use std::collections::HashMap;
use std::fs;
use std::path::Path;

use super::*;
use config::DEFAULT_ARTIST_SEPARATORS;
use store::{self, Store};

pub(super) fn separators() -> Vec<String> {
    DEFAULT_ARTIST_SEPARATORS.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn root_spellings_preserve_nested_cue_tracks_and_directory_filters() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("Music");
    let album = root.join("专辑 space");
    fs::create_dir_all(&album).unwrap();
    fs::copy(fixture("flac16.flac"), album.join("image.flac")).unwrap();
    fs::write(
        root.join("album.cue"),
        "FILE \"专辑 space\\image.flac\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n\
         TRACK 02 AUDIO\nINDEX 01 00:00:09\n",
    )
    .unwrap();
    let store = open_store(dir.path());
    let handle = store.handle();
    let filter = filter::FilterSet {
        directories: vec![store::path::path_blob(&scan::spelled(&album)).unwrap()],
        ..Default::default()
    };
    let selected = move |conn: &mut rusqlite::Connection| {
        let ids = filter::query(conn, &filter).unwrap();
        let (_, catalog) = catalog::Catalog::load(conn).unwrap();
        assert_eq!(catalog.filter(&filter), ids);
        ids
    };
    let sync_root =
        |path| sync(&handle, &[path], &separators(), &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!(sync_root(root.clone()).read, 2);
    let before = handle.call(selected.clone()).unwrap();
    assert_eq!(before.len(), 2);
    let mut aliases = vec![root.join(".")];
    if cfg!(windows) {
        aliases.push(root.to_str().unwrap().replace('\\', "/").into());
    }
    for alias in aliases {
        let stats = sync_root(alias);
        assert_eq!(stats, SyncStats { unchanged: 2, ..Default::default() });
        assert_eq!(handle.call(selected.clone()).unwrap(), before);
    }
    store.close();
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
        .call(move |conn| store::playlists::set_favorite(conn, &store::refs::local(id), None, true))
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
        name: "change of letter case",
        change: |root| fs::rename(root.join("a/x.flac"), root.join("a/X.flac")).unwrap(),
        expect: &[KEEP, ("a/X.flac", Some("a/x.flac"))],
        lost: None,
    },
    Scenario {
        name: "rename of a directory",
        change: |root| fs::rename(root.join("a"), root.join("b")).unwrap(),
        expect: &[("b/keep.mp3", Some("a/keep.mp3")), ("b/x.flac", Some("a/x.flac"))],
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
        let expected_lost: HashMap<i64, i64> =
            kept.map(|state| (before[Path::new(REFERENCED)], state as i64)).into_iter().collect();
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
    let sync = || sync(&handle, &roots, &separators(), &AtomicBool::new(false)).unwrap().unwrap();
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

/// Such a name cannot be stored there.
#[cfg(windows)]
#[test]
fn a_name_that_is_no_unicode_is_skipped_alone() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let dir = tempfile::tempdir().unwrap();
    let root = scenario_root(dir.path());
    let name = OsString::from_wide(&[0xD800, u16::from(b'.'), 0x66, 0x6C, 0x61, 0x63]);
    fs::copy(fixture("flac16.flac"), root.join(name)).unwrap();
    let store = open_store(dir.path());
    let handle = store.handle();
    let roots = [root.clone()];
    sync(&handle, &roots, &separators(), &AtomicBool::new(false)).unwrap().unwrap();
    assert_eq!(track_ids(&handle, &root).len(), 2);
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
    let sync = || sync(&handle, &roots, &separators(), &AtomicBool::new(false)).unwrap().unwrap();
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
        quality
            .iter()
            .all(|(ms, codec, rate)| *ms == Some(200) && codec.is_some() && *rate == Some(44100)),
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
        .call(|conn| conn.query_row("SELECT count(*) FROM roots", [], |row| row.get::<_, i64>(0)))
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
