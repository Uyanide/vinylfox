use crate::{index, refs::drop_dangling};
use anyhow::Result;
use rusqlite::Transaction;

/// Deletes refs nothing points at, then the lost library tracks they kept.
pub fn release(tx: &Transaction<'_>) -> Result<()> {
    drop_dangling(tx)?;
    index::drop_unreferenced(tx)
}
