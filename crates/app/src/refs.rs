//! References to tracks of any provider, shared by everything that points at tracks.
//!
//! A ref lives only while a referencing table points at it. A library track that vanished
//! stays as missing or broken while a ref names it.

use std::time::Duration;

use anyhow::Result;
use provider::TrackRef;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::consts::LOCAL_PROVIDER;
use crate::library::index;

/// Joins the artist names of a stored track snapshot; never part of a name.
const REF_ARTIST_SEPARATOR: char = '\u{1f}';

/// Every column pointing at `track_refs.id`, as `(table, column)`.
const REFERENCING: &[(&str, &str)] = &[
    ("playlist_entries", "ref_id"),
    ("queue_entries", "ref_id"),
    ("queue_stack", "ref_id"),
    ("playback_state", "current_ref"),
];

/// What a track of another provider looked like when it was referenced.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackInfo {
    pub title: Option<String>,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration: Option<Duration>,
}

/// The ref of library track `id`.
pub fn local(id: i64) -> TrackRef {
    TrackRef { provider: LOCAL_PROVIDER.into(), id: id.to_string() }
}

/// SQL condition: some ref names the library track whose id is in `column`.
pub fn local_referenced(column: &str) -> String {
    format!(
        "CAST({column} AS TEXT) IN (SELECT track_id FROM track_refs WHERE provider = '{LOCAL_PROVIDER}')"
    )
}

pub fn find(conn: &Connection, track: &TrackRef) -> Result<Option<i64>> {
    let id = conn
        .prepare_cached("SELECT id FROM track_refs WHERE provider = ?1 AND track_id = ?2")?
        .query_row([&track.provider, &track.id], |row| row.get(0))
        .optional()?;
    Ok(id)
}

/// The ref of `track`, created when absent; `info` replaces the stored snapshot.
///
/// `None` for a library track no longer in the library. Library tracks keep no snapshot.
pub fn ensure(
    tx: &Transaction<'_>,
    track: &TrackRef,
    info: Option<&TrackInfo>,
) -> Result<Option<i64>> {
    let local = track.provider == LOCAL_PROVIDER;
    if local {
        let Ok(row) = track.id.parse::<i64>() else { return Ok(None) };
        let exists = tx
            .prepare_cached("SELECT 1 FROM tracks WHERE id = ?1")?
            .query_row([row], |_| Ok(()))
            .optional()?;
        if exists.is_none() {
            return Ok(None);
        }
    }
    let id = match find(tx, track)? {
        Some(id) => id,
        None => {
            tx.prepare_cached("INSERT INTO track_refs (provider, track_id) VALUES (?1, ?2)")?
                .execute([&track.provider, &track.id])?;
            tx.last_insert_rowid()
        }
    };
    if let Some(info) = info.filter(|_| !local) {
        let duration = info.duration.map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        let artists = info.artists.join(&REF_ARTIST_SEPARATOR.to_string());
        tx.execute(
            "UPDATE track_refs SET title = ?2, artists = ?3, album = ?4, duration_ms = ?5 \
             WHERE id = ?1",
            params![id, info.title, artists, info.album, duration],
        )?;
    }
    Ok(Some(id))
}

/// A snapshot from its `track_refs` columns: title, artists, album, duration.
pub fn info(
    title: Option<String>,
    artists: Option<String>,
    album: Option<String>,
    duration_ms: Option<i64>,
) -> TrackInfo {
    let artists = artists
        .filter(|joined| !joined.is_empty())
        .map(|joined| joined.split(REF_ARTIST_SEPARATOR).map(str::to_owned).collect())
        .unwrap_or_default();
    let duration = duration_ms.map(|ms| Duration::from_millis(u64::try_from(ms).unwrap_or(0)));
    TrackInfo { title, artists, album, duration }
}

/// Deletes refs nothing points at.
pub fn drop_dangling(tx: &Transaction<'_>) -> Result<()> {
    // A NULL in a `NOT IN` list makes it match nothing, so nullable columns skip theirs.
    let pointed: Vec<String> = REFERENCING
        .iter()
        .map(|(table, column)| format!("SELECT {column} FROM {table} WHERE {column} IS NOT NULL"))
        .collect();
    tx.execute(
        &format!("DELETE FROM track_refs WHERE id NOT IN ({})", pointed.join(" UNION ")),
        [],
    )?;
    Ok(())
}

/// Deletes refs nothing points at, then the lost library tracks they kept.
pub fn release(tx: &Transaction<'_>) -> Result<()> {
    drop_dangling(tx)?;
    index::drop_unreferenced(tx)
}

/// Points every reference to `from` at `to`, then releases what `from` kept.
pub fn retarget(tx: &Transaction<'_>, from: &TrackRef, to: &TrackRef) -> Result<()> {
    let Some(old) = find(tx, from)? else { return Ok(()) };
    match find(tx, to)? {
        Some(new) => {
            // A playlist holds a track once: where `to` is already in, `from`'s entry goes.
            tx.execute(
                "DELETE FROM playlist_entries WHERE ref_id = ?1 AND playlist_id IN \
                 (SELECT playlist_id FROM playlist_entries WHERE ref_id = ?2)",
                [old, new],
            )?;
            for (table, column) in REFERENCING {
                tx.execute(
                    &format!("UPDATE {table} SET {column} = ?2 WHERE {column} = ?1"),
                    [old, new],
                )?;
            }
        }
        None => {
            // `from`'s snapshot does not describe `to`.
            tx.execute(
                "UPDATE track_refs SET provider = ?2, track_id = ?3, title = NULL, \
                 artists = NULL, album = NULL, duration_ms = NULL WHERE id = ?1",
                params![old, to.provider, to.id],
            )?;
        }
    }
    release(tx)
}
