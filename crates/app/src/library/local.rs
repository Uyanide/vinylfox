//! The provider of library tracks; a track id is the decimal row id.
//!
//! Row ids survive relocation, while paths do not.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use provider::{BoxFuture, Error, Gain, Input, Playback, Provider, ReplayGain, Segment, Source};
use rusqlite::{Connection, OptionalExtension};

use super::index::{Status, blob_path};
use crate::consts::LOCAL_PROVIDER;

#[cfg_attr(not(test), expect(dead_code, reason = "first caller is the playback queue"))]
pub struct LocalProvider {
    /// A read-only connection, shared with lookups on the blocking pool.
    conn: Arc<Mutex<Connection>>,
}

#[cfg_attr(not(test), expect(dead_code, reason = "first caller is the playback queue"))]
impl LocalProvider {
    pub fn new(conn: Connection) -> Self {
        Self { conn: Arc::new(Mutex::new(conn)) }
    }

    fn lookup(conn: &Mutex<Connection>, track_id: &str) -> Result<Playback, Error> {
        let id: i64 =
            track_id.parse().map_err(|_| Error::Unplayable(format!("bad track id {track_id}")))?;
        let conn = conn.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let row = conn
            .query_row(
                "SELECT path, status, start_ms, end_ms, rg_track_gain, rg_track_peak, \
                 rg_album_gain, rg_album_peak FROM tracks WHERE id = ?1",
                [id],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?, Row::read(row)?)),
            )
            .optional()
            .map_err(|err| Error::Other(err.into()))?;
        drop(conn);
        let Some((path, status, row)) = row else {
            return Err(Error::Unplayable("no longer in the library".into()));
        };
        if status == Status::Unsupported as i64 {
            return Err(Error::Unplayable("unsupported format".into()));
        }
        let path = blob_path(path);
        // Unreadable tags do not mean undecodable audio; the engine decides on open.
        if !path.is_file() {
            return Err(Error::Unplayable(format!("{} is missing", path.display())));
        }
        Ok(Playback::Engine(Source {
            input: Input::File(path),
            segment: row.segment,
            gain: row.gain,
        }))
    }
}

struct Row {
    segment: Option<Segment>,
    gain: ReplayGain,
}

impl Row {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let ms = |index| -> rusqlite::Result<Option<Duration>> {
            let value: Option<i64> = row.get(index)?;
            Ok(value.map(|ms| Duration::from_millis(u64::try_from(ms).unwrap_or(0))))
        };
        let gain = |db, peak| -> rusqlite::Result<Option<Gain>> {
            let db: Option<f32> = row.get(db)?;
            let peak: Option<f32> = row.get(peak)?;
            Ok(db.map(|db| Gain { db, peak }))
        };
        let end = ms(3)?;
        Ok(Self {
            segment: ms(2)?.map(|start| Segment { start, end }),
            gain: ReplayGain { track: gain(4, 5)?, album: gain(6, 7)? },
        })
    }
}

impl Provider for LocalProvider {
    fn name(&self) -> &'static str {
        LOCAL_PROVIDER
    }

    fn resolve<'a>(&'a self, track_id: &'a str) -> BoxFuture<'a, Result<Playback, Error>> {
        let conn = Arc::clone(&self.conn);
        let track_id = track_id.to_owned();
        Box::pin(async move {
            // The mutex and `is_file()` can block on a sleeping disk or a network mount.
            tokio::task::spawn_blocking(move || Self::lookup(&conn, &track_id))
                .await
                .map_err(|err| Error::Other(err.into()))?
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::library::tests::{open_store, separators};
    use crate::library::{fixture, sheet_fixture, sync};
    use crate::store::{self, StoreHandle};

    fn resolve(provider: &dyn Provider, id: i64) -> Result<Playback, Error> {
        let id = id.to_string();
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(provider.resolve(&id))
    }

    /// Row id of `name` (and CUE track `number`) under `root`.
    fn id(store: &StoreHandle, root: &Path, name: &str, number: u32) -> i64 {
        let path = crate::library::index::path_blob(&root.join(name)).unwrap();
        store
            .call(move |conn| {
                conn.query_row(
                    "SELECT id FROM tracks WHERE path = ?1 AND cue_track = ?2",
                    rusqlite::params![path, number],
                    |row| row.get(0),
                )
            })
            .unwrap()
            .unwrap()
    }

    #[test]
    fn resolves_library_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir(&root).unwrap();
        for (from, to) in [
            ("flac16.flac", "tagged.flac"),
            ("flac16.flac", "img.flac"),
            ("cbr320.mp3", "gone.mp3"),
            ("wavpack.wv", "unsupported.wv"),
        ] {
            fs::copy(fixture(from), root.join(to)).unwrap();
        }
        fs::copy(sheet_fixture("utf8.cue"), root.join("img.cue")).unwrap();
        let store = open_store(dir.path());
        let handle = store.handle();
        sync(&handle, std::slice::from_ref(&root), &separators(), &AtomicBool::new(false)).unwrap();
        let provider =
            LocalProvider::new(store::open_reader(&dir.path().join("store.db")).unwrap());
        let source = |id| match resolve(&provider, id) {
            Ok(Playback::Engine(source)) => source,
            other => panic!("expected a source, got {other:?}"),
        };
        let file = |source: &Source| match &source.input {
            Input::File(path) => path.clone(),
            Input::Http(_) => panic!("expected a file"),
        };

        let tagged = source(id(&handle, &root, "tagged.flac", 0));
        assert_eq!(file(&tagged), root.join("tagged.flac"));
        assert_eq!(tagged.segment, None);
        let expected = ReplayGain {
            track: Some(Gain { db: -6.5, peak: Some(0.9) }),
            album: Some(Gain { db: -7.0, peak: None }),
        };
        assert_eq!(tagged.gain, expected);

        let ms = Duration::from_millis;
        let first = source(id(&handle, &root, "img.flac", 1));
        let last = source(id(&handle, &root, "img.flac", 2));
        assert_eq!(file(&first), root.join("img.flac"));
        assert_eq!(first.segment, Some(Segment { start: ms(0), end: Some(ms(120)) }));
        assert_eq!(last.segment, Some(Segment { start: ms(120), end: None }));

        let unplayable = |id| matches!(resolve(&provider, id), Err(Error::Unplayable(_)));
        let gone = id(&handle, &root, "gone.mp3", 0);
        fs::remove_file(root.join("gone.mp3")).unwrap();
        assert!(unplayable(gone), "file deleted since the last sync");
        assert!(unplayable(id(&handle, &root, "unsupported.wv", 0)));
        assert!(unplayable(-1), "unknown id");
        store.close();
    }
}
