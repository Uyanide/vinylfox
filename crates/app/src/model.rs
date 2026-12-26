//! Read models follow the current and next resources selected by playback.

mod targets;
use crate::{event::AppEvent, reader::Lookup};
use config::Config;
use playback::session::Session;
use provider::TrackRef;
use std::{path::Path, sync::mpsc::Sender, time::Instant};
use store::{read::Details, refs::Total};
pub(crate) use targets::{Target, Targets};
use ui::{
    View,
    rows::{ROW_RETRY_DELAY, Rows},
};

#[derive(Default)]
pub struct Model {
    pub rows: Rows,
    snapshots: u64,
    pub lyrics: crate::words::Lyrics,
    pub position: Option<std::time::Duration>,
    asked: Option<TrackRef>,
    details_seq: u64,
    details: Option<(TrackRef, Details)>,
    details_retry: Option<Instant>,
    targets: Targets,
    asked_next: Option<u64>,
    // A favorite edit needs a fresh read of the same target without cancelling other resources.
    next_read: u64,
    /// Shown as soon as the track is current, until the read made then replaces them.
    next_details: Option<Details>,
    asked_total: Option<u64>,
    total: Option<(u64, Total)>,
    total_retry: Option<Instant>,
}

impl Model {
    pub fn details(&self, session: &Session) -> Option<&Details> {
        let current = session.player().queue().current()?;
        self.details
            .as_ref()
            .filter(|(track, _)| track == &current.track)
            .map(|(_, details)| details)
    }

    pub fn invalidate_details(&mut self) {
        self.asked = None;
        self.asked_next = None;
        self.next_details = None;
    }

    pub fn library_changed(&mut self) {
        self.targets.invalidate(true);
        self.invalidate_details();
        self.asked_total = None;
        self.rows.clear();
    }

    pub fn snapshots_changed(&mut self, revision: u64) -> bool {
        if self.snapshots == revision {
            return false;
        }
        self.snapshots = revision;
        self.targets.invalidate(false);
        self.rows.snapshots_changed();
        self.invalidate_details();
        self.asked_total = None;
        true
    }

    pub fn request_rows(
        &mut self,
        session: &Session,
        lookup: &Lookup,
        mut tracks: Vec<TrackRef>,
        now: Instant,
    ) {
        // Leave deferred snapshots unclaimed until finish_relink submits their write.
        let local = |track: &TrackRef| track.provider == store::LOCAL_PROVIDER;
        if session.relinking() {
            tracks.retain(local);
        }
        let wanted = self.rows.ask(tracks);
        if wanted.is_empty() {
            return;
        }
        let generation = self.rows.generation();
        if wanted.iter().all(local) {
            lookup.rows(generation, wanted)();
        } else if let Err(err) = session.after_writes(lookup.rows(generation, wanted.clone())) {
            tracing::warn!(%err, "cannot schedule rows");
            self.rows.insert(generation, Vec::new(), wanted, now);
        }
    }

    pub fn refresh(
        &mut self,
        session: &Session,
        lookup: &Lookup,
        artwork: &mut crate::artwork::Artwork,
        side: Option<u32>,
        tx: &Sender<AppEvent>,
        now: Instant,
    ) {
        if self.details_retry.take_if(|at| *at <= now).is_some() {
            self.asked = None;
        }
        if self.total_retry.take_if(|at| *at <= now).is_some() {
            self.asked_total = None;
        }
        let current = session.player().queue().current();
        let current = current.map(|pick| &pick.track);
        let next = session.player().lined_up().filter(|_| !session.relinking());
        self.targets.follow(current, next);
        self.lyrics.refresh(&self.targets, tx);
        artwork.follow(&self.targets, side);
        let snapshot = current.is_some_and(|track| track.provider != store::LOCAL_PROVIDER);
        if current != self.asked.as_ref() && !(snapshot && session.relinking()) {
            self.details_retry = None;
            self.details_seq += 1;
            self.asked = current.cloned();
            // The queue write may be the first time this reference has a snapshot.
            let request = lookup.details(self.details_seq, self.asked.clone());
            if !snapshot {
                request();
            } else if let Err(err) = session.after_writes(request) {
                tracing::warn!(%err, "cannot schedule details");
                self.details_retry = Some(now + ROW_RETRY_DELAY);
            }
        }
        if !session.relinking() && Some(session.source_writes()) != self.asked_total {
            let (writes, tx) = (session.source_writes(), tx.clone());
            self.total_retry = None;
            if let Err(err) = session.total(move |total| {
                let _ = tx.send(AppEvent::SourceTotal { writes, total });
            }) {
                tracing::warn!("cannot request the queue's durations: {err:#}");
                self.total_retry = Some(now + ROW_RETRY_DELAY);
            }
            self.asked_total = Some(writes);
        }
        // Kept for a track no longer current, they would show again, stale, when it returns.
        if self.details.as_ref().is_some_and(|(track, _)| Some(track) != current) {
            self.details = None;
        }
        if self.details.is_none()
            && let Some(target) = &self.targets.current
            && self.asked_next == Some(target.seq)
        {
            self.details = self.next_details.take().map(|info| (target.track.clone(), info));
        }
        if let Some((seq, track)) = self.request_next_details()
            && let Err(err) = session.after_writes(lookup.next_details(seq, track))
        {
            tracing::warn!(%err,"cannot schedule the next track's details");
        }
    }

    fn request_next_details(&mut self) -> Option<(u64, TrackRef)> {
        let next = self.targets.next.as_ref();
        let target = next.map(|t| t.seq);
        if self.asked_next == target {
            return None;
        }
        self.asked_next = target;
        self.next_details = None;
        let next = next?;
        self.next_read += 1;
        Some((self.next_read, next.track.clone()))
    }

    pub fn next_details_read(&mut self, seq: u64, track: TrackRef, found: Option<Details>) {
        if self.next_read == seq
            && self
                .targets
                .next
                .as_ref()
                .is_some_and(|t| self.asked_next == Some(t.seq) && t.track == track)
        {
            self.next_details = found;
        }
    }

    pub fn details_read(
        &mut self,
        seq: u64,
        track: TrackRef,
        found: Option<Details>,
        now: Instant,
    ) -> bool {
        if seq != self.details_seq || self.asked.as_ref() != Some(&track) {
            return false;
        }
        if let Some(found) = found {
            // Editing the lyrics tag changes the file's revision and nothing shown.
            if self
                .details
                .as_ref()
                .is_some_and(|(_, old)| old.revision != found.revision || old.info != found.info)
            {
                self.lyrics.library_changed();
            }
            self.details = Some((track, found));
            true
        } else {
            self.details_retry = Some(now + ROW_RETRY_DELAY);
            false
        }
    }

    pub fn total_read(&mut self, writes: u64, found: Option<Total>, now: Instant) -> bool {
        if Some(writes) != self.asked_total {
            return false;
        }
        if let Some(found) = found {
            self.total = Some((writes, found));
            true
        } else {
            self.total_retry = Some(now + ROW_RETRY_DELAY);
            false
        }
    }

    pub fn view<'a>(
        &'a self,
        config: &'a Config,
        config_file: &'a Path,
        session: &'a Session,
        cover: &crate::cover::Cover,
    ) -> View<'a> {
        let duration = self
            .total
            .filter(|(writes, _)| !session.relinking() && *writes == session.source_writes())
            .map(|(_, value)| value);
        View {
            config,
            config_file,
            playback: Some(session.view()),
            details: self.details(session),
            position: self.position,
            lyrics: self.lyrics.view(),
            lyric_state: self.lyrics.state(),
            rows: Some(&self.rows),
            total: duration,
            cover: cover.art(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use playback::player::Player;
    use std::{
        sync::{Arc, mpsc},
        time::Duration,
    };
    use store::Store;

    #[test]
    fn a_change_drops_the_next_details_read_before_it() {
        let track = store::refs::local(1);
        let found = || Some(Details::default());
        let mut model = Model::default();
        model.targets.follow(None, Some(&track));
        let target = model.targets.next.clone();
        let (first, _) = model.request_next_details().unwrap();
        model.next_details_read(first, track.clone(), found());
        assert!(model.next_details.is_some());
        model.invalidate_details();
        assert!(model.next_details.is_none());
        // Asked again while the old answer is under way.
        assert_eq!(model.targets.next, target);
        let (second, _) = model.request_next_details().unwrap();
        model.next_details_read(first, track.clone(), found());
        assert!(model.next_details.is_none());
        model.next_details_read(second, track, found());
        assert!(model.next_details.is_some());
    }

    #[test]
    fn first_snapshot_precedes_details_and_rows_even_across_relink() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join(crate::consts::DB_FILE_NAME);
        let store = Store::spawn(store::open(&db)?)?;
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let handle = runtime.handle().clone();
        let player = Player::new(
            None,
            Default::default(),
            handle.clone(),
            Arc::new(|_| panic!()),
            fastrand::Rng::new(),
        );
        let mut session = Session::restore(player, store.handle())?;
        let (tx, rx) = mpsc::channel();
        let (lookup, reader) =
            Lookup::spawn(store::open_reader(&db)?, Default::default(), handle, tx.clone())?;
        let mut model = Model::default();
        let mut artwork = crate::artwork::Artwork::default();
        let wait = Duration::from_secs(3);
        for id in ["first", "deferred"] {
            let (release, gate) = mpsc::channel();
            store.handle().submit(move |_| {
                let _ = gate.recv_timeout(wait);
            })?;
            let track = TrackRef { provider: "remote".into(), id: "same".into() };
            let info = provider::TrackInfo { title: Some(id.into()), ..Default::default() };
            if id == "deferred" {
                session.begin_relink();
            }
            session.play_search(
                vec![provider::SearchTrack {
                    playable: true,
                    track: track.clone(),
                    info: Some(info.clone()),
                }],
                0,
                playback::Source::Search { name: id.into() },
            );
            model.snapshots_changed(store.handle().snapshot_revision());
            let mut request = |session: &Session| {
                let now = Instant::now();
                model.refresh(session, &lookup, &mut artwork, None, &tx, now);
                model.request_rows(session, &lookup, vec![track.clone()], now);
            };
            request(&session);
            // A reader barrier would arrive after either premature lookup.
            let queries = lookup.queries(crate::event::FrontId::next());
            queries.request(ui::Query::Playlists(ui::PlaylistsRequest::List { seq: 1 }));
            assert!(matches!(rx.recv_timeout(wait)?, AppEvent::Front(..)));
            if session.relinking() {
                session.finish_relink(None);
                request(&session);
            }
            release.send(())?;
            let (mut details, mut rows, mut total) = (false, false, false);
            while !(details && rows && total) {
                match rx.recv_timeout(wait)? {
                    AppEvent::Details { seq, track, details: Some(d) } => {
                        assert_eq!(d.info.as_ref(), Some(&info));
                        assert!(model.details_read(seq, track, Some(d), Instant::now()));
                        details = true;
                    }
                    AppEvent::Rows { generation, found, failed } => {
                        assert_eq!(found[0].1.info, info);
                        model.rows.insert(generation, found, failed, Instant::now());
                        rows = true;
                    }
                    AppEvent::SourceTotal { .. } => total = true,
                    _ => panic!("unexpected lookup result"),
                }
            }
        }
        drop(lookup);
        reader.finish(Instant::now() + wait);
        drop(session.shutdown());
        store.close();
        Ok(())
    }
}
