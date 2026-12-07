//! In-memory search over track titles, artists and albums.
//!
//! Text is folded by [`text::words`]; a Han character also matches any non-empty prefix of
//! any of its readings, which covers full pinyin, initials, mixes and polyphones.
#![cfg_attr(not(test), expect(dead_code, reason = "first caller of queries is the search view"))]

use std::collections::HashMap;

use anyhow::Result;
use pinyin::ToPinyinMulti;
use rusqlite::Connection;

use super::filter::{ORDERED_TRACKS, TRACK_ORDER};
use super::index::blob_path;
use crate::text;

/// Rows to index, each list in library order.
#[derive(Debug, Default)]
pub struct Rows {
    pub artists: Vec<(i64, String)>,
    pub albums: Vec<(i64, String)>,
    pub tracks: Vec<TrackRow>,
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
}

/// Matching ids, best match first, then in library order.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Hits {
    pub tracks: Vec<i64>,
    pub albums: Vec<i64>,
    pub artists: Vec<i64>,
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
        let pairs = |sql: &str| -> Result<Vec<(i64, String)>> {
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        let artists = pairs("SELECT id, name FROM artists ORDER BY key")?;
        let albums = pairs(
            "SELECT al.id, al.title FROM albums al \
             LEFT JOIN album_artists aa ON aa.album_id = al.id AND aa.position = 0 \
             LEFT JOIN artists aar ON aar.id = aa.artist_id \
             ORDER BY aar.key NULLS LAST, al.group_key",
        )?;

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
        Ok(Self::build(Rows { artists, albums, tracks }))
    }

    pub fn build(rows: Rows) -> Self {
        let entry = |(id, name): &(i64, String)| Entry { id: *id, text: fold(name) };
        let artists: Vec<Entry> = rows.artists.iter().map(entry).collect();
        let albums: Vec<Entry> = rows.albums.iter().map(entry).collect();
        let positions = |entries: &[Entry]| -> HashMap<i64, u32> {
            (0..).zip(entries).map(|(at, entry)| (entry.id, at)).collect()
        };
        let (artist_at, album_at) = (positions(&artists), positions(&albums));
        let tracks = rows
            .tracks
            .into_iter()
            .map(|track| TrackEntry {
                entry: Entry { id: track.id, text: fold(&track.title) },
                artists: track.artists.iter().filter_map(|id| artist_at.get(id).copied()).collect(),
                album: track.album.and_then(|id| album_at.get(&id).copied()),
            })
            .collect();
        Self { artists, albums, tracks }
    }

    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    /// Every whitespace-separated term must match; a track term may match its title, one
    /// of its artists or its album.
    pub fn search(&self, query: &str) -> Hits {
        // Past `MAX_TERM` a term is cut short, which only widens what it matches.
        let terms: Vec<Box<[char]>> = query
            .split_whitespace()
            .map(|term| -> Box<[char]> { fold(term).iter().copied().take(MAX_TERM).collect() })
            .filter(|term| !term.is_empty())
            .collect();
        if terms.is_empty() {
            return Hits::default();
        }
        let whole: Box<[char]> =
            terms.iter().flat_map(|term| term.iter().copied()).take(MAX_TERM).collect();
        let named = |entries: &[Entry]| -> Vec<Vec<bool>> {
            terms
                .iter()
                .map(|term| entries.iter().map(|entry| contains(&entry.text, term)).collect())
                .collect()
        };
        let (artist_hits, album_hits) = (named(&self.artists), named(&self.albums));

        let ranked = |entries: &[Entry], hits: &[Vec<bool>]| -> Vec<i64> {
            let mut found: Vec<(Rank, i64)> = (0..entries.len())
                .filter(|&at| hits.iter().all(|term| term[at]))
                .map(|at| (rank(&entries[at].text, &whole), entries[at].id))
                .collect();
            // Stable, so equal ranks keep library order.
            found.sort_by_key(|(rank, _)| *rank);
            found.into_iter().map(|(_, id)| id).collect()
        };
        let mut tracks: Vec<(Rank, i64)> = self
            .tracks
            .iter()
            .filter(|track| {
                terms.iter().zip(&artist_hits).zip(&album_hits).all(|((term, artists), albums)| {
                    track.artists.iter().any(|&at| artists[at as usize])
                        || track.album.is_some_and(|at| albums[at as usize])
                        || contains(&track.entry.text, term)
                })
            })
            .map(|track| (rank(&track.entry.text, &whole), track.entry.id))
            .collect();
        tracks.sort_by_key(|(rank, _)| *rank);
        Hits {
            tracks: tracks.into_iter().map(|(_, id)| id).collect(),
            albums: ranked(&self.albums, &album_hits),
            artists: ranked(&self.artists, &artist_hits),
        }
    }
}

/// Longest term the matcher's bitset holds: one bit per position, plus the end.
const MAX_TERM: usize = u128::BITS as usize - 1;

fn fold(text: &str) -> Box<[char]> {
    text::words(text).iter().flat_map(|word| word.chars()).collect()
}

fn file_stem(path: Vec<u8>) -> String {
    let path = blob_path(path);
    path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default()
}

fn rank(text: &[char], query: &[char]) -> Rank {
    if matches(text, query, true, true) {
        Rank::Exact
    } else if matches(text, query, true, false) {
        Rank::Prefix
    } else {
        Rank::Inside
    }
}

fn contains(text: &[char], term: &[char]) -> bool {
    matches(text, term, false, false)
}

/// Whether `term` matches `text` from its start (`anchored`) or anywhere, through to its
/// end if `to_end`.
///
/// Tracks the set of term positions reached so far as a bitset, so polyphones sharing
/// prefixes cost O(text x term) instead of backtracking. `term` holds at most `MAX_TERM`.
fn matches(text: &[char], term: &[char], anchored: bool, to_end: bool) -> bool {
    let len = term.len();
    let done = 1u128 << len;
    let mut reached = 1u128;
    for &c in text {
        if !anchored {
            reached |= 1;
        }
        if reached & done != 0 && !to_end {
            return true;
        }
        let mut next = 0u128;
        let mut readings = None;
        let mut pending = reached & (done - 1);
        while pending != 0 {
            let j = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            let query = term[j];
            if c == query {
                next |= 1 << (j + 1);
            }
            if !query.is_ascii_lowercase() {
                continue;
            }
            let Some(multi) = *readings.get_or_insert_with(|| c.to_pinyin_multi()) else {
                continue;
            };
            for reading in multi {
                for (k, letter) in (j..len).zip(reading.plain().chars()) {
                    if !same_letter(letter, term[k]) {
                        break;
                    }
                    next |= 1 << (k + 1);
                }
            }
        }
        reached = next;
        if anchored && reached == 0 {
            return false;
        }
    }
    reached & done != 0
}

/// `ü` is typed as `v` by convention, or as `u`.
fn same_letter(reading: char, query: char) -> bool {
    reading == query || (reading == 'ü' && matches!(query, 'v' | 'u'))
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
            artists: vec![(10, "周杰倫".into())],
            albums: vec![(20, "叶惠美".into())],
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
        assert_eq!((hits.artists, hits.tracks), (vec![10], vec![1, 2]));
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
