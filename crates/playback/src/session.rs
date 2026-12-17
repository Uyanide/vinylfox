//! The player with what lives beside its queue (its source, the volume), kept in the
//! store so a restart finds it as it was.
//!
//! List changes are written at once; position and cursors at most every
//! `STATE_FLUSH_INTERVAL`, and on pause, seek, stop and shutdown.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::player::{Notice, Player, PlayerEvent};
use crate::state::{self, Saved, Source, Write};
use anyhow::Result;
use provider::TrackRef;
use queue::{Changes, EntryId, Queue, Repeat, SourceEntry, StackId};
use rusqlite::Connection;
use store::StoreHandle;
use store::lost;
use store::playlists::{self, Entry, Kind, PlaylistId};
use store::refs::{self, TrackInfo};

/// Longest a change of position or cursor waits to be written; what `kill -9` can lose.
const STATE_FLUSH_INTERVAL: Duration = Duration::from_secs(5);

/// Snapshots of tracks of other providers, stored with their refs on first write.
type Snapshots = HashMap<TrackRef, TrackInfo>;

pub struct Session {
    player: Player,
    store: StoreHandle,
    source: Option<Source>,
    volume: f32,
    /// When the state was last written.
    flushed: Instant,
    /// Something happened since then that a coalesced write should catch.
    dirty: bool,
    /// Counts the writes that carried the source's entries; the restored ones count as one.
    source_writes: u64,
}

impl Session {
    /// Restores the saved state into `player`, paused; a store that never saved has nothing
    /// to restore, and one that cannot be read restores the defaults.
    pub fn restore(mut player: Player, store: StoreHandle) -> Result<Self> {
        let (saved, unreadable) = match store.call(|conn| {
            let mut saved = state::load(conn)?;
            if let Some(Source::Playlist { id, name }) = &mut saved.source {
                match playlists::get(conn, *id) {
                    Ok(list) => *name = list.name,
                    Err(error)
                        if error.downcast_ref() == Some(&playlists::Refusal::NoSuchPlaylist) =>
                    {
                        saved.source =
                            Some(Source::Deleted { name: name.take().unwrap_or_default() })
                    }
                    Err(error) => tracing::warn!("cannot verify playlist binding: {error:#}"),
                }
            }
            anyhow::Ok(saved)
        })? {
            Ok(saved) => (saved, false),
            Err(err) => {
                tracing::warn!("cannot read the saved playback state, starting afresh: {err:#}");
                (Saved::default(), true)
            }
        };
        if let Some(engine) = player.engine() {
            engine.set_volume(saved.volume);
        }
        let mut queue = Queue::restore(saved.queue, fastrand::Rng::new());
        // The next save must replace the unread lists, or a later load brings them back.
        if unreadable {
            queue.mark_all_changed();
        }
        player.restore(queue, saved.position);
        Ok(Self {
            player,
            store,
            source: saved.source,
            volume: saved.volume,
            flushed: Instant::now(),
            dirty: false,
            source_writes: 1,
        })
    }

    /// Plays a playlist: a list (Favorites included) binds the queue, so its edits reach it;
    /// a smart playlist plays as a snapshot.
    pub fn play_playlist(&mut self, id: PlaylistId, start: Option<EntryId>) -> Result<()> {
        let (playlist, entries) = self.store.call(move |conn| {
            anyhow::Ok((playlists::get(conn, id)?, playlists::entries(conn, id)?))
        })??;
        let source = match playlist.kind {
            Kind::Smart(_) => Source::Smart { id, name: playlist.name.unwrap_or_default() },
            Kind::Favorites | Kind::Normal => Source::Playlist { id, name: playlist.name },
        };
        self.start(entries, start, Some(source));
        Ok(())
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
        // The same track can appear twice in a collection. Each position needs its own id.
        let entries = (1..)
            .zip(tracks)
            .map(|(id, item)| Entry { id: EntryId(id), track: item.track, info: item.info })
            .collect();
        self.start(entries, Some(EntryId(start as u64 + 1)), Some(source));
    }

    fn start(&mut self, entries: Vec<Entry>, start: Option<EntryId>, source: Option<Source>) {
        let (entries, snapshots) = split(entries);
        self.source = source;
        self.player.play_source(entries, start);
        self.write(&snapshots, None);
    }

    /// Runs a playlist change; when it is the bound playlist, its new entries reach the queue.
    pub fn edit_playlist<R: Send + 'static>(
        &mut self,
        id: PlaylistId,
        edit: impl FnOnce(&mut Connection) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let bound = self.bound() == Some(id);
        let (result, entries) = self.store.call(move |conn| {
            let result = edit(conn)?;
            let entries = bound.then(|| playlists::entries(conn, id)).transpose()?;
            anyhow::Ok((result, entries))
        })??;
        if let Some(entries) = entries {
            let (source, snapshots) = split(entries);
            self.player.update_source(source);
            self.save_changes(&snapshots);
        }
        Ok(result)
    }

    /// Likes `track` if it is not in Favorites, else unlikes it; returns whether it is in now.
    pub fn toggle_favorite(&mut self, track: TrackRef) -> Result<bool> {
        let favorites = self.store.call(|conn| playlists::favorites(conn))??;
        self.edit_playlist(favorites, move |conn| {
            let on = !playlists::is_favorite(conn, &track)?;
            playlists::set_favorite(conn, &track, None, on)?;
            Ok(on)
        })
    }

    /// Renames a playlist; when it is the bound one, the queue's source takes the new name.
    pub fn rename_playlist(&mut self, id: PlaylistId, name: String) -> Result<String> {
        let name = self.store.call(move |conn| playlists::rename(conn, id, &name))??;
        if let Some(Source::Playlist { id: bound, name: shown }) = &mut self.source
            && *bound == id
        {
            *shown = Some(name.clone());
            self.write(&Snapshots::new(), None);
        }
        Ok(name)
    }

    /// Deletes a playlist; when it is the bound one, the queue plays on unbound under its name.
    pub fn delete_playlist(&mut self, id: PlaylistId) -> Result<()> {
        self.store.call(move |conn| playlists::delete(conn, id))??;
        if let Some(Source::Playlist { id: bound, name }) = &self.source
            && *bound == id
        {
            self.source = Some(Source::Deleted { name: name.clone().unwrap_or_default() });
            self.write(&Snapshots::new(), None);
        }
        Ok(())
    }

    /// Moves every reference of lost library track `lost` to `to`, the queue's included; the
    /// bound playlist's entries reach the queue, as it may have lost one.
    pub fn relink(&mut self, lost: i64, to: i64) -> Result<bool> {
        let bound = self.bound();
        let (moved, entries) = self.store.call(move |conn| {
            let moved = lost::relink(conn, lost, to)?;
            let entries =
                bound.filter(|_| moved).map(|id| playlists::entries(conn, id)).transpose()?;
            anyhow::Ok((moved, entries))
        })??;
        if !moved {
            return Ok(false);
        }
        self.player.retarget(&refs::local(lost), &refs::local(to));
        let (source, snapshots) = entries.map(split).unzip();
        if let Some(source) = source {
            self.player.update_source(source);
        }
        self.write(&snapshots.unwrap_or_default(), None);
        Ok(true)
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
        self.player.set_shuffle(on);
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
        let notices = self.player.handle(event);
        self.dirty = true;
        self.save_changes(&Snapshots::new());
        notices
    }

    /// Writes coalesced state once `STATE_FLUSH_INTERVAL` passed while playing or since an
    /// event.
    pub fn tick(&mut self, now: Instant) {
        let playing = self.player.is_running() && self.player.position().is_some();
        if (playing || self.dirty) && now.duration_since(self.flushed) >= STATE_FLUSH_INTERVAL {
            self.write(&Snapshots::new(), None);
        }
    }

    /// Writes the final state and waits for it; dropping the player stops the engine.
    pub fn shutdown(mut self) -> Player {
        let write = self.build(&Snapshots::new(), None);
        match self.store.call(move |conn| state::save(conn, &write)) {
            Ok(Ok(())) => {}
            Ok(Err(err)) | Err(err) => tracing::warn!("cannot save playback state: {err:#}"),
        }
        self.player
    }

    pub fn player(&self) -> &Player {
        &self.player
    }

    pub fn source(&self) -> Option<&Source> {
        self.source.as_ref()
    }

    fn bound(&self) -> Option<PlaylistId> {
        self.source.as_ref().and_then(Source::bound)
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn source_writes(&self) -> u64 {
        self.source_writes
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

    fn write(&mut self, snapshots: &Snapshots, position: Option<Duration>) {
        let write = self.build(snapshots, position);
        let submitted = self.store.submit(move |conn| {
            if let Err(err) = state::save(conn, &write) {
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
    fn build(&mut self, snapshots: &Snapshots, position: Option<Duration>) -> Write {
        let changes = self.player.take_changes();
        self.source_writes += u64::from(changes.entries);
        let state = self.player.queue().state();
        let info = |track: &TrackRef| snapshots.get(track).cloned();
        let (deck_cursor, deck_detached) =
            state.deck.as_ref().map_or((None, false), |deck| (deck.cursor, deck.detached));
        Write {
            entries: changes.entries.then(|| {
                state.entries.iter().map(|entry| (entry.clone(), info(&entry.track))).collect()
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
