//! A queue as plain data, for saving and restoring.

use std::collections::HashSet;

use provider::TrackRef;

use super::{EntryId, Repeat, SourceEntry};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueState {
    pub entries: Vec<SourceEntry>,
    pub cursor: Option<usize>,
    pub detached: bool,
    pub current: Option<Current>,
    /// Play order, top first; ids are dealt anew on restore.
    pub stack: Vec<TrackRef>,
    pub repeat: Repeat,
    /// `Some` while shuffle is on.
    pub deck: Option<DeckState>,
    /// Source entries left out of this pass.
    pub skipped: Vec<EntryId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Current {
    pub track: TrackRef,
    /// `None` when it came from the stack.
    pub entry: Option<EntryId>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeckState {
    pub order: Vec<EntryId>,
    pub cursor: Option<usize>,
    pub detached: bool,
}

/// Which saved lists changed since the last `Queue::take_changes`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Changes {
    pub entries: bool,
    pub stack: bool,
    pub deck: bool,
    pub skipped: bool,
}

/// `cursor` over `len` entries, or none when it points past them; a detached cursor may sit
/// right after the last entry.
pub(super) fn valid_cursor(
    cursor: Option<usize>,
    detached: bool,
    len: usize,
) -> (Option<usize>, bool) {
    match cursor {
        Some(at) if at < len || (detached && at == len) => (Some(at), detached),
        Some(_) => {
            tracing::warn!("saved queue cursor {cursor:?} is out of range; reset");
            (None, false)
        }
        None => (None, false),
    }
}

/// Whether `order` holds each of `ids` exactly once.
pub(super) fn is_permutation(order: &[EntryId], ids: &[EntryId]) -> bool {
    let seen: HashSet<EntryId> = order.iter().copied().collect();
    order.len() == ids.len() && seen.len() == ids.len() && ids.iter().all(|id| seen.contains(id))
}

/// Whether no two entries share an id.
pub(super) fn ids_unique(entries: &[SourceEntry]) -> bool {
    let ids: HashSet<EntryId> = entries.iter().map(|entry| entry.id).collect();
    ids.len() == entries.len()
}
