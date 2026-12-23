//! Playback state as saved in the store: the queue, its source, position and volume.

use std::time::Duration;

use anyhow::Result;
use provider::TrackRef;
use queue::{Current, DeckState, EntryId, QueueState, Repeat, SourceEntry};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use store::playlists::PlaylistId;
use store::refs::{self, Total, TrackInfo};

/// Volume before anything was saved: the user-facing level, `0.0..=1.0`.
const DEFAULT_VOLUME: f32 = 1.0;

pub use crate::Source;
/// The kinds of source this version knows, as stored.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Stored {
    Station {
        provider: String,
        id: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        shuffle: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        seed: Option<(String, String)>,
    },
    Collection {
        name: String,
    },
    Playlist {
        id: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    Smart {
        id: i64,
        name: String,
    },
    /// Braces: TOML has no document for a bare name.
    History {},
    Deleted {
        name: String,
    },
    Search {
        name: String,
    },
    Album {
        name: String,
    },
    ArtistHotTracks {
        name: String,
    },
    RemotePlaylist {
        name: String,
    },
    Filter {
        name: String,
    },
}

impl Source {
    fn to_text(&self) -> Result<String> {
        let stored = match self.clone() {
            Self::Playlist { id, name } => Stored::Playlist { id: id.0, name },
            Self::Smart { id, name } => Stored::Smart { id: id.0, name },
            Self::History => Stored::History {},
            Self::Deleted { name } => Stored::Deleted { name },
            Self::Filter { name } => Stored::Filter { name },
            Self::Search { name } => Stored::Search { name },
            Self::Album { name } => Stored::Album { name },
            Self::ArtistHotTracks { name } => Stored::ArtistHotTracks { name },
            Self::RemotePlaylist { name } => Stored::RemotePlaylist { name },
            Self::Station { provider, id, name, shuffle, seed } => Stored::Station {
                provider,
                id,
                name,
                shuffle,
                seed: seed.map(|t| (t.provider, t.id)),
            },
            Self::Collection { name } => Stored::Collection { name },
            Self::Unknown(raw) => return Ok(raw),
        };
        Ok(toml::to_string(&stored)?.trim_end().to_owned())
    }

    fn from_text(text: String) -> Self {
        match toml::from_str(&text) {
            Ok(Stored::Playlist { id, name }) => Self::Playlist { id: PlaylistId(id), name },
            Ok(Stored::Smart { id, name }) => Self::Smart { id: PlaylistId(id), name },
            Ok(Stored::History {}) => Self::History,
            Ok(Stored::Deleted { name }) => Self::Deleted { name },
            Ok(Stored::Filter { name }) => Self::Filter { name },
            Ok(Stored::Search { name }) => Self::Search { name },
            Ok(Stored::Album { name }) => Self::Album { name },
            Ok(Stored::ArtistHotTracks { name }) => Self::ArtistHotTracks { name },
            Ok(Stored::RemotePlaylist { name }) => Self::RemotePlaylist { name },
            Ok(Stored::Station { provider, id, name, shuffle, seed }) => Self::Station {
                provider,
                id,
                name,
                shuffle,
                seed: seed.map(|(provider, id)| TrackRef { provider, id }),
            },
            Ok(Stored::Collection { name }) => Self::Collection { name },
            Err(_) => Self::Unknown(text),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Saved {
    pub queue: QueueState,
    pub position: Duration,
    pub volume: f32,
    pub source: Option<Source>,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            queue: QueueState::default(),
            position: Duration::ZERO,
            volume: DEFAULT_VOLUME,
            source: None,
        }
    }
}

/// One save: lists are `Some` only when changed; the rest is always written.
#[derive(Debug, Clone, Default)]
pub struct Write {
    pub entries: Option<Vec<(SourceEntry, Option<TrackInfo>)>>,
    pub stack: Option<Vec<(TrackRef, Option<TrackInfo>)>>,
    /// `Some(None)` clears the deck.
    pub deck: Option<Option<Vec<EntryId>>>,
    pub skipped: Option<Vec<EntryId>>,
    pub cursor: Option<usize>,
    pub detached: bool,
    pub deck_cursor: Option<usize>,
    pub deck_detached: bool,
    pub current: Option<(Current, Option<TrackInfo>)>,
    pub position: Duration,
    pub volume: f32,
    pub repeat: Repeat,
    pub shuffle: bool,
    pub source: Option<Source>,
}

/// The saved source's total length.
pub fn total(conn: &Connection) -> Result<Total> {
    refs::total(conn, "SELECT ref_id FROM queue_entries", [])
}

/// The saved state; a store that never saved gives the defaults.
pub fn load(conn: &Connection) -> Result<Saved> {
    let row = conn
        .query_row(
            "SELECT s.cursor, s.detached, s.deck, s.deck_cursor, s.deck_detached, \
             r.provider, r.track_id, s.current_entry, s.position_ms, s.volume, s.repeat, \
             s.shuffle, s.source, s.skipped \
             FROM playback_state s LEFT JOIN track_refs r ON r.id = s.current_ref",
            [],
            |row| {
                let current = match (row.get::<_, Option<String>>(5)?, row.get(6)?) {
                    (Some(provider), Some(id)) => Some(Current {
                        track: TrackRef { provider, id },
                        entry: row.get::<_, Option<i64>>(7)?.map(entry_id),
                    }),
                    _ => None,
                };
                let deck = row.get::<_, bool>(11)?.then(|| -> rusqlite::Result<DeckState> {
                    Ok(DeckState {
                        order: row
                            .get::<_, Option<Vec<u8>>>(2)?
                            .map(decode_ids)
                            .unwrap_or_default(),
                        cursor: index(row.get(3)?),
                        detached: row.get(4)?,
                    })
                });
                let volume: f64 = row.get(9)?;
                Ok(Saved {
                    queue: QueueState {
                        entries: Vec::new(),
                        cursor: index(row.get(0)?),
                        detached: row.get(1)?,
                        current,
                        stack: Vec::new(),
                        repeat: repeat_from(&row.get::<_, String>(10)?),
                        deck: deck.transpose()?,
                        skipped: row
                            .get::<_, Option<Vec<u8>>>(13)?
                            .map(decode_ids)
                            .unwrap_or_default(),
                    },
                    position: Duration::from_millis(
                        u64::try_from(row.get::<_, i64>(8)?).unwrap_or(0),
                    ),
                    volume: volume_from(volume as f32),
                    source: row.get::<_, Option<String>>(12)?.map(Source::from_text),
                })
            },
        )
        .optional()?;
    let Some(mut saved) = row else { return Ok(Saved::default()) };
    let mut stmt = conn.prepare(
        "SELECT q.entry_id, r.provider, r.track_id FROM queue_entries q \
         JOIN track_refs r ON r.id = q.ref_id ORDER BY q.position",
    )?;
    let entries = stmt.query_map([], |row| {
        Ok(SourceEntry {
            id: entry_id(row.get(0)?),
            track: TrackRef { provider: row.get(1)?, id: row.get(2)? },
        })
    })?;
    saved.queue.entries = entries.collect::<rusqlite::Result<_>>()?;
    let mut stmt = conn.prepare(
        "SELECT r.provider, r.track_id FROM queue_stack q \
         JOIN track_refs r ON r.id = q.ref_id ORDER BY q.position",
    )?;
    let stack =
        stmt.query_map([], |row| Ok(TrackRef { provider: row.get(0)?, id: row.get(1)? }))?;
    saved.queue.stack = stack.collect::<rusqlite::Result<_>>()?;
    Ok(saved)
}

/// Writes `write` in one transaction, then releases the refs nothing holds any more.
///
/// A track whose ref cannot be kept (a library track already gone) is left out.
pub fn save(conn: &mut Connection, write: &Write) -> Result<()> {
    persist(conn, write, None)
}

pub(crate) fn persist(
    conn: &mut Connection,
    write: &Write,
    playlist: Option<PlaylistId>,
) -> Result<()> {
    let tx = conn.transaction()?;
    if let Some(id) = playlist {
        // The writer receives this save before the next playlist command. Reuse its
        // refs, closing gaps left by removals and touching only changed positions.
        tx.execute(
            "INSERT INTO queue_entries (position, entry_id, ref_id) \
             SELECT row_number() OVER (ORDER BY position) - 1, id, ref_id \
             FROM playlist_entries WHERE playlist_id = ?1 \
             ON CONFLICT(position) DO UPDATE SET entry_id = excluded.entry_id, ref_id = excluded.ref_id \
             WHERE entry_id != excluded.entry_id OR ref_id != excluded.ref_id",
            [id.0],
        )?;
        tx.execute(
            "DELETE FROM queue_entries WHERE position >= \
             (SELECT count(*) FROM playlist_entries WHERE playlist_id = ?1)",
            [id.0],
        )?;
    } else if let Some(entries) = &write.entries {
        tx.execute("DELETE FROM queue_entries", [])?;
        let mut insert = tx.prepare(
            "INSERT INTO queue_entries (position, entry_id, ref_id) VALUES (?1, ?2, ?3)",
        )?;
        for (position, (entry, info)) in entries.iter().enumerate() {
            if let Some(ref_id) = refs::ensure(&tx, &entry.track, info.as_ref())? {
                insert.execute(params![i64::try_from(position)?, entry_bits(entry.id), ref_id])?;
            }
        }
    }
    if let Some(stack) = &write.stack {
        tx.execute("DELETE FROM queue_stack", [])?;
        let mut insert =
            tx.prepare("INSERT INTO queue_stack (position, ref_id) VALUES (?1, ?2)")?;
        for (position, (track, info)) in stack.iter().enumerate() {
            if let Some(ref_id) = refs::ensure(&tx, track, info.as_ref())? {
                insert.execute(params![i64::try_from(position)?, ref_id])?;
            }
        }
    }
    let (current_ref, current_entry) = match &write.current {
        Some((current, info)) => {
            let current_ref = refs::ensure(&tx, &current.track, info.as_ref())?;
            (current_ref, current_ref.and(current.entry.map(entry_bits)))
        }
        None => (None, None),
    };
    let source = write.source.as_ref().map(Source::to_text).transpose()?;
    let volume = f64::from(volume_from(write.volume));
    let position = i64::try_from(write.position.as_millis()).unwrap_or(i64::MAX);
    tx.execute("INSERT INTO playback_state (id) VALUES (1) ON CONFLICT DO NOTHING", [])?;
    tx.execute(
        "UPDATE playback_state SET cursor = ?1, detached = ?2, deck_cursor = ?3, \
         deck_detached = ?4, current_ref = ?5, current_entry = ?6, position_ms = ?7, \
         volume = ?8, repeat = ?9, shuffle = ?10, source = ?11",
        params![
            stored_index(write.cursor)?,
            write.detached,
            stored_index(write.deck_cursor)?,
            write.deck_detached,
            current_ref,
            current_entry,
            position,
            volume,
            repeat_text(write.repeat),
            write.shuffle,
            source,
        ],
    )?;
    if let Some(deck) = &write.deck {
        let blob = deck.as_deref().map(encode_ids);
        tx.execute("UPDATE playback_state SET deck = ?1", [blob])?;
    }
    if let Some(skipped) = &write.skipped {
        tx.execute("UPDATE playback_state SET skipped = ?1", [encode_ids(skipped)])?;
    }
    store::release(&tx)?;
    tx.commit()?;
    Ok(())
}

/// Entry ids are unsigned; SQLite keeps their bits in a signed integer.
fn entry_bits(id: EntryId) -> i64 {
    id.0.cast_signed()
}

fn entry_id(bits: i64) -> EntryId {
    EntryId(bits.cast_unsigned())
}

fn encode_ids(ids: &[EntryId]) -> Vec<u8> {
    ids.iter().flat_map(|id| id.0.to_le_bytes()).collect()
}

/// A blob that is not whole ids gives no ids: an empty deck, which restore deals anew.
fn decode_ids(blob: Vec<u8>) -> Vec<EntryId> {
    let (ids, rest) = blob.as_chunks::<8>();
    if !rest.is_empty() {
        return Vec::new();
    }
    ids.iter().map(|bytes| EntryId(u64::from_le_bytes(*bytes))).collect()
}

fn index(stored: Option<i64>) -> Option<usize> {
    stored.and_then(|at| usize::try_from(at).ok())
}

fn stored_index(index: Option<usize>) -> Result<Option<i64>> {
    Ok(index.map(i64::try_from).transpose()?)
}

fn volume_from(volume: f32) -> f32 {
    if volume.is_finite() { volume.clamp(0.0, 1.0) } else { DEFAULT_VOLUME }
}

fn repeat_text(repeat: Repeat) -> &'static str {
    match repeat {
        Repeat::Off => "off",
        Repeat::All => "all",
        Repeat::One => "one",
    }
}

fn repeat_from(text: &str) -> Repeat {
    match text {
        "all" => Repeat::All,
        "one" => Repeat::One,
        _ => Repeat::Off,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use rusqlite::OptionalExtension;

    use super::*;
    use queue::DeckState;
    use store::refs;
    use store::{self, MIGRATIONS, Store};

    fn db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        store::migrate(&mut conn, MIGRATIONS).unwrap();
        conn
    }

    fn remote(id: &str) -> TrackRef {
        TrackRef { provider: "remote".into(), id: id.into() }
    }

    fn entry(id: u64, track: &str) -> SourceEntry {
        SourceEntry { id: EntryId(id), track: remote(track) }
    }

    fn full() -> Write {
        let info = TrackInfo { title: Some("A".into()), ..TrackInfo::default() };
        Write {
            entries: Some(vec![
                (entry(1, "a"), Some(info)),
                (entry(2, "b"), None),
                (entry(u64::MAX, "c"), None),
            ]),
            stack: Some(vec![(remote("s"), None)]),
            deck: Some(Some(vec![EntryId(u64::MAX), EntryId(1), EntryId(2)])),
            skipped: Some(vec![EntryId(2)]),
            cursor: Some(1),
            detached: false,
            deck_cursor: Some(2),
            deck_detached: false,
            current: Some((Current { track: remote("x"), entry: None }, None)),
            position: Duration::from_millis(1234),
            volume: 0.4,
            repeat: Repeat::All,
            shuffle: true,
            source: Some(Source::Playlist { id: PlaylistId(1), name: Some("P".into()) }),
        }
    }

    fn stored_source(conn: &Connection) -> Option<String> {
        conn.query_row("SELECT source FROM playback_state", [], |row| row.get(0)).unwrap()
    }

    #[test]
    fn missing_row_loads_defaults() {
        let saved = load(&db()).unwrap();
        assert_eq!(saved.queue, QueueState::default());
        assert_eq!(saved.position, Duration::ZERO);
        assert_eq!(saved.volume, 1.0);
        assert_eq!(saved.source, None);
    }

    #[test]
    fn state_round_trips() {
        let mut conn = db();
        save(&mut conn, &full()).unwrap();
        let saved = load(&conn).unwrap();
        let expected = QueueState {
            entries: vec![entry(1, "a"), entry(2, "b"), entry(u64::MAX, "c")],
            cursor: Some(1),
            detached: false,
            current: Some(Current { track: remote("x"), entry: None }),
            stack: vec![remote("s")],
            repeat: Repeat::All,
            deck: Some(DeckState {
                order: vec![EntryId(u64::MAX), EntryId(1), EntryId(2)],
                cursor: Some(2),
                detached: false,
            }),
            skipped: vec![EntryId(2)],
        };
        assert_eq!(saved.queue, expected);
        assert_eq!(saved.position, Duration::from_millis(1234));
        assert_eq!(saved.volume, 0.4);
        assert_eq!(saved.source, full().source);
        assert_eq!(stored_source(&conn).as_deref(), Some("[playlist]\nid = 1\nname = \"P\""));
        let title: Option<String> = conn
            .query_row("SELECT title FROM track_refs WHERE track_id = 'a'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(title.as_deref(), Some("A"));
    }

    #[test]
    fn unchanged_lists_are_left_alone() {
        let mut conn = db();
        save(&mut conn, &full()).unwrap();
        save(&mut conn, &Write { shuffle: true, ..Write::default() }).unwrap();
        let saved = load(&conn).unwrap();
        assert_eq!(saved.queue.entries.len(), 3);
        assert_eq!(saved.queue.stack, vec![remote("s")]);
        assert_eq!(saved.queue.deck.unwrap().order.len(), 3);
        save(&mut conn, &Write { deck: Some(None), ..Write::default() }).unwrap();
        assert_eq!(load(&conn).unwrap().queue.deck, None);
    }

    #[test]
    fn odd_values_fall_back_and_unknown_source_round_trips() {
        let mut conn = db();
        save(&mut conn, &Write { volume: f32::NAN, ..Write::default() }).unwrap();
        assert_eq!(load(&conn).unwrap().volume, 1.0);
        let raw = "future = { provider = \"p\", id = \"s\" }";
        conn.execute("UPDATE playback_state SET volume = 7.0, repeat = 'x', source = ?1", [raw])
            .unwrap();
        let saved = load(&conn).unwrap();
        assert_eq!(saved.volume, 1.0);
        assert_eq!(saved.queue.repeat, Repeat::Off);
        assert_eq!(saved.source, Some(Source::Unknown(raw.into())));
        save(&mut conn, &Write { source: saved.source, ..Write::default() }).unwrap();
        assert_eq!(stored_source(&conn).as_deref(), Some(raw));
    }

    #[test]
    fn null_current_does_not_keep_dangling_refs() {
        let mut conn = db();
        save(&mut conn, &Write::default()).unwrap();
        conn.execute("INSERT INTO track_refs (provider, track_id) VALUES ('remote', 'gone')", [])
            .unwrap();
        let tx = conn.transaction().unwrap();
        store::release(&tx).unwrap();
        tx.commit().unwrap();
        let left: i64 =
            conn.query_row("SELECT count(*) FROM track_refs", [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn entries_keep_a_lost_track() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::copy(
            concat!(env!("CARGO_MANIFEST_DIR"), "/../app/tests/fixtures/audio/flac16.flac"),
            root.join("x.flac"),
        )
        .unwrap();
        let store = Store::spawn(store::open(&dir.path().join("store.db")).unwrap()).unwrap();
        let handle = store.handle();
        let roots = [root.clone()];
        let sync = || library::sync(&handle, &roots, &[], &AtomicBool::new(false)).unwrap();
        sync();
        let id: i64 = handle
            .call(|conn| conn.query_row("SELECT id FROM tracks", [], |row| row.get(0)))
            .unwrap()
            .unwrap();
        let entries = vec![(SourceEntry { id: EntryId(1), track: refs::local(id) }, None)];
        handle
            .call(move |conn| save(conn, &Write { entries: Some(entries), ..Write::default() }))
            .unwrap()
            .unwrap();
        std::fs::remove_file(root.join("x.flac")).unwrap();
        sync();
        // A later save that leaves the entries alone keeps the lost track too.
        handle.call(|conn| save(conn, &Write::default())).unwrap().unwrap();
        let lost: Option<Option<i64>> = handle
            .call(move |conn| {
                conn.query_row("SELECT lost FROM tracks WHERE id = ?1", [id], |row| row.get(0))
                    .optional()
            })
            .unwrap()
            .unwrap();
        assert_eq!(lost, Some(Some(1)), "kept as missing");
        store.close();
    }

    #[test]
    fn total_sums_known_durations() {
        let mut conn = db();
        save(&mut conn, &full()).unwrap();
        conn.execute("UPDATE track_refs SET duration_ms = 1500 WHERE track_id IN ('a', 'b')", [])
            .unwrap();
        let total = total(&conn).unwrap();
        assert_eq!(total, Total { duration: Duration::from_millis(3000), known: 2 });
    }
}
