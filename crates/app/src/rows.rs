//! What a track list shows of each track, read from the store.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use provider::{AudioQuality, TrackRef};
use rusqlite::{Connection, OptionalExtension};

use crate::consts::LOCAL_PROVIDER;
use crate::library::index::{self, Lost, Status};
use crate::refs::{self, TrackInfo};

/// Rows kept at most; past it the cache starts over, as the rows on screen come back at once.
const ROW_CACHE_LIMIT: usize = 4096;

/// Rows looked up so far, by track, and those asked for.
#[derive(Debug, Default)]
pub struct Rows {
    known: HashMap<TrackRef, TrackRow>,
    asked: HashSet<TrackRef>,
    /// Counts the times every row was forgotten; rows looked up before the last time are
    /// stale.
    generation: u64,
}

impl Rows {
    pub fn get(&self, track: &TrackRef) -> Option<&TrackRow> {
        self.known.get(track)
    }

    /// Those of `tracks` neither known nor asked for, now counted as asked.
    pub fn ask(&mut self, tracks: Vec<TrackRef>) -> Vec<TrackRef> {
        tracks
            .into_iter()
            .filter(|track| !self.known.contains_key(track) && self.asked.insert(track.clone()))
            .collect()
    }

    /// What a lookup of rows asked for now hands back to `insert`.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Takes rows looked up in `generation`; those of an older one are dropped.
    pub fn insert(&mut self, generation: u64, found: Vec<(TrackRef, TrackRow)>) {
        if generation != self.generation {
            return;
        }
        if self.known.len() + found.len() > ROW_CACHE_LIMIT {
            self.known.clear();
        }
        for (track, row) in found {
            self.asked.remove(&track);
            self.known.insert(track, row);
        }
    }

    /// Forgets every row, e.g. when the library changed under them.
    pub fn clear(&mut self) {
        self.known.clear();
        self.asked.clear();
        self.generation += 1;
    }
}

/// One track as a list row shows it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackRow {
    /// A title of `None` is a track the store no longer knows.
    pub info: TrackInfo,
    /// Known for library tracks only.
    pub quality: Option<AudioQuality>,
    pub mark: Option<Mark>,
}

/// What sets a library track apart from one that plays from the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Its file vanished and nothing matched it.
    Missing,
    /// Its file vanished and several files could be it.
    Broken,
    /// It lies below no library root; it plays while its file is there.
    Outside,
    /// Its format is known but not decoded.
    Unsupported,
}

/// `track` as a row shows it; a track the store no longer knows has no title.
pub fn read(conn: &Connection, track: &TrackRef) -> Result<TrackRow> {
    let info = refs::describe(conn, track)?.unwrap_or_default();
    let Some(id) =
        (track.provider == LOCAL_PROVIDER).then(|| track.id.parse::<i64>().ok()).flatten()
    else {
        return Ok(TrackRow { info, quality: None, mark: None });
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
            let status: i64 = row.get(5)?;
            let mark = match Lost::from_sql(row.get(6)?) {
                Some(Lost::Missing) => Some(Mark::Missing),
                Some(Lost::Broken) => Some(Mark::Broken),
                Some(Lost::Outside) => Some(Mark::Outside),
                None if status == Status::Unsupported as i64 => Some(Mark::Unsupported),
                None => None,
            };
            Ok((quality, mark))
        })
        .optional()?;
    let (quality, mark) = row.unwrap_or_default();
    Ok(TrackRow { info, quality, mark })
}
