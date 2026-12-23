//! Blocking adapters for tests that drive a session without the application loop.

use super::*;
use store::lost;

impl Session {
    /// Blocking convenience for callers without an event loop.
    pub fn restore(player: Player, store: StoreHandle) -> Result<Self> {
        let data = store.call(|conn| Restore::load(conn))?;
        Ok(Self::from_saved(player, store, data))
    }

    /// Plays a playlist: a list (Favorites included) binds the queue, so its edits reach it;
    /// a smart playlist or the history plays as a snapshot.
    pub fn play_playlist(&mut self, id: PlaylistId, start: Option<EntryId>) -> Result<()> {
        let (playlist, entries) = self.store.call(move |conn| {
            anyhow::Ok((playlists::get(conn, id)?, playlists::playable(conn, id)?))
        })??;
        self.start_playlist(playlist, entries, start);
        Ok(())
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
            self.refresh_playlist(id, entries);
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
        self.renamed(id, &name);
        Ok(name)
    }

    /// Deletes a playlist; when it is the bound one, the queue plays on unbound under its name.
    pub fn delete_playlist(&mut self, id: PlaylistId) -> Result<()> {
        self.store.call(move |conn| playlists::delete(conn, id))??;
        self.deleted(id);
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
        self.begin_relink();
        if let (Some(id), Some(entries)) = (bound, entries) {
            self.refresh_playlist(id, entries);
        }
        self.finish_relink(moved.then_some((lost, to)));
        Ok(moved)
    }
}
