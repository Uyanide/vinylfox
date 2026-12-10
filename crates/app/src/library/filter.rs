//! Filter queries over the library: AND across dimensions, OR within one.
//!
//! Values are natural keys, not row ids, so a saved filter set outlives pruned rows.
#![cfg_attr(not(test), expect(dead_code, reason = "first caller is the library view"))]

use std::collections::BTreeSet;
use std::path;

use anyhow::Result;
use rusqlite::Connection;
use rusqlite::types::Value;
use serde::{Deserialize, Serialize};

use super::index::{blob_path, path_blob};

/// Lossy bitrates (kbps) offered as quality choices: MPEG-1 Layer III (ISO/IEC 11172-3).
/// Measured bitrates snap to the nearest, so VBR averages do not scatter.
const LOSSY_BITRATE_STEPS: &[u32] =
    &[32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterSet {
    /// Path blobs; each matches its whole subtree.
    pub directories: Vec<Vec<u8>>,
    /// Case-folded artist keys.
    pub artists: Vec<String>,
    pub album_artists: Vec<String>,
    /// Album group keys.
    pub albums: Vec<Vec<u8>>,
    /// Codec names, e.g. `flac`.
    pub formats: Vec<String>,
    pub qualities: Vec<Quality>,
}

/// An audio quality choice; lossy bitrates are snapped to [`LOSSY_BITRATE_STEPS`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Quality {
    Lossy { codec: String, bitrate_kbps: Option<u32> },
    Lossless { codec: String, bits: Option<u8>, sample_rate: u32 },
}

/// A choice offered for a dimension: its key and a display name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice<K> {
    pub key: K,
    pub name: String,
}

/// The values present in the library for each dimension.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Facets {
    /// Directories holding tracks directly, as path blobs.
    pub directories: Vec<Vec<u8>>,
    pub artists: Vec<Choice<String>>,
    pub album_artists: Vec<Choice<String>>,
    pub albums: Vec<Choice<Vec<u8>>>,
    pub formats: Vec<String>,
    pub qualities: Vec<Quality>,
}

/// Joins and order shared with other readers that list tracks in library order: album
/// artist, album, disc, track, path; missing values last.
///
/// Group keys start with the folded album title, so they sort as titles do.
pub const ORDERED_TRACKS: &str = "FROM tracks t \
    LEFT JOIN albums al ON al.id = t.album_id \
    LEFT JOIN album_artists aa ON aa.album_id = t.album_id AND aa.position = 0 \
    LEFT JOIN artists aar ON aar.id = aa.artist_id";
pub const TRACK_ORDER: &str = "ORDER BY aar.key NULLS LAST, al.group_key NULLS LAST, \
    t.disc NULLS LAST, t.track_no NULLS LAST, t.path, t.cue_track";

/// Ids of the tracks matching `filter`, in library order.
pub fn query(conn: &Connection, filter: &FilterSet) -> Result<Vec<i64>> {
    let mut clauses = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    let mut any_of = |parts: Vec<String>| {
        if !parts.is_empty() {
            clauses.push(format!("({})", parts.join(" OR ")));
        }
    };

    any_of(
        filter
            .directories
            .iter()
            .map(|dir| {
                let (low, high) = subtree(dir);
                params.extend([Value::Blob(low), Value::Blob(high)]);
                "(t.path >= ? AND t.path < ?)".to_owned()
            })
            .collect(),
    );
    let mut list = |values: Vec<Value>, sql: &str| -> Vec<String> {
        if values.is_empty() {
            return Vec::new();
        }
        let marks = vec!["?"; values.len()].join(", ");
        params.extend(values);
        vec![sql.replace("{}", &marks)]
    };
    let texts = |values: &[String]| values.iter().cloned().map(Value::Text).collect();
    let blobs = |values: &[Vec<u8>]| values.iter().cloned().map(Value::Blob).collect();
    any_of(list(
        texts(&filter.artists),
        "t.id IN (SELECT ta.track_id FROM track_artists ta \
         JOIN artists a ON a.id = ta.artist_id WHERE a.key IN ({}))",
    ));
    any_of(list(
        texts(&filter.album_artists),
        "t.album_id IN (SELECT x.album_id FROM album_artists x \
         JOIN artists a ON a.id = x.artist_id WHERE a.key IN ({}))",
    ));
    any_of(list(
        blobs(&filter.albums),
        "t.album_id IN (SELECT id FROM albums WHERE group_key IN ({}))",
    ));
    any_of(list(texts(&filter.formats), "t.codec IN ({})"));
    any_of(filter.qualities.iter().map(|quality| quality_clause(quality, &mut params)).collect());

    let filter =
        if clauses.is_empty() { String::new() } else { format!("WHERE {}", clauses.join(" AND ")) };
    let sql = format!("SELECT t.id {ORDERED_TRACKS} {filter} {TRACK_ORDER}");
    let mut stmt = conn.prepare(&sql)?;
    let ids = stmt.query_map(rusqlite::params_from_iter(params), |row| row.get(0))?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

/// Lists the values present in the library for every dimension.
pub fn facets(conn: &Connection) -> Result<Facets> {
    let mut directories = BTreeSet::new();
    let mut stmt = conn.prepare("SELECT DISTINCT path FROM tracks")?;
    for path in stmt.query_map([], |row| row.get::<_, Vec<u8>>(0))? {
        if let Some(parent) = blob_path(path?).parent() {
            directories.insert(path_blob(parent)?);
        }
    }

    let choices = |sql: &str| -> Result<Vec<Choice<String>>> {
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([], |row| Ok(Choice { key: row.get(0)?, name: row.get(1)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    };
    let artists = choices(
        "SELECT key, name FROM artists WHERE id IN (SELECT artist_id FROM track_artists) \
         ORDER BY key",
    )?;
    let album_artists = choices(
        "SELECT key, name FROM artists WHERE id IN (SELECT artist_id FROM album_artists) \
         ORDER BY key",
    )?;

    let mut stmt = conn.prepare(
        "SELECT al.group_key, al.title FROM albums al \
         LEFT JOIN album_artists aa ON aa.album_id = al.id AND aa.position = 0 \
         LEFT JOIN artists aar ON aar.id = aa.artist_id \
         ORDER BY aar.key NULLS LAST, al.group_key",
    )?;
    let albums = stmt
        .query_map([], |row| Ok(Choice { key: row.get(0)?, name: row.get(1)? }))?
        .collect::<rusqlite::Result<_>>()?;

    let mut stmt =
        conn.prepare("SELECT DISTINCT codec FROM tracks WHERE codec IS NOT NULL ORDER BY codec")?;
    let formats = stmt.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;

    let mut stmt = conn.prepare(
        "SELECT DISTINCT codec, lossless, bitrate_kbps, bits, sample_rate FROM tracks \
         WHERE codec IS NOT NULL AND lossless IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |row| {
        let codec: String = row.get(0)?;
        Ok(if row.get(1)? {
            Quality::Lossless { codec, bits: row.get(3)?, sample_rate: row.get(4)? }
        } else {
            Quality::Lossy { codec, bitrate_kbps: row.get::<_, Option<u32>>(2)?.map(snap) }
        })
    })?;
    let qualities: BTreeSet<Quality> = rows.collect::<rusqlite::Result<_>>()?;

    Ok(Facets {
        directories: directories.into_iter().collect(),
        artists,
        album_artists,
        albums,
        formats,
        qualities: qualities.into_iter().collect(),
    })
}

/// Snaps a lossy bitrate to the nearest step; a tie goes to the higher one.
///
/// Must agree with the ranges [`quality_clause`] queries.
pub fn snap(kbps: u32) -> u32 {
    let steps = LOSSY_BITRATE_STEPS;
    steps
        .windows(2)
        .find(|pair| 2 * u64::from(kbps) < u64::from(pair[0] + pair[1]))
        .map_or(steps[steps.len() - 1], |pair| pair[0])
}

fn quality_clause(quality: &Quality, params: &mut Vec<Value>) -> String {
    match quality {
        Quality::Lossless { codec, bits, sample_rate } => {
            params.push(Value::Text(codec.clone()));
            params.push(Value::Integer(i64::from(*sample_rate)));
            let bits = match bits {
                Some(bits) => {
                    params.push(Value::Integer(i64::from(*bits)));
                    "t.bits = ?"
                }
                None => "t.bits IS NULL",
            };
            format!("(t.lossless = 1 AND t.codec = ? AND t.sample_rate = ? AND {bits})")
        }
        Quality::Lossy { codec, bitrate_kbps } => {
            params.push(Value::Text(codec.clone()));
            let Some(kbps) = bitrate_kbps else {
                return "(t.lossless = 0 AND t.codec = ? AND t.bitrate_kbps IS NULL)".to_owned();
            };
            // A hand-written value off the steps means the step it snaps to.
            let kbps = snap(*kbps);
            let steps = LOSSY_BITRATE_STEPS;
            let at = steps.iter().position(|&step| step == kbps).unwrap_or_default();
            // Bounds are midpoints to the neighbouring steps, doubled to stay integral.
            let mut bounds = String::new();
            if let Some(below) = at.checked_sub(1).map(|below| steps[below]) {
                params.push(Value::Integer(i64::from(below + kbps)));
                bounds.push_str(" AND 2 * t.bitrate_kbps >= ?");
            }
            if let Some(above) = steps.get(at + 1) {
                params.push(Value::Integer(i64::from(kbps + above)));
                bounds.push_str(" AND 2 * t.bitrate_kbps < ?");
            }
            format!("(t.lossless = 0 AND t.codec = ? AND t.bitrate_kbps IS NOT NULL{bounds})")
        }
    }
}

/// Blob range holding exactly the paths below `dir`.
fn subtree(dir: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let separator = path::MAIN_SEPARATOR as u8;
    let mut low = dir.to_vec();
    if !low.is_empty() && low.last() != Some(&separator) {
        low.push(separator);
    }
    let mut high = low.clone();
    if let Some(last) = high.last_mut() {
        *last += 1;
    }
    (low, high)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    use provider::{AudioQuality, Codec};

    use super::*;
    use crate::library::index::{Scanned, upsert};
    use crate::library::meta::TrackMeta;
    use crate::library::scan::{FileClass, FoundFile};
    use crate::library::tests::separators;
    use crate::store::{MIGRATIONS, migrate};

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

    fn library() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, MIGRATIONS).unwrap();
        let batch: Vec<Scanned> = TRACKS
            .iter()
            .map(|track| {
                let meta = TrackMeta {
                    artists: vec![track.artist.into()],
                    album: track.album.map(|(title, _)| title.into()),
                    album_artists: track
                        .album
                        .map(|(_, artist)| artist.into())
                        .into_iter()
                        .collect(),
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
        upsert(&mut conn, &batch, &separators()).unwrap();
        conn
    }

    /// `path` with the platform's separator, as walked paths have it.
    fn native(path: &str) -> PathBuf {
        PathBuf::from(path.replace('/', path::MAIN_SEPARATOR_STR))
    }

    fn lossy(kbps: u32) -> Quality {
        Quality::Lossy { codec: "mp3".into(), bitrate_kbps: Some(kbps) }
    }

    #[test]
    fn each_dimension_and_a_combination() {
        let conn = library();
        let facets = facets(&conn).unwrap();
        let album = |name: &str| facets.albums.iter().find(|a| a.name == name).unwrap().key.clone();
        let dir = |path: &str| path_blob(&native(path)).unwrap();
        let run = |filter: FilterSet| query(&conn, &filter).unwrap();

        assert_eq!(run(FilterSet::default()), [2, 1, 3, 4], "library order");
        assert_eq!(run(FilterSet { directories: vec![dir("/m/b")], ..Default::default() }), [3]);
        assert_eq!(run(FilterSet { directories: vec![dir("/m")], ..Default::default() }).len(), 4);
        assert_eq!(run(FilterSet { artists: vec!["y".into()], ..Default::default() }), [1]);
        assert_eq!(
            run(FilterSet { artists: vec!["y".into(), "z".into()], ..Default::default() }),
            [1, 3, 4],
            "OR within a dimension"
        );
        assert_eq!(run(FilterSet { album_artists: vec!["bb".into()], ..Default::default() }), [3]);
        assert_eq!(run(FilterSet { albums: vec![album("One")], ..Default::default() }), [2, 1]);
        assert_eq!(run(FilterSet { formats: vec!["mp3".into()], ..Default::default() }), [3, 4]);
        let lossless =
            Quality::Lossless { codec: "flac".into(), bits: Some(24), sample_rate: 96000 };
        assert_eq!(run(FilterSet { qualities: vec![lossless], ..Default::default() }), [2]);
        assert_eq!(run(FilterSet { qualities: vec![lossy(256)], ..Default::default() }), [3]);
        assert_eq!(
            run(FilterSet {
                directories: vec![dir("/m/b"), dir("/m/bb")],
                artists: vec!["z".into()],
                formats: vec!["mp3".into()],
                qualities: vec![lossy(320)],
                ..Default::default()
            }),
            [4],
            "AND across dimensions"
        );
    }

    #[test]
    fn facets_list_present_values() {
        let facets = facets(&library()).unwrap();
        let keys =
            |choices: &[Choice<String>]| choices.iter().map(|c| c.key.clone()).collect::<Vec<_>>();
        assert_eq!(keys(&facets.artists), ["x", "y", "z"]);
        assert_eq!(keys(&facets.album_artists), ["aa", "bb"]);
        assert_eq!(facets.albums.len(), 2, "case-only differences group into one album");
        assert_eq!(facets.formats, ["flac", "mp3"]);
        assert!(facets.qualities.contains(&lossy(256)), "250k snaps to 256k");
        assert_eq!(facets.directories.len(), 3);
    }

    #[test]
    fn snapping_matches_the_queried_ranges() {
        assert_eq!(
            [snap(1), snap(35), snap(36), snap(287), snap(288), snap(999), snap(u32::MAX)],
            [32, 32, 40, 256, 320, 320, 320]
        );
        let conn = Connection::open_in_memory().unwrap();
        for kbps in [1, 35, 36, 250, 287, 288, 999] {
            let mut params = Vec::new();
            let clause = quality_clause(&lossy(snap(kbps)), &mut params);
            let sql = format!(
                "SELECT {clause} FROM (SELECT 0 AS lossless, 'mp3' AS codec, {kbps} AS bitrate_kbps) t"
            );
            let hit: bool =
                conn.query_row(&sql, rusqlite::params_from_iter(params), |row| row.get(0)).unwrap();
            assert!(hit, "{kbps}k");
        }
    }

    #[test]
    fn filter_sets_round_trip() {
        let filter = FilterSet {
            directories: vec![b"/m/b".to_vec()],
            artists: vec!["z".into()],
            album_artists: vec!["bb".into()],
            albums: vec![b"two\0artists\0bb".to_vec()],
            formats: vec!["mp3".into()],
            qualities: vec![
                lossy(256),
                Quality::Lossy { codec: "aac".into(), bitrate_kbps: None },
                Quality::Lossless { codec: "flac".into(), bits: None, sample_rate: 44100 },
            ],
        };
        let text = toml::to_string(&filter).unwrap();
        assert_eq!(toml::from_str::<FilterSet>(&text).unwrap(), filter);
    }
}
