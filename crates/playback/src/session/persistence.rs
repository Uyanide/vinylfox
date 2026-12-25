//! The store thread folds an unsuccessful incremental save into its successor.
//! Only the latest scalar state survives, while each list survives until replaced.

use super::*;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

pub struct Restore {
    pub(super) saved: Saved,
    pub(super) recovery: Recovery,
}

pub(super) enum Recovery {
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

#[derive(Clone, Default)]
pub struct SaveStatus(Arc<Progress>);

#[derive(Default)]
struct Progress {
    // Only the writer touches the payload. The main loop observes the outcome without waiting.
    retry: Mutex<Option<Write>>,
    failed: AtomicBool,
    unrecoverable: AtomicBool,
}

impl SaveStatus {
    pub fn failed(&self) -> bool {
        self.0.failed.load(Ordering::Acquire) || self.0.unrecoverable.load(Ordering::Acquire)
    }

    fn commit(&self, conn: &mut Connection, mut write: Write, playlist: Option<PlaylistId>) {
        if self.0.unrecoverable.load(Ordering::Acquire) {
            return;
        }
        let mut retry = self.0.retry.lock().unwrap();
        if let Some(old) = retry.take() {
            write.inherit(old, playlist.is_some());
        }
        let result = state::persist(conn, &write, playlist);
        self.0.failed.store(result.is_err(), Ordering::Release);
        if let Err(err) = result {
            tracing::warn!("cannot save playback state: {err:#}");
            // Freeze the binding before the next edit can change the playlist.
            if let Some(id) = playlist {
                match playlists::entries(conn, id) {
                    Ok(entries) => {
                        write.entries = Some(
                            entries
                                .into_iter()
                                .map(|e| (SourceEntry { id: e.id, track: e.track }, e.info))
                                .collect(),
                        )
                    }
                    Err(err) => {
                        tracing::warn!("cannot snapshot failed binding: {err:#}");
                        self.0.unrecoverable.store(true, Ordering::Release);
                    }
                }
            }
            *retry = Some(write);
        }
    }
}

impl Write {
    fn snapshots(&mut self) -> impl Iterator<Item = (&TrackRef, &mut Option<TrackInfo>)> {
        self.entries
            .iter_mut()
            .flatten()
            .map(|(entry, info)| (&entry.track, info))
            .chain(self.stack.iter_mut().flatten().map(|(track, info)| (&*track, info)))
            .chain(self.current.iter_mut().map(|(pick, info)| (&pick.track, info)))
    }

    fn inherit(&mut self, mut old: Self, bound: bool) {
        // A track may move between lists. The newest snapshot wins across all of them.
        let mut info = Snapshots::new();
        for (track, slot) in old.snapshots().chain(self.snapshots()) {
            if let Some(value) = slot.take() {
                info.insert(track.clone(), value);
            }
        }
        if !bound {
            self.entries = self.entries.take().or(old.entries);
        }
        self.stack = self.stack.take().or(old.stack);
        self.deck = self.deck.take().or(old.deck);
        self.skipped = self.skipped.take().or(old.skipped);
        for (track, slot) in self.snapshots() {
            *slot = info.remove(track);
        }
    }
}

impl Session {
    pub fn source_writes(&self) -> u64 {
        self.source_writes
    }

    pub fn after_writes(&self, done: impl FnOnce() + Send + 'static) -> Result<()> {
        self.store.submit(move |_| done())
    }

    /// Hands the saved source's total length to `done` on the store thread, after every
    /// write made so far.
    pub fn total(&self, done: impl FnOnce(Option<refs::Total>) + Send + 'static) -> Result<()> {
        let status = self.saves.clone();
        let unread = self.protects_unread_queue();
        self.store.submit(move |conn| {
            if unread || status.failed() {
                return done(None);
            }
            done(
                state::total(conn)
                    .inspect_err(|err| tracing::warn!("cannot sum the queue's durations: {err:#}"))
                    .ok(),
            );
        })
    }

    /// Writes at once when a list changed; the rest waits for the next coalesced write.
    pub(super) fn save_changes(&mut self, snapshots: &Snapshots) {
        if self.player.peek_changes() != Changes::default() {
            self.write(snapshots, None);
        }
    }

    /// Only a fresh playlist read can supply the saved entries directly. A restored
    /// binding can carry a different snapshot if an edit committed before a crash.
    pub(super) fn write_source(&mut self) {
        let bound = self.bound();
        if let Some(deferred) = &mut self.deferred {
            deferred.playlist = bound;
            return;
        }
        self.persist(&Snapshots::new(), None, bound);
    }

    pub(super) fn write(&mut self, snapshots: &Snapshots, position: Option<Duration>) {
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

    pub(super) fn persist(
        &mut self,
        snapshots: &Snapshots,
        position: Option<Duration>,
        playlist: Option<PlaylistId>,
    ) {
        // A failed read gives scalar changes and idle shutdown no authority to erase a queue.
        if let Some(held) = &mut self.while_unread {
            // Replacing the source keeps the stack, including remote tracks added during recovery.
            held.extend(snapshots.clone());
            if !self.player.peek_changes().entries {
                return;
            }
            self.player.mark_all_changed();
        }
        let held = self.while_unread.take();
        let write = self.build(held.as_ref().unwrap_or(snapshots), position, playlist.is_some());
        let status = self.saves.clone();
        if let Err(err) = self.store.submit(move |conn| status.commit(conn, write, playlist)) {
            self.saves.0.unrecoverable.store(true, Ordering::Release);
            tracing::warn!("cannot queue playback state: {err:#}");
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
