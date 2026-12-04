//! SQLite store: one write connection, schema migrations keyed by `user_version`.

use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;

use crate::consts::DB_BUSY_TIMEOUT;

/// Index `i` migrates `user_version` `i` to `i + 1`; append only, never edit.
pub const MIGRATIONS: &[&str] = &[];

/// Opens the single write connection and brings the schema up to date.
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

/// Each migration commits with its version bump, so a failure keeps the last good version.
pub fn migrate(conn: &mut Connection, migrations: &[&str]) -> Result<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let current = usize::try_from(current).context("negative database version")?;
    if current > migrations.len() {
        bail!(
            "database version {current} is newer than this vinylfox supports ({})",
            migrations.len()
        );
    }
    for (index, sql) in migrations.iter().enumerate().skip(current) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql).with_context(|| format!("migration {} failed", index + 1))?;
        tx.pragma_update(None, "user_version", i64::try_from(index + 1)?)?;
        tx.commit()?;
    }
    Ok(())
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
    fn open_non_sqlite_file_names_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vinylfox.db");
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
}
