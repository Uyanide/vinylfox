//! Library thread: startup sync, manual rescans and debounced file watching.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::Result;
use notify::event::ModifyKind;
use notify::{EventKind, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};
use rusqlite::hooks::Action;

use super::catalog::Catalog;
use super::search::SearchIndex;
use super::{SyncFailure, SyncReport, scan};
use crate::config::LibraryConfig;
use crate::consts::THREAD_JOIN_TIMEOUT;
use crate::event::AppEvent;
use crate::store::{self, StoreHandle};
use crate::worker::Worker;

/// Quiet period after the last file change before a rescan; a file still being copied waits.
const WATCH_DEBOUNCE: Duration = Duration::from_millis(500);

enum Request {
    Configure(LibraryConfig),
    Rescan,
    /// Something under a watched root changed.
    Changed,
    /// A track row was deleted: by a sync, or a lost one with its last reference.
    Deleted,
    Stop,
}

/// What a request makes due.
#[derive(Debug, PartialEq, Eq)]
enum Due {
    /// `manual` when a rescan request is among those it covers.
    Sync {
        manual: bool,
    },
    Index,
    Configure,
}

pub struct Library {
    worker: Worker,
    tx: Sender<Request>,
    stop: Arc<AtomicBool>,
    stopped_at: Cell<Option<Instant>>,
}

impl Library {
    /// Starts the thread, which syncs right away and again after every change or rescan.
    ///
    /// A fresh search index and catalog go to `events` at start, after every sync that
    /// changed rows and after track rows were deleted; every sync's report follows them.
    pub fn spawn(
        store: StoreHandle,
        db: &Path,
        config: &LibraryConfig,
        events: Sender<AppEvent>,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let deleted = Arc::new(AtomicBool::new(false));
        watch_deletions(&store, Arc::clone(&deleted), tx.clone())?;
        let thread = LibraryThread {
            store,
            db: db.to_owned(),
            events,
            roots: config.roots.clone(),
            separators: config.artist_separators.clone(),
            stop: Arc::clone(&stop),
            deleted,
        };
        let watcher_tx = tx.clone();
        let worker = Worker::spawn("library", move || thread.run(&rx, watcher_tx))?;
        Ok(Self { worker, tx, stop, stopped_at: Cell::new(None) })
    }

    pub fn configure(&self, config: &LibraryConfig) {
        let _ = self.tx.send(Request::Configure(config.clone()));
    }

    /// Queues a full sync; requests arriving during one coalesce into the next.
    pub fn rescan(&self) {
        let _ = self.tx.send(Request::Rescan);
    }

    /// Asks the thread to stop, abandoning a sync in progress.
    pub fn stop(&self) {
        if self.stopped_at.get().is_none() {
            self.stopped_at.set(Some(Instant::now()));
        }
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.tx.send(Request::Stop);
    }

    /// Stops the thread, waiting up to `THREAD_JOIN_TIMEOUT` from the first stop request.
    pub fn finish(self) {
        self.stop();
        let stopped_at = self.stopped_at.get().unwrap_or_else(Instant::now);
        self.worker.finish(stopped_at + THREAD_JOIN_TIMEOUT);
    }
}

struct LibraryThread {
    store: StoreHandle,
    db: PathBuf,
    events: Sender<AppEvent>,
    roots: Vec<PathBuf>,
    separators: Vec<String>,
    stop: Arc<AtomicBool>,
    /// A track row was deleted since the index was last read.
    deleted: Arc<AtomicBool>,
}

impl LibraryThread {
    fn run(mut self, rx: &Receiver<Request>, watcher_tx: Sender<Request>) {
        // Changes during a sync queue up and trigger the next one, so watch before syncing.
        let watch = || {
            new_watcher(watcher_tx.clone())
                .inspect_err(|err| tracing::warn!("library changes are not watched: {err}"))
                .ok()
        };
        let mut watcher = watch();
        let mut pending: Option<LibraryConfig> = None;
        let mut first = true;
        let mut split_due = true;
        let mut sync_due = true;
        let mut publish_due = false;
        let mut due = Due::Sync { manual: false };
        loop {
            let mut configured = false;
            if let Some(config) = pending.take() {
                if self.roots != config.roots {
                    self.roots = config.roots;
                    watcher = watch();
                    sync_due = true;
                    configured = true;
                }
                if self.separators != config.artist_separators {
                    self.separators = config.artist_separators;
                    split_due = true;
                    configured = true;
                }
            }
            let manual = configured || matches!(due, Due::Sync { manual: true });
            sync_due |= matches!(due, Due::Sync { .. });
            if sync_due && let Some(watcher) = &mut watcher {
                watch_roots(watcher, &self.roots);
            }
            let mut outcome = None;
            let mut regrouped = false;
            if split_due {
                let rules = self.separators.clone();
                match self
                    .store
                    .call(move |conn| super::index::resplit(conn, &rules))
                    .and_then(|r| r)
                {
                    Ok(rebuilt) => {
                        split_due = false;
                        publish_due |= rebuilt;
                        regrouped = rebuilt;
                    }
                    Err(err) => {
                        tracing::error!("artist indexing failed: {err:#}");
                        outcome = Some(Err(SyncFailure::Regroup));
                    }
                }
            }
            if first {
                publish_due = !self.publish();
                first = false;
            }
            // A failed regrouping retries at the next wake; the sync links what it reads by the
            // current rules, which the retry then rewrites along with the rest.
            if sync_due {
                let started = Instant::now();
                let synced =
                    match super::sync(&self.store, &self.roots, &self.separators, &self.stop) {
                        Ok(Some(stats)) => {
                            tracing::info!(?stats, elapsed = ?started.elapsed(), "library synced");
                            // Lost tracks change their marks, relocated ones their paths.
                            sync_due = false;
                            publish_due |=
                                stats.read + stats.removed + stats.lost + stats.relocated > 0;
                            Ok(Some(stats))
                        }
                        Ok(None) => return,
                        Err(err) => {
                            publish_due = true;
                            tracing::error!("library sync failed: {err:#}");
                            Err(SyncFailure::Scan)
                        }
                    };
                // A regrouping failure outweighs the scan's findings: it persists until fixed.
                if outcome.is_none() {
                    outcome = Some(synced);
                }
            }
            // Cleared before the index is read, so a deletion after that flags the next one.
            if self.deleted.swap(false, Ordering::Relaxed) {
                // The deleting transaction may still be open; a job queued now runs after it.
                let _ = self.store.call(|_| ());
                publish_due = true;
            }
            if publish_due {
                publish_due = !self.publish();
                if publish_due {
                    outcome = Some(Err(SyncFailure::Read));
                }
            }
            if regrouped && outcome.is_none() {
                outcome = Some(Ok(None));
            }
            // After the index and catalog, so the UI reads the report against the library it
            // describes.
            if let Some(outcome) = outcome {
                let roots = self.roots.len();
                let report = SyncReport { manual, roots, regrouped, outcome };
                let _ = self.events.send(AppEvent::Synced(report));
            }
            match wait(rx, &mut pending) {
                Some(next) => due = next,
                None => return,
            }
        }
    }
}

impl LibraryThread {
    /// Skipped once stopping: a rebuild would only eat into the join deadline.
    fn publish(&self) -> bool {
        if self.stop.load(Ordering::Relaxed) {
            return false;
        }
        let started = Instant::now();
        // A fresh connection reads the latest commit; both are rebuilt rarely. One transaction
        // reads them from the same commit.
        let read = || -> Result<(SearchIndex, Catalog)> {
            let mut conn = store::open_reader(&self.db)?;
            let tx = conn.transaction()?;
            Ok((SearchIndex::load(&tx)?, Catalog::load(&tx)?))
        };
        match read() {
            Ok((index, catalog)) => {
                tracing::debug!(tracks = index.track_count(), elapsed = ?started.elapsed(), "library read");
                let (index, catalog) = (Arc::new(index), Arc::new(catalog));
                self.events.send(AppEvent::LibraryChanged { index, catalog }).is_ok()
            }
            Err(err) => {
                tracing::error!("cannot read the library: {err:#}");
                false
            }
        }
    }
}

fn new_watcher(tx: Sender<Request>) -> notify::Result<RecommendedWatcher> {
    let handler = move |event: notify::Result<notify::Event>| {
        let relevant = match &event {
            Ok(event) => relevant(event),
            // Errors such as a queue overflow may hide changes; a sync catches up.
            Err(err) => {
                tracing::warn!("file watcher: {err}");
                true
            }
        };
        if relevant {
            let _ = tx.send(Request::Changed);
        }
    };
    // Read access is left out: the tag reads of a sync would trigger the next one.
    // Close-after-write stays, as mmap writes report nothing else.
    let kinds = EventKindMask::CORE | EventKindMask::ACCESS_CLOSE;
    RecommendedWatcher::new(handler, notify::Config::default().with_event_kinds(kinds))
}

/// Content changes count only for audio files, CUE sheets and directories, so a file written
/// for long next to the music (a download, a cover) cannot hold off the sync; the rest counts.
fn relevant(event: &notify::Event) -> bool {
    match event.kind {
        EventKind::Access(_)
        | EventKind::Modify(ModifyKind::Any | ModifyKind::Data(_) | ModifyKind::Metadata(_)) => {
            event.paths.iter().any(|path| path.is_dir() || scan::classify(path).is_some())
        }
        _ => true,
    }
}

/// Registers every online root again: a root replaced, moved back or remounted since the
/// last sync has lost its watch, and the walk that follows covers any gap.
fn watch_roots(watcher: &mut RecommendedWatcher, roots: &[PathBuf]) {
    for root in roots.iter().filter(|root| root.is_dir()) {
        if let Err(err) = watcher.watch(root, RecursiveMode::Recursive) {
            tracing::warn!("not watching {}: {err}", root.display());
        }
    }
}

/// Tells the library thread about track rows deleted on the store's write connection, whose
/// one update hook this takes.
fn watch_deletions(
    store: &StoreHandle,
    deleted: Arc<AtomicBool>,
    tx: Sender<Request>,
) -> Result<()> {
    store.call(move |conn| {
        conn.update_hook(Some(move |action, _: &str, table: &str, _| {
            // One request until the thread clears the flag, however many rows go.
            if action == Action::SQLITE_DELETE
                && table == "tracks"
                && !deleted.swap(true, Ordering::Relaxed)
            {
                let _ = tx.send(Request::Deleted);
            }
        }))
    })??;
    Ok(())
}

/// Blocks until a sync is due (on request, or once changes settle) or, on a deletion, an
/// index rebuild; `None` on stop.
///
/// When a sync is due, requests queued by then are covered by it and dropped, except a stop.
fn wait(rx: &Receiver<Request>, pending: &mut Option<LibraryConfig>) -> Option<Due> {
    let mut changed = false;
    let mut manual = false;
    loop {
        let request = if changed {
            rx.recv_timeout(WATCH_DEBOUNCE)
        } else {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        match request {
            Ok(Request::Configure(config)) => {
                *pending = Some(config);
                break;
            }
            Ok(Request::Rescan) => {
                manual = true;
                break;
            }
            Err(RecvTimeoutError::Timeout) => break,
            Ok(Request::Changed) => changed = true,
            // While changes settle, the sync they lead to rebuilds the index anyway.
            Ok(Request::Deleted) if !changed => return Some(Due::Index),
            Ok(Request::Deleted) => {}
            Ok(Request::Stop) | Err(RecvTimeoutError::Disconnected) => return None,
        }
    }
    loop {
        match rx.try_recv() {
            Ok(Request::Rescan) => manual = true,
            Ok(Request::Configure(config)) => *pending = Some(config),
            Ok(Request::Changed) => changed = true,
            Ok(Request::Deleted) => {}
            Ok(Request::Stop) | Err(TryRecvError::Disconnected) => return None,
            Err(TryRecvError::Empty) if !changed && !manual => return Some(Due::Configure),
            Err(TryRecvError::Empty) => return Some(Due::Sync { manual }),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use super::*;
    use crate::consts::DB_FILE_NAME;
    use crate::library::SYNC_BATCH;
    use crate::library::tests::{
        REFERENCED, SCENARIOS, SHEET, lost_ids, open_store, reference, rows, scenario_root,
        separators, track_ids,
    };
    use crate::library::{fixture, sheet_fixture};
    use crate::store::Store;
    use crate::{playlists, refs};

    fn config(root: &Path) -> LibraryConfig {
        LibraryConfig { roots: vec![root.to_owned()], artist_separators: separators() }
    }

    /// Starts a library over `root` whose store lives in `dir`.
    fn spawn(store: &Store, dir: &Path, root: &Path) -> (Library, Receiver<AppEvent>) {
        let (tx, rx) = mpsc::channel();
        let library =
            Library::spawn(store.handle(), &dir.join(DB_FILE_NAME), &config(root), tx).unwrap();
        (library, rx)
    }

    /// Polls `done` until it holds; panics after `timeout`.
    fn wait_until(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < timeout, "{what}: not within {timeout:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    const STARTUP: Duration = Duration::from_secs(5);

    #[test]
    fn content_changes_count_only_for_audio_sheets_and_directories() {
        use notify::event::{AccessKind, AccessMode, CreateKind, DataChange};

        let dir = tempfile::tempdir().unwrap();
        let event = |kind, name: &str| notify::Event::new(kind).add_path(dir.path().join(name));
        let write = EventKind::Modify(ModifyKind::Data(DataChange::Any));
        let close = EventKind::Access(AccessKind::Close(AccessMode::Write));
        assert!(relevant(&event(write, "a.FLAC")));
        assert!(relevant(&event(close, "a.mp3")));
        assert!(relevant(&event(write, "a.cue")));
        assert!(!relevant(&event(write, "cover.jpg")));
        assert!(!relevant(&event(close, "download.part")));
        assert!(relevant(&event(write, "")), "a directory");
        assert!(relevant(&event(EventKind::Create(CreateKind::Any), "cover.jpg")));
    }

    #[test]
    fn queued_requests_coalesce_but_stop_wins() {
        let (tx, rx) = mpsc::channel();
        for request in [Request::Changed, Request::Rescan, Request::Changed] {
            tx.send(request).unwrap();
        }
        assert_eq!(
            wait(&rx, &mut None),
            Some(Due::Sync { manual: true }),
            "a rescan among them counts"
        );
        assert!(rx.try_recv().is_err(), "one sync covers every queued request");
        tx.send(Request::Deleted).unwrap();
        assert_eq!(wait(&rx, &mut None), Some(Due::Index));
        tx.send(Request::Rescan).unwrap();
        tx.send(Request::Stop).unwrap();
        assert_eq!(wait(&rx, &mut None), None);
    }

    #[test]
    fn changes_while_running() {
        for (scenario, referenced) in SCENARIOS.iter().flat_map(|s| [(s, false), (s, true)]) {
            let dir = tempfile::tempdir().unwrap();
            let root = scenario_root(dir.path());
            let store = open_store(dir.path());
            let handle = store.handle();
            let (library, _events) = spawn(&store, dir.path(), &root);
            wait_until("startup sync", STARTUP, || track_ids(&handle, &root).len() == 2);
            if referenced {
                reference(&handle, &root, REFERENCED);
            }
            let before = track_ids(&handle, &root);
            (scenario.change)(&root);
            wait_until(scenario.name, WATCH_DEBOUNCE + Duration::from_secs(1), || {
                scenario.holds(referenced, &before, &track_ids(&handle, &root), &lost_ids(&handle))
            });
            library.finish();
            store.close();
        }
    }

    #[test]
    fn missing_track_returns_while_running() {
        let dir = tempfile::tempdir().unwrap();
        let root = scenario_root(dir.path());
        let store = open_store(dir.path());
        let handle = store.handle();
        let (library, _events) = spawn(&store, dir.path(), &root);
        wait_until("startup sync", STARTUP, || track_ids(&handle, &root).len() == 2);
        let id = reference(&handle, &root, REFERENCED);
        let away = dir.path().join("away.flac");
        let settle = WATCH_DEBOUNCE + Duration::from_secs(1);
        fs::rename(root.join(REFERENCED), &away).unwrap();
        wait_until("missing", settle, || lost_ids(&handle).contains_key(&id));
        fs::rename(&away, root.join(REFERENCED)).unwrap();
        wait_until("returned", settle, || lost_ids(&handle).is_empty());
        assert_eq!(track_ids(&handle, &root)[Path::new(REFERENCED)], id);
        library.finish();
        store.close();
    }

    #[test]
    fn a_separator_edit_republishes_without_scanning_and_removing_all_roots_syncs() {
        let dir = tempfile::tempdir().unwrap();
        let root = scenario_root(dir.path());
        let store = open_store(dir.path());
        let (library, events) = spawn(&store, dir.path(), &root);
        let next = || events.recv_timeout(STARTUP).unwrap();
        while !matches!(next(), AppEvent::Synced(_)) {}
        let mut settings = config(&root);
        settings.artist_separators.clear();
        library.configure(&settings);
        assert!(matches!(next(), AppEvent::LibraryChanged { .. }));
        let regrouped = SyncReport { manual: true, roots: 1, regrouped: true, outcome: Ok(None) };
        assert!(matches!(next(), AppEvent::Synced(report) if report == regrouped));
        settings.roots.clear();
        library.configure(&settings);
        let AppEvent::LibraryChanged { index, .. } = next() else { panic!("expected empty index") };
        assert_eq!(index.track_count(), 0);
        let scanned = |r: &SyncReport| r.manual && r.roots == 0 && matches!(r.outcome, Ok(Some(_)));
        assert!(matches!(next(), AppEvent::Synced(report) if scanned(&report)));
        library.finish();
        store.close();
    }

    #[test]
    fn a_failing_regroup_leaves_syncs_running() {
        let dir = tempfile::tempdir().unwrap();
        let root = scenario_root(dir.path());
        let store = open_store(dir.path());
        let handle = store.handle();
        let (library, events) = spawn(&store, dir.path(), &root);
        let next = || events.recv_timeout(STARTUP).unwrap();
        while !matches!(next(), AppEvent::Synced(_)) {}
        let before = track_ids(&handle, &root).len();
        handle
            .call(|conn| conn.execute("UPDATE tracks SET raw_artists = 'not toml'", []))
            .unwrap()
            .unwrap();
        let mut settings = config(&root);
        settings.artist_separators.clear();
        library.configure(&settings);
        let failed = |r: &SyncReport| r.outcome == Err(SyncFailure::Regroup);
        while !matches!(next(), AppEvent::Synced(report) if failed(&report)) {}
        fs::copy(fixture("flac16.flac"), root.join("new.flac")).unwrap();
        library.rescan();
        wait_until("rescan", STARTUP, || track_ids(&handle, &root).len() == before + 1);
        library.finish();
        store.close();
    }

    #[test]
    fn search_index_follows_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let root = scenario_root(dir.path());
        let store = open_store(dir.path());
        let handle = store.handle();
        let (library, events) = spawn(&store, dir.path(), &root);
        let next_count = || loop {
            match events.recv_timeout(STARTUP).unwrap() {
                AppEvent::LibraryChanged { index, .. } => break index.track_count(),
                AppEvent::Synced(_) => {}
                other => panic!("unexpected {other:?}"),
            }
        };
        assert_eq!(next_count(), 0, "published before the first sync");
        assert_eq!(next_count(), 2);
        let id = reference(&handle, &root, REFERENCED);
        fs::remove_file(root.join(REFERENCED)).unwrap();
        let settle = WATCH_DEBOUNCE + Duration::from_secs(1);
        wait_until("missing", settle, || lost_ids(&handle).contains_key(&id));
        assert_eq!(next_count(), 2, "a lost track stays, with its mark changed");
        handle
            .call(move |conn| playlists::set_favorite(conn, &refs::local(id), None, false))
            .unwrap()
            .unwrap();
        assert_eq!(next_count(), 1, "the lost track went with its last reference");
        fs::remove_file(root.join("a/keep.mp3")).unwrap();
        assert_eq!(next_count(), 0);
        library.finish();
        store.close();
    }

    #[test]
    fn edited_cue_sheet_is_reindexed_while_running() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::copy(fixture("flac16.flac"), root.join("img.flac")).unwrap();
        fs::copy(sheet_fixture("utf8.cue"), root.join("a.cue")).unwrap();
        let store = open_store(dir.path());
        let handle = store.handle();
        let (library, _events) = spawn(&store, dir.path(), &root);
        wait_until("startup sync", STARTUP, || rows(&handle, &root).len() == 2);
        fs::write(root.join("a.cue"), SHEET.replace("二", "贰")).unwrap();
        wait_until("edited sheet", WATCH_DEBOUNCE + Duration::from_secs(1), || {
            rows(&handle, &root)[1].2.as_deref() == Some("贰")
        });
        library.finish();
        store.close();
    }

    #[test]
    fn rescan_picks_up_a_root_that_came_online_and_watches_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let store = open_store(dir.path());
        let handle = store.handle();
        let (library, _events) = spawn(&store, dir.path(), &root);
        fs::create_dir(&root).unwrap();
        fs::copy(fixture("flac16.flac"), root.join("one.flac")).unwrap();
        library.rescan();
        wait_until("rescan", STARTUP, || track_ids(&handle, &root).len() == 1);
        fs::copy(fixture("cbr320.mp3"), root.join("two.mp3")).unwrap();
        wait_until("watched change", WATCH_DEBOUNCE + Duration::from_secs(1), || {
            track_ids(&handle, &root).len() == 2
        });
        library.finish();
        store.close();
    }

    #[test]
    fn replaced_root_is_watched_again() {
        let dir = tempfile::tempdir().unwrap();
        let root = scenario_root(dir.path());
        let store = open_store(dir.path());
        let handle = store.handle();
        let (library, _events) = spawn(&store, dir.path(), &root);
        wait_until("startup sync", STARTUP, || track_ids(&handle, &root).len() == 2);
        fs::rename(&root, dir.path().join("old")).unwrap();
        fs::create_dir(&root).unwrap();
        let settle = WATCH_DEBOUNCE + Duration::from_secs(1);
        wait_until("replacement", settle, || track_ids(&handle, &root).is_empty());
        fs::copy(fixture("flac16.flac"), root.join("new.flac")).unwrap();
        wait_until("change in the new root", settle, || track_ids(&handle, &root).len() == 1);
        library.finish();
        store.close();
    }

    #[test]
    fn quitting_mid_scan_joins_in_time() {
        const FILES: usize = 5000;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir(&root).unwrap();
        for index in 0..FILES {
            fs::copy(fixture("opus.opus"), root.join(format!("{index}.opus"))).unwrap();
        }
        let store = open_store(dir.path());
        let handle = store.handle();
        let (library, _events) = spawn(&store, dir.path(), &root);
        wait_until("first batch", STARTUP, || !track_ids(&handle, &root).is_empty());
        let started = Instant::now();
        library.stop();
        // Counted after the stop request, so only a batch already sent may still land.
        let indexed = track_ids(&handle, &root).len();
        library.finish();
        let elapsed = started.elapsed();
        assert!(elapsed < THREAD_JOIN_TIMEOUT, "{elapsed:?}");
        let after = track_ids(&handle, &root).len();
        assert!(after <= indexed + SYNC_BATCH && after < FILES, "{indexed} -> {after}");
        store.close();
    }
}
