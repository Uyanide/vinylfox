//! The player with what lives beside its queue (its source, the volume), kept in the
//! store so a restart finds it as it was.
//!
//! List changes are written at once; position and cursors at most every
//! `STATE_FLUSH_INTERVAL`, and on pause, seek, stop and shutdown.

#[cfg(any(test, feature = "test-support"))]
mod blocking;
mod station;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::listen::Listen;
use crate::player::{Notice, Player, PlayerEvent};
use crate::state::{self, Saved, Source, Write};
use anyhow::Result;
use provider::TrackRef;
use queue::{Changes, EntryId, Queue, Repeat, SourceEntry, StackId};
use rusqlite::Connection;
use store::StoreHandle;
use store::playlists::{self, Entry, Kind, Playlist, PlaylistId};
use store::refs::{self, TrackInfo};

/// Longest a change of position or cursor waits to be written; what `kill -9` can lose.
const STATE_FLUSH_INTERVAL: Duration = Duration::from_secs(5);

/// Snapshots of tracks of other providers, stored with their refs on first write.
type Snapshots = HashMap<TrackRef, TrackInfo>;

pub struct Restore {
    saved: Saved,
    recovery: Recovery,
}

enum Recovery {
    Loaded,
    Invalid,
    Unread,
}

impl Restore {
    pub fn load(conn: &Connection) -> Self {
        match Self::read(conn) {
            Ok(saved) => Self { saved, recovery: Recovery::Loaded },
            Err(err) => {
                tracing::warn!("cannot read the saved playback state, starting afresh: {err:#}");
                let recovery = match err.downcast_ref::<rusqlite::Error>() {
                    Some(
                        rusqlite::Error::InvalidColumnType(..)
                        | rusqlite::Error::IntegralValueOutOfRange(..),
                    ) => Recovery::Invalid,
                    _ => Recovery::Unread,
                };
                Self { saved: Saved::default(), recovery }
            }
        }
    }

    fn read(conn: &Connection) -> Result<Saved> {
        let mut saved = state::load(conn)?;
        if let Some(Source::Playlist { id, name }) = &mut saved.source {
            match playlists::get(conn, *id) {
                Ok(list) => *name = list.name,
                Err(error) if error.downcast_ref() == Some(&playlists::Refusal::NoSuchPlaylist) => {
                    saved.source = Some(Source::Deleted { name: name.take().unwrap_or_default() })
                }
                Err(error) => tracing::warn!("cannot verify playlist binding: {error:#}"),
            }
        }
        Ok(saved)
    }
}

#[derive(Default)]
struct Deferred {
    playlist: Option<PlaylistId>,
    snapshots: Snapshots,
    seek: Option<(engine::Token, Duration)>,
}

pub struct Session {
    station: station::Feed,
    unavailable: HashSet<TrackRef>,
    deferred: Option<Deferred>,
    player: Player,
    store: StoreHandle,
    source: Option<Source>,
    volume: f32,
    listen: Listen,
    /// When the state was last written.
    flushed: Instant,
    /// Something happened since then that a coalesced write should catch.
    dirty: bool,
    /// Counts the writes that carried the source's entries; the restored ones count as one.
    source_writes: u64,
    protect_unread: bool,
}

impl Session {
    pub fn from_saved(mut player: Player, store: StoreHandle, data: Restore) -> Self {
        let Restore { saved, recovery } = data;
        if let Some(engine) = player.engine() {
            engine.set_volume(saved.volume);
        }
        let mut queue = Queue::restore(saved.queue, fastrand::Rng::new());
        // The next save must replace the unread lists, or a later load brings them back.
        if matches!(recovery, Recovery::Invalid) {
            queue.mark_all_changed();
        }
        queue.set_streaming(matches!(saved.source, Some(Source::Station { .. })));
        player.restore(queue, saved.position);
        Self {
            station: station::Feed::default(),
            unavailable: HashSet::new(),
            deferred: None,
            player,
            store,
            source: saved.source,
            volume: saved.volume,
            listen: Listen::default(),
            flushed: Instant::now(),
            dirty: false,
            source_writes: 1,
            protect_unread: matches!(recovery, Recovery::Unread),
        }
    }

    pub fn start_playlist(
        &mut self,
        playlist: Playlist,
        entries: Vec<Entry>,
        start: Option<EntryId>,
    ) {
        let id = playlist.id;
        let source = match playlist.kind {
            Kind::History => return self.start(entries, start, Some(Source::History)),
            Kind::Smart(_) => Source::Smart { id, name: playlist.name.unwrap_or_default() },
            Kind::Favorites | Kind::Normal => Source::Playlist { id, name: playlist.name },
        };
        self.unavailable.clear();
        self.detach();
        self.source = Some(source);
        self.player.play_source(playlist_source(entries), start);
        self.write_source();
    }

    /// Plays entries nothing keeps in step, from no source the header can name.
    pub fn play_snapshot(&mut self, entries: Vec<Entry>, start: Option<EntryId>) {
        self.start(entries, start, None);
    }

    /// Plays library tracks a filter matched, from `start`, a track among them; `name` is
    /// the filter as the UI words it, kept for the header.
    pub fn play_filter(&mut self, tracks: &[i64], start: Option<i64>, name: String) {
        // Track ids as entry ids, as smart playlists have them: a filter lists a track once.
        let entry = |&id: &i64| Entry {
            id: EntryId(id.cast_unsigned()),
            track: refs::local(id),
            info: None,
        };
        let start = start.map(|id| EntryId(id.cast_unsigned()));
        self.start(tracks.iter().map(entry).collect(), start, Some(Source::Filter { name }));
    }

    pub fn play_search(
        &mut self,
        tracks: Vec<provider::SearchTrack>,
        start: usize,
        source: Source,
    ) {
        let hints = tracks.iter().filter(|t| !t.playable).map(|t| t.track.clone()).collect();
        // The same track can appear twice in a collection. Each position needs its own id.
        let entries = (1..)
            .zip(tracks)
            .map(|(id, item)| Entry { id: EntryId(id), track: item.track, info: item.info })
            .collect();
        self.start(entries, Some(EntryId(start as u64 + 1)), Some(source));
        self.unavailable = hints;
    }

    fn start(&mut self, entries: Vec<Entry>, start: Option<EntryId>, source: Option<Source>) {
        let (entries, snapshots) = split(entries);
        self.unavailable.clear();
        self.detach();
        self.source = source;
        self.player.play_source(entries, start);
        self.write(&snapshots, None);
    }

    pub fn refresh_playlist(&mut self, id: PlaylistId, entries: Vec<Entry>) {
        if self.bound() == Some(id) {
            self.player.update_source(playlist_source(entries));
            self.write_source();
        }
    }

    pub fn renamed(&mut self, id: PlaylistId, name: &str) {
        if let Some(Source::Playlist { id: bound, name: shown }) = &mut self.source
            && *bound == id
        {
            *shown = Some(name.to_owned());
            self.write(&Snapshots::new(), None);
        }
    }

    pub fn deleted(&mut self, id: PlaylistId) {
        if let Some(Source::Playlist { id: bound, name }) = &self.source
            && *bound == id
        {
            self.source = Some(Source::Deleted { name: name.clone().unwrap_or_default() });
            self.write(&Snapshots::new(), None);
        }
    }

    /// Saving an old track id after the store has retargeted it would drop its references.
    pub fn begin_relink(&mut self) {
        debug_assert!(self.deferred.is_none());
        self.deferred = Some(Deferred::default());
    }

    pub fn relinking(&self) -> bool {
        self.deferred.is_some()
    }

    pub fn finish_relink(&mut self, moved: Option<(i64, i64)>) {
        if let Some((lost, to)) = moved {
            self.player.retarget(&refs::local(lost), &refs::local(to));
        }
        let deferred = self.deferred.take().expect("relink started");
        let position = deferred
            .seek
            .and_then(|(token, to)| (self.player.heard_token() == Some(token)).then_some(to));
        self.persist(&deferred.snapshots, position, deferred.playlist);
    }

    pub fn push_next(&mut self, track: TrackRef, info: Option<TrackInfo>) -> StackId {
        let snapshots: Snapshots = info.map(|info| (track.clone(), info)).into_iter().collect();
        let id = self.player.push_next(track);
        self.save_changes(&snapshots);
        id
    }

    /// Queues source entry `id` to play next.
    pub fn push_entry(&mut self, id: EntryId) {
        let Some(entry) = self.player.queue().entry(id) else { return };
        let track = entry.track.clone();
        self.push_next(track, None);
    }

    /// Plays stack entry `id` now; the rest of the stack stays as it was.
    pub fn play_next_now(&mut self, id: StackId) {
        if self.player.engine().is_none() {
            return;
        }
        if !self.player.move_next(id, 0) {
            return;
        }
        self.player.next();
        self.save_changes(&Snapshots::new());
    }

    pub fn remove_next(&mut self, id: StackId) {
        self.player.remove_next(id);
        self.save_changes(&Snapshots::new());
    }

    pub fn skip(&mut self, id: EntryId) {
        self.player.skip(id);
        self.check_tail();
        self.save_changes(&Snapshots::new());
    }

    pub fn pick(&mut self, id: EntryId) {
        self.player.pick(id);
        self.save_changes(&Snapshots::new());
    }

    pub fn next(&mut self) {
        self.player.next();
        self.save_changes(&Snapshots::new());
    }

    pub fn prev(&mut self) {
        self.player.prev();
        self.save_changes(&Snapshots::new());
    }

    pub fn reload_audio(&mut self) {
        self.player.reload_audio();
        self.save_changes(&Snapshots::new());
    }

    pub fn play(&mut self) {
        self.player.play();
        self.save_changes(&Snapshots::new());
    }

    pub fn pause(&mut self) {
        let Some(engine) = self.player.engine() else {
            return;
        };
        engine.pause();
        self.write(&Snapshots::new(), None);
    }

    /// The target is what gets saved: the engine reports the new position only once it got
    /// there.
    ///
    /// Without a position there is nothing to seek, and saving the target would make a
    /// restart resume there.
    pub fn seek(&mut self, to: Duration) {
        if self.player.engine().is_none() || self.player.position().is_none() {
            return;
        }
        self.player.seek(to);
        self.write(&Snapshots::new(), Some(to));
    }

    /// Empties the queue, which then has no source, and stops.
    pub fn clear_queue(&mut self) {
        self.unavailable.clear();
        self.detach();
        self.source = None;
        self.player.clear();
        self.write(&Snapshots::new(), None);
    }

    pub fn stop(&mut self) {
        if self.player.engine().is_none() {
            return;
        }
        self.player.stop();
        self.write(&Snapshots::new(), None);
    }

    pub fn set_repeat(&mut self, repeat: Repeat) {
        self.player.set_repeat(repeat);
        self.write(&Snapshots::new(), None);
    }

    pub fn set_shuffle(&mut self, on: bool) {
        if let Some(Source::Station { shuffle, .. }) = &mut self.source {
            *shuffle = on;
        } else {
            self.player.set_shuffle(on);
        }
        self.write(&Snapshots::new(), None);
    }

    /// The user-facing level, `0.0..=1.0`; the engine takes it unchanged.
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = if volume.is_nan() { 0.0 } else { volume.clamp(0.0, 1.0) };
        if let Some(engine) = self.player.engine() {
            engine.set_volume(self.volume);
        }
        self.write(&Snapshots::new(), None);
    }

    pub fn handle(&mut self, event: PlayerEvent) -> Vec<Notice> {
        if let PlayerEvent::Batch { request, epoch, result } = event {
            return self.receive_batch(request, epoch, result);
        }
        let started = match &event {
            PlayerEvent::Engine(engine::Event::Started { token, .. }) => Some(*token),
            _ => None,
        };
        let failed = matches!(
            event,
            PlayerEvent::Resolved { result: Err(_), .. }
                | PlayerEvent::Engine(engine::Event::Failed { .. })
        );
        let notices = self.player.handle(event);
        if started == self.player.heard_token()
            && let Some(track) = self.player.heard_track()
        {
            self.unavailable.remove(track);
        }
        if started.is_some() || failed {
            self.check_tail();
        }
        self.dirty = true;
        self.save_changes(&Snapshots::new());
        notices
    }

    /// Writes coalesced state once `STATE_FLUSH_INTERVAL` passed while playing or since an
    /// event.
    pub fn tick(&mut self, now: Instant) {
        self.retry_station(now);
        let playing = self.player.is_running() && self.player.position().is_some();
        if (playing || self.dirty) && now.duration_since(self.flushed) >= STATE_FLUSH_INTERVAL {
            self.write(&Snapshots::new(), None);
        }
    }

    /// The heard track, once per load, when enough of it was listened to that it counts as
    /// played. Listening is measured between calls, so call this on every tick; `Started` alone
    /// says nothing, as it also fires for a track restored paused.
    pub fn take_played(&mut self) -> Option<TrackRef> {
        let token = self.player.heard_token()?;
        let at = self.player.position()?;
        let duration = self.player.heard_info()?.duration;
        let played = self.listen.at(token, at, duration);
        played.then(|| self.player.heard_track().cloned()).flatten()
    }

    /// Store::close drains this final write before releasing the connection.
    pub fn shutdown(mut self) -> Player {
        debug_assert!(!self.relinking());
        self.write(&Snapshots::new(), None);
        self.player
    }

    pub fn marked_unavailable(&self, track: &TrackRef) -> bool {
        self.unavailable.contains(track)
    }

    pub fn player(&self) -> &Player {
        &self.player
    }

    pub fn source(&self) -> Option<&Source> {
        self.source.as_ref()
    }

    pub fn bound(&self) -> Option<PlaylistId> {
        self.source.as_ref().and_then(Source::bound)
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn source_writes(&self) -> u64 {
        self.source_writes
    }

    pub fn after_writes(&self, done: impl FnOnce() + Send + 'static) -> Result<()> {
        self.store.submit(move |_| done())
    }

    /// Hands the saved source's total length to `done` on the store thread, after every
    /// write made so far.
    pub fn total(&self, done: impl FnOnce(Option<refs::Total>) + Send + 'static) -> Result<()> {
        self.store.submit(move |conn| {
            done(
                state::total(conn)
                    .inspect_err(|err| tracing::warn!("cannot sum the queue's durations: {err:#}"))
                    .ok(),
            );
        })
    }

    /// Writes at once when a list changed; the rest waits for the next coalesced write.
    fn save_changes(&mut self, snapshots: &Snapshots) {
        if self.player.peek_changes() != Changes::default() {
            self.write(snapshots, None);
        }
    }

    /// Only a fresh playlist read can supply the saved entries directly. A restored
    /// binding can carry a different snapshot if an edit committed before a crash.
    fn write_source(&mut self) {
        let bound = self.bound();
        if let Some(deferred) = &mut self.deferred {
            deferred.playlist = bound;
            return;
        }
        self.persist(&Snapshots::new(), None, bound);
    }

    fn write(&mut self, snapshots: &Snapshots, position: Option<Duration>) {
        if let Some(deferred) = &mut self.deferred {
            deferred.snapshots.extend(snapshots.clone());
            // Loading and parked tracks already carry their target in Player. A
            // heard track can change before the engine reports the seek.
            if let Some(to) = position {
                deferred.seek = self.player.heard_token().map(|token| (token, to));
            }
            return;
        }
        self.persist(snapshots, position, None);
    }

    fn persist(
        &mut self,
        snapshots: &Snapshots,
        position: Option<Duration>,
        playlist: Option<PlaylistId>,
    ) {
        // A failed read gives scalar changes and idle shutdown no authority to erase a queue.
        if self.protect_unread {
            if !self.player.peek_changes().entries {
                return;
            }
            self.protect_unread = false;
            self.player.mark_all_changed();
        }
        let write = self.build(snapshots, position, playlist.is_some());
        let submitted = self.store.submit(move |conn| {
            if let Err(err) = state::persist(conn, &write, playlist) {
                tracing::warn!("cannot save playback state: {err:#}");
            }
        });
        if let Err(err) = submitted {
            tracing::warn!("cannot save playback state: {err:#}");
        }
        self.flushed = Instant::now();
        self.dirty = false;
    }

    /// The state to write, with the lists that changed since the last one.
    fn build(
        &mut self,
        snapshots: &Snapshots,
        position: Option<Duration>,
        copy_playlist: bool,
    ) -> Write {
        let changes = self.player.take_changes();
        self.source_writes += u64::from(changes.entries);
        let queue = self.player.queue();
        let state = queue.state_without_entries();
        let info = |track: &TrackRef| snapshots.get(track).cloned();
        let (deck_cursor, deck_detached) =
            state.deck.as_ref().map_or((None, false), |deck| (deck.cursor, deck.detached));
        Write {
            entries: (changes.entries && !copy_playlist).then(|| {
                queue.entries().iter().map(|entry| (entry.clone(), info(&entry.track))).collect()
            }),
            stack: changes
                .stack
                .then(|| state.stack.iter().map(|track| (track.clone(), info(track))).collect()),
            deck: changes.deck.then(|| state.deck.as_ref().map(|deck| deck.order.clone())),
            skipped: changes.skipped.then(|| state.skipped.clone()),
            cursor: state.cursor,
            detached: state.detached,
            deck_cursor,
            deck_detached,
            current: state.current.map(|current| {
                let info = info(&current.track);
                (current, info)
            }),
            position: position.or_else(|| self.player.position()).unwrap_or_default(),
            volume: self.volume,
            repeat: state.repeat,
            shuffle: state.deck.is_some(),
            source: self.source.clone(),
        }
    }
}

fn playlist_source(entries: Vec<Entry>) -> Vec<SourceEntry> {
    entries.into_iter().map(|entry| SourceEntry { id: entry.id, track: entry.track }).collect()
}

/// Source entries and the snapshots that came with them.
fn split(entries: Vec<Entry>) -> (Vec<SourceEntry>, Snapshots) {
    let mut snapshots = Snapshots::new();
    let source = entries
        .into_iter()
        .map(|entry| {
            if let Some(info) = entry.info {
                snapshots.insert(entry.track.clone(), info);
            }
            SourceEntry { id: entry.id, track: entry.track }
        })
        .collect();
    (source, snapshots)
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::Store;

    #[test]
    fn binding_survives_without_output_and_is_checked_on_restore() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        store::migrate(&mut db, store::MIGRATIONS)?;
        let id = playlists::create(&mut db, "first", None)?;
        let track = |id: &str| TrackRef { provider: "remote".into(), id: id.into() };
        playlists::add(&mut db, id, &[(track("a"), None), (track("b"), None)])?;
        let store = Store::spawn(db)?;
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let restart = || {
            let player = Player::new(
                None,
                Default::default(),
                runtime.handle().clone(),
                std::sync::Arc::new(|_| panic!("unexpected resolution")),
                fastrand::Rng::new(),
            );
            Session::restore(player, store.handle())
        };
        let mut session = restart()?;
        session.play_playlist(id, None)?;
        session.rename_playlist(id, "second".into())?;
        let renamed = Source::Playlist { id, name: Some("second".into()) };
        session.next();
        assert_eq!(session.player().queue().current().unwrap().track, track("a"));
        assert!(session.toggle_favorite(track("a"))?);
        assert_eq!(session.source(), Some(&renamed));
        drop(session.shutdown());
        let mut session = restart()?;
        assert_eq!(session.source(), Some(&renamed));
        assert_eq!(session.player().queue().current().unwrap().track, track("a"));
        session.delete_playlist(id)?;
        let deleted = Source::Deleted { name: "second".into() };
        assert_eq!(session.source(), Some(&deleted));
        drop(session.shutdown());
        let mut session = restart()?;
        assert_eq!(session.source(), Some(&deleted));

        let id = store.handle().call(|db| playlists::create(db, "third", None))??;
        session.play_playlist(id, None)?;
        drop(session.shutdown());
        store.handle().call(move |db| playlists::rename(db, id, "fourth"))??;
        let session = restart()?;
        assert_eq!(session.source(), Some(&Source::Playlist { id, name: Some("fourth".into()) }));
        drop(session.shutdown());
        store.handle().call(move |db| playlists::delete(db, id))??;
        assert_eq!(restart()?.source(), Some(&Source::Deleted { name: "fourth".into() }));
        store.close();
        Ok(())
    }
}
