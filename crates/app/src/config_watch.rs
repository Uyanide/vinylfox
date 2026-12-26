//! Tells the main loop when the config file may have changed on disk.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use notify::{EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};

use crate::event::AppEvent;

/// Links followed before they are taken for a circle, as Linux does.
const MAX_LINKS: usize = 40;

pub struct ConfigWatch {
    watcher: RecommendedWatcher,
    file: PathBuf,
    /// What changes under one of these may lead to another file.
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

    /// Watches where the file is now: a directory may be new, and a link lead elsewhere.
    /// Directories and not the file, which most programs replace when they save.
    pub fn follow(&mut self) {
        // What appears before its directory is watched shows in the next look.
        while self.look() {}
    }

    /// Whether it watches a directory it did not before.
    fn look(&mut self) -> bool {
        let steps = steps(&self.file);
        *self.names.lock().unwrap_or_else(PoisonError::into_inner) =
            steps.iter().map(|(_, name)| name.clone()).collect();
        let dirs: BTreeSet<PathBuf> = steps.into_iter().map(|(dir, _)| dir).collect();
        for old in self.dirs.difference(&dirs) {
            let _ = self.watcher.unwatch(old);
        }
        self.dirs.retain(|dir| dirs.contains(dir));
        let mut more = false;
        for new in dirs {
            if self.dirs.contains(&new) {
                continue;
            }
            match self.watcher.watch(&new, RecursiveMode::NonRecursive) {
                Ok(()) => more |= self.dirs.insert(new),
                Err(err) => tracing::warn!("not watching {}: {err}", new.display()),
            }
        }
        more
    }
}

/// What decides where `file` leads, as directories and names in them: each link on the way, and
/// the file or the first part of the way that is missing.
fn steps(file: &Path) -> Vec<(PathBuf, OsString)> {
    let parts = |path: &Path| path.components().rev().map(|c| c.as_os_str().to_owned()).collect();
    let mut steps = Vec::new();
    let mut links = 0;
    let mut dir = PathBuf::new();
    let mut ahead: Vec<OsString> = parts(file);
    while let Some(name) = ahead.pop() {
        if name == ".." {
            dir.pop();
            continue;
        }
        let path = dir.join(&name);
        if path.parent().is_none() || path.file_name().is_none() {
            dir = path;
            continue;
        }
        let target = fs::read_link(&path).ok();
        let missing = target.is_none() && fs::symlink_metadata(&path).is_err();
        // Links in the root belong to the system, and macOS would report on the whole disk.
        let system = target.is_some() && dir.parent().is_none();
        if !system && (target.is_some() || missing || ahead.is_empty()) {
            steps.push((dir.clone(), name));
        }
        if missing {
            break;
        }
        let Some(target) = target else {
            dir = path;
            continue;
        };
        links += 1;
        if links > MAX_LINKS {
            break;
        }
        let further: Vec<OsString> = parts(&target);
        ahead.extend(further);
    }
    steps
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Duration;

    use super::*;

    #[track_caller]
    fn noticed(watch: &mut ConfigWatch, rx: &Receiver<AppEvent>) {
        assert!(rx.recv_timeout(Duration::from_secs(10)).is_ok(), "no change was noticed");
        while rx.recv_timeout(Duration::from_millis(100)).is_ok() {}
        watch.follow();
    }

    #[test]
    fn a_file_is_noticed_in_directories_that_did_not_exist() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a/b/config.toml");
        let (tx, rx) = channel();
        let mut watch = ConfigWatch::start(&file, tx).unwrap();
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        noticed(&mut watch, &rx);
        fs::write(&file, "x").unwrap();
        noticed(&mut watch, &rx);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_followed_at_each_step_and_while_it_leads_nowhere() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let at = |path: &str| dir.path().join(path);
        for made in ["config", "links", "one", "two"] {
            fs::create_dir(at(made)).unwrap();
        }
        fs::write(at("two/real"), "").unwrap();
        symlink(at("links/middle"), at("config/config.toml")).unwrap();
        symlink("../one/real", at("links/middle")).unwrap();
        let (tx, rx) = channel();
        let mut watch = ConfigWatch::start(&at("config/config.toml"), tx).unwrap();
        fs::write(at("one/real"), "x").unwrap();
        noticed(&mut watch, &rx);
        fs::remove_file(at("one/real")).unwrap();
        noticed(&mut watch, &rx);
        fs::write(at("one/real"), "x").unwrap();
        noticed(&mut watch, &rx);

        symlink("../two/real", at("links/new")).unwrap();
        fs::rename(at("links/new"), at("links/middle")).unwrap();
        noticed(&mut watch, &rx);
        fs::write(at("two/real"), "x").unwrap();
        noticed(&mut watch, &rx);
    }
}
