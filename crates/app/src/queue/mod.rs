//! What plays next: a play source in order, repeat modes and the Next-Up stack.
//!
//! Pure state: a `Pick` says what would play, `advance_to` commits it once it starts.

mod stack;

use provider::TrackRef;

use stack::Stack;
pub use stack::{StackEntry, StackId};

/// Names an entry within its source; given by the source's owner, so duplicates of a track
/// stay apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntryId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceEntry {
    pub id: EntryId,
    pub track: TrackRef,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Repeat {
    /// Sequential: stops after the last entry.
    #[default]
    Off,
    All,
    /// A track's natural end plays it again; manual next moves on as under `All`.
    One,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Source(EntryId),
    Stack(StackId),
    /// The current pick again.
    Again,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub origin: Origin,
    pub track: TrackRef,
}

#[derive(Debug, Default)]
pub struct Queue {
    entries: Vec<SourceEntry>,
    /// Source index of the last committed source entry.
    cursor: Option<usize>,
    current: Option<Pick>,
    stack: Stack,
    repeat: Repeat,
    shuffle: bool,
}

impl Queue {
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds to a new source; the stack is kept. Returns the pick to play: `start`, or the
    /// first entry.
    pub fn replace(&mut self, entries: Vec<SourceEntry>, start: Option<EntryId>) -> Option<Pick> {
        self.entries = entries;
        self.cursor = None;
        match start {
            Some(id) => self.pick(id),
            None => self.entries.first().map(source_pick),
        }
    }

    /// The pick for an entry of the current source chosen directly.
    pub fn pick(&mut self, id: EntryId) -> Option<Pick> {
        self.entries.iter().find(|entry| entry.id == id).map(source_pick)
    }

    /// What follows when the current track ends; stable until the queue changes.
    pub fn upcoming(&mut self) -> Option<Pick> {
        if self.repeat == Repeat::One
            && let Some(current) = &self.current
        {
            return Some(Pick { origin: Origin::Again, track: current.track.clone() });
        }
        self.manual_next()
    }

    pub fn manual_next(&mut self) -> Option<Pick> {
        if let Some(top) = self.stack.top() {
            return Some(Pick { origin: Origin::Stack(top.id), track: top.track.clone() });
        }
        let next = match self.cursor {
            None => 0,
            Some(at) if at + 1 < self.entries.len() => at + 1,
            Some(_) if self.repeat != Repeat::Off => 0,
            Some(_) => return None,
        };
        self.entries.get(next).map(source_pick)
    }

    /// The previous source entry; from a stack track, the source entry played before it.
    ///
    /// At the first entry, sequential replays the current pick; the repeat modes wrap.
    pub fn prev(&mut self) -> Option<Pick> {
        let current = self.current.as_ref()?;
        let again = Pick { origin: Origin::Again, track: current.track.clone() };
        let Some(at) = self.cursor else { return Some(again) };
        let at = match current.origin {
            Origin::Stack(_) => at,
            _ if at > 0 => at - 1,
            _ if self.repeat != Repeat::Off => self.entries.len() - 1,
            _ => return Some(again),
        };
        self.entries.get(at).map(source_pick)
    }

    /// Commits `pick` as the current one; `false` when its entry is gone.
    pub fn advance_to(&mut self, pick: &Pick) -> bool {
        match pick.origin {
            Origin::Source(id) => {
                let Some(at) = self.entries.iter().position(|entry| entry.id == id) else {
                    return false;
                };
                self.cursor = Some(at);
            }
            Origin::Stack(id) => {
                if self.stack.remove(id).is_none() {
                    return false;
                }
            }
            Origin::Again => return self.current.is_some(),
        }
        self.current = Some(pick.clone());
        true
    }

    pub fn current(&self) -> Option<&Pick> {
        self.current.as_ref()
    }

    pub fn push_next(&mut self, track: TrackRef) -> StackId {
        self.stack.push(track)
    }

    pub fn remove_next(&mut self, id: StackId) -> bool {
        self.stack.remove(id).is_some()
    }

    /// Moves a stack entry to play order index `to` (0 plays first).
    pub fn move_next(&mut self, id: StackId, to: usize) -> bool {
        self.stack.move_to(id, to)
    }

    /// The stack in play order, top first.
    pub fn stack(&self) -> &[StackEntry] {
        self.stack.entries()
    }

    pub fn set_repeat(&mut self, repeat: Repeat) {
        self.repeat = repeat;
    }

    pub fn set_shuffle(&mut self, on: bool) {
        self.shuffle = on;
    }

    /// Source and stack entries together.
    pub fn len(&self) -> usize {
        self.entries.len() + self.stack.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn source_pick(entry: &SourceEntry) -> Pick {
    Pick { origin: Origin::Source(entry.id), track: entry.track.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: u64) -> TrackRef {
        TrackRef { provider: "test".into(), id: id.to_string() }
    }

    fn entries(n: u64) -> Vec<SourceEntry> {
        (1..=n).map(|id| SourceEntry { id: EntryId(id), track: track(id) }).collect()
    }

    /// A queue over entries `1..=n`, playing entry 1.
    fn playing(n: u64) -> Queue {
        let mut queue = Queue::new();
        let first = queue.replace(entries(n), None).unwrap();
        assert!(queue.advance_to(&first));
        queue
    }

    /// Commits `pick` as a `Started` would, returning its origin.
    fn play(queue: &mut Queue, pick: Option<Pick>) -> Option<Origin> {
        let pick = pick?;
        assert!(queue.advance_to(&pick));
        Some(pick.origin)
    }

    fn source(id: u64) -> Option<Origin> {
        Some(Origin::Source(EntryId(id)))
    }

    #[test]
    fn sequential_stops_at_the_end() {
        let mut queue = playing(3);
        let next = queue.upcoming();
        assert_eq!(play(&mut queue, next), source(2));
        let next = queue.manual_next();
        assert_eq!(play(&mut queue, next), source(3));
        assert_eq!(queue.upcoming(), None);
        assert_eq!(queue.manual_next(), None);
    }

    #[test]
    fn repeat_all_wraps() {
        let mut queue = playing(3);
        queue.set_repeat(Repeat::All);
        let prev = queue.prev();
        assert_eq!(play(&mut queue, prev), source(3));
        assert_eq!(queue.upcoming().map(|pick| pick.origin), source(1));
        assert_eq!(queue.manual_next().map(|pick| pick.origin), source(1));
    }

    #[test]
    fn prev_at_first_entry_replays_it() {
        let mut queue = playing(3);
        assert_eq!(queue.prev().map(|pick| pick.origin), Some(Origin::Again));
    }

    #[test]
    fn repeat_one_repeats_on_natural_end_only() {
        let mut queue = playing(3);
        queue.set_repeat(Repeat::One);
        let pick = queue.upcoming().unwrap();
        assert_eq!((pick.origin, &pick.track), (Origin::Again, &track(1)));
        assert_eq!(play(&mut queue, Some(pick)), Some(Origin::Again));
        assert_eq!(queue.current().map(|pick| pick.origin), source(1));
        let last = queue.pick(EntryId(3));
        play(&mut queue, last);
        assert_eq!(queue.manual_next().map(|pick| pick.origin), source(1));
    }

    #[test]
    fn empty_source_has_no_next() {
        let mut queue = Queue::new();
        assert_eq!(queue.replace(Vec::new(), None), None);
        for repeat in [Repeat::Off, Repeat::All, Repeat::One] {
            queue.set_repeat(repeat);
            assert_eq!(queue.upcoming(), None);
            assert_eq!(queue.manual_next(), None);
            assert_eq!(queue.prev(), None);
        }
    }

    #[test]
    fn stack_is_lifo() {
        let mut queue = playing(2);
        let a = queue.push_next(track(10));
        let b = queue.push_next(track(11));
        let next = queue.upcoming();
        assert_eq!(play(&mut queue, next), Some(Origin::Stack(b)));
        let next = queue.upcoming();
        assert_eq!(play(&mut queue, next), Some(Origin::Stack(a)));
        assert_eq!(queue.upcoming().map(|pick| pick.origin), source(2));
    }

    #[test]
    fn stack_pops_when_started() {
        let mut queue = playing(2);
        queue.push_next(track(10));
        let b = queue.push_next(track(11));
        assert_eq!(queue.upcoming().map(|pick| pick.origin), Some(Origin::Stack(b)));
        let next = queue.upcoming();
        assert_eq!(next.as_ref().map(|pick| pick.origin), Some(Origin::Stack(b)));
        assert_eq!(queue.stack().len(), 2);
        play(&mut queue, next);
        assert_eq!(queue.stack().len(), 1);
    }

    #[test]
    fn stack_wins_over_source_and_shuffle_toggle() {
        let mut queue = playing(5);
        queue.set_shuffle(true);
        let a = queue.push_next(track(10));
        queue.set_shuffle(false);
        assert_eq!(queue.upcoming().map(|pick| pick.origin), Some(Origin::Stack(a)));
        queue.set_shuffle(true);
        assert_eq!(queue.manual_next().map(|pick| pick.origin), Some(Origin::Stack(a)));
    }

    #[test]
    fn repeat_one_keeps_stack_for_manual_next() {
        let mut queue = playing(2);
        queue.set_repeat(Repeat::One);
        let a = queue.push_next(track(10));
        assert_eq!(queue.upcoming().map(|pick| pick.origin), Some(Origin::Again));
        assert_eq!(queue.manual_next().map(|pick| pick.origin), Some(Origin::Stack(a)));
    }

    #[test]
    fn prev_from_stack_replays_cursor_entry() {
        let mut queue = playing(3);
        let next = queue.upcoming();
        play(&mut queue, next);
        let x = queue.push_next(track(10));
        let next = queue.upcoming();
        assert_eq!(play(&mut queue, next), Some(Origin::Stack(x)));
        assert_eq!(queue.prev().map(|pick| pick.origin), source(2));
    }

    #[test]
    fn replace_keeps_stack() {
        let mut queue = playing(2);
        let a = queue.push_next(track(10));
        let b = queue.push_next(track(10));
        let c = queue.push_next(track(12));
        let ids = |queue: &Queue| queue.stack().iter().map(|entry| entry.id).collect::<Vec<_>>();
        assert_eq!(ids(&queue), [c, b, a], "duplicates are separate entries");
        assert!(queue.move_next(a, 0));
        assert!(queue.remove_next(b));
        assert!(!queue.remove_next(b));
        assert_eq!(ids(&queue), [a, c]);
        let start = queue.replace(entries(4), Some(EntryId(3)));
        assert_eq!(start.map(|pick| pick.origin), source(3));
        assert_eq!(ids(&queue), [a, c]);
    }
}
