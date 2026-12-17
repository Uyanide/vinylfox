//! A small indexed library shared by the tests of the store and of the crates above it.

use rusqlite::Connection;
use std::path;
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use provider::{AudioQuality, Codec};

use crate::filter::*;
use crate::index::{Scanned, upsert};
use crate::model::TrackMeta;
use crate::model::{FileClass, FoundFile};
use crate::path::path_blob;
use crate::{MIGRATIONS, migrate};

struct Track {
    path: &'static str,
    artist: &'static str,
    album: Option<(&'static str, &'static str)>,
    number: u32,
    quality: AudioQuality,
}

const FLAC16: AudioQuality =
    AudioQuality::Lossless { codec: Codec::Flac, bits: Some(16), sample_rate: 44100 };
const FLAC24: AudioQuality =
    AudioQuality::Lossless { codec: Codec::Flac, bits: Some(24), sample_rate: 96000 };
const fn mp3(kbps: u32) -> AudioQuality {
    AudioQuality::Lossy { codec: Codec::Mp3, bitrate_kbps: Some(kbps) }
}

/// Row ids follow this order: 1 to 4.
const TRACKS: &[Track] = &[
    Track {
        path: "/m/a/1.flac",
        artist: "X / Y",
        album: Some(("One", "AA")),
        number: 2,
        quality: FLAC16,
    },
    Track {
        path: "/m/a/2.flac",
        artist: "x",
        album: Some(("one", "aa")),
        number: 1,
        quality: FLAC24,
    },
    Track {
        path: "/m/b/3.mp3",
        artist: "Z",
        album: Some(("Two", "BB")),
        number: 1,
        quality: mp3(250),
    },
    // `/m/bb` shares a prefix with `/m/b` without lying below it.
    Track { path: "/m/bb/4.mp3", artist: "Z", album: None, number: 1, quality: mp3(320) },
];

/// A library of four tracks indexed with `separators`, the fixture's artists including
/// a joined pair (`X / Y`).
pub fn library(separators: &[String]) -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    migrate(&mut conn, MIGRATIONS).unwrap();
    let batch: Vec<Scanned> = TRACKS
        .iter()
        .map(|track| {
            let meta = TrackMeta {
                artists: vec![track.artist.into()],
                album: track.album.map(|(title, _)| title.into()),
                album_artists: track.album.map(|(_, artist)| artist.into()).into_iter().collect(),
                track: Some(track.number),
                disc: Some(1),
                duration: Duration::from_secs(1),
                quality: Some(track.quality),
                ..TrackMeta::default()
            };
            let file = FoundFile {
                root: 0,
                path: native(track.path),
                size: 1,
                mtime: UNIX_EPOCH,
                class: FileClass::Decodable,
            };
            Scanned { root: "/m".into(), file, meta: Ok(meta), existing: None, cue: None }
        })
        .collect();
    upsert(&mut conn, &batch, separators).unwrap();
    conn
}

/// `path` with the platform's separator, as walked paths have it.
fn native(path: &str) -> PathBuf {
    PathBuf::from(path.replace('/', path::MAIN_SEPARATOR_STR))
}

/// A directory as a filter set holds it.
pub fn dir(path: &str) -> Vec<u8> {
    path_blob(&native(path)).unwrap()
}

pub fn lossy(kbps: u32) -> Quality {
    Quality::Lossy { codec: "mp3".into(), bitrate_kbps: Some(kbps) }
}
