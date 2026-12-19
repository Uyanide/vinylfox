use crate::{event::AppEvent, reader::Lookup};
use config::Config;
use playback::session::Session;
use provider::TrackRef;
use std::{path::Path, sync::mpsc::Sender, time::Instant};
use store::{read::Details, refs::Total};
use ui::{
    View,
    rows::{ROW_RETRY_DELAY, Rows},
};

#[derive(Default)]
pub struct Model {
    pub rows: Rows,
    pub lyrics: crate::words::Lyrics,
    pub position: Option<std::time::Duration>,
    asked: Option<TrackRef>,
    details_seq: u64,
    details: Option<(TrackRef, Details)>,
    details_retry: Option<Instant>,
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
    }

    pub fn library_changed(&mut self) {
        self.invalidate_details();
        self.asked_total = None;
        self.rows.clear();
    }

    pub fn refresh(
        &mut self,
        session: &Session,
        lookup: &Lookup,
        cover: &mut crate::cover::Cover,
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
        self.lyrics.refresh(current, tx);
        cover.refresh(current);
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
            session: Some(session),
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
