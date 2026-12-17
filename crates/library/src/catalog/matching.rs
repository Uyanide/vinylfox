use super::*;

/// A bit per dimension, all set.
const ALL_MATCHED: u8 = (1 << Dimension::ALL.len()) - 1;

/// A filter set turned into positions, so a track is checked without string compares.
pub(super) struct Selection<'a> {
    filter: &'a FilterSet,
    /// Per dimension, the chosen positions; `None` when nothing is chosen there.
    chosen: [Option<Vec<bool>>; Dimension::ALL.len()],
    /// Directory prefixes, each ending in a separator.
    prefixes: Vec<Vec<u8>>,
}

impl Catalog {
    /// The tracks `filter` matches, in library order.
    pub fn filter(&self, filter: &FilterSet) -> Vec<i64> {
        let selection = self.select(filter);
        let matched = |track: &&Track| selection.matched(self, track) == ALL_MATCHED;
        self.tracks.iter().filter(matched).map(|track| track.id).collect()
    }

    pub(super) fn select<'a>(&self, filter: &'a FilterSet) -> Selection<'a> {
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

impl Selection<'_> {
    pub(super) fn matches_others(
        &self,
        catalog: &Catalog,
        track: &Track,
        dimension: Dimension,
    ) -> bool {
        self.matched(catalog, track) | (1 << dimension as u8) == ALL_MATCHED
    }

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
