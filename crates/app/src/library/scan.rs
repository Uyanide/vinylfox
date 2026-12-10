//! Walks library roots and classifies audio files and CUE sheets.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use walkdir::{DirEntry, WalkDir};

/// Extensions the decoder stack plays; lowercase.
/// `.mkv` is left out: it is mostly video, whose audio would list as tracks.
const DECODABLE_EXTENSIONS: &[&str] = &[
    "flac", "mp3", "mp2", "mp1", "m4a", "m4b", "mp4", "aac", "ogg", "oga", "opus", "wav", "wave",
    "aif", "aiff", "aifc", "caf", "mka", "webm", "weba",
];
/// The decodable extensions `lofty` has no reader for, so the engine probe reads their
/// headers; a subset of `DECODABLE_EXTENSIONS`.
///
/// Not left to `lofty`'s content sniffing, which takes Matroska for AAC (measured).
pub(super) const PROBED_EXTENSIONS: &[&str] = &["caf", "mka", "webm", "weba"];
/// Known audio formats the decoder stack cannot play; indexed and marked unsupported.
const UNSUPPORTED_EXTENSIONS: &[&str] =
    &["ape", "wv", "tta", "dsf", "dff", "wma", "mpc", "mp+", "mpp"];
/// CUE sheets split an audio file into virtual tracks; lowercase.
const CUE_EXTENSION: &str = "cue";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileClass {
    Decodable,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Audio(FileClass),
    CueSheet,
}

#[derive(Debug, Clone)]
pub struct FoundFile {
    /// Index into the walked roots.
    pub root: usize,
    /// Logical path under the root, possibly through symlinks.
    pub path: PathBuf,
    pub size: u64,
    pub mtime: SystemTime,
    pub class: FileClass,
}

/// A CUE sheet found by the walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SheetFile {
    pub path: PathBuf,
    pub size: u64,
    pub mtime: SystemTime,
}

#[derive(Debug, Default)]
pub struct Walk {
    pub files: Vec<FoundFile>,
    pub sheets: Vec<SheetFile>,
    /// Offline roots and entries that failed to read; indexed rows under them stay untouched.
    pub unreachable: Vec<PathBuf>,
}

#[derive(Debug)]
pub struct Stopped;

/// Walks roots in order, following symlinks; a file reachable twice is kept once (first seen).
///
/// Unreadable entries are logged and skipped. Returns `Stopped` once `stop` is set.
pub fn walk(roots: &[PathBuf], stop: &AtomicBool) -> Result<Walk, Stopped> {
    let mut walk = Walk::default();
    let mut seen = HashSet::new();
    for (root_index, root) in roots.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            return Err(Stopped);
        }
        if !root.is_dir() {
            tracing::warn!("library root offline: {}", root.display());
            walk.unreachable.push(root.clone());
            continue;
        }
        // `walkdir` detects symlink loops against the ancestors and reports them as errors.
        for entry in WalkDir::new(root).follow_links(true).sort_by_file_name() {
            if stop.load(Ordering::Relaxed) {
                return Err(Stopped);
            }
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    tracing::warn!("skipped while scanning: {err}");
                    walk.unreachable.extend(err.path().map(Path::to_owned));
                    continue;
                }
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(kind) = classify(entry.path()) else { continue };
            match stat(&entry, &mut seen) {
                Ok(Some((size, mtime))) => {
                    let path = entry.path().to_owned();
                    match kind {
                        Kind::Audio(class) => {
                            walk.files.push(FoundFile {
                                root: root_index,
                                path,
                                size,
                                mtime,
                                class,
                            });
                        }
                        Kind::CueSheet => walk.sheets.push(SheetFile { path, size, mtime }),
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!("skipped {}: {err}", entry.path().display());
                    walk.unreachable.push(entry.path().to_owned());
                }
            }
        }
    }
    Ok(walk)
}

pub(super) fn classify(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if DECODABLE_EXTENSIONS.contains(&ext.as_str()) {
        Some(Kind::Audio(FileClass::Decodable))
    } else if UNSUPPORTED_EXTENSIONS.contains(&ext.as_str()) {
        Some(Kind::Audio(FileClass::Unsupported))
    } else if ext == CUE_EXTENSION {
        Some(Kind::CueSheet)
    } else {
        None
    }
}

/// Size and mtime; `None` when the same file was already reached through another path.
fn stat(
    entry: &DirEntry,
    seen: &mut HashSet<FileId>,
) -> std::io::Result<Option<(u64, SystemTime)>> {
    let metadata = entry.metadata()?;
    if !seen.insert(file_id(entry.path(), &metadata)?) {
        return Ok(None);
    }
    Ok(Some((metadata.len(), metadata.modified()?)))
}

#[cfg(unix)]
type FileId = (u64, u64);

/// Device + inode come with the metadata already read, so dedup costs no extra syscall.
#[cfg(unix)]
fn file_id(_path: &Path, metadata: &std::fs::Metadata) -> std::io::Result<FileId> {
    use std::os::unix::fs::MetadataExt;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
type FileId = PathBuf;

#[cfg(not(unix))]
fn file_id(path: &Path, _metadata: &std::fs::Metadata) -> std::io::Result<FileId> {
    std::fs::canonicalize(path)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::library::fixture;

    fn relative(walk: &Walk, base: &Path) -> Vec<(String, usize, FileClass)> {
        let mut files: Vec<_> = walk
            .files
            .iter()
            .map(|f| {
                let parts: Vec<_> = f.path.strip_prefix(base).unwrap().iter().collect();
                (parts.join("/".as_ref()).to_string_lossy().into_owned(), f.root, f.class)
            })
            .collect();
        files.sort();
        files
    }

    /// Every entry under `dir` without following links: (path, size, mtime).
    #[cfg(unix)]
    fn snapshot(dir: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
        WalkDir::new(dir)
            .sort_by_file_name()
            .into_iter()
            .map(|entry| {
                let entry = entry.unwrap();
                let metadata = entry.path().symlink_metadata().unwrap();
                (entry.path().to_owned(), metadata.len(), metadata.modified().unwrap())
            })
            .collect()
    }

    #[test]
    fn overlapping_roots_and_classes() {
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().join("outer");
        let inner = outer.join("inner");
        fs::create_dir_all(&inner).unwrap();
        fs::copy(fixture("flac16.flac"), inner.join("UPPER.FLAC")).unwrap();
        fs::copy(fixture("wavpack.wv"), outer.join("x.wv")).unwrap();
        fs::write(outer.join("notes.txt"), "").unwrap();
        fs::write(outer.join("cover.jpg"), "").unwrap();

        let walk = walk(&[outer, inner, dir.path().join("gone")], &AtomicBool::new(false)).unwrap();
        assert_eq!(
            relative(&walk, dir.path()),
            [
                (
                    Path::new("outer/inner/UPPER.FLAC").display().to_string(),
                    0,
                    FileClass::Decodable
                ),
                (Path::new("outer/x.wv").display().to_string(), 0, FileClass::Unsupported),
            ]
        );
        assert_eq!(walk.unreachable, [dir.path().join("gone")]);
    }

    #[cfg(unix)]
    #[test]
    fn follows_symlinks_once_and_writes_nothing() {
        use std::os::unix::fs::symlink;

        use crate::library::meta;

        let dir = tempfile::tempdir().unwrap();
        let (root, outside) = (dir.path().join("root"), dir.path().join("outside"));
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::copy(fixture("flac16.flac"), root.join("a/one.flac")).unwrap();
        fs::copy(fixture("cbr320.mp3"), root.join("a/two.mp3")).unwrap();
        fs::write(root.join("broken.flac"), "not audio").unwrap();
        fs::copy(fixture("vorbis.ogg"), outside.join("three.ogg")).unwrap();
        fs::copy(fixture("opus.opus"), dir.path().join("four.opus")).unwrap();
        symlink("../outside", root.join("linkdir")).unwrap();
        symlink("../four.opus", root.join("linkfile.opus")).unwrap();
        symlink(".", root.join("loop")).unwrap();
        symlink("a/one.flac", root.join("again.flac")).unwrap();
        let before = snapshot(dir.path());

        let walk = walk(&[root], &AtomicBool::new(false)).unwrap();
        let decodable = |path: &str| (path.to_owned(), 0, FileClass::Decodable);
        assert_eq!(
            relative(&walk, dir.path()),
            [
                decodable("root/a/one.flac"),
                decodable("root/a/two.mp3"),
                decodable("root/broken.flac"),
                decodable("root/linkdir/three.ogg"),
                decodable("root/linkfile.opus"),
            ]
        );
        for file in &walk.files {
            let _ = meta::read(&file.path);
        }
        assert_eq!(snapshot(dir.path()), before);
    }
}
