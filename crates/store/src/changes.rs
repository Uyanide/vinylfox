//! Coalesced invalidations on the writer. A hook fires inside SQLite, so consumers
//! only hear from us after the job and always read the resulting state themselves.

use rusqlite::{Connection, hooks::Action};
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

const DELETIONS: u8 = 1;
const SNAPSHOTS: u8 = 2;

#[derive(Default)]
pub(super) struct Changes {
    pending: Arc<AtomicU8>,
    committed: Arc<AtomicU8>,
    pub listeners: Vec<Box<dyn FnMut() -> bool + Send>>,
}

impl Changes {
    pub fn install(conn: &mut Connection) -> rusqlite::Result<Self> {
        let changes = Self::default();
        let pending = changes.pending.clone();
        #[expect(clippy::disallowed_methods, reason = "the writer's single update hook")]
        conn.update_hook(Some(move |action, db: &str, table: &str, _| {
            if db != "main" {
                return;
            }
            let flag = match (action, table) {
                (Action::SQLITE_DELETE, "tracks") => DELETIONS,
                (Action::SQLITE_UPDATE, "track_refs") => SNAPSHOTS,
                _ => return,
            };
            pending.fetch_or(flag, Ordering::Relaxed);
        }))?;
        let pending = changes.pending.clone();
        #[expect(clippy::disallowed_methods, reason = "the writer's single rollback hook")]
        conn.rollback_hook(Some(move || pending.store(0, Ordering::Relaxed)))?;
        let pending = changes.pending.clone();
        let committed = changes.committed.clone();
        // One job may commit several transactions and then roll back its last one.
        #[expect(clippy::disallowed_methods, reason = "the writer's single commit hook")]
        conn.commit_hook(Some(move || {
            committed.fetch_or(pending.swap(0, Ordering::Relaxed), Ordering::Relaxed);
            false
        }))?;
        Ok(changes)
    }

    pub fn publish(&mut self, snapshots: &std::sync::atomic::AtomicU64) {
        let flags = self.committed.swap(0, Ordering::Relaxed);
        if flags & SNAPSHOTS != 0 {
            snapshots.fetch_add(1, Ordering::Release);
        }
        if flags & DELETIONS != 0 {
            self.listeners.retain_mut(|notify| notify());
        }
    }
}
