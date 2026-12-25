//! References to tracks of any provider, shared by everything that points at tracks.
//!
//! A ref lives only while a referencing table points at it. A library track that vanished
//! stays as missing or broken while a ref names it.

use std::time::Duration;

use anyhow::Result;
use provider::TrackRef;
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::LOCAL_PROVIDER;

/// Joins the artist names of a stored track snapshot; never part of a name.
const REF_ARTIST_SEPARATOR: char = '\u{1f}';

/// Every column pointing at `track_refs.id`, as `(table, column)`.
const REFERENCING: &[(&str, &str)] = &[
    ("playlist_entries", "ref_id"),
    ("lyric_overrides", "ref_id"),
    ("queue_entries", "ref_id"),
    ("queue_stack", "ref_id"),
    ("playback_state", "current_ref"),
];

pub use provider::TrackInfo;

/// A list's length.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Total {
    /// Sum of the durations known.
    pub duration: Duration,
    /// Entries with a known duration.
    pub known: usize,
}

/// The length of the refs `refs_sql` selects as `ref_id`, one row per entry: library tracks
/// by their tags, others by their snapshot.
pub fn total(conn: &Connection, refs_sql: &str, params: impl rusqlite::Params) -> Result<Total> {
    let sql = format!(
        "SELECT COALESCE(SUM(d), 0), COUNT(d) FROM (\
         SELECT CASE WHEN r.provider = '{LOCAL_PROVIDER}' THEN t.duration_ms \
         ELSE r.duration_ms END AS d \
         FROM ({refs_sql}) x JOIN track_refs r ON r.id = x.ref_id \
         LEFT JOIN tracks t ON r.provider = '{LOCAL_PROVIDER}' \
         AND t.id = CAST(r.track_id AS INTEGER))"
    );
    let (ms, known): (i64, i64) =
        conn.query_row(&sql, params, |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(total_of(ms, known))
}

/// A total from summed milliseconds and the count of durations summed.
pub fn total_of(ms: i64, known: i64) -> Total {
    Total {
        duration: Duration::from_millis(u64::try_from(ms).unwrap_or(0)),
        known: usize::try_from(known).unwrap_or(0),
    }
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
        let duration = info.duration.map(stored_duration);
        let artists = join_artists(&info.artists);
        tx.execute(
            "UPDATE track_refs SET title = ?2, artists = ?3, album = ?4, duration_ms = ?5 \
             WHERE id = ?1 AND (title IS NOT ?2 OR artists IS NOT ?3 OR album IS NOT ?4 OR duration_ms IS NOT ?5)",
            params![id, info.title, artists, info.album, duration],
        )?;
    }
    Ok(Some(id))
}

/// A track as shown.
pub struct Description {
    pub info: TrackInfo,
    /// The title is the file name of an untagged track, which stays on this machine.
    pub title_from_file: bool,
}

/// Tags or snapshot suitable for external queries. File names stay local.
pub fn tags(conn: &Connection, track: &TrackRef) -> Result<Option<TrackInfo>> {
    let found = describe(conn, track)?;
    Ok(found.map(|Description { mut info, title_from_file }| {
        if title_from_file {
            info.title = None;
        }
        info
    }))
}

/// What is known of `track`: a library track's tags, else the snapshot stored with its ref.
///
/// `None` for a library track no longer in the library or a ref that no longer exists.
pub fn describe(conn: &Connection, track: &TrackRef) -> Result<Option<Description>> {
    if track.provider != LOCAL_PROVIDER {
        let info = conn
            .prepare_cached(
                "SELECT title, artists, album, duration_ms FROM track_refs \
                 WHERE provider = ?1 AND track_id = ?2",
            )?
            .query_row([&track.provider, &track.id], |row| {
                Ok(info(row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .optional()?;
        return Ok(info.map(|info| Description { info, title_from_file: false }));
    }
    let Ok(id) = track.id.parse::<i64>() else { return Ok(None) };
    let row = conn
        .prepare_cached(
            "SELECT t.title, t.path, al.title, t.duration_ms FROM tracks t \
             LEFT JOIN albums al ON al.id = t.album_id WHERE t.id = ?1",
        )?
        .query_row([id], |row| {
            let title: Option<String> = row.get(0)?;
            // An untagged track goes by its file name, as in listings and search.
            let (title, title_from_file) = match title {
                None => (crate::path::file_stem(row.get(1)?), true),
                Some(title) => (title, false),
            };
            let duration: Option<i64> = row.get(3)?;
            Ok((title, title_from_file, row.get::<_, Option<String>>(2)?, duration))
        })
        .optional()?;
    let Some((title, title_from_file, album, duration_ms)) = row else { return Ok(None) };
    let artists = conn
        .prepare_cached(
            "SELECT a.name FROM track_artists ta JOIN artists a ON a.id = ta.artist_id \
             WHERE ta.track_id = ?1 ORDER BY ta.position",
        )?
        .query_map([id], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    let duration = duration_ms.map(|ms| Duration::from_millis(u64::try_from(ms).unwrap_or(0)));
    let info = TrackInfo { title: Some(title), artists, album, duration };
    Ok(Some(Description { info, title_from_file }))
}

#[test]
fn missing_title_is_only_filled_for_display() {
    let conn = crate::fixture::library(&[]);
    conn.execute("UPDATE tracks SET title=NULL WHERE id=1", []).unwrap();
    conn.execute("UPDATE tracks SET title='Tagged' WHERE id=2", []).unwrap();
    let details = |id| crate::read::details(&conn, &local(id)).unwrap();
    assert!(details(1).revision.is_some());
    assert!(details(1).title_from_file);
    assert!(!details(2).title_from_file);
    assert!(tags(&conn, &local(1)).unwrap().unwrap().title.is_none());
    assert!(details(1).info.unwrap().title.is_some());
}

pub(crate) fn stored_duration(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// Artist names as a snapshot column stores them.
pub(crate) fn join_artists(names: &[String]) -> String {
    names.join(&REF_ARTIST_SEPARATOR.to_string())
}

/// A snapshot from its stored columns: title, artists, album, duration.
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

/// Points every reference to `from` at `to`, plays included; what `from` kept stays until a
/// release.
pub fn retarget(tx: &Transaction<'_>, from: &TrackRef, to: &TrackRef) -> Result<()> {
    crate::history::retarget(tx, from, to)?;
    let Some(old) = find(tx, from)? else { return Ok(()) };
    match find(tx, to)? {
        Some(new) => {
            // A playlist holds a track once: where `to` is already in, `from`'s entry goes.
            tx.execute(
                "DELETE FROM playlist_entries WHERE ref_id = ?1 AND playlist_id IN \
                 (SELECT playlist_id FROM playlist_entries WHERE ref_id = ?2)",
                [old, new],
            )?;
            // The target pin and its offset describe one document and stay together.
            tx.execute("DELETE FROM lyric_overrides WHERE ref_id=?1 AND EXISTS (SELECT 1 FROM lyric_overrides WHERE ref_id=?2)",[old,new])?;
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
    Ok(())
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
