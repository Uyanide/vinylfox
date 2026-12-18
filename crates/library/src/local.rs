//! The provider of library tracks; a track id is the decimal row id.
//!
//! Row ids survive relocation, while paths do not.

#[cfg(test)]
use provider::{Gain, ReplayGain, Segment};
use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::time::Duration;

use provider::{BoxFuture, Error, Input, Playback, Provider, Source};
use rusqlite::Connection;

use super::index::Status;
use store::LOCAL_PROVIDER;
use store::path::blob_path;

mod lyrics;

pub struct LocalProvider {
    /// A read-only connection, shared with lookups on the blocking pool.
    conn: Arc<Mutex<Connection>>,
}

impl LocalProvider {
    pub fn new(conn: Connection) -> Self {
        Self { conn: Arc::new(Mutex::new(conn)) }
    }

    fn audio(conn: &Mutex<Connection>, track_id: &str) -> Result<store::read::Audio, Error> {
        let id: i64 =
            track_id.parse().map_err(|_| Error::Unplayable(format!("bad track id {track_id}")))?;
        let conn = conn.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let row = store::read::audio(&conn, id).map_err(|err| Error::Other(err.into()))?;
        drop(conn);
        let Some(row) = row else {
            return Err(Error::Unplayable("no longer in the library".into()));
        };
        Ok(row)
    }

    fn lookup(conn: &Mutex<Connection>, track_id: &str) -> Result<Playback, Error> {
        let row = Self::audio(conn, track_id)?;
        if row.status == Status::Unsupported as i64 {
            return Err(Error::Unplayable("unsupported format".into()));
        }
        let path = blob_path(row.path);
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

impl Provider for LocalProvider {
    fn id(&self) -> &'static str {
        LOCAL_PROVIDER
    }

    // The provider's own name, as out-of-tree providers carry theirs, so it stays out of the
    // UI strings module.
    fn name(&self) -> &'static str {
        "本地"
    }

    fn lyrics(&self) -> Option<&dyn provider::Lyrics> {
        Some(self)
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
    use crate::tests::{open_store, separators};
    use crate::{fixture, sheet_fixture, sync};
    use store::{self, StoreHandle};

    fn resolve(provider: &dyn Provider, id: i64) -> Result<Playback, Error> {
        let id = id.to_string();
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(provider.resolve(&id))
    }

    /// Row id of `name` (and CUE track `number`) under `root`.
    fn id(store: &StoreHandle, root: &Path, name: &str, number: u32) -> i64 {
        let path = store::path::path_blob(&root.join(name)).unwrap();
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
