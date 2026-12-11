//! What the UI shows about the current track and listed tracks, read from the store off the
//! main thread.

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::Result;
use provider::TrackRef;
use rusqlite::Connection;
use tokio::runtime::Handle;

use crate::event::AppEvent;
use crate::playlists;
use crate::refs::{self, TrackInfo};
use crate::rows;

/// The stored side of a track: its tags or snapshot, and whether it is a favorite.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Details {
    /// `None` when the store no longer knows the track.
    pub info: Option<TrackInfo>,
    pub favorite: bool,
}

/// Looks up details on the blocking pool; a sleeping disk then stalls no loop.
pub struct Lookup {
    /// A read-only connection.
    conn: Arc<Mutex<Connection>>,
    runtime: Handle,
    tx: Sender<AppEvent>,
}

impl Lookup {
    pub fn new(conn: Connection, runtime: Handle, tx: Sender<AppEvent>) -> Self {
        Self { conn: Arc::new(Mutex::new(conn)), runtime, tx }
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
        self.runtime.spawn_blocking(move || {
            let conn = conn.lock().unwrap_or_else(PoisonError::into_inner);
            let found = tracks
                .into_iter()
                .filter_map(|track| match rows::read(&conn, &track) {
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

fn details(conn: &Connection, track: &TrackRef) -> Result<Details> {
    Ok(Details {
        info: refs::describe(conn, track)?,
        favorite: playlists::is_favorite(conn, track)?,
    })
}
