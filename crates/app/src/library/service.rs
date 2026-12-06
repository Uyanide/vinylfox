//! Library thread: startup sync, manual rescans and debounced file watching.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::Instant;

use anyhow::Result;
use notify::event::ModifyKind;
use notify::{EventKind, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};

use super::scan;
use super::search::SearchIndex;
use crate::config::LibraryConfig;
use crate::consts::{THREAD_JOIN_TIMEOUT, WATCH_DEBOUNCE};
use crate::event::AppEvent;
use crate::store::{self, StoreHandle};
use crate::worker::Worker;

enum Request {
    Rescan,
    /// Something under a watched root changed.
    Changed,
    Stop,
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
    /// A fresh search index goes to `events` at start and after every sync that changed rows.
    pub fn spawn(
        store: StoreHandle,
        db: &Path,
        config: &LibraryConfig,
        events: Sender<AppEvent>,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = LibraryThread {
            store,
            db: db.to_owned(),
            events,
            roots: config.roots.clone(),
            separators: config.artist_separators.clone(),
            stop: Arc::clone(&stop),
        };
        let watcher_tx = tx.clone();
        let worker = Worker::spawn("library", move || thread.run(&rx, watcher_tx))?;
        Ok(Self { worker, tx, stop, stopped_at: Cell::new(None) })
    }

    /// Queues a full sync; requests arriving during one coalesce into the next.
    #[cfg_attr(not(test), expect(dead_code, reason = "first caller is the rescan key"))]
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
}

impl LibraryThread {
    fn run(self, rx: &Receiver<Request>, watcher_tx: Sender<Request>) {
        // Changes during a sync queue up and trigger the next one, so watch before syncing.
        let mut watcher = new_watcher(watcher_tx)
            .inspect_err(|err| tracing::warn!("library changes are not watched: {err}"))
            .ok();
        // The index serves searches while the first sync is still running.
        self.publish_index();
        loop {
            if let Some(watcher) = &mut watcher {
                watch_roots(watcher, &self.roots);
            }
            let started = Instant::now();
            match super::sync(&self.store, &self.roots, &self.separators, &self.stop) {
                Ok(Some(stats)) => {
                    tracing::info!(?stats, elapsed = ?started.elapsed(), "library synced");
                    if stats.read + stats.removed > 0 {
                        self.publish_index();
                    }
                }
                Ok(None) => return,
                Err(err) => tracing::error!("library sync failed: {err:#}"),
            }
            if !wait(rx) {
                return;
            }
        }
    }
}

impl LibraryThread {
    /// Skipped once stopping: a rebuild would only eat into the join deadline.
    fn publish_index(&self) {
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        let started = Instant::now();
        // A fresh connection reads the latest commit; the index is rebuilt rarely.
        match store::open_reader(&self.db).and_then(|conn| SearchIndex::load(&conn)) {
            Ok(index) => {
                tracing::debug!(tracks = index.track_count(), elapsed = ?started.elapsed(), "search index built");
                let _ = self.events.send(AppEvent::LibraryChanged(Arc::new(index)));
            }
            Err(err) => tracing::error!("cannot build the search index: {err:#}"),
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

/// Blocks until a sync is due: on request, or once changes settle; `false` on stop.
///
/// Requests queued by then are covered by that sync and dropped, except a stop.
fn wait(rx: &Receiver<Request>) -> bool {
    let mut changed = false;
    loop {
        let request = if changed {
            rx.recv_timeout(WATCH_DEBOUNCE)
        } else {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        match request {
            Ok(Request::Rescan) | Err(RecvTimeoutError::Timeout) => break,
            Ok(Request::Changed) => changed = true,
            Ok(Request::Stop) | Err(RecvTimeoutError::Disconnected) => return false,
        }
    }
    loop {
        match rx.try_recv() {
            Ok(Request::Rescan | Request::Changed) => {}
            Ok(Request::Stop) | Err(TryRecvError::Disconnected) => return false,
            Err(TryRecvError::Empty) => return true,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use super::*;
    use crate::consts::{DB_FILE_NAME, SYNC_BATCH};
    use crate::library::tests::{
        REFERENCED, SCENARIOS, SHEET, lost_ids, open_store, reference, rows, scenario_root,
        separators, track_ids,
    };
    use crate::library::{fixture, sheet_fixture};
    use crate::store::Store;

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
        for request in [Request::Rescan, Request::Rescan, Request::Changed] {
            tx.send(request).unwrap();
        }
        assert!(wait(&rx));
        assert!(rx.try_recv().is_err(), "one sync covers every queued request");
        tx.send(Request::Rescan).unwrap();
        tx.send(Request::Stop).unwrap();
        assert!(!wait(&rx));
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
    fn search_index_follows_the_library() {
        let dir = tempfile::tempdir().unwrap();
        let root = scenario_root(dir.path());
        let store = open_store(dir.path());
        let (library, events) = spawn(&store, dir.path(), &root);
        let next_count = || match events.recv_timeout(STARTUP).unwrap() {
            AppEvent::LibraryChanged(index) => index.track_count(),
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(next_count(), 0, "published before the first sync");
        assert_eq!(next_count(), 2);
        fs::remove_file(root.join("a/x.flac")).unwrap();
        assert_eq!(next_count(), 1);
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
