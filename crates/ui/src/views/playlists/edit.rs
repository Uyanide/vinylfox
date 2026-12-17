use super::*;
use std::time::Duration;

/// How long the move keys rest before the moves they made are written.
///
/// Longer than a held key's repeat interval, so a held key makes one write.
pub(super) const MOVE_SETTLE: Duration = Duration::from_millis(250);

/// The moves of one entry shown and not yet written.
#[derive(Debug, Clone, Copy)]
pub(super) struct Pending {
    entry: EntryId,
    /// Where it is in the playlist as written, and where it is shown.
    from: usize,
    to: usize,
    /// When it got to `to`.
    at: Instant,
}

impl PlaylistsPage {
    pub fn edit_started(&mut self, id: PlaylistId) {
        self.edits.push(id);
        if self.asked == Some(id) {
            self.entries_seq += 1;
        }
    }

    pub fn edit_finished(&mut self, id: PlaylistId) {
        if let Some(at) = self.edits.iter().position(|&editing| editing == id) {
            self.edits.swap_remove(at);
        }
        if self.asked == Some(id) {
            self.entries_stale = true;
        }
    }

    /// The write of the moves shown, once the move keys have rested for `MOVE_SETTLE`, or
    /// at once when `now` is `None`.
    pub fn settle(&mut self, now: Option<Instant>) -> Option<Command> {
        let Pending { entry, from, to, at } = self.pending?;
        if now.is_some_and(|now| now < at + MOVE_SETTLE) {
            return None;
        }
        self.pending = None;
        let id = self.current_entries().map(|shown| shown.id)?;
        (from != to).then_some(Command::MoveEntry { id, entry, to })
    }

    pub(super) fn remove(&mut self, id: PlaylistId, entry: EntryId) -> Outcome {
        if self.removed {
            return Outcome::Ignored;
        }
        self.removed = true;
        Outcome::Run(Command::RemoveEntry { id, entry })
    }

    /// Swaps the shown entry at `from` with its neighbor at `to`, to be written once the
    /// move keys rest.
    pub(super) fn shift(&mut self, from: usize, to: usize, now: Instant) -> Outcome {
        if self.removed {
            return Outcome::Ignored;
        }
        let Some(shown) = self.shown.as_mut() else { return Outcome::Ignored };
        shown.entries.swap(from, to);
        let entry = shown.entries[to].id;
        // The keys between moves settle them, so the pending moves are this entry's.
        let from = self.pending.map_or(from, |pending| pending.from);
        self.pending = Some(Pending { entry, from, to, at: now });
        self.entries.select(to);
        Outcome::Redraw
    }
}
