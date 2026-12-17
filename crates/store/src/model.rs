use provider::{AudioQuality, ReplayGain};
use std::{
    path::PathBuf,
    time::{Duration, SystemTime},
};
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileClass {
    Decodable,
    Unsupported,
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

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackMeta {
    pub title: Option<String>,
    /// Unsplit tag values; splitting happens at index time.
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub album_artists: Vec<String>,
    pub disc: Option<u32>,
    pub track: Option<u32>,
    pub duration: Duration,
    /// `None` when the container does not reveal the codec.
    pub quality: Option<AudioQuality>,
    pub gain: ReplayGain,
}
