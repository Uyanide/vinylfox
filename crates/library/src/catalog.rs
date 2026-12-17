//! The library held in memory for browsing: which tracks a filter set matches, and how many
//! tracks each choice of a dimension would match given the selections of the others.
//!
//! Selects what [`filter::query`] selects, in the same order; a test holds the two together.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::Connection;

use super::filter::{self, Dimension, FilterSet, Quality, State, Value};
use super::search::SearchIndex;
use store::browse;
use store::path::{blob_path, path_blob};

#[derive(Debug, Default)]
pub struct Catalog {
    /// In library order.
    tracks: Vec<Track>,
    directories: Vec<Directory>,
    artists: Vec<Named>,
    albums: Vec<Album>,
    formats: Vec<String>,
    qualities: Vec<Quality>,
    /// Artist positions in choice order (by key), each list holding only those it may count.
    artist_order: Vec<u32>,
    album_order: Vec<u32>,
}

#[derive(Debug)]
struct Track {
    id: i64,
    path: Vec<u8>,
    /// Every directory from its folder up to its root.
    directories: Box<[u32]>,
    artists: Box<[u32]>,
    album: Option<u32>,
    format: Option<u32>,
    quality: Option<u32>,
    /// Position in [`State::ALL`].
    state: u32,
}

#[derive(Debug)]
struct Directory {
    path: Vec<u8>,
    name: String,
}

#[derive(Debug)]
struct Named {
    key: String,
    name: String,
}

#[derive(Debug)]
struct Album {
    key: Vec<u8>,
    title: String,
    artists: Box<[u32]>,
    /// Name of the folder its first track lies in.
    folder: String,
}

/// A value of a dimension with the tracks choosing it would match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub value: Value,
    pub name: Name,
    pub count: usize,
}

/// What a choice is called; the UI words it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Name {
    /// A name as stored: an artist's, or a directory's path below its root.
    Plain(String),
    Album {
        title: String,
        artists: Vec<String>,
        folder: String,
    },
    /// A codec as stored, e.g. `flac`.
    Format(String),
    Quality(Quality),
    State(State),
}

/// What a filter set selects, for browsing.
#[derive(Debug, Default)]
pub struct Filtered {
    pub filter: FilterSet,
    /// Track ids in library order.
    pub tracks: Vec<i64>,
    /// Per dimension, in [`Dimension::ALL`] order, its choices.
    pub choices: Vec<Vec<Choice>>,
}

/// A filter set turned into positions, so a track is checked without string compares.
struct Selection<'a> {
    filter: &'a FilterSet,
    /// Per dimension, the chosen positions; `None` when nothing is chosen there.
    chosen: [Option<Vec<bool>>; Dimension::ALL.len()],
    /// Directory prefixes, each ending in a separator.
    prefixes: Vec<Vec<u8>>,
}

// Keep only a temporary position per track until all distinct choices are known.
fn intern<T: Ord>(choices: &mut BTreeMap<T, u32>, value: T) -> u32 {
    let next = position(choices.len());
    *choices.entry(value).or_insert(next)
}

fn sorted<T>(choices: BTreeMap<T, u32>, values: &mut Vec<T>) -> Vec<u32> {
    let mut order = vec![0; choices.len()];
    for (value, at) in choices {
        order[at as usize] = position(values.len());
        values.push(value);
    }
    order
}

impl Catalog {
    /// Reads every track in library order with what the dimensions need.
    pub fn load(conn: &Connection) -> Result<(SearchIndex, Self)> {
        let mut search = SearchIndex::default();
        let mut catalog = Self::default();

        let mut artist_at = HashMap::new();
        for (id, key, name) in browse::artists(conn)? {
            artist_at.insert(id, position(catalog.artists.len()));
            search.artist(id, &name, &key);
            catalog.artists.push(Named { key, name });
        }
        catalog.artist_order = (0..position(catalog.artists.len())).collect();

        let mut album_artists: HashMap<i64, Vec<u32>> = HashMap::new();
        for (album, artist) in browse::album_artists(conn)? {
            if let Some(&at) = artist_at.get(&artist) {
                album_artists.entry(album).or_default().push(at);
            }
        }
        let mut album_at = HashMap::new();
        for (id, key, title) in browse::albums(conn)? {
            album_at.insert(id, position(catalog.albums.len()));
            let artists: Box<[u32]> = album_artists.remove(&id).unwrap_or_default().into();
            search.album(id, &title, &key, &artists);
            catalog.albums.push(Album { key, title, artists, folder: String::new() });
        }
        catalog.album_order = (0..position(catalog.albums.len())).collect();

        let mut track_artists: HashMap<i64, Vec<u32>> = HashMap::new();
        for (track, artist) in browse::track_artists(conn)? {
            if let Some(&at) = artist_at.get(&artist) {
                track_artists.entry(track).or_default().push(at);
            }
        }

        let roots = browse::roots(conn)?;
        let mut directories: HashMap<Vec<u8>, u32> = HashMap::new();
        let mut formats: BTreeMap<String, u32> = BTreeMap::new();
        let mut qualities: BTreeMap<Quality, u32> = BTreeMap::new();
        let mut tracks = Vec::new();
        browse::tracks(conn, |track| {
            let root = blob_path(track.root);
            let file = blob_path(track.path.clone());
            let mut dirs = Vec::new();
            for dir in file.ancestors().skip(1) {
                if !dir.starts_with(&root) {
                    break;
                }
                let blob = path_blob(dir)?;
                let next = position(directories.len());
                dirs.push(*directories.entry(blob).or_insert(next));
            }
            let album = track.album.and_then(|id| album_at.get(&id).copied());
            if let Some(album) = album {
                let album = &mut catalog.albums[album as usize];
                if album.folder.is_empty() {
                    album.folder = folder_name(file.parent().unwrap_or(&file));
                }
            }
            let artists = track_artists.remove(&track.id).unwrap_or_default();
            let title = track.title.unwrap_or_else(|| {
                file.file_stem().unwrap_or_default().to_string_lossy().into_owned()
            });
            search.track(track.id, &title, &artists, album);
            tracks.push(Track {
                id: track.id,
                path: track.path,
                directories: dirs.into(),
                artists: artists.into(),
                album,
                format: track.format.map(|f| intern(&mut formats, f)),
                quality: track.quality.map(|q| intern(&mut qualities, q)),
                state: position(
                    State::ALL.iter().position(|&each| each == track.state).unwrap_or(0),
                ),
            });
            Ok(())
        })?;
        search.finish();
        let format_order = sorted(formats, &mut catalog.formats);
        let quality_order = sorted(qualities, &mut catalog.qualities);
        // By components, so a folder's subfolders follow it before any sibling: as bytes,
        // `a b` would sort between `a` and `a/x`.
        let mut by_path: Vec<(Vec<u8>, u32)> = directories.into_iter().collect();
        by_path.sort_by_cached_key(|(blob, _)| blob_path(blob.clone()));
        let mut moved = vec![0; by_path.len()];
        for (at, (_, found)) in by_path.iter().enumerate() {
            moved[*found as usize] = position(at);
        }
        for track in &mut tracks {
            track.format = track.format.map(|at| format_order[at as usize]);
            track.quality = track.quality.map(|at| quality_order[at as usize]);
            track.directories.iter_mut().for_each(|at| *at = moved[*at as usize]);
        }
        catalog.tracks = tracks;
        let roots: Vec<_> = roots.into_iter().map(blob_path).collect();
        let labels = root_labels(&roots);
        catalog.directories = by_path
            .into_iter()
            .map(|(blob, _)| {
                let path = blob_path(blob.clone());
                let name = directory_name(&path, &roots, &labels);
                Directory { path: blob, name }
            })
            .collect();
        Ok((search, catalog))
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    /// The tracks `filter` matches and the choices of every dimension.
    pub fn run(&self, filter: FilterSet) -> Filtered {
        let choices = Dimension::ALL.map(|dimension| self.choices(&filter, dimension)).into();
        Filtered { tracks: self.filter(&filter), choices, filter }
    }

    /// The tracks `filter` matches, in library order.
    pub fn filter(&self, filter: &FilterSet) -> Vec<i64> {
        let selection = self.select(filter);
        let matched = |track: &&Track| selection.matched(self, track) == ALL_MATCHED;
        self.tracks.iter().filter(matched).map(|track| track.id).collect()
    }

    /// The choices of `dimension` some track would match given the other dimensions'
    /// selections, with those counts, and every chosen value even without a match.
    ///
    /// In the dimension's order; chosen values the library lacks come last.
    pub fn choices(&self, filter: &FilterSet, dimension: Dimension) -> Vec<Choice> {
        let selection = self.select(filter);
        let bit = 1 << dimension as u8;
        let mut counts = vec![0usize; self.values(dimension)];
        for track in &self.tracks {
            if selection.matched(self, track) | bit != ALL_MATCHED {
                continue;
            }
            let mut add = |at: u32| counts[at as usize] += 1;
            match dimension {
                Dimension::Directory => track.directories.iter().copied().for_each(&mut add),
                Dimension::Artist => track.artists.iter().copied().for_each(&mut add),
                Dimension::AlbumArtist => {
                    let artists = track.album.map(|at| &self.albums[at as usize].artists);
                    artists.into_iter().flatten().copied().for_each(&mut add);
                }
                Dimension::Album => track.album.into_iter().for_each(&mut add),
                Dimension::Format => track.format.into_iter().for_each(&mut add),
                Dimension::Quality => track.quality.into_iter().for_each(&mut add),
                Dimension::State => add(track.state),
            }
        }
        let order: Box<dyn Iterator<Item = u32>> = match dimension {
            Dimension::Artist | Dimension::AlbumArtist => {
                Box::new(self.artist_order.iter().copied())
            }
            Dimension::Album => Box::new(self.album_order.iter().copied()),
            _ => Box::new(0..position(counts.len())),
        };
        let mut choices: Vec<Choice> = order
            .filter_map(|at| {
                let value = self.value(dimension, at);
                let count = counts[at as usize];
                (count > 0 || filter.contains(&value)).then(|| Choice {
                    name: self.name(dimension, at),
                    value,
                    count,
                })
            })
            .collect();
        for value in filter.values(dimension) {
            if !choices.iter().any(|choice| choice.value == value) {
                let name = fallback_name(&value);
                choices.push(Choice { value, name, count: 0 });
            }
        }
        choices
    }

    fn values(&self, dimension: Dimension) -> usize {
        match dimension {
            Dimension::Directory => self.directories.len(),
            Dimension::Artist | Dimension::AlbumArtist => self.artists.len(),
            Dimension::Album => self.albums.len(),
            Dimension::Format => self.formats.len(),
            Dimension::Quality => self.qualities.len(),
            Dimension::State => State::ALL.len(),
        }
    }

    fn value(&self, dimension: Dimension, at: u32) -> Value {
        let at = at as usize;
        match dimension {
            Dimension::Directory => Value::Directory(self.directories[at].path.clone()),
            Dimension::Artist => Value::Artist(self.artists[at].key.clone()),
            Dimension::AlbumArtist => Value::AlbumArtist(self.artists[at].key.clone()),
            Dimension::Album => Value::Album(self.albums[at].key.clone()),
            Dimension::Format => Value::Format(self.formats[at].clone()),
            Dimension::Quality => Value::Quality(self.qualities[at].clone()),
            Dimension::State => Value::State(State::ALL[at]),
        }
    }

    fn name(&self, dimension: Dimension, at: u32) -> Name {
        let at = at as usize;
        match dimension {
            Dimension::Directory => Name::Plain(self.directories[at].name.clone()),
            Dimension::Artist | Dimension::AlbumArtist => {
                Name::Plain(self.artists[at].name.clone())
            }
            Dimension::Album => {
                let album = &self.albums[at];
                Name::Album {
                    title: album.title.clone(),
                    artists: album
                        .artists
                        .iter()
                        .map(|&artist| self.artists[artist as usize].name.clone())
                        .collect(),
                    folder: album.folder.clone(),
                }
            }
            Dimension::Format => Name::Format(self.formats[at].clone()),
            Dimension::Quality => Name::Quality(self.qualities[at].clone()),
            Dimension::State => Name::State(State::ALL[at]),
        }
    }

    fn select<'a>(&self, filter: &'a FilterSet) -> Selection<'a> {
        let flags = |len: usize, picked: &mut dyn Iterator<Item = Option<usize>>| {
            let mut flags = vec![false; len];
            for at in picked.flatten() {
                flags[at] = true;
            }
            flags
        };
        let artist_at = |key: &String| self.artists.iter().position(|artist| &artist.key == key);
        let chosen = Dimension::ALL.map(|dimension| {
            if filter.count(dimension) == 0 {
                return None;
            }
            Some(match dimension {
                // Matched by prefix, so a directory the catalog lacks still matches below it.
                Dimension::Directory => Vec::new(),
                Dimension::Artist => {
                    flags(self.artists.len(), &mut filter.artists.iter().map(artist_at))
                }
                Dimension::AlbumArtist => {
                    flags(self.artists.len(), &mut filter.album_artists.iter().map(artist_at))
                }
                Dimension::Album => flags(
                    self.albums.len(),
                    &mut filter
                        .albums
                        .iter()
                        .map(|key| self.albums.iter().position(|album| &album.key == key)),
                ),
                Dimension::Format => flags(
                    self.formats.len(),
                    &mut filter
                        .formats
                        .iter()
                        .map(|name| self.formats.iter().position(|f| f == name)),
                ),
                Dimension::Quality => flags(
                    self.qualities.len(),
                    &mut filter.qualities.iter().map(|quality| {
                        let quality = quality.snapped();
                        self.qualities.iter().position(|q| *q == quality)
                    }),
                ),
                Dimension::State => flags(
                    State::ALL.len(),
                    &mut filter.states.iter().map(|s| State::ALL.iter().position(|each| each == s)),
                ),
            })
        });
        // An empty path names no directory, and the query's range for it is empty as well.
        let prefixes = filter
            .directories
            .iter()
            .filter(|dir| !dir.is_empty())
            .map(|dir| filter::prefix(dir))
            .collect();
        Selection { filter, chosen, prefixes }
    }
}

/// A bit per dimension, all set.
const ALL_MATCHED: u8 = (1 << Dimension::ALL.len()) - 1;

impl Selection<'_> {
    /// A bit per dimension the track matches; one without a selection matches every track.
    fn matched(&self, catalog: &Catalog, track: &Track) -> u8 {
        let mut bits = 0;
        for dimension in Dimension::ALL {
            let Some(chosen) = &self.chosen[dimension as usize] else {
                bits |= 1 << dimension as u8;
                continue;
            };
            let picked = |at: &u32| chosen[*at as usize];
            let hit = match dimension {
                Dimension::Directory => {
                    debug_assert!(!self.filter.directories.is_empty());
                    self.prefixes.iter().any(|prefix| track.path.starts_with(prefix))
                }
                Dimension::Artist => track.artists.iter().any(picked),
                Dimension::AlbumArtist => track
                    .album
                    .is_some_and(|at| catalog.albums[at as usize].artists.iter().any(picked)),
                Dimension::Album => track.album.as_ref().is_some_and(picked),
                Dimension::Format => track.format.as_ref().is_some_and(picked),
                Dimension::Quality => track.quality.as_ref().is_some_and(picked),
                Dimension::State => picked(&track.state),
            };
            if hit != self.filter.is_excluded(dimension) {
                bits |= 1 << dimension as u8;
            }
        }
        bits
    }
}

/// A directory by its path below its root, the root by its label; with several roots,
/// every path starts with its root's label.
fn directory_name(dir: &Path, roots: &[PathBuf], labels: &[String]) -> String {
    let Some((root, label)) = roots
        .iter()
        .zip(labels)
        .filter(|(root, _)| dir.starts_with(root))
        .max_by_key(|(root, _)| root.as_os_str().len())
    else {
        return dir.display().to_string();
    };
    let below = dir.strip_prefix(root).unwrap_or(dir);
    if below.as_os_str().is_empty() {
        label.clone()
    } else if roots.len() > 1 {
        Path::new(label).join(below).display().to_string()
    } else {
        below.display().to_string()
    }
}

/// Each root's label: its last components, as few as tell it from the other roots, so
/// `/mnt/a/Music` and `/mnt/b/Music` read `a/Music` and `b/Music`.
fn root_labels(roots: &[PathBuf]) -> Vec<String> {
    let last = |root: &Path, count: usize| -> PathBuf {
        let mut parts: Vec<_> = root.components().rev().take(count).collect();
        parts.reverse();
        parts.into_iter().collect()
    };
    roots
        .iter()
        .map(|root| {
            let depth = root.components().count();
            let count = (1..depth)
                .find(|&count| {
                    let own = last(root, count);
                    roots
                        .iter()
                        .filter(|other| *other != root)
                        .all(|other| last(other, count) != own)
                })
                .unwrap_or(depth);
            last(root, count).display().to_string()
        })
        .collect()
}

/// A directory's own name; the whole path for one without, such as `/`.
fn folder_name(dir: &Path) -> String {
    dir.file_name()
        .map_or_else(|| dir.display().to_string(), |name| name.to_string_lossy().into_owned())
}

/// A chosen value the library no longer holds, named by its key.
fn fallback_name(value: &Value) -> Name {
    match value {
        Value::Directory(blob) => Name::Plain(blob_path(blob.clone()).display().to_string()),
        Value::Artist(key) | Value::AlbumArtist(key) => Name::Plain(key.clone()),
        Value::Album(key) => {
            let title = key.split(|&byte| byte == 0).next().unwrap_or_default();
            Name::Plain(String::from_utf8_lossy(title).into_owned())
        }
        Value::Format(name) => Name::Format(name.clone()),
        Value::Quality(quality) => Name::Quality(quality.clone()),
        Value::State(state) => Name::State(*state),
    }
}

fn position(at: usize) -> u32 {
    u32::try_from(at).expect("fewer than 2^32 values")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::separators;
    use store::fixture::{dir, lossy};

    fn library() -> rusqlite::Connection {
        store::fixture::library(&separators())
    }
    use crate::index::{Lost, Status};

    fn ids(catalog: &Catalog, filter: &FilterSet) -> Vec<i64> {
        catalog.filter(filter)
    }

    #[test]
    fn selects_what_the_query_selects() {
        let conn = library();
        conn.execute_batch(&format!(
            "UPDATE tracks SET lost = {} WHERE id = 4; UPDATE tracks SET status = {} WHERE id = 3",
            Lost::Outside as i64,
            Status::Unsupported as i64
        ))
        .unwrap();
        let (_, catalog) = Catalog::load(&conn).unwrap();
        let album = |title: &str| {
            let choices = catalog.choices(&FilterSet::default(), Dimension::Album);
            let found = choices
                .into_iter()
                .find(|c| matches!(&c.name, Name::Album { title: t, .. } if t == title));
            match found.unwrap().value {
                Value::Album(key) => key,
                _ => unreachable!(),
            }
        };
        let filters = [
            FilterSet::default(),
            FilterSet { directories: vec![dir("/m/b")], ..Default::default() },
            FilterSet { directories: vec![dir("/")], ..Default::default() },
            FilterSet { artists: vec!["y".into(), "z".into()], ..Default::default() },
            FilterSet { album_artists: vec!["bb".into()], ..Default::default() },
            FilterSet { albums: vec![album("One")], ..Default::default() },
            FilterSet { formats: vec!["mp3".into()], ..Default::default() },
            FilterSet { qualities: vec![lossy(250)], ..Default::default() },
            FilterSet { states: vec![State::Outside, State::Unsupported], ..Default::default() },
            FilterSet { states: vec![State::Normal], ..Default::default() },
            FilterSet { states: vec![State::Missing], ..Default::default() },
            // An album excluded keeps the track without one, whose column is NULL.
            FilterSet {
                albums: vec![album("One")],
                excluded: vec![Dimension::Album],
                ..Default::default()
            },
            FilterSet {
                directories: vec![dir("/m/b")],
                artists: vec!["x".into()],
                excluded: vec![Dimension::Directory, Dimension::Artist],
                ..Default::default()
            },
            FilterSet { excluded: vec![Dimension::Format], ..Default::default() },
            FilterSet {
                directories: vec![dir("/m/b"), dir("/m/bb")],
                artists: vec!["z".into()],
                qualities: vec![lossy(320)],
                ..Default::default()
            },
        ];
        for filter in filters {
            assert_eq!(
                ids(&catalog, &filter),
                filter::query(&conn, &filter).unwrap(),
                "{filter:?}"
            );
        }
    }

    #[test]
    fn roots_of_one_name_are_told_apart() {
        let roots: Vec<PathBuf> =
            ["/mnt/a/Music", "/mnt/b/Music", "/data/Other"].map(PathBuf::from).into();
        assert_eq!(root_labels(&roots), ["a/Music", "b/Music", "Other"]);
    }

    #[test]
    fn counts_follow_the_other_dimensions() {
        let (_, catalog) = Catalog::load(&library()).unwrap();
        let counts = |filter: &FilterSet, dimension| -> Vec<(String, usize)> {
            catalog
                .choices(filter, dimension)
                .into_iter()
                .map(|choice| match choice.name {
                    Name::Plain(name) | Name::Format(name) => (name, choice.count),
                    other => (format!("{other:?}"), choice.count),
                })
                .collect()
        };
        let none = FilterSet::default();
        assert_eq!(counts(&none, Dimension::Format), [("flac".into(), 2), ("mp3".into(), 2)]);
        assert_eq!(
            counts(&none, Dimension::Directory),
            [("m".into(), 4), ("a".into(), 2), ("b".into(), 1), ("bb".into(), 1)],
            "every directory up to the root, a subtree's tracks counted"
        );
        let flac = FilterSet { formats: vec!["flac".into()], ..Default::default() };
        assert_eq!(
            counts(&flac, Dimension::Format),
            [("flac".into(), 2), ("mp3".into(), 2)],
            "a dimension's own selection leaves its counts alone"
        );
        assert_eq!(
            counts(&flac, Dimension::Artist),
            [("X".into(), 2), ("Y".into(), 1)],
            "values the others rule out are left out"
        );
        let gone = FilterSet { artists: vec!["gone".into()], ..Default::default() };
        assert_eq!(counts(&gone, Dimension::Artist).last(), Some(&("gone".into(), 0)));
    }

    /// Acceptance: `cargo test --release -- --ignored load_benchmark`.
    ///
    /// Peak is the resident set's rise while loading, from a reset high-water mark.
    #[test]
    #[ignore = "timing and memory hold in release builds only"]
    #[cfg(target_os = "linux")]
    #[allow(clippy::print_stdout, reason = "reports the measurements")]
    fn load_benchmark() {
        use provider::{AudioQuality, Codec};
        use std::time::{Duration, Instant, UNIX_EPOCH};
        use store::index::{Scanned, upsert};
        use store::model::{FileClass, FoundFile, TrackMeta};
        const TRACKS: usize = 50_000;
        const PER_ALBUM: usize = 10;
        const ARTISTS: usize = 2_000;
        const RUNS: usize = 3;

        fn kib(field: &str) -> u64 {
            let status = std::fs::read_to_string("/proc/self/status").unwrap();
            let line = status.lines().find(|line| line.starts_with(field)).unwrap();
            line.split_whitespace().nth(1).unwrap().parse().unwrap()
        }

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("store.db");
        let mut conn = store::open(&db).unwrap();
        let separators = separators();
        let batch: Vec<Scanned> = (0..TRACKS)
            .map(|n| {
                let album = n / PER_ALBUM;
                let artist = |k: usize| format!("Artist {}", k % ARTISTS);
                let artists = if n % 7 == 0 {
                    vec![format!("{} / {}", artist(album), artist(album + 1))]
                } else {
                    vec![artist(album)]
                };
                let quality = match n % 3 {
                    0 => AudioQuality::Lossless {
                        codec: Codec::Flac,
                        bits: Some(16),
                        sample_rate: 44100,
                    },
                    1 => AudioQuality::Lossy { codec: Codec::Mp3, bitrate_kbps: Some(320) },
                    _ => AudioQuality::Lossy { codec: Codec::Opus, bitrate_kbps: Some(160) },
                };
                let meta = TrackMeta {
                    title: Some(format!("Track {n} of album {album}")),
                    artists,
                    album: Some(format!("Album {album}")),
                    album_artists: vec![artist(album)],
                    track: u32::try_from(n % PER_ALBUM + 1).ok(),
                    disc: Some(1),
                    duration: Duration::from_secs(200),
                    quality: Some(quality),
                    ..TrackMeta::default()
                };
                let path = format!("/m/{}/{album}/{n}.flac", album % 100);
                let file = FoundFile {
                    root: 0,
                    path: path.into(),
                    size: 1,
                    mtime: UNIX_EPOCH,
                    class: FileClass::Decodable,
                };
                Scanned { root: "/m".into(), file, meta: Ok(meta), existing: None, cue: None }
            })
            .collect();
        for chunk in batch.chunks(1000) {
            upsert(&mut conn, chunk, &separators).unwrap();
        }
        drop((conn, batch));

        let mut took = Vec::new();
        let mut peak = 0;
        for _ in 0..RUNS {
            let mut reader = store::open_reader(&db).unwrap();
            let before = kib("VmRSS:");
            std::fs::write("/proc/self/clear_refs", "5").unwrap();
            let started = Instant::now();
            let tx = reader.transaction().unwrap();
            let loaded = Catalog::load(&tx).unwrap();
            took.push(started.elapsed());
            drop(tx);
            peak = peak.max(kib("VmHWM:") - before);
            drop(loaded);
        }
        took.sort();
        println!("load: {:?} (median of {RUNS}), peak +{peak} KiB", took[RUNS / 2]);
    }
}
