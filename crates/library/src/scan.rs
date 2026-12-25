//! Walks library roots and classifies audio files and CUE sheets.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use walkdir::{DirEntry, Metadata, WalkDir};

// Following links costs two descriptors per open directory. Keep ten levels open
// so deep trees leave descriptors for playback and the database.
const WALK_MAX_OPEN: usize = 2 * 10;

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
const PROBED_EXTENSIONS: &[&str] = &["caf", "mka", "webm", "weba"];

/// Whether `path` is one of the formats whose headers only the engine probe reads.
pub(super) fn probed(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| PROBED_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}
/// Known audio formats the decoder stack cannot play; indexed and marked unsupported.
const UNSUPPORTED_EXTENSIONS: &[&str] =
    &["ape", "wv", "tta", "dsf", "dff", "wma", "mpc", "mp+", "mpp"];
/// CUE sheets split an audio file into virtual tracks; lowercase.
const CUE_EXTENSION: &str = "cue";

pub use store::model::{FileClass, FoundFile, SheetFile};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Audio(FileClass),
    CueSheet,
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
        // The empty mount point of an unplugged drive counts as an emptied root: only references
        // keep the tracks below it.
        if !root.is_dir() {
            tracing::warn!("library root offline: {}", root.display());
            walk.unreachable.push(root.clone());
            continue;
        }
        // `walkdir` detects symlink loops against the ancestors and reports them as errors.
        let entries =
            WalkDir::new(root).follow_links(true).max_open(WALK_MAX_OPEN).sort_by_file_name();
        for entry in entries {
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

/// `path` with each directory named as its parent lists it and the drive letter in capitals:
/// on a case-insensitive file system a respelled root would index its files anew.
///
/// Only a spelling that reaches the entry is replaced, so case-sensitive names stay as given,
/// as does a component that cannot be listed.
pub fn spelled(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => {
                let listed = listed_name(&out, name);
                out.push(listed.as_deref().unwrap_or(name));
            }
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(letter) => {
                    out.push(format!("{}:", letter.to_ascii_uppercase() as char))
                }
                _ => out.push(prefix.as_os_str()),
            },
            other => out.push(other),
        }
    }
    out
}

fn listed_name(dir: &Path, name: &OsStr) -> Option<OsString> {
    let wanted = name.to_str()?.to_lowercase();
    let mut folded = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let listed = entry.file_name();
        if listed == name {
            return None;
        }
        if folded.is_none() && listed.to_str().is_some_and(|l| l.to_lowercase() == wanted) {
            folded = Some(listed);
        }
    }
    folded.filter(|_| dir.join(name).exists())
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
fn file_id(_path: &Path, metadata: &Metadata) -> std::io::Result<FileId> {
    use walkdir::os::unix::MetadataExt;
    Ok((metadata.dev(), metadata.ino()))
}

/// Volume serial and the 128-bit file id; the 64-bit index of the older call can repeat on ReFS.
///
/// An open and a query per file, as same-file does. Over 20k files on NTFS (measured):
/// same-file 340 ms, `canonicalize` 650 ms, metadata alone 90 ms.
#[cfg(windows)]
type FileId = (u64, [u8; 16]);

#[cfg(windows)]
fn file_id(path: &Path, _metadata: &Metadata) -> std::io::Result<FileId> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle,
            GetFileInformationByHandleEx,
        },
    };

    // Attribute access only: no other opener's share mode refuses it.
    let file = std::fs::OpenOptions::new().access_mode(0).open(path)?;
    let handle = HANDLE(file.as_raw_handle());
    let mut info = FILE_ID_INFO::default();
    // SAFETY: the file keeps the handle open for the call; the buffer is the size given.
    let full = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if full.is_ok() {
        return Ok((info.VolumeSerialNumber, info.FileId.Identifier));
    }
    // FAT and exFAT answer only the 64-bit index: their query has no case for the 128-bit
    // id [code: Windows-driver-samples filesys/fastfat/fileinfo.c, FatCommonQueryInformation].
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: as above.
    unsafe { GetFileInformationByHandle(handle, &mut info) }?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    let mut id = [0; 16];
    id[..8].copy_from_slice(&index.to_le_bytes());
    Ok((u64::from(info.dwVolumeSerialNumber), id))
}

#[cfg(not(any(unix, windows)))]
type FileId = PathBuf;

#[cfg(not(any(unix, windows)))]
fn file_id(path: &Path, _metadata: &Metadata) -> std::io::Result<FileId> {
    std::fs::canonicalize(path)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::fixture;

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
    fn respelled_root_takes_the_listed_names() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("Music/Sub")).unwrap();
        let given = dir.path().join("music/SUB");
        let spelled = spelled(&given);
        if given.exists() {
            assert!(spelled.ends_with("Music/Sub"), "{}", spelled.display());
        } else {
            assert_eq!(spelled, given);
        }
        assert_eq!(
            super::spelled(&dir.path().join("Music")),
            super::spelled(dir.path()).join("Music")
        );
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

        use crate::meta;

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
