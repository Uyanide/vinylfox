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
        assert_eq!(ids(&catalog, &filter), filter::query(&conn, &filter).unwrap(), "{filter:?}");
    }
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

/// Peak is the resident set's rise while loading, from a reset high-water mark.
#[test]
#[ignore = "release measurements via scripts/performance"]
#[allow(clippy::print_stdout, reason = "reports the measurements")]
fn catalog_benchmark() {
    use provider::{AudioQuality, Codec};
    use std::time::{Duration, Instant, UNIX_EPOCH};
    use store::index::{Scanned, upsert};
    use store::model::{FileClass, FoundFile, TrackMeta};
    const TRACKS: usize = 50_000;
    const PER_ALBUM: usize = 10;
    const ARTISTS: usize = 2_000;
    const RUNS: usize = 3;

    #[cfg(target_os = "linux")]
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

    let filter = FilterSet {
        formats: vec!["mp3".into(), "flac".into()],
        states: vec![State::Normal],
        ..Default::default()
    };
    // Later loads reuse allocations, so take one peak per process.
    #[cfg(target_os = "linux")]
    let mut peak = 0;
    for _ in 0..RUNS {
        let mut reader = store::open_reader(&db).unwrap();
        #[cfg(target_os = "linux")]
        let before = {
            let rss = kib("VmRSS:");
            std::fs::write("/proc/self/clear_refs", "5").unwrap();
            rss
        };
        let started = Instant::now();
        let tx = reader.transaction().unwrap();
        let (index, catalog) = Catalog::load(&tx).unwrap();
        let ns = started.elapsed().as_nanos();
        drop(tx);
        #[cfg(target_os = "linux")]
        {
            peak = peak.max(kib("VmHWM:").saturating_sub(before));
        }
        println!("SAMPLE {ns} catalog/{TRACKS}/load");

        // Match across track and artist fields, including ranking and result materialization.
        for query in ["track", "track 123 artist"] {
            let started = Instant::now();
            let hits = index.search(query);
            let ns = started.elapsed().as_nanos();
            assert!(!hits.tracks.is_empty());
            println!("SAMPLE {ns} catalog/{TRACKS}/search/{query}");
        }
        let started = Instant::now();
        let ids = catalog.filter(&filter);
        let ns = started.elapsed().as_nanos();
        assert!(!ids.is_empty() && ids.len() < TRACKS);
        println!("SAMPLE {ns} catalog/{TRACKS}/filter");
        for dimension in [Dimension::Artist, Dimension::Album, Dimension::Directory] {
            let started = Instant::now();
            let choices = catalog.choices(&filter, dimension);
            let ns = started.elapsed().as_nanos();
            assert!(!choices.is_empty());
            println!("SAMPLE {ns} catalog/{TRACKS}/choices/{dimension:?}");
        }
    }
    #[cfg(target_os = "linux")]
    println!("KIB {peak} catalog/{TRACKS}/peak-rss-rise");
}
