use super::*;
use store::path::blob_path;

impl Catalog {
    /// The choices of `dimension` some track would match given the other dimensions'
    /// selections, with those counts, and every chosen value even without a match.
    ///
    /// In the dimension's order; chosen values the library lacks come last.
    pub fn choices(&self, filter: &FilterSet, dimension: Dimension) -> Vec<Choice> {
        let selection = self.select(filter);
        let mut counts = vec![0usize; self.values(dimension)];
        for track in &self.tracks {
            if !selection.matches_others(self, track, dimension) {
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
