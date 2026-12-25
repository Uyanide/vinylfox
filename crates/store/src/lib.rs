//! SQLite store: one write connection, schema migrations keyed by `user_version`.

pub mod browse;
mod changes;
pub mod filter;
pub mod history;
pub mod index;
pub mod lost;
pub mod lyrics;
pub mod model;
mod names;
pub mod path;
pub mod playlists;
pub mod read;
pub mod refs;
mod release;
pub use release::release;
pub const LOCAL_PROVIDER: &str = "local";
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OpenFlags};

/// Only this process writes, so waiting on a lock means a stuck statement.
const DB_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Index `i` migrates `user_version` `i` to `i + 1`; append only, never edit.
pub const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/001_library.sql"),
    include_str!("../migrations/002_match_key.sql"),
    include_str!("../migrations/003_cue.sql"),
    include_str!("../migrations/004_playlists.sql"),
    include_str!("../migrations/005_playback_state.sql"),
    include_str!("../migrations/006_source.sql"),
    include_str!("../migrations/007_lossy_measure.sql"),
    include_str!("../migrations/008_skipped.sql"),
    include_str!("../migrations/009_artist_tags.sql"),
    include_str!("../migrations/010_lyrics.sql"),
    include_str!("../migrations/011_history.sql"),
];

/// Opens the single write connection and brings the schema up to date.
#[expect(clippy::disallowed_methods, reason = "the one place that opens the writer")]
pub fn open(path: &Path) -> Result<Connection> {
    // The file is only read on first use, so a corrupt one fails in the pragmas.
    let init = || -> Result<Connection> {
        let mut conn = Connection::open(path)?;
        conn.busy_timeout(DB_BUSY_TIMEOUT)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        migrate(&mut conn, MIGRATIONS)?;
        Ok(conn)
    };
    init().with_context(|| format!("cannot open database {}", path.display()))
}

/// Opens a read-only connection; under WAL it never blocks the writer.
#[expect(clippy::disallowed_methods, reason = "the one place that opens readers")]
pub fn open_reader(path: &Path) -> Result<Connection> {
    let open = || -> Result<Connection> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        conn.busy_timeout(DB_BUSY_TIMEOUT)?;
        Ok(conn)
    };
    open().with_context(|| format!("cannot open database {} for reading", path.display()))
}

/// Each migration commits with its version bump, so a failure keeps the last good version.
pub fn migrate(conn: &mut Connection, migrations: &[&str]) -> Result<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let current = usize::try_from(current).context("negative database version")?;
    if current > migrations.len() {
        bail!("database version {current} is newer than supported ({})", migrations.len());
    }
    for (index, sql) in migrations.iter().enumerate().skip(current) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql).with_context(|| format!("migration {} failed", index + 1))?;
        tx.pragma_update(None, "user_version", i64::try_from(index + 1)?)?;
        tx.commit()?;
    }
    Ok(())
}

struct Writer {
    conn: Connection,
    changes: changes::Changes,
    snapshots: Arc<AtomicU64>,
}

impl Writer {
    fn run<R>(&mut self, job: impl FnOnce(&mut Connection) -> R) -> R {
        let result = job(&mut self.conn);
        if self.conn.is_autocommit() {
            self.changes.publish(&self.snapshots);
        }
        result
    }
}

type Job = Box<dyn FnOnce(&mut Writer) + Send>;

enum Message {
    Run(Job),
    OnDeletion(Box<dyn FnMut() -> bool + Send>),
    /// Ends the thread even while other handles are alive; their later calls fail.
    Stop,
}

/// Owns the write connection on a dedicated thread; jobs run one at a time in submission order.
pub struct Store {
    handle: StoreHandle,
    thread: JoinHandle<()>,
}

/// Cheap to clone; calls fail once the store is closed.
#[derive(Clone)]
pub struct StoreHandle {
    tx: Sender<Message>,
    snapshots: Arc<AtomicU64>,
}

impl Store {
    pub fn spawn(mut conn: Connection) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let changes = changes::Changes::install(&mut conn)?;
        let snapshots = Arc::new(AtomicU64::default());
        let mut writer = Writer { conn, changes, snapshots: snapshots.clone() };
        let thread = thread::Builder::new()
            .name("store".into())
            .spawn(move || {
                for message in rx {
                    match message {
                        Message::Run(job) => job(&mut writer),
                        Message::OnDeletion(notify) => writer.changes.listeners.push(notify),
                        Message::Stop => break,
                    }
                }
            })
            .context("cannot start the store thread")?;
        Ok(Self { handle: StoreHandle { tx, snapshots }, thread })
    }

    pub fn handle(&self) -> StoreHandle {
        self.handle.clone()
    }

    /// Finishes jobs queued so far and closes the connection.
    ///
    /// Waits at most for those jobs, so handles leaked by timed-out tasks cannot block it.
    pub fn close(self) {
        let _ = self.handle.tx.send(Message::Stop);
        // A panicking job already ended the process through the panic hook.
        let _ = self.thread.join();
    }
}

impl StoreHandle {
    /// Called on the writer after a job that may have removed tracks. Return false to unsubscribe.
    pub fn on_tracks_deleted(&self, notify: impl FnMut() -> bool + Send + 'static) -> Result<()> {
        self.tx
            .send(Message::OnDeletion(Box::new(notify)))
            .map_err(|_| anyhow!("store thread stopped"))
    }

    pub fn snapshot_revision(&self) -> u64 {
        self.snapshots.load(Ordering::Acquire)
    }

    /// Queues `job` without waiting for it; a failure inside is the job's to report.
    pub fn submit(&self, job: impl FnOnce(&mut Connection) + Send + 'static) -> Result<()> {
        self.tx
            .send(Message::Run(Box::new(move |writer| writer.run(job))))
            .map_err(|_| anyhow!("store thread stopped"))
    }

    /// Waits for the job and publication of its committed changes.
    pub fn call<R: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Connection) -> R + Send + 'static,
    ) -> Result<R> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let job: Job = Box::new(move |writer| {
            let _ = reply_tx.send(writer.run(job));
        });
        self.tx.send(Message::Run(job)).map_err(|_| anyhow!("store thread stopped"))?;
        reply_rx.recv().map_err(|_| anyhow!("store thread stopped"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO: &[&str] = &["CREATE TABLE a(x)", "CREATE TABLE b(y)"];

    fn version(conn: &Connection) -> u32 {
        conn.pragma_query_value(None, "user_version", |row| row.get(0)).unwrap()
    }

    fn has_table(conn: &Connection, name: &str) -> bool {
        conn.query_row("SELECT count(*) FROM sqlite_master WHERE name = ?1", [name], |row| {
            row.get::<_, u32>(0)
        })
        .unwrap()
            == 1
    }

    #[test]
    fn close_does_not_wait_for_other_handles() {
        let store = Store::spawn(Connection::open_in_memory().unwrap()).unwrap();
        let leaked = store.handle();
        store.close();
        assert!(leaked.call(|_| ()).is_err());
    }

    #[test]
    fn submitted_jobs_run_before_later_calls() {
        let store = Store::spawn(Connection::open_in_memory().unwrap()).unwrap();
        let handle = store.handle();
        handle.submit(|conn| conn.execute_batch("CREATE TABLE a(x)").unwrap()).unwrap();
        assert!(handle.call(|conn| has_table(conn, "a")).unwrap());
        store.close();
    }

    #[test]
    fn open_non_sqlite_file_names_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.db");
        std::fs::write(&path, vec![b'x'; 4096]).unwrap();
        let err = open(&path).unwrap_err();
        assert!(format!("{err:#}").contains(&path.display().to_string()), "{err:#}");
    }

    #[test]
    fn migrates_empty_db() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, TWO).unwrap();
        assert_eq!(version(&conn), 2);
        assert!(has_table(&conn, "a") && has_table(&conn, "b"));
    }

    #[test]
    fn migrates_older_db() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &TWO[..1]).unwrap();
        migrate(&mut conn, TWO).unwrap();
        assert_eq!(version(&conn), 2);
        assert!(has_table(&conn, "b"));
    }

    #[test]
    fn refuses_newer_db() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", 5).unwrap();
        let err = migrate(&mut conn, TWO).unwrap_err();
        assert!(format!("{err:#}").contains("newer"));
    }

    #[test]
    fn failed_migration_keeps_previous_version() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn, &["CREATE TABLE a(x)", "INVALID SQL"]).unwrap_err();
        assert_eq!(version(&conn), 1);
        assert!(has_table(&conn, "a"));
    }
    #[test]
    fn track_deletions_notify_all_live_consumers_after_commit() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(
            "CREATE TABLE tracks(id INTEGER PRIMARY KEY); INSERT INTO tracks VALUES (1),(2),(3);",
        )?;
        let store = Store::spawn(db)?;
        let handle = store.handle();
        let (tx, rx) = mpsc::channel();
        for keep in [false, true] {
            let tx = tx.clone();
            handle.on_tracks_deleted(move || tx.send(keep).is_ok() && keep)?;
        }
        handle.call(|db| db.execute_batch("BEGIN; DELETE FROM tracks WHERE id=1; ROLLBACK;"))??;
        handle.call(|db| db.execute_batch("DELETE FROM tracks WHERE id<3"))??;
        handle.call(|db| db.execute_batch("DELETE FROM tracks WHERE id=3"))??;
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [false, true, true]);
        store.close();
        Ok(())
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod fixture;
