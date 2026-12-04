//! Local library: scanning, indexing and queries over the configured roots.

pub mod index;
pub mod meta;
pub mod names;
pub mod scan;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;

use crate::consts::SYNC_BATCH;
use crate::store::StoreHandle;
use index::Scanned;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SyncStats {
    /// Files whose tags were read: new or changed since the last sync.
    pub read: usize,
    pub unchanged: usize,
}

/// Brings the index up to date with the files under `roots`; `None` once `stop` is set.
///
/// Tags are read on the calling thread; the store thread only runs short batch writes.
pub fn sync(
    store: &StoreHandle,
    roots: &[PathBuf],
    separators: &[String],
    stop: &AtomicBool,
) -> Result<Option<SyncStats>> {
    let Ok(walk) = scan::walk(roots, stop) else { return Ok(None) };
    let known = store.call(|conn| index::known_files(conn))??;
    let root_keys = roots.iter().map(|root| index::path_blob(root)).collect::<Result<Vec<_>>>()?;
    let mut stats = SyncStats::default();
    let mut batch = Vec::new();
    let flush = |batch: &mut Vec<Scanned>| -> Result<()> {
        let (batch, separators) = (std::mem::take(batch), separators.to_vec());
        store.call(move |conn| index::upsert(conn, &batch, &separators))?
    };
    for file in walk.files {
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let key = match index::path_blob(&file.path) {
            Ok(key) => key,
            Err(err) => {
                tracing::warn!("skipped: {err:#}");
                continue;
            }
        };
        let existing = known.get(&key);
        if existing.is_some_and(|known| known.matches(&file, &root_keys[file.root])) {
            stats.unchanged += 1;
            continue;
        }
        let meta = meta::read(&file.path).map_err(|err| format!("{err:#}"));
        if let Err(err) = &meta {
            tracing::debug!("{err}");
        }
        let root = roots[file.root].clone();
        batch.push(Scanned { root, file, meta, existing: existing.map(|known| known.id) });
        stats.read += 1;
        if batch.len() >= SYNC_BATCH {
            flush(&mut batch)?;
        }
    }
    if !batch.is_empty() {
        flush(&mut batch)?;
    }
    // Rows only change through re-read files until removals arrive (M1.4).
    if stats.read > 0 {
        store.call(|conn| index::prune_orphans(conn))??;
    }
    Ok(Some(stats))
}

/// Path of a committed audio fixture (`tests/fixtures/generate.sh`).
#[cfg(test)]
pub fn fixture(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio").join(name)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;

    use super::*;
    use crate::consts::DEFAULT_ARTIST_SEPARATORS;
    use crate::store::{self, Store};

    fn track_ids(store: &StoreHandle) -> HashMap<Vec<u8>, i64> {
        store
            .call(|conn| {
                let mut stmt = conn.prepare("SELECT path, id FROM tracks").unwrap();
                stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                    .unwrap()
                    .collect::<rusqlite::Result<_>>()
                    .unwrap()
            })
            .unwrap()
    }

    #[test]
    fn rescan_writes_only_changes_and_keeps_ids() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir(&root).unwrap();
        for name in ["flac16.flac", "cbr320.mp3", "wavpack.wv"] {
            fs::copy(fixture(name), root.join(name)).unwrap();
        }
        fs::write(root.join("broken.flac"), "not audio").unwrap();
        let store = Store::spawn(store::open(&dir.path().join("store.db")).unwrap()).unwrap();
        let handle = store.handle();
        let separators: Vec<String> =
            DEFAULT_ARTIST_SEPARATORS.iter().map(|s| (*s).to_owned()).collect();
        let roots = [root.clone()];
        let sync = || sync(&handle, &roots, &separators, &AtomicBool::new(false)).unwrap();
        let changes = || handle.call(|conn| conn.total_changes()).unwrap();

        assert_eq!(sync(), Some(SyncStats { read: 4, unchanged: 0 }));
        let (ids, written) = (track_ids(&handle), changes());
        assert_eq!(ids.len(), 4);
        assert_eq!(sync(), Some(SyncStats { read: 0, unchanged: 4 }));
        assert_eq!(changes(), written, "unchanged rescan must not write");

        fs::copy(fixture("flac24.flac"), root.join("flac16.flac")).unwrap();
        assert_eq!(sync(), Some(SyncStats { read: 1, unchanged: 3 }));
        assert_eq!(track_ids(&handle), ids);

        // Moving the root up a level re-reads every file into the new root, keeping ids.
        let parent = [dir.path().to_owned()];
        let stats = super::sync(&handle, &parent, &separators, &AtomicBool::new(false)).unwrap();
        assert_eq!(stats, Some(SyncStats { read: 4, unchanged: 0 }));
        assert_eq!(track_ids(&handle), ids);
        let roots = handle
            .call(|conn| {
                conn.query_row("SELECT count(*) FROM roots", [], |row| row.get::<_, i64>(0))
            })
            .unwrap()
            .unwrap();
        assert_eq!(roots, 1, "the old root is pruned");
        drop(handle);
        store.close();
    }
}
