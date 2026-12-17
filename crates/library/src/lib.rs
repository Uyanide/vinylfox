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
mod tests {
    use std::collections::HashMap;
    use std::fs;
    use std::path::Path;

    use super::*;
    use config::DEFAULT_ARTIST_SEPARATORS;
    use store::{self, Store};

    pub(super) fn separators() -> Vec<String> {
        DEFAULT_ARTIST_SEPARATORS.iter().map(|s| (*s).to_owned()).collect()
    }

    pub(super) fn open_store(dir: &Path) -> Store {
        Store::spawn(store::open(&dir.join("store.db")).unwrap()).unwrap()
    }

    /// Track ids by path relative to `base`.
    pub(super) fn track_ids(store: &StoreHandle, base: &Path) -> HashMap<PathBuf, i64> {
        let rows: Vec<(Vec<u8>, i64)> = store
            .call(|conn| {
                let mut stmt = conn.prepare("SELECT path, id FROM tracks").unwrap();
                stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                    .unwrap()
                    .collect::<rusqlite::Result<_>>()
                    .unwrap()
            })
            .unwrap();
        let relative = |blob| PathBuf::from(String::from_utf8(blob).unwrap());
        rows.into_iter()
            .map(|(blob, id)| (relative(blob).strip_prefix(base).unwrap().to_owned(), id))
            .collect()
    }

    /// Lost tracks: id to state.
    pub(super) fn lost_ids(store: &StoreHandle) -> HashMap<i64, i64> {
        store
            .call(|conn| {
                let mut stmt =
                    conn.prepare("SELECT id, lost FROM tracks WHERE lost IS NOT NULL").unwrap();
                stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                    .unwrap()
                    .collect::<rusqlite::Result<_>>()
                    .unwrap()
            })
            .unwrap()
    }

    /// Likes the track at `path` below `base`, so that something references it.
    pub(super) fn reference(store: &StoreHandle, base: &Path, path: &str) -> i64 {
        let id = track_ids(store, base)[Path::new(path)];
        store
            .call(move |conn| {
                store::playlists::set_favorite(conn, &store::refs::local(id), None, true)
            })
            .unwrap()
            .unwrap();
        id
    }

    /// A file change and the tracks it must leave: each path with the original path whose
    /// id it keeps, or `None` for a new id.
    pub(super) struct Scenario {
        pub name: &'static str,
        pub change: fn(&Path),
        pub expect: &'static [(&'static str, Option<&'static str>)],
        /// What `REFERENCED` becomes when referenced, keeping its path and id.
        pub lost: Option<Lost>,
    }

    /// The track a referenced run references.
    pub(super) const REFERENCED: &str = "a/x.flac";

    const KEEP: (&str, Option<&str>) = ("a/keep.mp3", Some("a/keep.mp3"));

    pub(super) const SCENARIOS: &[Scenario] = &[
        Scenario {
            name: "move",
            change: |root| {
                fs::create_dir(root.join("b")).unwrap();
                fs::rename(root.join("a/x.flac"), root.join("b/x.flac")).unwrap();
            },
            expect: &[KEEP, ("b/x.flac", Some("a/x.flac"))],
            lost: None,
        },
        Scenario {
            name: "rename",
            change: |root| fs::rename(root.join("a/x.flac"), root.join("a/y.flac")).unwrap(),
            expect: &[KEEP, ("a/y.flac", Some("a/x.flac"))],
            lost: None,
        },
        Scenario {
            name: "delete",
            change: |root| fs::remove_file(root.join("a/x.flac")).unwrap(),
            expect: &[KEEP],
            lost: Some(Lost::Missing),
        },
        Scenario {
            name: "copy",
            change: |root| {
                fs::create_dir(root.join("b")).unwrap();
                fs::copy(root.join("a/x.flac"), root.join("b/x.flac")).unwrap();
            },
            expect: &[KEEP, ("a/x.flac", Some("a/x.flac")), ("b/x.flac", None)],
            lost: None,
        },
        Scenario {
            name: "move with two identical candidates",
            change: |root| {
                fs::create_dir(root.join("b")).unwrap();
                fs::create_dir(root.join("c")).unwrap();
                fs::copy(root.join("a/x.flac"), root.join("c/x.flac")).unwrap();
                fs::rename(root.join("a/x.flac"), root.join("b/x.flac")).unwrap();
            },
            expect: &[KEEP, ("b/x.flac", None), ("c/x.flac", None)],
            lost: Some(Lost::Broken),
        },
    ];

    /// A root holding the files every scenario starts from.
    pub(super) fn scenario_root(dir: &Path) -> PathBuf {
        let root = dir.join("root");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::copy(fixture("flac16.flac"), root.join("a/x.flac")).unwrap();
        fs::copy(fixture("cbr320.mp3"), root.join("a/keep.mp3")).unwrap();
        root
    }

    impl Scenario {
        /// Whether ids and lost states after the change are as expected; `referenced` says
        /// whether `REFERENCED` was referenced before it.
        pub(super) fn holds(
            &self,
            referenced: bool,
            before: &HashMap<PathBuf, i64>,
            after: &HashMap<PathBuf, i64>,
            lost: &HashMap<i64, i64>,
        ) -> bool {
            let kept = self.lost.filter(|_| referenced);
            let mut expect = self.expect.to_vec();
            if kept.is_some() {
                expect.push((REFERENCED, Some(REFERENCED)));
            }
            let expected_lost: HashMap<i64, i64> = kept
                .map(|state| (before[Path::new(REFERENCED)], state as i64))
                .into_iter()
                .collect();
            after.len() == expect.len()
                && *lost == expected_lost
                && expect.iter().all(|(path, origin)| {
                    let Some(id) = after.get(Path::new(path)) else { return false };
                    match origin {
                        Some(origin) => before.get(Path::new(origin)) == Some(id),
                        None => !before.values().any(|old| old == id),
                    }
                })
        }
    }

    #[test]
    fn changes_while_stopped() {
        for (scenario, referenced) in SCENARIOS.iter().flat_map(|s| [(s, false), (s, true)]) {
            let dir = tempfile::tempdir().unwrap();
            let root = scenario_root(dir.path());
            let store = open_store(dir.path());
            let handle = store.handle();
            let roots = [root.clone()];
            let sync = || sync(&handle, &roots, &separators(), &AtomicBool::new(false)).unwrap();
            sync();
            if referenced {
                reference(&handle, &root, REFERENCED);
            }
            let before = track_ids(&handle, &root);
            (scenario.change)(&root);
            sync();
            let (after, lost) = (track_ids(&handle, &root), lost_ids(&handle));
            assert!(
                scenario.holds(referenced, &before, &after, &lost),
                "{} (referenced: {referenced}): {before:?} -> {after:?}, lost {lost:?}",
                scenario.name
            );
            store.close();
        }
    }

    #[test]
    fn lost_track_returns_and_goes_with_its_last_reference() {
        let dir = tempfile::tempdir().unwrap();
        let root = scenario_root(dir.path());
        let store = open_store(dir.path());
        let handle = store.handle();
        let roots = [root.clone()];
        let sync =
            || sync(&handle, &roots, &separators(), &AtomicBool::new(false)).unwrap().unwrap();
        sync();
        let id = reference(&handle, &root, REFERENCED);
        // Moving out and back keeps size and mtime, so only the lost state marks it changed.
        let away = dir.path().join("away.flac");
        fs::rename(root.join(REFERENCED), &away).unwrap();
        assert_eq!(sync().lost, 1);
        assert_eq!(lost_ids(&handle), HashMap::from([(id, Lost::Missing as i64)]));
        assert_eq!(sync(), SyncStats { unchanged: 1, ..SyncStats::default() }, "stays missing");
        fs::rename(&away, root.join(REFERENCED)).unwrap();
        sync();
        assert!(lost_ids(&handle).is_empty());
        assert_eq!(track_ids(&handle, &root)[Path::new(REFERENCED)], id);

        fs::remove_file(root.join(REFERENCED)).unwrap();
        sync();
        let unlike = move |conn: &mut rusqlite::Connection| {
            store::playlists::set_favorite(conn, &store::refs::local(id), None, false)
        };
        handle.call(unlike).unwrap().unwrap();
        assert!(!track_ids(&handle, &root).values().any(|&row| row == id));
        store.close();
    }

    #[test]
    fn a_dropped_root_leaves_its_tracks_outside() {
        let dir = tempfile::tempdir().unwrap();
        let root = scenario_root(dir.path());
        let store = open_store(dir.path());
        let handle = store.handle();
        let sync = |roots: &[PathBuf]| {
            sync(&handle, roots, &separators(), &AtomicBool::new(false)).unwrap().unwrap()
        };
        sync(std::slice::from_ref(&root));
        let id = reference(&handle, &root, REFERENCED);
        assert_eq!(sync(&[]).lost, 1);
        assert_eq!(lost_ids(&handle), HashMap::from([(id, Lost::Outside as i64)]));
        assert_eq!(sync(&[]).lost, 0, "stays outside");
        fs::remove_file(root.join(REFERENCED)).unwrap();
        sync(std::slice::from_ref(&root));
        assert_eq!(lost_ids(&handle), HashMap::from([(id, Lost::Missing as i64)]));
        store.close();
    }

    /// Track rows: path relative to `base`, CUE track, title, start, end, duration.
    pub(super) type Row = (String, u32, Option<String>, Option<i64>, Option<i64>, Option<i64>);

    pub(super) fn rows(store: &StoreHandle, base: &Path) -> Vec<Row> {
        let base = base.to_owned();
        store
            .call(move |conn| {
                let mut stmt = conn
                    .prepare(
                        "SELECT path, cue_track, title, start_ms, end_ms, duration_ms \
                         FROM tracks ORDER BY path, cue_track",
                    )
                    .unwrap();
                stmt.query_map([], |row| {
                    let path = PathBuf::from(String::from_utf8(row.get(0)?).unwrap());
                    let path = path.strip_prefix(&base).unwrap().to_string_lossy().into_owned();
                    Ok((path, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))
                })
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
            })
            .unwrap()
    }

    pub(super) fn row(path: &str, number: u32, title: &str, start: i64, end: Option<i64>) -> Row {
        // Fixture audio lasts 200 ms.
        let duration = end.unwrap_or(200) - start;
        (path.into(), number, Some(title.into()), Some(start), end, Some(duration))
    }

    /// Two tracks of `img.flac`: 9 frames are exactly 120 ms.
    pub(super) const SHEET: &str = include_str!("../../app/tests/fixtures/cue/utf8.cue");

    #[test]
    fn cue_sheets_index_as_virtual_tracks() {
        let image =
            || vec![row("img.flac", 1, "一", 0, Some(120)), row("img.flac", 2, "二", 120, None)];
        // Sheet, audio files, expected rows.
        type Case = (&'static str, &'static [&'static str], Vec<Row>);
        let cases: [Case; 5] = [
            ("utf8.cue", &["img.flac"], image()),
            ("bom.cue", &["img.flac"], image()),
            ("gb18030.cue", &["img.flac"], image()),
            (
                "multi.cue",
                &["a.flac", "b.flac"],
                vec![
                    row("a.flac", 1, "x", 0, None),
                    row("b.flac", 2, "y", 0, Some(120)),
                    row("b.flac", 3, "z", 120, None),
                ],
            ),
            // `img.wav` was renamed when encoded; `gone.flac` does not exist.
            (
                "missing.cue",
                &["img.flac", "other.flac"],
                vec![row("img.flac", 2, "y", 0, None), {
                    let mut other = row("other.flac", 0, "Title", 0, None);
                    (other.3, other.4) = (None, None);
                    other
                }],
            ),
        ];
        for (name, audio, expected) in cases {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("root");
            fs::create_dir(&root).unwrap();
            for file in audio {
                fs::copy(fixture("flac16.flac"), root.join(file)).unwrap();
            }
            fs::copy(sheet_fixture(name), root.join("a.cue")).unwrap();
            // A second sheet for the same file is ignored.
            fs::copy(sheet_fixture("second.cue"), root.join("b.cue")).unwrap();
            let store = open_store(dir.path());
            let roots = [root.clone()];
            sync(&store.handle(), &roots, &separators(), &AtomicBool::new(false)).unwrap();
            assert_eq!(rows(&store.handle(), &root), expected, "{name}");
            store.close();
        }
    }

    #[test]
    fn editing_a_cue_sheet_reindexes_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::copy(fixture("flac16.flac"), root.join("img.flac")).unwrap();
        fs::copy(sheet_fixture("utf8.cue"), root.join("a.cue")).unwrap();
        let store = open_store(dir.path());
        let handle = store.handle();
        let roots = [root.clone()];
        let sync =
            || sync(&handle, &roots, &separators(), &AtomicBool::new(false)).unwrap().unwrap();
        let ids = || {
            let query = "SELECT id FROM tracks ORDER BY cue_track";
            let collect = |conn: &mut rusqlite::Connection| -> Vec<i64> {
                let mut stmt = conn.prepare(query).unwrap();
                stmt.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
            };
            handle.call(collect).unwrap()
        };
        assert_eq!(sync().read, 2);
        let before = ids();
        assert_eq!(sync(), SyncStats { unchanged: 2, ..SyncStats::default() });

        fs::write(root.join("a.cue"), SHEET.replace("二", "贰").replace("00:00:09", "00:00:06"))
            .unwrap();
        assert_eq!(sync().read, 2);
        let expected = [row("img.flac", 1, "一", 0, Some(80)), row("img.flac", 2, "贰", 80, None)];
        assert_eq!(rows(&handle, &root), expected);
        assert_eq!(ids(), before, "edited tracks keep their ids");

        // Without its sheet the file is a whole track again.
        fs::remove_file(root.join("a.cue")).unwrap();
        sync();
        let rows = rows(&handle, &root);
        assert_eq!((rows.len(), rows[0].1), (1, 0));
        store.close();
    }

    #[test]
    fn formats_only_the_engine_reads_index_and_relocate() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir_all(root.join("a")).unwrap();
        fs::copy(fixture("alac.caf"), root.join("a/x.caf")).unwrap();
        fs::copy(fixture("tagged.mka"), root.join("a/y.mka")).unwrap();
        let store = open_store(dir.path());
        let handle = store.handle();
        let roots = [root.clone()];
        let sync = || sync(&handle, &roots, &separators(), &AtomicBool::new(false)).unwrap();
        sync();
        let quality: Vec<(Option<i64>, Option<String>, Option<i64>)> = handle
            .call(|conn| {
                let mut stmt = conn
                    .prepare("SELECT duration_ms, codec, sample_rate FROM tracks ORDER BY path")
                    .unwrap();
                stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                    .unwrap()
                    .collect::<rusqlite::Result<_>>()
                    .unwrap()
            })
            .unwrap();
        assert!(
            quality.iter().all(|(ms, codec, rate)| *ms == Some(200)
                && codec.is_some()
                && *rate == Some(44100)),
            "{quality:?}"
        );
        let before = track_ids(&handle, &root);
        fs::create_dir(root.join("b")).unwrap();
        fs::rename(root.join("a/x.caf"), root.join("b/x.caf")).unwrap();
        sync();
        let after = track_ids(&handle, &root);
        assert_eq!(after.get(Path::new("b/x.caf")), before.get(Path::new("a/x.caf")));
        store.close();
    }

    #[test]
    fn rescan_writes_only_changes_and_keeps_ids() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir(&root).unwrap();
        for name in ["flac16.flac", "cbr320.mp3", "wavpack.wv"] {
            fs::copy(fixture(name), root.join(name)).unwrap();
        }
        fs::write(root.join("broken.flac"), "not audio").unwrap();
        let store = open_store(dir.path());
        let handle = store.handle();
        let separators = separators();
        let roots = [root.clone()];
        let sync = |roots: &[PathBuf]| {
            super::sync(&handle, roots, &separators, &AtomicBool::new(false)).unwrap().unwrap()
        };
        let changes = || handle.call(|conn| conn.total_changes()).unwrap();
        let stats = |read, unchanged| SyncStats { read, unchanged, ..SyncStats::default() };

        assert_eq!(sync(&roots), stats(4, 0));
        let (ids, written) = (track_ids(&handle, dir.path()), changes());
        assert_eq!(ids.len(), 4);
        assert_eq!(sync(&roots), stats(0, 4));
        assert_eq!(changes(), written, "unchanged rescan must not write");
        let measure_again = include_str!("../../store/migrations/007_lossy_measure.sql");
        handle.call(move |conn| conn.execute_batch(measure_again)).unwrap().unwrap();
        assert_eq!(sync(&roots), stats(1, 3), "lossy files alone are read again");
        assert_eq!(track_ids(&handle, dir.path()), ids);

        fs::copy(fixture("flac24.flac"), root.join("flac16.flac")).unwrap();
        assert_eq!(sync(&roots), stats(1, 3));
        assert_eq!(track_ids(&handle, dir.path()), ids);

        // Moving the root up a level re-reads every file into the new root, keeping ids.
        assert_eq!(sync(&[dir.path().to_owned()]), stats(4, 0));
        assert_eq!(track_ids(&handle, dir.path()), ids);
        let root_rows = handle
            .call(|conn| {
                conn.query_row("SELECT count(*) FROM roots", [], |row| row.get::<_, i64>(0))
            })
            .unwrap()
            .unwrap();
        assert_eq!(root_rows, 1, "the old root is pruned");

        // An offline root keeps its rows.
        fs::rename(&root, dir.path().join("moved")).unwrap();
        let offline = SyncStats { unreachable: 1, offline_roots: 1, ..SyncStats::default() };
        assert_eq!(sync(&roots), offline);
        assert_eq!(track_ids(&handle, dir.path()), ids);
        store.close();
    }
}

#[cfg(test)]
#[path = "../../store/src/fixture.rs"]
mod fixture;
