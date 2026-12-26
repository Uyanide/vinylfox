//! Tells the main loop when the config file may have changed on disk.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use notify::{EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};

use crate::event::AppEvent;

pub struct ConfigWatch {
    watcher: RecommendedWatcher,
    file: PathBuf,
    /// What the file and the one a link leads to are called.
    names: Arc<Mutex<BTreeSet<OsString>>>,
    dirs: BTreeSet<PathBuf>,
}

impl ConfigWatch {
    pub fn start(file: &Path, tx: Sender<AppEvent>) -> notify::Result<Self> {
        let names = Arc::<Mutex<BTreeSet<OsString>>>::default();
        let watched = Arc::clone(&names);
        let handler = move |event: notify::Result<notify::Event>| {
            let relevant = match event {
                // By name, as systems report the directory's path in a spelling of their own.
                Ok(event) => {
                    let names = watched.lock().unwrap_or_else(PoisonError::into_inner);
                    let named =
                        |path: &PathBuf| path.file_name().is_some_and(|name| names.contains(name));
                    event.need_rescan() || event.paths.iter().any(named)
                }
                Err(err) => {
                    tracing::warn!("config watcher: {err}");
                    true
                }
            };
            if relevant {
                let _ = tx.send(AppEvent::ConfigTouched);
            }
        };
        // Without reads, or the one that follows a change would report the next.
        let kinds = EventKindMask::CORE | EventKindMask::ACCESS_CLOSE;
        let config = notify::Config::default().with_event_kinds(kinds);
        let watcher = RecommendedWatcher::new(handler, config)?;
        let mut watch = Self { watcher, file: file.to_owned(), names, dirs: BTreeSet::new() };
        watch.follow();
        Ok(watch)
    }

    /// Watches where the file is now: its directory may be new, and a link lead elsewhere.
    /// Directories and not the file, which most programs replace when they save.
    pub fn follow(&mut self) {
        let files = [Some(self.file.clone()), fs::canonicalize(&self.file).ok()];
        let files = || files.iter().flatten();
        *self.names.lock().unwrap_or_else(PoisonError::into_inner) =
            files().filter_map(|file| file.file_name()).map(ToOwned::to_owned).collect();
        let dirs: BTreeSet<PathBuf> =
            files().filter_map(|file| fs::canonicalize(file.parent()?).ok()).collect();
        for old in self.dirs.difference(&dirs) {
            let _ = self.watcher.unwatch(old);
        }
        self.dirs.retain(|dir| dirs.contains(dir));
        for new in dirs {
            if self.dirs.contains(&new) {
                continue;
            }
            match self.watcher.watch(&new, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    self.dirs.insert(new);
                }
                Err(err) => tracing::warn!("not watching {}: {err}", new.display()),
            }
        }
    }
}
