use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::Connection;

use super::*;
use crate::search::SearchIndex;
use store::browse;
use store::path::{blob_path, path_blob};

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

#[test]
fn roots_of_one_name_are_told_apart() {
    let roots: Vec<PathBuf> =
        ["/mnt/a/Music", "/mnt/b/Music", "/data/Other"].map(PathBuf::from).into();
    let expected = [Path::new("a").join("Music"), Path::new("b").join("Music"), "Other".into()]
        .map(|path| path.display().to_string());
    assert_eq!(root_labels(&roots), expected);
}
