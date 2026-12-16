//! Filter queries over the library: AND across dimensions, OR within one; an excluded
//! dimension matches the tracks that none of its values match.
//!
//! Values are natural keys, not row ids, so a saved filter set outlives pruned rows.

use std::path;

use anyhow::Result;
use rusqlite::Connection;
use rusqlite::types::Value as SqlValue;
use serde::{Deserialize, Serialize};

use super::index::{Lost, Mark, Status};
use crate::refs::{self, Total};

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
    pub states: Vec<State>,
    /// Dimensions whose values are excluded; one without values excludes nothing.
    pub excluded: Vec<Dimension>,
}

/// An audio quality choice; lossy bitrates are snapped to [`LOSSY_BITRATE_STEPS`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Quality {
    Lossy { codec: String, bitrate_kbps: Option<u32> },
    Lossless { codec: String, bits: Option<u8>, sample_rate: u32 },
}

/// A state choice: a track's mark, or none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// No mark.
    Normal,
    Missing,
    Broken,
    Outside,
    Unsupported,
}

impl State {
    pub const ALL: [Self; 5] =
        [Self::Normal, Self::Missing, Self::Broken, Self::Outside, Self::Unsupported];

    pub fn of(mark: Option<Mark>) -> Self {
        match mark {
            None => Self::Normal,
            Some(Mark::Missing) => Self::Missing,
            Some(Mark::Broken) => Self::Broken,
            Some(Mark::Outside) => Self::Outside,
            Some(Mark::Unsupported) => Self::Unsupported,
        }
    }

    pub fn mark(self) -> Option<Mark> {
        match self {
            Self::Normal => None,
            Self::Missing => Some(Mark::Missing),
            Self::Broken => Some(Mark::Broken),
            Self::Outside => Some(Mark::Outside),
            Self::Unsupported => Some(Mark::Unsupported),
        }
    }
}

/// A filter dimension, in the order the filter dialog lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dimension {
    Directory,
    Artist,
    AlbumArtist,
    Album,
    Format,
    Quality,
    State,
}

impl Dimension {
    pub const ALL: [Self; 7] = [
        Self::Directory,
        Self::Artist,
        Self::AlbumArtist,
        Self::Album,
        Self::Format,
        Self::Quality,
        Self::State,
    ];
}

/// One value of one dimension, as a filter set holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Directory(Vec<u8>),
    Artist(String),
    AlbumArtist(String),
    Album(Vec<u8>),
    Format(String),
    Quality(Quality),
    State(State),
}

impl Value {
    pub fn dimension(&self) -> Dimension {
        match self {
            Self::Directory(_) => Dimension::Directory,
            Self::Artist(_) => Dimension::Artist,
            Self::AlbumArtist(_) => Dimension::AlbumArtist,
            Self::Album(_) => Dimension::Album,
            Self::Format(_) => Dimension::Format,
            Self::Quality(_) => Dimension::Quality,
            Self::State(_) => Dimension::State,
        }
    }
}

impl FilterSet {
    pub fn is_empty(&self) -> bool {
        Dimension::ALL.into_iter().all(|dimension| self.count(dimension) == 0)
    }

    /// Values chosen in `dimension`.
    pub fn count(&self, dimension: Dimension) -> usize {
        match dimension {
            Dimension::Directory => self.directories.len(),
            Dimension::Artist => self.artists.len(),
            Dimension::AlbumArtist => self.album_artists.len(),
            Dimension::Album => self.albums.len(),
            Dimension::Format => self.formats.len(),
            Dimension::Quality => self.qualities.len(),
            Dimension::State => self.states.len(),
        }
    }

    /// The values chosen in `dimension`, in the order they were chosen.
    pub fn values(&self, dimension: Dimension) -> Vec<Value> {
        match dimension {
            Dimension::Directory => {
                self.directories.iter().cloned().map(Value::Directory).collect()
            }
            Dimension::Artist => self.artists.iter().cloned().map(Value::Artist).collect(),
            Dimension::AlbumArtist => {
                self.album_artists.iter().cloned().map(Value::AlbumArtist).collect()
            }
            Dimension::Album => self.albums.iter().cloned().map(Value::Album).collect(),
            Dimension::Format => self.formats.iter().cloned().map(Value::Format).collect(),
            Dimension::Quality => self.qualities.iter().cloned().map(Value::Quality).collect(),
            Dimension::State => self.states.iter().copied().map(Value::State).collect(),
        }
    }

    pub fn contains(&self, value: &Value) -> bool {
        match value {
            Value::Directory(dir) => self.directories.contains(dir),
            Value::Artist(key) => self.artists.contains(key),
            Value::AlbumArtist(key) => self.album_artists.contains(key),
            Value::Album(key) => self.albums.contains(key),
            Value::Format(name) => self.formats.contains(name),
            Value::Quality(quality) => self.qualities.contains(quality),
            Value::State(state) => self.states.contains(state),
        }
    }

    /// Chooses `value`, or takes it back when chosen.
    pub fn toggle(&mut self, value: Value) {
        fn flip<T: PartialEq>(list: &mut Vec<T>, value: T) {
            match list.iter().position(|each| *each == value) {
                Some(at) => {
                    list.remove(at);
                }
                None => list.push(value),
            }
        }
        match value {
            Value::Directory(dir) => flip(&mut self.directories, dir),
            Value::Artist(key) => flip(&mut self.artists, key),
            Value::AlbumArtist(key) => flip(&mut self.album_artists, key),
            Value::Album(key) => flip(&mut self.albums, key),
            Value::Format(name) => flip(&mut self.formats, name),
            Value::Quality(quality) => flip(&mut self.qualities, quality),
            Value::State(state) => flip(&mut self.states, state),
        }
    }

    pub fn is_excluded(&self, dimension: Dimension) -> bool {
        self.excluded.contains(&dimension)
    }

    /// Switches `dimension` between matching its values and excluding them.
    pub fn toggle_excluded(&mut self, dimension: Dimension) {
        match self.excluded.iter().position(|&each| each == dimension) {
            Some(at) => {
                self.excluded.remove(at);
            }
            None => self.excluded.push(dimension),
        }
    }

    /// Takes back the values of `dimension`, and its exclusion.
    pub fn clear(&mut self, dimension: Dimension) {
        self.excluded.retain(|&each| each != dimension);
        match dimension {
            Dimension::Directory => self.directories.clear(),
            Dimension::Artist => self.artists.clear(),
            Dimension::AlbumArtist => self.album_artists.clear(),
            Dimension::Album => self.albums.clear(),
            Dimension::Format => self.formats.clear(),
            Dimension::Quality => self.qualities.clear(),
            Dimension::State => self.states.clear(),
        }
    }
}

impl Quality {
    /// The choice this quality falls under: a lossy bitrate snapped to its step.
    pub fn snapped(&self) -> Self {
        match self {
            Self::Lossy { codec, bitrate_kbps } => {
                Self::Lossy { codec: codec.clone(), bitrate_kbps: bitrate_kbps.map(snap) }
            }
            Self::Lossless { .. } => self.clone(),
        }
    }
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
    let (filter, params) = selection(filter);
    let sql = format!("SELECT t.id {ORDERED_TRACKS} {filter} {TRACK_ORDER}");
    let mut stmt = conn.prepare(&sql)?;
    let ids = stmt.query_map(rusqlite::params_from_iter(params), |row| row.get(0))?;
    Ok(ids.collect::<rusqlite::Result<_>>()?)
}

/// How many tracks match `filter`, and their length.
pub fn measure(conn: &Connection, filter: &FilterSet) -> Result<(usize, Total)> {
    let (filter, params) = selection(filter);
    let sql = format!(
        "SELECT COUNT(*), COALESCE(SUM(t.duration_ms), 0), COUNT(t.duration_ms) \
         FROM tracks t {filter}"
    );
    let (count, ms, known): (i64, i64, i64) =
        conn.query_row(&sql, rusqlite::params_from_iter(params), |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
    Ok((usize::try_from(count).unwrap_or(0), refs::total_of(ms, known)))
}

/// The `WHERE` clause selecting the tracks `filter` matches, over `tracks t`, with its
/// parameters; empty without a filter.
fn selection(filter: &FilterSet) -> (String, Vec<SqlValue>) {
    let mut clauses = Vec::new();
    let mut params: Vec<SqlValue> = Vec::new();
    let mut any_of = |dimension: Dimension, parts: Vec<String>| {
        if parts.is_empty() {
            return;
        }
        let any = parts.join(" OR ");
        // `IS NOT 1` also keeps a track whose column is NULL, which matches no value.
        clauses.push(if filter.is_excluded(dimension) {
            format!("(({any}) IS NOT 1)")
        } else {
            format!("({any})")
        });
    };

    any_of(
        Dimension::Directory,
        filter
            .directories
            .iter()
            .map(|dir| {
                let (low, high) = subtree(dir);
                params.extend([SqlValue::Blob(low), SqlValue::Blob(high)]);
                "(t.path >= ? AND t.path < ?)".to_owned()
            })
            .collect(),
    );
    let mut list = |values: Vec<SqlValue>, sql: &str| -> Vec<String> {
        if values.is_empty() {
            return Vec::new();
        }
        let marks = vec!["?"; values.len()].join(", ");
        params.extend(values);
        vec![sql.replace("{}", &marks)]
    };
    let texts = |values: &[String]| values.iter().cloned().map(SqlValue::Text).collect();
    let blobs = |values: &[Vec<u8>]| values.iter().cloned().map(SqlValue::Blob).collect();
    any_of(
        Dimension::Artist,
        list(
            texts(&filter.artists),
            "t.id IN (SELECT ta.track_id FROM track_artists ta \
         JOIN artists a ON a.id = ta.artist_id WHERE a.key IN ({}))",
        ),
    );
    any_of(
        Dimension::AlbumArtist,
        list(
            texts(&filter.album_artists),
            "t.album_id IN (SELECT x.album_id FROM album_artists x \
         JOIN artists a ON a.id = x.artist_id WHERE a.key IN ({}))",
        ),
    );
    any_of(
        Dimension::Album,
        list(
            blobs(&filter.albums),
            "t.album_id IN (SELECT id FROM albums WHERE group_key IN ({}))",
        ),
    );
    any_of(Dimension::Format, list(texts(&filter.formats), "t.codec IN ({})"));
    any_of(
        Dimension::Quality,
        filter.qualities.iter().map(|quality| quality_clause(quality, &mut params)).collect(),
    );
    any_of(Dimension::State, filter.states.iter().map(|&state| state_clause(state)).collect());

    let filter =
        if clauses.is_empty() { String::new() } else { format!("WHERE {}", clauses.join(" AND ")) };
    (filter, params)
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

fn quality_clause(quality: &Quality, params: &mut Vec<SqlValue>) -> String {
    match quality {
        Quality::Lossless { codec, bits, sample_rate } => {
            params.push(SqlValue::Text(codec.clone()));
            params.push(SqlValue::Integer(i64::from(*sample_rate)));
            let bits = match bits {
                Some(bits) => {
                    params.push(SqlValue::Integer(i64::from(*bits)));
                    "t.bits = ?"
                }
                None => "t.bits IS NULL",
            };
            format!("(t.lossless = 1 AND t.codec = ? AND t.sample_rate = ? AND {bits})")
        }
        Quality::Lossy { codec, bitrate_kbps } => {
            params.push(SqlValue::Text(codec.clone()));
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
                params.push(SqlValue::Integer(i64::from(below + kbps)));
                bounds.push_str(" AND 2 * t.bitrate_kbps >= ?");
            }
            if let Some(above) = steps.get(at + 1) {
                params.push(SqlValue::Integer(i64::from(kbps + above)));
                bounds.push_str(" AND 2 * t.bitrate_kbps < ?");
            }
            format!("(t.lossless = 0 AND t.codec = ? AND t.bitrate_kbps IS NOT NULL{bounds})")
        }
    }
}

/// Must agree with [`Mark::of`].
fn state_clause(state: State) -> String {
    let unsupported = Status::Unsupported as i64;
    let lost = match state {
        State::Normal => return format!("(t.lost IS NULL AND t.status IS NOT {unsupported})"),
        State::Unsupported => return format!("(t.lost IS NULL AND t.status = {unsupported})"),
        State::Missing => Lost::Missing,
        State::Broken => Lost::Broken,
        State::Outside => Lost::Outside,
    };
    format!("t.lost = {}", lost as i64)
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
pub(super) mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, UNIX_EPOCH};

    use provider::{AudioQuality, Codec};

    use super::*;
    use crate::library::index::{Scanned, path_blob, upsert};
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

    pub(in crate::library) fn library() -> Connection {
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

    /// A directory as a filter set holds it.
    pub(in crate::library) fn dir(path: &str) -> Vec<u8> {
        path_blob(&native(path)).unwrap()
    }

    pub(in crate::library) fn lossy(kbps: u32) -> Quality {
        Quality::Lossy { codec: "mp3".into(), bitrate_kbps: Some(kbps) }
    }

    #[test]
    fn each_dimension_and_a_combination() {
        let conn = library();
        let album = |title: &str| -> Vec<u8> {
            conn.query_row("SELECT group_key FROM albums WHERE title = ?1", [title], |row| {
                row.get(0)
            })
            .unwrap()
        };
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
            states: vec![State::Normal, State::Outside],
            excluded: vec![Dimension::AlbumArtist, Dimension::State],
        };
        let text = toml::to_string(&filter).unwrap();
        assert_eq!(toml::from_str::<FilterSet>(&text).unwrap(), filter);
    }
}
