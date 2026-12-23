//! Plays, kept as snapshots that hold no reference to their track.
//!
//! A reference would keep every deleted file ever played in the library as missing.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use provider::TrackRef;
use queue::EntryId;
use rusqlite::{Connection, Transaction, params};

use crate::LOCAL_PROVIDER;
use crate::playlists::Entry;
use crate::refs::{self, Total};

/// Plays kept; recording one more drops the oldest.
const HISTORY_LIMIT: i64 = 10_000;

/// The latest play of each track.
const LATEST: &str = "id IN (SELECT max(id) FROM history GROUP BY provider, track_id)";

/// Records a play of `track` at `at`; `false` when the store no longer knows the track.
pub fn record(conn: &mut Connection, track: &TrackRef, at: SystemTime) -> Result<bool> {
    let tx = conn.transaction()?;
    let Some(found) = refs::describe(&tx, track)? else { return Ok(false) };
    let info = found.info;
    let at = at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    tx.execute(
        "INSERT INTO history (played_at, provider, track_id, title, artists, album, duration_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            i64::try_from(at)?,
            track.provider,
            track.id,
            info.title,
            refs::join_artists(&info.artists),
            info.album,
            info.duration.map(refs::stored_duration),
        ],
    )?;
    tx.execute("DELETE FROM history WHERE id <= ?1", [tx.last_insert_rowid() - HISTORY_LIMIT])?;
    tx.commit()?;
    Ok(true)
}

pub fn clear(conn: &Connection) -> Result<()> {
    conn.execute("DELETE FROM history", [])?;
    Ok(())
}

/// Each track played, the latest play first, by the id of that play.
pub(crate) fn entries(conn: &Connection) -> Result<Vec<Entry>> {
    read(conn, "")
}

/// The entries without library tracks that are gone.
pub(crate) fn playable(conn: &Connection) -> Result<Vec<Entry>> {
    let present = format!(
        "AND (provider != '{LOCAL_PROVIDER}' \
         OR CAST(track_id AS INTEGER) IN (SELECT id FROM tracks))"
    );
    read(conn, &present)
}

fn read(conn: &Connection, condition: &str) -> Result<Vec<Entry>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT id, provider, track_id, title, artists, album, duration_ms FROM history \
         WHERE {LATEST} {condition} ORDER BY id DESC"
    ))?;
    let rows = stmt.query_map([], |row| {
        Ok(Entry {
            id: EntryId(row.get::<_, i64>(0)?.cast_unsigned()),
            track: TrackRef { provider: row.get(1)?, id: row.get(2)? },
            info: Some(refs::info(row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// How many tracks were played, and their length: a library track's by its tags, as its row
/// shows it, else by the snapshot.
pub(crate) fn measure(conn: &Connection) -> Result<(usize, Total)> {
    let (count, ms, known): (i64, i64, i64) = conn.query_row(
        &format!(
            "SELECT count(*), coalesce(sum(d), 0), count(d) FROM (\
             SELECT CASE WHEN t.id IS NULL THEN h.duration_ms ELSE t.duration_ms END AS d \
             FROM (SELECT * FROM history WHERE {LATEST}) h \
             LEFT JOIN tracks t ON h.provider = '{LOCAL_PROVIDER}' \
             AND t.id = CAST(h.track_id AS INTEGER))"
        ),
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok((usize::try_from(count).unwrap_or(0), refs::total_of(ms, known)))
}

/// Points the plays of `from` at `to`, so they play again. They keep their snapshots, which
/// show only once `to` is gone too.
pub(crate) fn retarget(tx: &Transaction<'_>, from: &TrackRef, to: &TrackRef) -> Result<()> {
    tx.execute(
        "UPDATE history SET provider = ?3, track_id = ?4 WHERE provider = ?1 AND track_id = ?2",
        [&from.provider, &from.id, &to.provider, &to.id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::playlists::{self, Kind, Refusal};

    fn ids(entries: Vec<Entry>) -> Vec<String> {
        entries.into_iter().map(|entry| entry.track.id).collect()
    }

    fn play(conn: &mut Connection, id: i64) {
        assert!(record(conn, &refs::local(id), SystemTime::now()).unwrap());
    }

    #[test]
    fn lists_each_track_by_its_latest_play_as_a_read_only_list() {
        let mut conn = crate::fixture::library(&[]);
        for id in [1, 2, 1] {
            play(&mut conn, id);
        }
        assert!(!record(&mut conn, &refs::local(99), SystemTime::now()).unwrap());
        let summaries = playlists::summaries(&conn).unwrap();
        let (list, count) =
            summaries.into_iter().find(|(list, _)| list.kind == Kind::History).unwrap();
        assert_eq!(count, 2);
        assert_eq!(ids(playlists::entries(&conn, list.id).unwrap()), ["1", "2"]);
        let refusal = |result: Result<()>| *result.unwrap_err().downcast_ref::<Refusal>().unwrap();
        let added = playlists::add(&mut conn, list.id, &[(refs::local(1), None)]);
        assert_eq!(refusal(added.map(drop)), Refusal::WrongKind);
        assert_eq!(refusal(playlists::delete(&mut conn, list.id)), Refusal::Builtin);
        clear(&conn).unwrap();
        assert!(playlists::entries(&conn, list.id).unwrap().is_empty());
    }

    #[test]
    fn a_play_outlives_its_track_without_keeping_it() {
        let mut conn = crate::fixture::library(&[]);
        play(&mut conn, 1);
        play(&mut conn, 2);
        let title = entries(&conn).unwrap()[1].info.clone().unwrap().title;
        assert!(title.is_some());
        conn.execute("UPDATE tracks SET lost = 1 WHERE id = 1", []).unwrap();
        let tx = conn.transaction().unwrap();
        crate::release(&tx).unwrap();
        tx.commit().unwrap();
        let left: i64 =
            conn.query_row("SELECT count(*) FROM tracks WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0, "a play is not a reference");
        let listed = entries(&conn).unwrap();
        assert_eq!(listed[1].info.clone().unwrap().title, title);
        assert_eq!(ids(playable(&conn).unwrap()), ["2"]);
    }

    #[test]
    fn plays_follow_a_relink_and_the_oldest_are_dropped() {
        let mut conn = crate::fixture::library(&[]);
        play(&mut conn, 1);
        conn.execute("UPDATE tracks SET lost = 1 WHERE id = 1", []).unwrap();
        assert!(crate::lost::relink(&mut conn, 1, 2).unwrap());
        assert_eq!(ids(playable(&conn).unwrap()), ["2"]);
        conn.execute("UPDATE tracks SET duration_ms = 7000 WHERE id = 2", []).unwrap();
        let (_, total) = measure(&conn).unwrap();
        assert_eq!(total.duration, Duration::from_secs(7), "as the row shows the track");
        conn.execute("UPDATE sqlite_sequence SET seq = ?1 WHERE name = 'history'", [HISTORY_LIMIT])
            .unwrap();
        play(&mut conn, 3);
        assert_eq!(ids(entries(&conn).unwrap()), ["3"]);
    }
}
