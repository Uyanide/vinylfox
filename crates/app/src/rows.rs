//! What a track list shows of each track, read from the store.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::Result;
use provider::{AudioQuality, TrackRef};
use rusqlite::{Connection, OptionalExtension};

use crate::consts::LOCAL_PROVIDER;
use crate::library::index::{self, Mark};
use crate::player::ProviderNames;
use crate::refs::{self, TrackInfo};

pub const ROW_RETRY_DELAY: Duration = Duration::from_secs(1);

/// Rows kept at most; past it the cache starts over, as the rows on screen come back at once.
const ROW_CACHE_LIMIT: usize = 4096;

/// Rows looked up so far, by track, and those asked for.
#[derive(Debug, Default)]
pub struct Rows {
    known: HashMap<TrackRef, TrackRow>,
    asked: HashSet<TrackRef>,
    failed: HashMap<TrackRef, Instant>,
    /// Counts the times every row was forgotten; rows looked up before the last time are
    /// stale.
    generation: u64,
}

impl Rows {
    pub fn get(&self, track: &TrackRef) -> Option<&TrackRow> {
        self.known.get(track)
    }

    /// Claims uncached tracks that are ready for a read.
    pub fn ask(&mut self, tracks: Vec<TrackRef>) -> Vec<TrackRef> {
        tracks
            .into_iter()
            .filter(|track| {
                !self.failed.contains_key(track)
                    && !self.known.contains_key(track)
                    && self.asked.insert(track.clone())
            })
            .collect()
    }

    pub fn retry_due(&mut self, now: Instant) -> bool {
        if self.failed.is_empty() {
            return false;
        }
        let before = self.failed.len();
        self.failed.retain(|_, deadline| *deadline > now);
        before != self.failed.len()
    }

    /// What a lookup of rows asked for now hands back to `insert`.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Takes rows looked up in `generation`; those of an older one are dropped.
    pub fn insert(
        &mut self,
        generation: u64,
        found: Vec<(TrackRef, TrackRow)>,
        failed: Vec<TrackRef>,
        now: Instant,
    ) {
        if generation != self.generation {
            return;
        }
        if self.known.len() + found.len() > ROW_CACHE_LIMIT {
            self.known.clear();
        }
        for track in failed {
            self.asked.remove(&track);
            self.failed.insert(track, now + ROW_RETRY_DELAY);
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
        self.failed.clear();
        self.generation += 1;
    }
}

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
pub fn read(conn: &Connection, names: &ProviderNames, track: &TrackRef) -> Result<TrackRow> {
    let info = refs::describe(conn, track)?.unwrap_or_default();
    let source = names.get(track.provider.as_str()).copied();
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
