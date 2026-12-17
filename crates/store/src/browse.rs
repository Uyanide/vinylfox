//! Rows shared by catalog and search, streamed in library order.
use crate::{
    filter::{self, ORDERED_TRACKS, Quality, State, TRACK_ORDER},
    index::Mark,
};
use anyhow::Result;
use rusqlite::Connection;

pub fn artists(conn: &Connection) -> Result<Vec<(i64, String, String)>> {
    let mut stmt = conn.prepare("SELECT id, key, name FROM artists ORDER BY key")?;
    Ok(stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn album_artists(conn: &Connection) -> Result<Vec<(i64, i64)>> {
    let mut stmt =
        conn.prepare("SELECT album_id, artist_id FROM album_artists ORDER BY album_id, position")?;
    Ok(stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn albums(conn: &Connection) -> Result<Vec<(i64, Vec<u8>, String)>> {
    let mut stmt = conn.prepare(
        "SELECT al.id, al.group_key, al.title FROM albums al \
             LEFT JOIN album_artists aa ON aa.album_id = al.id AND aa.position = 0 \
             LEFT JOIN artists aar ON aar.id = aa.artist_id \
             ORDER BY aar.key NULLS LAST, al.group_key",
    )?;
    Ok(stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn track_artists(conn: &Connection) -> Result<Vec<(i64, i64)>> {
    let mut stmt =
        conn.prepare("SELECT track_id, artist_id FROM track_artists ORDER BY track_id, position")?;
    Ok(stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn roots(conn: &Connection) -> Result<Vec<Vec<u8>>> {
    let roots: Vec<Vec<u8>> = conn
        .prepare("SELECT DISTINCT r.path FROM roots r JOIN tracks t ON t.root_id = r.id")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;

    Ok(roots)
}

pub struct Track {
    pub title: Option<String>,
    pub id: i64,
    pub path: Vec<u8>,
    pub root: Vec<u8>,
    pub album: Option<i64>,
    pub format: Option<String>,
    pub quality: Option<Quality>,
    pub state: State,
}

pub fn tracks(conn: &Connection, mut visit: impl FnMut(Track) -> Result<()>) -> Result<()> {
    let sql = format!(
        "SELECT t.id, t.path, r.path, t.album_id, t.codec, t.lossless, t.bitrate_kbps, \
             t.bits, t.sample_rate, t.lost, t.status, t.title {ORDERED_TRACKS} JOIN roots r ON r.id = t.root_id {TRACK_ORDER}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |row| {
        let codec: Option<String> = row.get(4)?;
        let lossless: Option<bool> = row.get(5)?;
        let sample_rate: Option<u32> = row.get(8)?;
        let quality = match (codec.clone(), lossless, sample_rate) {
            (Some(codec), Some(true), Some(sample_rate)) => {
                Some(Quality::Lossless { codec, bits: row.get(7)?, sample_rate })
            }
            (Some(codec), Some(false), _) => Some(Quality::Lossy {
                codec,
                bitrate_kbps: row.get::<_, Option<u32>>(6)?.map(filter::snap),
            }),
            _ => None,
        };
        Ok(Track {
            title: row.get(11)?,
            id: row.get(0)?,
            path: row.get(1)?,
            root: row.get(2)?,
            album: row.get(3)?,
            format: codec,
            quality,
            state: State::of(Mark::of(row.get(9)?, row.get(10)?)),
        })
    })?;
    for row in rows {
        visit(row?)?;
    }
    Ok(())
}
