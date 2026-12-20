//! In-memory search over track titles, artists and albums.
//!
//! Matching is [`text::contains`]: folded text, pinyin and romaji included.

use super::filter::Value;
use text::MAX_TERM;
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

#[derive(Debug, Default)]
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
    pub(super) fn artist(&mut self, id: i64, name: &str, key: &str) {
        self.artists.push(Entry { id, text: text::joined(name) });
        self.artist_rows.push(Named::new(id, name.into(), Value::Artist(key.into())));
    }

    pub(super) fn album(&mut self, id: i64, title: &str, key: &[u8], artists: &[u32]) {
        self.albums.push(Entry { id, text: text::joined(title) });
        let mut row = Named::new(id, title.into(), Value::Album(key.into()));
        row.artists =
            artists.iter().map(|&at| self.artist_rows[at as usize].name.clone()).collect();
        self.album_rows.push(row);
        self.album_artists.push(artists.iter().map(|&at| at as usize).collect());
    }

    pub(super) fn track(&mut self, id: i64, title: &str, artists: &[u32], album: Option<u32>) {
        for &at in artists {
            self.artist_rows[at as usize].count += 1;
        }
        if let Some(at) = album {
            self.album_rows[at as usize].count += 1;
        }
        self.tracks.push(TrackEntry {
            entry: Entry { id, text: text::joined(title) },
            artists: artists.into(),
            album,
        });
    }

    pub(super) fn finish(&mut self) {
        let mut counts = vec![0; self.artists.len()];
        for (album, credits) in self.album_rows.iter().zip(&self.album_artists) {
            for &at in credits {
                counts[at] += album.count;
            }
        }
        for (artist, count) in self.artist_rows.iter_mut().zip(counts) {
            if artist.count == 0
                && let Value::Artist(key) = &artist.filter
            {
                artist.filter = Value::AlbumArtist(key.clone());
                artist.count = count;
            }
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
        let mut index = SearchIndex::default();
        for (id, title) in (1..).zip(titles) {
            index.track(id, title, &[], None);
        }
        index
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
            ("shiro", "しろ", true),
            ("siro", "シロ", true),
            ("sh", "しろ", true),
            ("kmn", "きみの", false),
            ("a", "か", false),
            ("tokyo", "とうきょう", true),
            ("toukyou", "とうきょう", true),
            ("toukyou", "トーキョー", true),
            ("osaka", "おおさか", true),
            ("ramen", "ラーメン", true),
            ("ra-men", "ラーメン", true),
            ("koohii", "コーヒー", true),
            ("matcha", "まっちゃ", true),
            ("maccha", "マッチャ", true),
            ("mattya", "まっちゃ", true),
            ("makcha", "まっちゃ", false),
            ("shimbun", "しんぶん", true),
            ("onna", "おんな", true),
            ("konnichiwa", "こんにちは", true),
            ("fantaji", "ファンタジー", true),
            ("vaiorin", "ヴァイオリン", true),
            ("junno", "君の名は", true),
            ("か", "カ", true),
            ("とき", "とうき", false),
        ];
        for (query, title, expected) in cases {
            let found = !index(&[title]).search(query).tracks.is_empty();
            assert_eq!(found, expected, "{query} in {title}");
        }
    }

    #[test]
    fn terms_match_across_fields_and_rank() {
        let mut index = SearchIndex::default();
        index.artist(10, "周杰倫", "周杰倫");
        index.album(20, "叶惠美", &[], &[0]);
        index.track(1, "晴天 (Live)", &[0], None);
        index.track(2, "晴天", &[0], Some(0));
        index.track(3, "雨天", &[], None);
        index.track(4, "好晴天", &[], None);
        index.finish();
        assert_eq!(index.search("jay").tracks, [] as [i64; 0]);
        assert_eq!(index.search("zjl qt").tracks, [1, 2], "artist and title terms");
        assert_eq!(index.search("yhm 晴天").tracks, [2], "album and title terms");
        assert_eq!(index.search("qingtian").tracks, [2, 1, 4], "exact, prefix, inside");
        let hits = index.search("zhou");
        assert_eq!(hits.artists[0].id, 10);
        assert_eq!(hits.tracks, [1, 2]);
        assert_eq!(index.search("zjl yhm").albums[0].id, 20);
        index.track(5, "ラーメンの歌", &[], None);
        index.track(6, "ラーメン", &[], None);
        assert_eq!(index.search("ramen").tracks, [6, 5], "exact, prefix in romaji");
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

    #[test]
    #[ignore = "release measurements via scripts/performance"]
    #[allow(clippy::print_stdout, reason = "reports the measured timings")]
    fn search_benchmark() {
        const TITLES: usize = 50_000;
        const RUNS: usize = 5;
        const QUERIES: [&str; 9] =
            ["z", "zhong", "zhongguo", "zg", "zhgr", "中国", "xyz", "a b c", "shiro"];
        const BUILD_LIMIT: Duration = Duration::from_millis(100);
        const QUERY_LIMIT: Duration = Duration::from_millis(16);

        fn report(label: &str, mut times: [Duration; RUNS], limit: Duration) {
            times.sort_unstable();
            let median = times[RUNS / 2];
            let max = times[RUNS - 1];
            let status = if median > limit { "WARNING" } else { "PERF" };
            println!(
                "{status} {label} median of {RUNS} {median:?}, max {max:?} (target <= {limit:?})"
            );
        }

        // Deterministic 10-character titles from the common Han block, then from kana.
        let mut seed: u32 = 1;
        for (script, first, count) in [("Han", 0x4e00, 0x51a6), ("kana", 0x3041, 0xbc)] {
            let mut next = || {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                char::from_u32(first + (seed >> 8) % count).unwrap()
            };
            let titles: Vec<String> =
                (0..TITLES).map(|_| (0..10).map(|_| next()).collect()).collect();
            let mut builds = [Duration::ZERO; RUNS];
            let mut queries = [[Duration::ZERO; RUNS]; QUERIES.len()];
            let mut hits = [0; QUERIES.len()];
            for (run, built) in builds.iter_mut().enumerate() {
                let started = Instant::now();
                let mut index = SearchIndex::default();
                for (id, title) in (0..).zip(&titles) {
                    index.track(id, title, &[], None);
                }
                *built = started.elapsed();
                for (i, query) in QUERIES.iter().enumerate() {
                    let started = Instant::now();
                    hits[i] = index.search(query).tracks.len();
                    queries[i][run] = started.elapsed();
                }
            }
            report(&format!("{script} build ({TITLES} titles)"), builds, BUILD_LIMIT);
            for (i, query) in QUERIES.iter().enumerate() {
                let label = format!("{script} {query:?} ({} hits)", hits[i]);
                report(&label, queries[i], QUERY_LIMIT);
            }
        }
    }
}
