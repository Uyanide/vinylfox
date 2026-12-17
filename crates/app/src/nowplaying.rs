//! What the UI shows about the current track and listed tracks, read from the store off the
//! main thread.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Result;
use provider::TrackRef;
use rusqlite::Connection;
use tokio::runtime::Handle;

use crate::event::AppEvent;
use crate::library::catalog::Catalog;
use crate::library::filter::FilterSet;
use crate::library::index::blob_path;
use crate::library::lost;
use crate::player::ProviderNames;
use crate::playlists::{self, PlaylistId};
use crate::refs::{self, TrackInfo};
use crate::rows;

/// The stored side of a track: its tags or snapshot, and whether it is a favorite.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Details {
    /// `None` when the store no longer knows the track.
    pub info: Option<TrackInfo>,
    pub favorite: bool,
}

/// A present track a lost one may have become.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub id: i64,
    /// Below its root.
    pub path: String,
    /// Its number in a CUE sheet, for a virtual track.
    pub cue_track: Option<u32>,
}

/// Looks up details on the blocking pool; a sleeping disk then stalls no loop.
pub struct Lookup {
    /// A read-only connection.
    conn: Arc<Mutex<Connection>>,
    names: Arc<ProviderNames>,
    runtime: Handle,
    tx: Sender<AppEvent>,
    /// The latest entries read asked for; one waiting behind it on the connection is
    /// skipped, as its result would be dropped.
    entries_seq: Arc<AtomicU64>,
}

impl Lookup {
    pub fn new(
        conn: Connection,
        names: ProviderNames,
        runtime: Handle,
        tx: Sender<AppEvent>,
    ) -> Self {
        let (conn, names) = (Arc::new(Mutex::new(conn)), Arc::new(names));
        Self { conn, names, runtime, tx, entries_seq: Arc::default() }
    }

    /// Sends `AppEvent::Details` for `track` when done; a failed read is logged and sends
    /// nothing.
    pub fn request(&self, track: TrackRef) {
        let (conn, tx) = (Arc::clone(&self.conn), self.tx.clone());
        self.runtime.spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(PoisonError::into_inner);
            match details(&conn, &track) {
                Ok(details) => {
                    let _ = tx.send(AppEvent::Details { track, details });
                }
                Err(err) => tracing::warn!("cannot read details of {track:?}: {err:#}"),
            }
        });
    }
}

impl Lookup {
    /// Sends `AppEvent::Rows` for `tracks` when done; a failed read is logged and leaves
    /// its track out.
    pub fn rows(&self, generation: u64, tracks: Vec<TrackRef>) {
        let (conn, tx) = (Arc::clone(&self.conn), self.tx.clone());
        let names = Arc::clone(&self.names);
        self.runtime.spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(PoisonError::into_inner);
            let found = tracks
                .into_iter()
                .filter_map(|track| match rows::read(&conn, &names, &track) {
                    Ok(row) => Some((track, row)),
                    Err(err) => {
                        tracing::warn!("cannot read the row of {track:?}: {err:#}");
                        None
                    }
                })
                .collect();
            let _ = tx.send(AppEvent::Rows { generation, found });
        });
    }
}

impl Lookup {
    pub fn search(&self, request: crate::search::Request) {
        request.run(&self.runtime, self.tx.clone());
    }

    /// Runs `filter` over `catalog` and sends `AppEvent::Filtered` tagged `seq`.
    pub fn filter(&self, catalog: Arc<Catalog>, filter: FilterSet, seq: u64) {
        let tx = self.tx.clone();
        self.runtime.spawn_blocking(move || {
            let _ = tx.send(AppEvent::Filtered { seq, filtered: catalog.run(filter) });
        });
    }

    /// Sends `AppEvent::Candidates` for lost track `lost`; a failed read sends none found.
    pub fn candidates(&self, lost: i64) {
        let (conn, tx) = (Arc::clone(&self.conn), self.tx.clone());
        self.runtime.spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(PoisonError::into_inner);
            let found = candidates(&conn, lost).unwrap_or_else(|err| {
                tracing::warn!("cannot find relink candidates of {lost}: {err:#}");
                Vec::new()
            });
            let _ = tx.send(AppEvent::Candidates { lost, found });
        });
    }
}

impl Lookup {
    /// Sends `AppEvent::Playlists` tagged `seq`; a failed read is logged and sends nothing.
    pub fn playlists(&self, seq: u64) {
        let (conn, tx) = (Arc::clone(&self.conn), self.tx.clone());
        self.runtime.spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(PoisonError::into_inner);
            match playlists::summaries(&conn) {
                Ok(summaries) => {
                    let _ = tx.send(AppEvent::Playlists { seq, summaries });
                }
                Err(err) => tracing::warn!("cannot read the playlists: {err:#}"),
            }
        });
    }

    /// Sends `AppEvent::Entries` of playlist `id` tagged `seq`; a failed read, such as of a
    /// playlist deleted meanwhile, is logged and sends nothing.
    pub fn entries(&self, seq: u64, id: PlaylistId) {
        let (conn, tx) = (Arc::clone(&self.conn), self.tx.clone());
        let latest = Arc::clone(&self.entries_seq);
        latest.store(seq, Ordering::Relaxed);
        self.runtime.spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(PoisonError::into_inner);
            if latest.load(Ordering::Relaxed) != seq {
                return;
            }
            match entries(&conn, id) {
                Ok((entries, total)) => {
                    let _ = tx.send(AppEvent::Entries { seq, id, entries, total });
                }
                Err(err) => tracing::warn!("cannot read the entries of {id:?}: {err:#}"),
            }
        });
    }
}

/// The entries of playlist `id` with their total, read in one snapshot so the total counts
/// the entries read.
fn entries(conn: &Connection, id: PlaylistId) -> Result<(Vec<playlists::Entry>, refs::Total)> {
    let snapshot = conn.unchecked_transaction()?;
    let entries = playlists::entries(&snapshot, id)?;
    let total = playlists::total(&snapshot, id)?;
    Ok((entries, total))
}

/// Candidates of lost track `lost` with their paths below their roots.
fn candidates(conn: &Connection, lost: i64) -> Result<Vec<Candidate>> {
    let mut found = Vec::new();
    for id in lost::candidates(conn, lost)? {
        let (path, root, cue_track): (Vec<u8>, Vec<u8>, i64) = conn.query_row(
            "SELECT t.path, r.path, t.cue_track FROM tracks t JOIN roots r ON r.id = t.root_id \
             WHERE t.id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let (path, root) = (blob_path(path), blob_path(root));
        let path = path.strip_prefix(&root).unwrap_or(&path).display().to_string();
        let cue_track = u32::try_from(cue_track).ok().filter(|&n| n > 0);
        found.push(Candidate { id, path, cue_track });
    }
    Ok(found)
}

fn details(conn: &Connection, track: &TrackRef) -> Result<Details> {
    Ok(Details {
        info: refs::describe(conn, track)?,
        favorite: playlists::is_favorite(conn, track)?,
    })
}
