//! Lost tracks: vanished files kept as missing or broken for their references.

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
    crate::release(&tx)?;
    tx.commit()?;
    Ok(true)
}
