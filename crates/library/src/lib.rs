//! Local library: scanning and indexing of the configured roots.

pub mod catalog;
pub mod cue;
use store::filter;
use store::index;
pub mod local;
#[cfg(test)]
mod lost_tests;
pub mod meta;

pub mod scan;
pub mod search;
mod service;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use index::{CueTrack, Known, Lost, Scanned, TrackKey, Vanished};
pub use service::{Library, LibraryEvent, Settings};
use store::StoreHandle;

/// Rows per write transaction while syncing; bounds how long other store jobs wait.
pub const SYNC_BATCH: usize = 256;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncStats {
    /// Tracks whose tags were read: new or changed since the last sync.
    pub read: usize,
    pub unchanged: usize,
    /// Vanished tracks found again at a new path, keeping their ids.
    pub relocated: usize,
    pub removed: usize,
    /// Vanished tracks that became missing or broken, kept for their references.
    pub lost: usize,
    /// Offline roots and entries the walk could not read; rows below them stay untouched.
    pub unreachable: usize,
    /// Roots among them.
    pub offline_roots: usize,
}

/// How a sync of the library thread ended, for the UI to tell.
#[derive(Debug, PartialEq, Eq)]
pub struct SyncReport {
    /// Asked for by the user (a rescan or a library setting), not set off by startup or a
    /// file change.
    pub manual: bool,
    /// Roots the library is configured with: none tells an unset library from one where
    /// nothing was found.
    pub roots: usize,
    /// Artist links and album groups were rebuilt from stored tags.
    pub regrouped: bool,
    /// What a scan found, `None` when only regrouping ran; the step that failed otherwise,
    /// whose reason went to the log.
    pub outcome: Result<Option<SyncStats>, SyncFailure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncFailure {
    Regroup,
    Scan,
    /// Reading the updated library for the UI.
    Read,
}

/// Brings the index up to date with the files under `roots`; `None` once `stop` is set.
///
/// Tags are read on the calling thread; the store thread only runs short batch writes.
/// Nothing is removed before the walk and all reads complete.
pub fn sync(
    store: &StoreHandle,
    roots: &[PathBuf],
    separators: &[String],
    stop: &AtomicBool,
) -> Result<Option<SyncStats>> {
    let roots = &roots.iter().map(|root| scan::spelled(root)).collect::<Vec<_>>();
    let Ok(walk) = scan::walk(roots, stop) else { return Ok(None) };
    let known = store.call(|conn| index::known_files(conn))??;
    let root_keys =
        roots.iter().map(|root| store::path::path_blob(root)).collect::<Result<Vec<_>>>()?;
    // A path without a key cannot have indexed rows below it, so nothing needs protecting.
    let unreachable: Vec<_> =
        walk.unreachable.iter().filter_map(|path| store::path::path_blob(path).ok()).collect();
    let mut files = Vec::with_capacity(walk.files.len());
    for file in walk.files {
        match store::path::path_blob(&file.path) {
            Ok(key) => files.push((key, file)),
            Err(err) => tracing::warn!("skipped: {err:#}"),
        }
    }
    // A file split by a sheet is indexed only as its virtual tracks.
    let claims = cue::claim(&walk.sheets, &files);
    let numbers = |index: usize| -> Vec<u32> {
        claims.get(&index).map_or(vec![0], |claim| claim.tracks.iter().map(|t| t.number).collect())
    };
    let walked: HashSet<TrackKey> = files
        .iter()
        .enumerate()
        .flat_map(|(index, (key, _))| numbers(index).into_iter().map(|n| (key.clone(), n)))
        .collect();
    let vanished: Vec<&Known> = known
        .iter()
        .filter(|(key, _)| !walked.contains(*key))
        .filter(|((path, _), _)| !unreachable.iter().any(|dir| is_under(path, dir)))
        .map(|(_, known)| known)
        .collect();
    let outside: HashSet<i64> = known
        .iter()
        .filter(|((path, _), _)| !root_keys.iter().any(|root| is_under(path, root)))
        .map(|(_, known)| known.id)
        .collect();
    let candidate_sizes: HashSet<u64> = vanished
        .iter()
        .filter(|known| known.match_key.is_some() && known.lost != Some(Lost::Broken))
        .map(|known| known.size)
        .collect();

    let offline_roots = walk.unreachable.iter().filter(|path| roots.contains(path)).count();
    let mut stats =
        SyncStats { unreachable: unreachable.len(), offline_roots, ..SyncStats::default() };
    let (mut batch, mut held) = (Vec::new(), Vec::new());
    let flush = |batch: Vec<Scanned>| -> Result<()> {
        let separators = separators.to_vec();
        store.call(move |conn| index::upsert(conn, &batch, &separators))?
    };
    for (index, (key, file)) in files.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let claim = claims.get(&index);
        let sheet = claim.map(|claim| &claim.sheet);
        let numbers = numbers(index);
        let known_id = |number: u32| known.get(&(key.clone(), number));
        if numbers.iter().all(|&number| {
            known_id(number).is_some_and(|known| known.matches(file, &root_keys[file.root], sheet))
        }) {
            stats.unchanged += numbers.len();
            continue;
        }
        let meta = meta::read(&file.path).map_err(|err| format!("{err:#}"));
        if let Err(err) = &meta {
            tracing::debug!("{err}");
        }
        let scanned = |meta, number, cue| Scanned {
            root: roots[file.root].clone(),
            file: file.clone(),
            meta,
            existing: known_id(number).map(|known| known.id),
            cue,
        };
        let tracks = match claim {
            None => vec![scanned(meta, 0, None)],
            Some(claim) => cue::split(claim, &meta)
                .into_iter()
                .map(|track| {
                    let cue = CueTrack {
                        number: track.number,
                        sheet: claim.sheet.clone(),
                        start_ms: track.start_ms,
                        end_ms: track.end_ms,
                    };
                    scanned(track.meta, track.number, Some(cue))
                })
                .collect(),
        };
        for scanned in tracks {
            stats.read += 1;
            // A new track that may be a vanished one waits until every vanished track is matched.
            if scanned.existing.is_none() && candidate_sizes.contains(&file.size) {
                held.push(scanned);
                continue;
            }
            batch.push(scanned);
            if batch.len() >= SYNC_BATCH {
                flush(std::mem::take(&mut batch))?;
            }
        }
    }
    let mut vanished = relocate(&mut held, &vanished);
    (vanished.outside, vanished.unmatched) =
        vanished.unmatched.into_iter().partition(|id| outside.contains(id));
    stats.relocated = held.iter().filter(|scanned| scanned.existing.is_some()).count();
    batch.append(&mut held);
    // Stopping between batches is safe: unwritten files are still new on the next sync.
    while !batch.is_empty() {
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let rest = batch.split_off(batch.len().min(SYNC_BATCH));
        flush(std::mem::replace(&mut batch, rest))?;
    }
    if stop.load(Ordering::Relaxed) {
        return Ok(None);
    }
    // Pruning even when nothing changed cleans up after a sync stopped between batches.
    (stats.removed, stats.lost) =
        store.call(move |conn| index::remove_and_prune(conn, &vanished))??;
    Ok(Some(stats))
}

/// Gives a vanished track's id to the only new file with its size and match key, unless
/// that file also matches another vanished track.
///
/// `held` has no file indexed before, so a vanished track never takes over a copy that was.
/// A broken track never moves here; the user relinks it.
fn relocate(held: &mut [Scanned], vanished: &[&Known]) -> Vanished {
    let mut new_files: HashMap<(u64, Vec<u8>), Vec<usize>> = HashMap::new();
    for (index, scanned) in held.iter().enumerate() {
        if let Ok(meta) = &scanned.meta {
            let key = (scanned.file.size, index::match_key(meta));
            new_files.entry(key).or_default().push(index);
        }
    }
    let mut gone: HashMap<(u64, Vec<u8>), Vec<i64>> = HashMap::new();
    let mut result = Vanished::default();
    for known in vanished {
        match &known.match_key {
            Some(key) if known.lost != Some(Lost::Broken) => {
                gone.entry((known.size, key.clone())).or_default().push(known.id);
            }
            _ => result.unmatched.push(known.id),
        }
    }
    for (key, ids) in gone {
        match (ids.as_slice(), new_files.get(&key).map(Vec::as_slice)) {
            (&[id], Some(&[index])) => held[index].existing = Some(id),
            (_, None) => result.unmatched.extend(ids),
            (_, Some(_)) => result.ambiguous.extend(ids),
        }
    }
    result
}

/// Whether path blob `path` is `dir` or lies below it.
fn is_under(path: &[u8], dir: &[u8]) -> bool {
    let is_separator = |byte: &u8| std::path::is_separator(char::from(*byte));
    path.strip_prefix(dir).is_some_and(|rest| {
        rest.is_empty()
            || rest.first().is_some_and(is_separator)
            || dir.last().is_some_and(is_separator)
    })
}

/// Path of a committed audio fixture (`tests/fixtures/generate.sh`).
#[cfg(test)]
pub fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../app/tests/fixtures/audio").join(name)
}

/// Path of a committed CUE sheet fixture.
#[cfg(test)]
pub fn sheet_fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../app/tests/fixtures/cue").join(name)
}

#[cfg(test)]
mod tests;
