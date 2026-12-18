//! Next-Up: tracks queued by hand, played before the source; last in, first out.

use provider::TrackRef;

use super::retarget;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StackId(pub(super) u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackEntry {
    pub id: StackId,
    pub track: TrackRef,
}

#[derive(Debug, Default)]
pub(super) struct Stack {
    /// Play order: the top comes first.
    entries: Vec<StackEntry>,
    next_id: u64,
}

impl Stack {
    /// A stack holding `tracks` in play order, top first.
    pub fn from_tracks(tracks: Vec<TrackRef>) -> Self {
        let mut stack = Self::default();
        for track in tracks.into_iter().rev() {
            stack.push(track);
        }
        stack
    }

    /// An id no entry has, for a track that left the stack.
    pub fn fresh_id(&mut self) -> StackId {
        let id = StackId(self.next_id);
        self.next_id += 1;
        id
    }

    pub fn push(&mut self, track: TrackRef) -> StackId {
        let id = self.fresh_id();
        self.entries.insert(0, StackEntry { id, track });
        id
    }

    pub fn top(&self) -> Option<&StackEntry> {
        self.entries.first()
    }

    pub fn remove(&mut self, id: StackId) -> Option<StackEntry> {
        let at = self.entries.iter().position(|entry| entry.id == id)?;
        Some(self.entries.remove(at))
    }

    /// Moves `id` to play order index `to`, clamped to the end.
    pub fn move_to(&mut self, id: StackId, to: usize) -> bool {
        let Some(entry) = self.remove(id) else { return false };
        let to = to.min(self.entries.len());
        self.entries.insert(to, entry);
        true
    }

    pub fn entries(&self) -> &[StackEntry] {
        &self.entries
    }

    /// Whether any entry named `from`.
    pub fn retarget(&mut self, from: &TrackRef, to: &TrackRef) -> bool {
        retarget(self.entries.iter_mut().map(|entry| &mut entry.track), from, to)
    }

    /// Empties the stack; ids already given out are not given again.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}
