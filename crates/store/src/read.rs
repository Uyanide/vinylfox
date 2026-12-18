use crate::{
    LOCAL_PROVIDER,
    index::{self, Mark},
    lost,
    path::blob_path,
    playlists::{self, PlaylistId},
    refs::{self, TrackInfo},
};
use anyhow::Result;
use provider::{AudioQuality, Gain, ReplayGain, Segment, TrackRef};
use rusqlite::{Connection, OptionalExtension};
use std::time::Duration;

/// One track as a list row shows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackRow {
    /// A title of `None` is a track the store no longer knows.
    pub info: TrackInfo,
    /// Its provider's name; `None` for a provider this build does not have.
    pub source: Option<&'static str>,
    /// Known for library tracks only.
    pub quality: Option<AudioQuality>,
    pub mark: Option<Mark>,
}

/// `track` as a row shows it; a track the store no longer knows has no title.
pub fn track_row(conn: &Connection, track: &TrackRef) -> Result<TrackRow> {
    let info = refs::describe(conn, track)?.unwrap_or_default();
    let source = None;
    let Some(id) =
        (track.provider == LOCAL_PROVIDER).then(|| track.id.parse::<i64>().ok()).flatten()
    else {
        return Ok(TrackRow { info, source, quality: None, mark: None });
    };
    let row = conn
        .prepare_cached(
            "SELECT codec, lossless, bitrate_kbps, bits, sample_rate, status, lost \
             FROM tracks WHERE id = ?1",
        )?
        .query_row([id], |row| {
            let codec: Option<String> = row.get(0)?;
            let lossless: Option<bool> = row.get(1)?;
            let (bitrate, bits, rate): (Option<u32>, Option<u8>, Option<u32>) =
                (row.get(2)?, row.get(3)?, row.get(4)?);
            let codec = codec.as_deref().and_then(index::codec_by_name);
            let quality = match (codec, lossless, rate) {
                (Some(codec), Some(true), Some(sample_rate)) => {
                    Some(AudioQuality::Lossless { codec, bits, sample_rate })
                }
                (Some(codec), Some(false), _) => {
                    Some(AudioQuality::Lossy { codec, bitrate_kbps: bitrate })
                }
                _ => None,
            };
            Ok((quality, Mark::of(row.get(6)?, row.get(5)?)))
        })
        .optional()?;
    let (quality, mark) = row.unwrap_or_default();
    Ok(TrackRow { info, source, quality, mark })
}

/// The stored side of a track: its tags or snapshot, and whether it is a favorite.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Details {
    /// `None` when the store no longer knows the track.
    pub info: Option<TrackInfo>,
    pub favorite: bool,
    pub revision: Option<FileRevision>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileRevision {
    path: Vec<u8>,
    size: i64,
    modified: i64,
    sheet_modified: Option<i64>,
    start: Option<i64>,
    end: Option<i64>,
    lost: Option<i64>,
}

/// A present track a lost one may have become.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub id: i64,
    /// Below its root.
    pub path: String,
    /// Its number in a CUE sheet, for a virtual track.
    pub cue_track: Option<u32>,
}

/// The entries of playlist `id` with their total, read in one snapshot so the total counts
/// the entries read.
pub fn entries(conn: &Connection, id: PlaylistId) -> Result<(Vec<playlists::Entry>, refs::Total)> {
    let snapshot = conn.unchecked_transaction()?;
    let entries = playlists::entries(&snapshot, id)?;
    let total = playlists::total(&snapshot, id)?;
    Ok((entries, total))
}

/// Candidates of lost track `lost` with their paths below their roots.
pub fn candidates(conn: &Connection, lost: i64) -> Result<Vec<Candidate>> {
    let mut found = Vec::new();
    for id in lost::candidates(conn, lost)? {
        let (path, root, cue_track): (Vec<u8>, Vec<u8>, i64) = conn.query_row(
            "SELECT t.path, r.path, t.cue_track FROM tracks t JOIN roots r ON r.id = t.root_id \
             WHERE t.id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let (path, root) = (blob_path(path), blob_path(root));
        let path = path.strip_prefix(&root).unwrap_or(&path).display().to_string();
        let cue_track = u32::try_from(cue_track).ok().filter(|&n| n > 0);
        found.push(Candidate { id, path, cue_track });
    }
    Ok(found)
}

pub fn details(conn: &Connection, track: &TrackRef) -> Result<Details> {
    let revision = if track.provider == LOCAL_PROVIDER
        && let Ok(id) = track.id.parse::<i64>()
    {
        conn.query_row(
            "SELECT path,size,mtime_ns,cue_mtime_ns,start_ms,end_ms,lost FROM tracks WHERE id=?1",
            [id],
            |row| {
                Ok(FileRevision {
                    path: row.get(0)?,
                    size: row.get(1)?,
                    modified: row.get(2)?,
                    sheet_modified: row.get(3)?,
                    start: row.get(4)?,
                    end: row.get(5)?,
                    lost: row.get(6)?,
                })
            },
        )
        .optional()?
    } else {
        None
    };
    Ok(Details {
        revision,
        info: refs::describe(conn, track)?,
        favorite: playlists::is_favorite(conn, track)?,
    })
}

pub struct Audio {
    pub path: Vec<u8>,
    pub status: i64,
    pub segment: Option<Segment>,
    pub gain: ReplayGain,
}

impl Audio {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let ms = |index| -> rusqlite::Result<Option<Duration>> {
            let value: Option<i64> = row.get(index)?;
            Ok(value.map(|ms| Duration::from_millis(u64::try_from(ms).unwrap_or(0))))
        };
        let gain = |db, peak| -> rusqlite::Result<Option<Gain>> {
            let db: Option<f32> = row.get(db)?;
            let peak: Option<f32> = row.get(peak)?;
            Ok(db.map(|db| Gain { db, peak }))
        };
        let end = ms(3)?;
        Ok(Self {
            path: row.get(0)?,
            status: row.get(1)?,
            segment: ms(2)?.map(|start| Segment { start, end }),
            gain: ReplayGain { track: gain(4, 5)?, album: gain(6, 7)? },
        })
    }
}

pub fn audio(conn: &Connection, id: i64) -> rusqlite::Result<Option<Audio>> {
    conn.query_row(
        "SELECT path, status, start_ms, end_ms, rg_track_gain, rg_track_peak, \
                 rg_album_gain, rg_album_peak FROM tracks WHERE id = ?1",
        [id],
        Audio::read,
    )
    .optional()
}
