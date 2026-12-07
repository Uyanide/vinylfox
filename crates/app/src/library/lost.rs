//! Lost tracks: vanished files kept as missing or broken for their references.
#![cfg_attr(not(test), expect(dead_code, reason = "first caller is the library view"))]

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension};

use crate::refs;

/// Present tracks the file of lost track `id` may have become: equal size and match key.
pub fn candidates(conn: &Connection, id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT t.id FROM tracks t JOIN tracks l ON l.id = ?1 \
         WHERE l.lost IS NOT NULL AND t.lost IS NULL \
         AND t.size = l.size AND t.match_key = l.match_key ORDER BY t.path, t.cue_track",
    )?;
    let ids = stmt.query_map([id], |row| row.get(0))?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

/// Moves every reference of lost track `id` to present track `to`, which need not be a
/// candidate; the lost row goes. `false` when `id` is not lost or `to` is not present.
pub fn relink(conn: &mut Connection, id: i64, to: i64) -> Result<bool> {
    let tx = conn.transaction()?;
    let lost = |id| -> Result<Option<bool>> {
        let found = tx
            .query_row("SELECT lost IS NOT NULL FROM tracks WHERE id = ?1", [id], |row| row.get(0))
            .optional()?;
        Ok(found)
    };
    if lost(id)? != Some(true) || lost(to)? != Some(false) {
        return Ok(false);
    }
    refs::retarget(&tx, &refs::local(id), &refs::local(to))?;
    tx.commit()?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::library::tests::{
        REFERENCED, SCENARIOS, open_store, reference, scenario_root, separators, track_ids,
    };
    use crate::playlists;

    #[test]
    fn relinking_a_broken_track_moves_its_references() {
        let dir = tempfile::tempdir().unwrap();
        let root = scenario_root(dir.path());
        let store = open_store(dir.path());
        let handle = store.handle();
        let roots = [root.clone()];
        let sync = || crate::library::sync(&handle, &roots, &separators(), &AtomicBool::new(false));
        sync().unwrap();
        let broken = reference(&handle, &root, REFERENCED);
        let ambiguous = SCENARIOS.iter().find(|s| s.name.contains("two identical")).unwrap();
        (ambiguous.change)(&root);
        sync().unwrap();
        let ids = track_ids(&handle, &root);
        let (b, c) = (ids[Path::new("b/x.flac")], ids[Path::new("c/x.flac")]);
        assert_eq!(handle.call(move |conn| candidates(conn, broken)).unwrap().unwrap(), [b, c]);

        assert!(!handle.call(move |conn| relink(conn, b, c)).unwrap().unwrap(), "b is not lost");
        // Favorites holds both: relinking leaves `b` there once.
        reference(&handle, &root, "b/x.flac");
        assert!(handle.call(move |conn| relink(conn, broken, b)).unwrap().unwrap());
        let favorites = handle
            .call(|conn| {
                let id = playlists::favorites(conn)?;
                playlists::entries(conn, id)
            })
            .unwrap()
            .unwrap();
        let tracks: Vec<_> = favorites.into_iter().map(|entry| entry.track).collect();
        assert_eq!(tracks, [refs::local(b)]);
        assert!(!track_ids(&handle, &root).values().any(|&id| id == broken), "lost row goes");
        store.close();
    }
}
