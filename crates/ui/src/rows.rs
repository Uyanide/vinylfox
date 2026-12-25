//! What a track list shows of each track, read from the store.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use provider::TrackRef;
pub use store::read::TrackRow;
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

    pub fn snapshots_changed(&mut self) {
        self.known.retain(|track, _| track.provider == store::LOCAL_PROVIDER);
        self.failed.retain(|track, _| track.provider == store::LOCAL_PROVIDER);
        self.asked.clear();
        self.generation += 1;
    }

    /// Forgets every row, e.g. when the library changed under them.
    pub fn clear(&mut self) {
        self.known.clear();
        self.asked.clear();
        self.failed.clear();
        self.generation += 1;
    }
}
