//! The library held in memory for browsing: which tracks a filter set matches, and how many
//! tracks each choice of a dimension would match given the selections of the others.
//!
//! Selects what [`filter::query`] selects, in the same order; a test holds the two together.

mod facets;
mod load;
mod matching;
#[cfg(test)]
mod tests;

use super::filter::{self, Dimension, FilterSet, Quality, State, Value};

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

impl Catalog {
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
}

fn position(at: usize) -> u32 {
    u32::try_from(at).expect("fewer than 2^32 values")
}
