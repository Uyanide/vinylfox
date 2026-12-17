//! In-memory search over track titles, artists and albums.
//!
//! Matching is [`text::contains`]: folded text, pinyin included.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::Connection;

use super::filter::{ORDERED_TRACKS, TRACK_ORDER, Value};
use super::index::file_stem;
use crate::text::{self, MAX_TERM};

/// Rows to index, each list in library order.
#[derive(Debug, Default)]
pub struct Rows {
    pub artists: Vec<Named>,
    pub albums: Vec<Named>,
    pub tracks: Vec<TrackRow>,
    credits: HashMap<i64, Vec<i64>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    pub id: i64,
    pub name: String,
    pub filter: Value,
    pub artists: Vec<String>,
    pub count: usize,
}

impl Named {
    fn new(id: i64, name: String, filter: Value) -> Self {
        Self { id, name, filter, artists: Vec::new(), count: 0 }
    }
}

#[derive(Debug)]
pub struct TrackRow {
    pub id: i64,
    pub title: String,
    pub artists: Vec<i64>,
    pub album: Option<i64>,
}

#[derive(Debug)]
pub struct SearchIndex {
    artists: Vec<Entry>,
    albums: Vec<Entry>,
    tracks: Vec<TrackEntry>,
    artist_rows: Vec<Named>,
    album_rows: Vec<Named>,
    album_artists: Vec<Vec<usize>>,
}

/// Matching rows, best match first, then in library order.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Hits {
    pub tracks: Vec<i64>,
    pub albums: Vec<Named>,
    pub artists: Vec<Named>,
}

#[derive(Debug)]
struct Entry {
    id: i64,
    /// Folded words joined, so a match may span punctuation and spaces.
    text: Box<[char]>,
}

#[derive(Debug)]
struct TrackEntry {
    entry: Entry,
    /// Positions in `artists` and `albums`.
    artists: Box<[u32]>,
    album: Option<u32>,
}

/// How well the whole query matches an entry's own text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Exact,
    Prefix,
    /// Somewhere inside, or only across the fields of a track.
    Inside,
}

impl SearchIndex {
    /// Reads every artist, album and track, the latter in library order; missing and broken
    /// tracks stay searchable.
    pub fn load(conn: &Connection) -> Result<Self> {
        let mut stmt = conn.prepare("SELECT id, name, key FROM artists ORDER BY key")?;
        let artists = stmt
            .query_map([], |row| {
                Ok(Named::new(row.get(0)?, row.get(1)?, Value::Artist(row.get(2)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut stmt = conn.prepare(
            "SELECT al.id, al.title, al.group_key FROM albums al \
             LEFT JOIN album_artists aa ON aa.album_id = al.id AND aa.position = 0 \
             LEFT JOIN artists aar ON aar.id = aa.artist_id \
             ORDER BY aar.key NULLS LAST, al.group_key",
        )?;
        let albums = stmt
            .query_map([], |row| {
                Ok(Named::new(row.get(0)?, row.get(1)?, Value::Album(row.get(2)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let mut credits: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut stmt = conn
            .prepare("SELECT album_id, artist_id FROM album_artists ORDER BY album_id, position")?;
        for row in stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))? {
            let (album, artist) = row?;
            credits.entry(album).or_default().push(artist);
        }
        let mut track_artists: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut stmt = conn
            .prepare("SELECT track_id, artist_id FROM track_artists ORDER BY track_id, position")?;
        for row in stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))? {
            let (track, artist) = row?;
            track_artists.entry(track).or_default().push(artist);
        }
        let mut stmt = conn.prepare(&format!(
            "SELECT t.id, t.title, t.path, t.album_id {ORDERED_TRACKS} {TRACK_ORDER}"
        ))?;
        let rows = stmt.query_map([], |row| {
            let id: i64 = row.get(0)?;
            let title: Option<String> = row.get(1)?;
            // An untagged track is found by its file name.
            let title = match title {
                Some(title) => title,
                None => file_stem(row.get(2)?),
            };
            Ok(TrackRow { id, title, artists: Vec::new(), album: row.get(3)? })
        })?;
        let mut tracks = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        for track in &mut tracks {
            track.artists = track_artists.remove(&track.id).unwrap_or_default();
        }
        Ok(Self::build(Rows { artists, albums, tracks, credits }))
    }

    fn build(mut rows: Rows) -> Self {
        let entry = |row: &Named| Entry { id: row.id, text: text::joined(&row.name) };
        let artists: Vec<Entry> = rows.artists.iter().map(entry).collect();
        let albums: Vec<Entry> = rows.albums.iter().map(entry).collect();
        let positions = |entries: &[Entry]| -> HashMap<i64, u32> {
            (0..).zip(entries).map(|(at, entry)| (entry.id, at)).collect()
        };
        let (artist_at, album_at) = (positions(&artists), positions(&albums));
        let tracks: Vec<TrackEntry> = rows
            .tracks
            .into_iter()
            .map(|track| TrackEntry {
                entry: Entry { id: track.id, text: text::joined(&track.title) },
                artists: track.artists.iter().filter_map(|id| artist_at.get(id).copied()).collect(),
                album: track.album.and_then(|id| album_at.get(&id).copied()),
            })
            .collect();
        for track in &tracks {
            for &at in &track.artists {
                rows.artists[at as usize].count += 1;
            }
            if let Some(at) = track.album {
                rows.albums[at as usize].count += 1;
            }
        }
        let mut album_artists = Vec::new();
        let mut counts = vec![0; artists.len()];
        for album in &mut rows.albums {
            let mut positions = Vec::new();
            for id in rows.credits.get(&album.id).into_iter().flatten() {
                let at = artist_at[id] as usize;
                positions.push(at);
                album.artists.push(rows.artists[at].name.clone());
                counts[at] += album.count;
            }
            album_artists.push(positions);
        }
        for (artist, count) in rows.artists.iter_mut().zip(counts) {
            if artist.count == 0
                && let Value::Artist(key) = &artist.filter
            {
                artist.filter = Value::AlbumArtist(key.clone());
                artist.count = count;
            }
        }
        Self {
            artists,
            albums,
            tracks,
            album_artists,
            artist_rows: rows.artists,
            album_rows: rows.albums,
        }
    }

    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    /// Every whitespace-separated term must match; a track term may match its title, one
    /// of its artists or its album.
    pub fn search(&self, query: &str) -> Hits {
        let terms = text::terms(query);
        if terms.is_empty() {
            return Hits::default();
        }
        let whole: Box<[char]> =
            terms.iter().flat_map(|term| term.iter().copied()).take(MAX_TERM).collect();
        let named = |entries: &[Entry]| -> Vec<Vec<bool>> {
            terms
                .iter()
                .map(|term| entries.iter().map(|entry| text::contains(&entry.text, term)).collect())
                .collect()
        };
        let (artist_hits, mut album_hits) = (named(&self.artists), named(&self.albums));

        let ranked = |entries: &[Entry], hits: &[Vec<bool>], rows: &[Named]| -> Vec<Named> {
            let mut found: Vec<(Rank, usize)> = (0..entries.len())
                .filter(|&at| hits.iter().all(|term| term[at]))
                .map(|at| (rank(&entries[at].text, &whole), at))
                .collect();
            // Stable, so equal ranks keep library order.
            found.sort_by_key(|(rank, _)| *rank);
            found.into_iter().map(|(_, at)| rows[at].clone()).collect()
        };
        let mut tracks: Vec<(Rank, i64)> = self
            .tracks
            .iter()
            .filter(|track| {
                terms.iter().zip(&artist_hits).zip(&album_hits).all(|((term, artists), albums)| {
                    track.artists.iter().any(|&at| artists[at as usize])
                        || track.album.is_some_and(|at| albums[at as usize])
                        || text::contains(&track.entry.text, term)
                })
            })
            .map(|track| (rank(&track.entry.text, &whole), track.entry.id))
            .collect();
        tracks.sort_by_key(|(rank, _)| *rank);
        // Only albums match their album artists. Track terms use the album title alone.
        for (albums, artists) in album_hits.iter_mut().zip(&artist_hits) {
            for (hit, credits) in albums.iter_mut().zip(&self.album_artists) {
                *hit |= credits.iter().any(|&at| artists[at]);
            }
        }
        Hits {
            tracks: tracks.into_iter().map(|(_, id)| id).collect(),
            albums: ranked(&self.albums, &album_hits, &self.album_rows),
            artists: ranked(&self.artists, &artist_hits, &self.artist_rows),
        }
    }
}

fn rank(text: &[char], query: &[char]) -> Rank {
    if text::matches(text, query, true, true) {
        Rank::Exact
    } else if text::matches(text, query, true, false) {
        Rank::Prefix
    } else {
        Rank::Inside
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn index(titles: &[&str]) -> SearchIndex {
        let tracks = (1..)
            .zip(titles)
            .map(|(id, title)| TrackRow {
                id,
                title: (*title).into(),
                artists: Vec::new(),
                album: None,
            })
            .collect();
        SearchIndex::build(Rows { tracks, ..Rows::default() })
    }

    #[test]
    fn match_cases() {
        // Query, title, whether it matches.
        let cases = [
            ("晴天", "晴天", true),
            ("qingtian", "晴天", true),
            ("qt", "晴天", true),
            ("qtian", "晴天", true),
            ("qingt", "晴天", true),
            ("qin", "晴天", true),
            ("tian", "晴天", true),
            ("zhgr", "中国人", true),
            ("ing", "晴天", false),
            ("chongqing", "重庆", true),
            ("zhongliang", "重量", true),
            ("lv", "绿色", true),
            ("lu", "绿色", true),
            ("后来", "後來", true),
            ("後來", "后来", true),
            ("aib", "A・I・B", true),
            ("re:zero", "Re:Zero", true),
            ("rezero", "Re Zero", true),
            ("beyonce", "Beyoncé", true),
            ("ｆｕｌｌ", "Full", true),
            ("か", "が", false),
            ("中", "终", false),
            ("x", "晴天", false),
        ];
        for (query, title, expected) in cases {
            let found = !index(&[title]).search(query).tracks.is_empty();
            assert_eq!(found, expected, "{query} in {title}");
        }
    }

    #[test]
    fn terms_match_across_fields_and_rank() {
        let rows = Rows {
            artists: vec![Named::new(10, "周杰倫".into(), Value::Artist("周杰倫".into()))],
            albums: vec![Named::new(20, "叶惠美".into(), Value::Album(vec![]))],
            credits: HashMap::from([(20, vec![10])]),
            tracks: vec![
                TrackRow { id: 1, title: "晴天 (Live)".into(), artists: vec![10], album: None },
                TrackRow { id: 2, title: "晴天".into(), artists: vec![10], album: Some(20) },
                TrackRow { id: 3, title: "雨天".into(), artists: Vec::new(), album: None },
                TrackRow { id: 4, title: "好晴天".into(), artists: Vec::new(), album: None },
            ],
        };
        let index = SearchIndex::build(rows);
        assert_eq!(index.search("jay").tracks, [] as [i64; 0]);
        assert_eq!(index.search("zjl qt").tracks, [1, 2], "artist and title terms");
        assert_eq!(index.search("yhm 晴天").tracks, [2], "album and title terms");
        assert_eq!(index.search("qingtian").tracks, [2, 1, 4], "exact, prefix, inside");
        let hits = index.search("zhou");
        assert_eq!(hits.artists[0].id, 10);
        assert_eq!(hits.tracks, [1, 2]);
        assert_eq!(index.search("zjl yhm").albums[0].id, 20);
        assert_eq!(index.search(" ~ ").tracks, [] as [i64; 0], "nothing left to match");
    }

    #[test]
    fn polyphone_runs_do_not_backtrack() {
        // Readings with equal plain forms must not branch per character: 20 of them took ~55 ms.
        let title = "子".repeat(60);
        let started = Instant::now();
        let hits = index(&[title.as_str()]).search(&format!("{}x", "zi".repeat(59)));
        assert!(hits.tracks.is_empty());
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
        let long = "a".repeat(300);
        assert_eq!(index(&[long.as_str()]).search(&long).tracks, [1], "long terms are cut");
    }

    /// Acceptance: `cargo test --release -- --ignored search_benchmark`.
    #[test]
    #[ignore = "timing bars hold in release builds only"]
    #[allow(clippy::print_stdout, reason = "reports the measured timings")]
    fn search_benchmark() {
        const TITLES: usize = 50_000;
        const BUILD_LIMIT: Duration = Duration::from_millis(100);
        const QUERY_LIMIT: Duration = Duration::from_millis(16);
        // Deterministic 10-character titles from the common Han block.
        let mut seed: u32 = 1;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            char::from_u32(0x4e00 + (seed >> 8) % 0x51a6).unwrap()
        };
        let tracks: Vec<TrackRow> = (0..TITLES)
            .map(|id| TrackRow {
                id: id as i64,
                title: (0..10).map(|_| next()).collect(),
                artists: Vec::new(),
                album: None,
            })
            .collect();
        let started = Instant::now();
        let index = SearchIndex::build(Rows { tracks, ..Rows::default() });
        let built = started.elapsed();
        println!("build: {built:?}");
        assert!(built <= BUILD_LIMIT, "build took {built:?}");
        for query in ["z", "zhong", "zhongguo", "zg", "zhgr", "中国", "xyz", "a b c"] {
            let started = Instant::now();
            let hits = index.search(query).tracks.len();
            let took = started.elapsed();
            println!("{query}: {hits} hits in {took:?}");
            assert!(took <= QUERY_LIMIT, "{query} took {took:?}");
        }
    }
}
