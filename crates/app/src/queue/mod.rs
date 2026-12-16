//! What plays next: a play source in order, repeat modes and the Next-Up stack.
//!
//! Pure state: a `Pick` says what would play, `advance_to` makes it current: a choice as it
//! is made, a track playback moved on to by itself once it starts.

mod deck;
mod stack;
mod state;

use std::collections::{HashMap, HashSet};

use provider::TrackRef;

use deck::{Deck, Slot};
use stack::Stack;
pub use stack::{StackEntry, StackId};
pub use state::{Changes, Current, DeckState, QueueState};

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
    /// Where in the shuffle deck: the same entry can sit both behind and ahead of the cursor
    /// across a reshuffle.
    slot: Option<Slot>,
    /// Starts the next pass over the source, which skips nothing.
    new_pass: bool,
}

/// Why a source entry is left out of a pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LeftOut {
    /// The user's choice; saved with the queue.
    Skipped,
    /// It could not play; a new pass, or picking it, tries it again.
    Failed,
}

#[derive(Debug)]
pub struct Queue {
    entries: Vec<SourceEntry>,
    /// Source index of each entry, rebuilt whenever `entries` changes.
    index: HashMap<EntryId, usize>,
    /// Source index of the last committed source entry.
    cursor: Option<usize>,
    /// That entry was removed; `cursor` is where the rest resumes.
    detached: bool,
    current: Option<Pick>,
    stack: Stack,
    repeat: Repeat,
    /// `Some` while shuffle is on.
    deck: Option<Deck>,
    /// Source entries left out of this pass: next, prev and `ahead` pass over them.
    left_out: HashMap<EntryId, LeftOut>,
    /// Source entries that failed as the opening of the next pass, before it began; they are
    /// left out of it.
    ///
    /// They hold only while the queue stands where it was when they failed: any other commit
    /// or change to what the next pass is drops them, so it tries them again.
    failed_next: HashSet<EntryId>,
    rng: fastrand::Rng,
    changes: Changes,
}

impl Queue {
    pub fn new(rng: fastrand::Rng) -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
            cursor: None,
            detached: false,
            current: None,
            stack: Stack::default(),
            repeat: Repeat::default(),
            deck: None,
            left_out: HashMap::new(),
            failed_next: HashSet::new(),
            rng,
            changes: Changes::default(),
        }
    }

    /// Takes a saved queue; an invalid part falls back to its default and counts as changed,
    /// so the next save replaces it.
    ///
    /// Duplicate entry ids drop the source; a deck that is not a permutation of the entries
    /// is dealt anew, opening with the current entry.
    pub fn restore(state: QueueState, mut rng: fastrand::Rng) -> Self {
        let QueueState { mut entries, cursor, detached, current, stack, repeat, deck, skipped } =
            state;
        let mut changes = Changes::default();
        if !state::ids_unique(&entries) {
            tracing::warn!("saved queue has duplicate entry ids; source dropped");
            entries.clear();
            changes.entries = true;
        }
        let (cursor, detached) = state::valid_cursor(cursor, detached, entries.len());
        let mut stack = Stack::from_tracks(stack);
        let current = current.map(|current| {
            let origin = match current.entry {
                Some(id) => Origin::Source(id),
                None => Origin::Stack(stack.fresh_id()),
            };
            Pick { origin, track: current.track, slot: None, new_pass: false }
        });
        let ids: Vec<EntryId> = entries.iter().map(|entry| entry.id).collect();
        let deck = deck.map(|deck| {
            if state::is_permutation(&deck.order, &ids) {
                return Deck::restore(deck);
            }
            tracing::warn!("saved shuffle deck does not match the source; dealt anew");
            changes.deck = true;
            let first = current.as_ref().and_then(|pick| match pick.origin {
                Origin::Source(id) => Some(id),
                _ => None,
            });
            Deck::new(ids, first, current.is_some(), &mut rng)
        });
        let index = index_of(&entries);
        let left_out = skipped
            .into_iter()
            .filter(|id| index.contains_key(id))
            .map(|id| (id, LeftOut::Skipped))
            .collect();
        let mut queue = Self {
            entries,
            index,
            cursor,
            detached,
            current,
            stack,
            repeat,
            deck,
            left_out,
            failed_next: HashSet::new(),
            rng,
            changes,
        };
        queue.deal_ahead();
        queue
    }

    /// Counts every list as changed, so the next save writes them all.
    pub fn mark_all_changed(&mut self) {
        self.changes = Changes { entries: true, stack: true, deck: true, skipped: true };
    }

    pub fn state(&self) -> QueueState {
        let current = self.current.as_ref().map(|pick| Current {
            track: pick.track.clone(),
            entry: match pick.origin {
                Origin::Source(id) => Some(id),
                Origin::Stack(_) | Origin::Again => None,
            },
        });
        QueueState {
            entries: self.entries.clone(),
            cursor: self.cursor,
            detached: self.detached,
            current,
            stack: self.stack.entries().iter().map(|entry| entry.track.clone()).collect(),
            repeat: self.repeat,
            deck: self.deck.as_ref().map(Deck::state),
            skipped: self.left_out_for(LeftOut::Skipped).collect(),
        }
    }

    pub fn take_changes(&mut self) -> Changes {
        std::mem::take(&mut self.changes)
    }

    pub fn peek_changes(&self) -> Changes {
        self.changes
    }

    /// The current track as a pick to load again.
    pub fn resume_pick(&self) -> Option<Pick> {
        self.current.as_ref().map(again)
    }

    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    pub fn shuffle(&self) -> bool {
        self.deck.is_some()
    }

    /// Points every entry, stack entry and the current track naming `from` at `to`; failures
    /// of those entries no longer hold, as they name another file now.
    pub fn retarget(&mut self, from: &TrackRef, to: &TrackRef) {
        for entry in self.entries.iter().filter(|entry| entry.track == *from) {
            if self.left_out.get(&entry.id) == Some(&LeftOut::Failed) {
                self.left_out.remove(&entry.id);
            }
            self.failed_next.remove(&entry.id);
        }
        let tracks = self.entries.iter_mut().map(|entry| &mut entry.track);
        self.changes.entries |= retarget(tracks, from, to);
        self.changes.stack |= self.stack.retarget(from, to);
        retarget(self.current.as_mut().map(|current| &mut current.track), from, to);
    }

    /// Binds to a new source; the stack is kept. Returns the pick to play: `start`, else the
    /// first entry of the source or, under shuffle, of the deck.
    ///
    /// Without a pick (no entries, or `start` is not among them), nothing is current.
    pub fn replace(&mut self, entries: Vec<SourceEntry>, start: Option<EntryId>) -> Option<Pick> {
        self.index = index_of(&entries);
        self.entries = entries;
        self.cursor = None;
        self.detached = false;
        self.changes.entries = true;
        self.clear_left_out();
        if self.deck.is_some() {
            self.deck = Some(Deck::new(self.ids(), start, false, &mut self.rng));
            self.changes.deck = true;
        }
        let pick = match start {
            Some(id) if !self.index.contains_key(&id) => None,
            _ if self.deck.is_some() => self.deck_pick(Deck::next),
            Some(id) => self.pick(id),
            None => self.entries.first().map(source_pick),
        };
        if pick.is_none() {
            self.current = None;
        }
        self.deal_ahead();
        pick
    }

    /// The pick for an entry of the current source chosen directly; under shuffle, it moves
    /// to the cursor and the unplayed rest is reshuffled.
    ///
    /// A skipped or failed entry is left out no more.
    pub fn pick(&mut self, id: EntryId) -> Option<Pick> {
        let mut pick = source_pick(self.entry(id)?);
        let was = self.left_out.remove(&id);
        self.changes.skipped |= was == Some(LeftOut::Skipped);
        self.failed_next.remove(&id);
        if let Some(deck) = &mut self.deck {
            pick.slot = deck.pick(id, &mut self.rng);
            self.changes.deck = true;
        }
        self.deal_ahead();
        Some(pick)
    }

    /// Leaves source entry `id` out of this pass; `false` when it is not in the source.
    pub fn skip(&mut self, id: EntryId) -> bool {
        if !self.index.contains_key(&id) {
            return false;
        }
        let was = self.left_out.insert(id, LeftOut::Skipped);
        self.changes.skipped |= was != Some(LeftOut::Skipped);
        true
    }

    /// Leaves `pick`, chosen to follow the current one, out of play as failed without making
    /// it current: a stack entry leaves the stack, a source entry its pass.
    pub fn pass_over(&mut self, pick: &Pick) {
        match pick.origin {
            Origin::Source(id) if pick.new_pass => {
                self.failed_next.insert(id);
            }
            Origin::Source(id) => self.fail(id),
            Origin::Stack(id) => {
                self.remove_next(id);
            }
            Origin::Again => {}
        }
    }

    /// The current pick could not play: a source entry is left out of this pass as failed.
    pub fn current_failed(&mut self) {
        if let Some(Pick { origin: Origin::Source(id), .. }) = self.current {
            self.fail(id);
        }
    }

    /// The current pick plays: a failure of its entry no longer holds.
    pub fn current_plays(&mut self) {
        let Some(Pick { origin: Origin::Source(id), .. }) = self.current else { return };
        if self.left_out.get(&id) == Some(&LeftOut::Failed) {
            self.left_out.remove(&id);
        }
        self.failed_next.remove(&id);
    }

    /// Lets the next pass try the entries that failed as its opening again, e.g. once every
    /// entry failed and nothing else is left to try.
    pub fn retry_next_pass(&mut self) {
        self.failed_next.clear();
    }

    /// Whether source entry `id` could not play, in this pass or as the next one's opening.
    pub fn failed(&self, id: EntryId) -> bool {
        self.left_out.get(&id) == Some(&LeftOut::Failed) || self.failed_next.contains(&id)
    }

    /// What follows when the current track ends; stable until the queue changes.
    pub fn upcoming(&mut self) -> Option<Pick> {
        if self.repeat == Repeat::One
            && let Some(current) = &self.current
        {
            return Some(again(current));
        }
        self.manual_next()
    }

    pub fn manual_next(&mut self) -> Option<Pick> {
        if let Some(top) = self.stack.top() {
            return Some(Pick {
                origin: Origin::Stack(top.id),
                track: top.track.clone(),
                slot: None,
                new_pass: false,
            });
        }
        if self.deck.is_some() {
            return self.deck_pick(Deck::next);
        }
        let from = self.cursor.map_or(0, |at| if self.detached { at } else { at + 1 });
        let kept = (from..self.entries.len()).find(|&at| !self.is_left_out(at));
        match kept {
            Some(at) => Some(source_pick(&self.entries[at])),
            None if self.cursor.is_some() && self.repeat != Repeat::Off => {
                let first =
                    self.entries.iter().find(|entry| !self.failed_next.contains(&entry.id))?;
                Some(Pick { new_pass: true, ..source_pick(first) })
            }
            None => None,
        }
    }

    /// The previous source entry; from a stack track, the source entry played before it.
    ///
    /// At the first entry, sequential and shuffle replay the current pick; repeat wraps.
    pub fn prev(&mut self) -> Option<Pick> {
        let current = self.current.as_ref()?;
        let again = again(current);
        let from_stack = matches!(current.origin, Origin::Stack(_));
        if self.deck.is_some() {
            if from_stack {
                return self.deck_pick(|deck, _, _, _| deck.current()).or(Some(again));
            }
            return self.deck_pick(|deck, _, left_out, _| deck.prev(left_out)).or(Some(again));
        }
        let Some(at) = self.cursor else { return Some(again) };
        let back = |from: usize| (0..=from).rev().find(|&at| !self.is_left_out(at));
        let at = match at {
            _ if from_stack && self.detached => return Some(again),
            _ if from_stack => Some(at),
            _ => at.checked_sub(1).and_then(back),
        };
        let wrap = || match self.entries.len() {
            0 => None,
            len if self.repeat != Repeat::Off => back(len - 1),
            _ => None,
        };
        match at.or_else(wrap) {
            Some(at) => Some(source_pick(&self.entries[at])),
            None => Some(again),
        }
    }

    /// Commits `pick` as the current one; `false` when its entry is gone.
    pub fn advance_to(&mut self, pick: &Pick) -> bool {
        match pick.origin {
            Origin::Source(id) => {
                let Some(&at) = self.index.get(&id) else { return false };
                if let Some(deck) = &mut self.deck {
                    let generation = deck.generation();
                    if !deck.commit(pick.slot, id) {
                        return false;
                    }
                    self.changes.deck |= deck.generation() != generation;
                }
                self.cursor = Some(at);
                self.detached = false;
                let failed = std::mem::take(&mut self.failed_next);
                if pick.new_pass {
                    self.clear_left_out();
                    self.left_out = failed.into_iter().map(|id| (id, LeftOut::Failed)).collect();
                }
                self.deal_ahead();
            }
            Origin::Stack(id) => {
                if self.stack.remove(id).is_none() {
                    return false;
                }
                self.changes.stack = true;
                self.failed_next.clear();
            }
            Origin::Again => return self.current.is_some(),
        }
        self.current = Some(pick.clone());
        true
    }

    /// Drops the source, the stack and the current track; repeat and shuffle stay.
    pub fn clear(&mut self) {
        self.replace(Vec::new(), None);
        self.changes.stack |= self.stack.len() > 0;
        self.stack.clear();
    }

    pub fn current(&self) -> Option<&Pick> {
        self.current.as_ref()
    }

    pub fn push_next(&mut self, track: TrackRef) -> StackId {
        self.changes.stack = true;
        self.stack.push(track)
    }

    pub fn remove_next(&mut self, id: StackId) -> bool {
        let removed = self.stack.remove(id).is_some();
        self.changes.stack |= removed;
        removed
    }

    /// Moves a stack entry to play order index `to` (0 plays first).
    pub fn move_next(&mut self, id: StackId, to: usize) -> bool {
        let moved = self.stack.move_to(id, to);
        self.changes.stack |= moved;
        moved
    }

    /// The stack in play order, top first.
    pub fn stack(&self) -> &[StackEntry] {
        self.stack.entries()
    }

    pub fn set_repeat(&mut self, repeat: Repeat) {
        if repeat != self.repeat {
            self.failed_next.clear();
        }
        self.repeat = repeat;
    }

    /// Turning shuffle on deals a deck that opens with the current source entry; turning it
    /// off goes on in source order after that entry.
    pub fn set_shuffle(&mut self, on: bool) {
        if on == self.deck.is_some() {
            return;
        }
        self.changes.deck = true;
        // A new pass starts at the current entry, in the new order's terms.
        self.deck = on.then(|| {
            let current = self.cursor.filter(|_| !self.detached).map(|at| self.entries[at].id);
            Deck::new(self.ids(), current, true, &mut self.rng)
        });
        self.clear_left_out();
        self.deal_ahead();
    }

    fn ids(&self) -> Vec<EntryId> {
        self.entries.iter().map(|entry| entry.id).collect()
    }

    /// Whether the entry at source index `at` is left out of this pass.
    fn is_left_out(&self, at: usize) -> bool {
        self.left_out.contains_key(&self.entries[at].id)
    }

    fn fail(&mut self, id: EntryId) {
        let was = self.left_out.insert(id, LeftOut::Failed);
        self.changes.skipped |= was == Some(LeftOut::Skipped);
    }

    fn left_out_for(&self, why: LeftOut) -> impl Iterator<Item = EntryId> + '_ {
        self.left_out.iter().filter(move |&(_, &was)| was == why).map(|(&id, _)| id)
    }

    /// Starts afresh: nothing is skipped, and failed entries get tried again.
    fn clear_left_out(&mut self) {
        let skipped = self.left_out_for(LeftOut::Skipped).next().is_some();
        self.changes.skipped |= skipped;
        self.left_out.clear();
        self.failed_next.clear();
    }

    /// Shuffles the next deck as soon as this one is final, so `ahead` can look past its end
    /// without changing the queue.
    fn deal_ahead(&mut self) {
        if let Some(deck) = &mut self.deck {
            deck.deal_next(&mut self.rng);
        }
    }

    /// The deck's choice as a pick.
    fn deck_pick(
        &mut self,
        step: impl FnOnce(
            &mut Deck,
            &mut fastrand::Rng,
            &HashMap<EntryId, LeftOut>,
            &HashSet<EntryId>,
        ) -> Option<(Slot, EntryId)>,
    ) -> Option<Pick> {
        let deck = self.deck.as_mut()?;
        let (slot, id) = step(deck, &mut self.rng, &self.left_out, &self.failed_next)?;
        let new_pass = deck.is_next(slot);
        Some(Pick { slot: Some(slot), new_pass, ..source_pick(self.entry(id)?) })
    }

    /// Up to `n` source entries that follow the cursor in play order, as next would reach
    /// them.
    pub fn ahead(&self, n: usize) -> Ahead<'_> {
        let order = self.play_order();
        let kept = (order.played..order.len())
            .filter_map(|at| order.get(at))
            .filter(|entry| !self.left_out.contains_key(&entry.id));
        let this_pass: Vec<&SourceEntry> = kept.take(n).collect();
        let rest = n - this_pass.len();
        let next_pass = match &self.deck {
            Some(deck) => {
                let next = deck.next_order().iter().filter_map(|&id| self.entry(id));
                next.filter(|entry| !self.failed_next.contains(&entry.id)).take(rest).collect()
            }
            None if self.cursor.is_some() && self.repeat != Repeat::Off => {
                let next = self.entries.iter();
                next.filter(|entry| !self.failed_next.contains(&entry.id)).take(rest).collect()
            }
            None => Vec::new(),
        };
        Ahead { this_pass, next_pass }
    }

    /// Whether source entry `id` is behind the cursor in play order, or left out: this pass is
    /// done with it.
    pub fn passed(&self, id: EntryId) -> bool {
        let order = self.play_order();
        self.left_out.contains_key(&id) || order.position(id).is_some_and(|at| at < order.played)
    }

    /// The source in its own order.
    pub fn entries(&self) -> &[SourceEntry] {
        &self.entries
    }

    /// Source index of entry `id`.
    pub fn source_position(&self, id: EntryId) -> Option<usize> {
        self.index.get(&id).copied()
    }

    pub fn entry(&self, id: EntryId) -> Option<&SourceEntry> {
        self.index.get(&id).map(|&at| &self.entries[at])
    }

    /// The source in the order it plays, with where playback stands in it.
    pub fn play_order(&self) -> PlayOrder<'_> {
        let (order, cursor, detached) = match &self.deck {
            Some(deck) => {
                let (cursor, detached) = deck.cursor();
                (Some(deck.order()), cursor, detached)
            }
            None => (None, self.cursor, self.detached),
        };
        let played = cursor.map_or(0, |at| if detached { at } else { at + 1 });
        let from_source = matches!(self.current, Some(Pick { origin: Origin::Source(_), .. }));
        let current = cursor.filter(|_| !detached && from_source);
        PlayOrder { queue: self, order, played, current }
    }

    /// Takes the source's new entries, matched by id; the current entry plays on even when it
    /// was removed, and what follows it is what followed its old place.
    pub fn update_source(&mut self, entries: Vec<SourceEntry>) {
        let old: Vec<EntryId> = self.ids();
        self.index = index_of(&entries);
        self.entries = entries;
        let ids = self.ids();
        (self.cursor, self.detached) = relocate(&old, &ids, self.cursor, self.detached);
        self.changes.entries = true;
        let index = &self.index;
        self.left_out.retain(|id, why| {
            let kept = index.contains_key(id);
            self.changes.skipped |= !kept && *why == LeftOut::Skipped;
            kept
        });
        self.failed_next.clear();
        if let Some(deck) = &mut self.deck {
            deck.update(&ids, &mut self.rng);
            self.changes.deck = true;
        }
        self.deal_ahead();
    }

    /// Source and stack entries together.
    pub fn len(&self) -> usize {
        self.entries.len() + self.stack.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Source entries that follow the cursor in play order, split where the next pass starts.
#[derive(Debug)]
pub struct Ahead<'a> {
    /// The rest of this pass, without the entries left out of it.
    pub this_pass: Vec<&'a SourceEntry>,
    /// The opening of the next pass, where there is one; only failures can leave entries out
    /// of it before it begins.
    pub next_pass: Vec<&'a SourceEntry>,
}

/// The source in play order: source order, or the shuffle deck.
#[derive(Debug, Clone, Copy)]
pub struct PlayOrder<'a> {
    queue: &'a Queue,
    /// The deck while shuffled.
    order: Option<&'a [EntryId]>,
    /// Entries before this index were played this pass.
    pub played: usize,
    /// Index of the entry playing, when the current track came from the source.
    pub current: Option<usize>,
}

impl<'a> PlayOrder<'a> {
    pub fn len(&self) -> usize {
        self.queue.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The entry at play order index `at`.
    pub fn get(&self, at: usize) -> Option<&'a SourceEntry> {
        match self.order {
            Some(order) => self.queue.entry(*order.get(at)?),
            None => self.queue.entries.get(at),
        }
    }

    /// Play order index of entry `id`; scans the deck while shuffled.
    pub fn position(&self, id: EntryId) -> Option<usize> {
        match self.order {
            Some(order) => order.iter().position(|&entry| entry == id),
            None => self.queue.index.get(&id).copied(),
        }
    }
}

fn index_of(entries: &[SourceEntry]) -> HashMap<EntryId, usize> {
    entries.iter().enumerate().map(|(at, entry)| (entry.id, at)).collect()
}

/// Where a cursor into `old` lands in `new`, and whether its entry is gone.
///
/// A cursor whose entry is gone points at the first entry that followed it, else right after
/// the last one before it, so entries added there play next.
fn relocate(
    old: &[EntryId],
    new: &[EntryId],
    cursor: Option<usize>,
    detached: bool,
) -> (Option<usize>, bool) {
    let Some(at) = cursor else { return (None, false) };
    let position = |id: &EntryId| new.iter().position(|entry| entry == id);
    if !detached && let Some(found) = position(&old[at]) {
        return (Some(found), false);
    }
    let from = if detached { at } else { at + 1 };
    let after = old[from..].iter().find_map(position);
    let before = || old[..from].iter().rev().find_map(position).map(|found| found + 1);
    (Some(after.or_else(before).unwrap_or(0)), true)
}

/// Points the tracks naming `from` at `to`; whether there were any.
fn retarget<'a>(
    tracks: impl IntoIterator<Item = &'a mut TrackRef>,
    from: &TrackRef,
    to: &TrackRef,
) -> bool {
    let mut found = false;
    for track in tracks.into_iter().filter(|track| **track == *from) {
        *track = to.clone();
        found = true;
    }
    found
}

fn source_pick(entry: &SourceEntry) -> Pick {
    Pick {
        origin: Origin::Source(entry.id),
        track: entry.track.clone(),
        slot: None,
        new_pass: false,
    }
}

fn again(current: &Pick) -> Pick {
    Pick { origin: Origin::Again, track: current.track.clone(), slot: None, new_pass: false }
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
        let mut queue = Queue::new(fastrand::Rng::with_seed(1));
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
    fn clear_empties_everything_but_the_modes() {
        let mut queue = playing(3);
        queue.set_shuffle(true);
        queue.set_repeat(Repeat::All);
        queue.push_next(track(9));
        queue.take_changes();
        queue.clear();
        assert!(queue.is_empty() && queue.current().is_none() && queue.stack().is_empty());
        assert_eq!(queue.upcoming(), None);
        assert!(queue.shuffle() && queue.repeat() == Repeat::All);
        let changes = queue.take_changes();
        assert!(changes.entries && changes.stack);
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
        let mut queue = Queue::new(fastrand::Rng::with_seed(1));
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

    /// Plays `count` natural ends, returning the source entry ids heard.
    fn run(queue: &mut Queue, count: usize) -> Vec<u64> {
        (0..count)
            .map(|_| {
                let next = queue.upcoming();
                play(queue, next)
            })
            .map(|origin| match origin {
                Some(Origin::Source(EntryId(id))) => id,
                other => panic!("expected a source entry, got {other:?}"),
            })
            .collect()
    }

    fn shuffled(n: u64) -> Queue {
        let mut queue = playing(n);
        queue.set_shuffle(true);
        queue
    }

    #[test]
    fn next_and_prev_move_without_reshuffle() {
        let mut queue = shuffled(5);
        let mut deck = vec![1];
        deck.extend(run(&mut queue, 4));
        let mut sorted = deck.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, [1, 2, 3, 4, 5], "one deck plays every entry once");
        for back in [3, 2, 1, 0] {
            let prev = queue.prev();
            assert_eq!(play(&mut queue, prev), source(deck[back]));
        }
        assert_eq!(queue.prev().map(|pick| pick.origin), Some(Origin::Again), "deck start");
        assert_eq!(run(&mut queue, 4), deck[1..]);
    }

    #[test]
    fn two_entries_alternate_in_shuffle() {
        let mut queue = shuffled(2);
        let heard = run(&mut queue, 20);
        assert!(heard.windows(2).all(|pair| pair[0] != pair[1]), "{heard:?}");
        assert_ne!(heard[0], 1);
    }

    #[test]
    fn upcoming_is_stable_across_peeks() {
        let mut queue = shuffled(4);
        run(&mut queue, 3);
        let first = queue.upcoming();
        assert_eq!(queue.upcoming(), first);
        assert_eq!(queue.manual_next(), first);
        let Some(Origin::Source(EntryId(first))) = play(&mut queue, first) else {
            panic!("expected a source entry");
        };
        let mut deck = [vec![first], run(&mut queue, 3)].concat();
        deck.sort_unstable();
        assert_eq!(deck, [1, 2, 3, 4], "the next deck plays every entry once");
    }

    #[test]
    fn single_entry_loops_in_shuffle() {
        let mut queue = shuffled(1);
        assert_eq!(run(&mut queue, 3), [1, 1, 1]);
    }

    #[test]
    fn pick_moves_to_cursor_and_reshuffles_unplayed() {
        let mut queue = shuffled(8);
        let played = [vec![1], run(&mut queue, 1)].concat();
        let target = (1..=8).find(|id| !played.contains(id)).unwrap();
        let pick = queue.pick(EntryId(target));
        assert_eq!(play(&mut queue, pick), source(target));
        for back in [1, 0] {
            let prev = queue.prev();
            assert_eq!(play(&mut queue, prev), source(played[back]), "played part kept");
        }
        run(&mut queue, 2);
        let mut rest = run(&mut queue, 5);
        rest.sort_unstable();
        let mut expected: Vec<u64> =
            (1..=8).filter(|id| !played.contains(id) && *id != target).collect();
        expected.sort_unstable();
        assert_eq!(rest, expected);
    }

    #[test]
    fn toggle_starts_a_pass_at_the_current_entry() {
        let mut queue = playing(6);
        let next = queue.upcoming();
        play(&mut queue, next);
        assert!(queue.skip(EntryId(4)));
        queue.set_shuffle(true);
        assert!([1, 3, 4, 5, 6].iter().all(|&id| !queue.passed(EntryId(id))));
        assert_eq!(queue.prev().map(|pick| pick.origin), Some(Origin::Again));
        let heard = run(&mut queue, 2);
        queue.set_shuffle(false);
        let last = heard[1];
        let expected = if last == 6 { None } else { source(last + 1) };
        assert_eq!(queue.upcoming().map(|pick| pick.origin), expected);
    }

    #[test]
    fn shuffle_starts_a_source_at_its_pick_or_anywhere() {
        let mut queue = Queue::new(fastrand::Rng::with_seed(7));
        queue.set_shuffle(true);
        let start = queue.replace(entries(9), Some(EntryId(5)));
        assert_eq!(play(&mut queue, start), source(5));
        let mut rest = run(&mut queue, 8);
        rest.sort_unstable();
        assert_eq!(rest, [1, 2, 3, 4, 6, 7, 8, 9]);
        assert!(queue.replace(entries(9), None).is_some());
    }

    fn without(n: u64, gone: &[u64]) -> Vec<SourceEntry> {
        entries(n).into_iter().filter(|entry| !gone.contains(&entry.id.0)).collect()
    }

    #[test]
    fn added_entries_land_in_unplayed_part() {
        let mut queue = shuffled(6);
        let played = [vec![1], run(&mut queue, 1)].concat();
        queue.update_source(entries(9));
        let mut rest = run(&mut queue, 7);
        rest.sort_unstable();
        let mut expected: Vec<u64> = (1..=9).filter(|id| !played.contains(id)).collect();
        expected.sort_unstable();
        assert_eq!(rest, expected);
        for _ in 0..7 {
            let prev = queue.prev();
            play(&mut queue, prev);
        }
        let prev = queue.prev();
        assert_eq!(play(&mut queue, prev), source(played[0]), "played part kept");
    }

    #[test]
    fn removed_entries_leave_the_deck() {
        let mut queue = shuffled(6);
        let played = [vec![1], run(&mut queue, 1)].concat();
        let gone = (1..=6).find(|id| !played.contains(id)).unwrap();
        queue.update_source(without(6, &[gone]));
        let mut rest = run(&mut queue, 3);
        rest.sort_unstable();
        let expected: Vec<u64> = (1..=6).filter(|id| !played.contains(id) && *id != gone).collect();
        assert_eq!(rest, expected);
    }

    #[test]
    fn removed_current_entry_continues_after_its_old_place() {
        let mut queue = playing(4);
        let next = queue.upcoming();
        play(&mut queue, next);
        queue.update_source(without(4, &[2]));
        assert_eq!(queue.current().map(|pick| pick.origin), source(2), "plays to its end");
        assert_eq!(queue.upcoming().map(|pick| pick.origin), source(3));
        assert_eq!(queue.prev().map(|pick| pick.origin), source(1));

        let mut queue = shuffled(5);
        let current = run(&mut queue, 1)[0];
        let following = queue.upcoming().map(|pick| pick.origin);
        queue.update_source(without(5, &[current]));
        assert_eq!(queue.upcoming().map(|pick| pick.origin), following);
    }

    #[test]
    fn emptied_source_ends_without_panic() {
        for repeat in [Repeat::Off, Repeat::All, Repeat::One] {
            let mut queue = playing(2);
            queue.set_repeat(repeat);
            queue.update_source(Vec::new());
            assert_eq!(queue.manual_next(), None);
            assert_eq!(queue.prev().map(|pick| pick.origin), Some(Origin::Again));
        }
    }

    #[test]
    fn unknown_start_picks_nothing_in_both_orders() {
        let mut queue = Queue::new(fastrand::Rng::with_seed(1));
        assert_eq!(queue.replace(entries(3), Some(EntryId(9))), None);
        queue.set_shuffle(true);
        assert_eq!(queue.replace(entries(3), Some(EntryId(9))), None);
        let order = queue.state().deck.unwrap().order;
        assert!(state::is_permutation(&order, &queue.ids()), "the deck follows the source");
    }

    #[test]
    fn a_source_without_a_pick_leaves_nothing_current() {
        for shuffle in [false, true] {
            let mut queue = playing(2);
            queue.set_shuffle(shuffle);
            assert_eq!(queue.replace(Vec::new(), None), None);
            assert_eq!(queue.current(), None);
            assert_eq!(queue.resume_pick(), None);
        }
    }

    #[test]
    fn entries_added_after_a_removed_last_entry_play_next() {
        let mut queue = playing(2);
        let next = queue.upcoming();
        play(&mut queue, next);
        queue.update_source(entries(1));
        queue.update_source(vec![entries(1).remove(0), entries(3).remove(2)]);
        assert_eq!(queue.upcoming().map(|pick| pick.origin), source(3));
        assert_eq!(queue.prev().map(|pick| pick.origin), source(1));
    }

    fn tracks_of(queue: &mut Queue, n: usize) -> Vec<TrackRef> {
        (0..n)
            .map(|_| {
                let pick = queue.manual_next().unwrap();
                assert!(queue.advance_to(&pick));
                pick.track
            })
            .collect()
    }

    #[test]
    fn state_round_trips_through_restore() {
        let mut queue = playing(6);
        queue.set_shuffle(true);
        tracks_of(&mut queue, 2);
        queue.push_next(track(20));
        queue.push_next(track(21));
        queue.set_repeat(Repeat::All);
        // The current track comes from the stack.
        tracks_of(&mut queue, 1);
        let state = queue.state();
        assert_eq!(state.current.as_ref().unwrap().entry, None);
        let mut restored = Queue::restore(state.clone(), fastrand::Rng::with_seed(9));
        assert_eq!(restored.state(), state);
        assert_eq!(restored.repeat(), Repeat::All);
        assert!(restored.shuffle());
        assert_eq!(restored.prev().unwrap().track, queue.prev().unwrap().track);
        assert_eq!(tracks_of(&mut restored, 3), tracks_of(&mut queue, 3));
    }

    #[test]
    fn restore_resets_invalid_parts() {
        let mut queue = playing(5);
        queue.set_shuffle(true);
        queue.push_next(track(20));
        let good = queue.state();
        let ids: Vec<EntryId> = (1..=5).map(EntryId).collect();
        let restore =
            |state: QueueState| Queue::restore(state, fastrand::Rng::with_seed(2)).state();

        let state = restore(QueueState { cursor: Some(9), ..good.clone() });
        assert_eq!((state.cursor, state.detached), (None, false));

        let mut broken = good.clone();
        broken.deck.as_mut().unwrap().order.pop();
        let deck = restore(broken).deck.unwrap();
        let mut order = deck.order.clone();
        order.sort_by_key(|id| id.0);
        assert_eq!(order, ids);
        assert_eq!(deck.order[0], EntryId(1));

        let mut doubled = good.clone();
        doubled.entries[1].id = EntryId(1);
        let repaired = Queue::restore(doubled.clone(), fastrand::Rng::with_seed(2)).take_changes();
        assert_eq!(
            repaired,
            Changes { entries: true, stack: false, deck: true, skipped: false },
            "saved anew"
        );
        let state = restore(doubled);
        assert!(state.entries.is_empty());
        assert_eq!(state.cursor, None);
        assert!(state.deck.unwrap().order.is_empty());
        assert_eq!(state.current, good.current);
        assert_eq!(state.stack, good.stack);
    }

    #[test]
    fn deck_dealt_on_restore_around_a_removed_current_entry_plays_every_entry() {
        let mut queue = shuffled(4);
        let current = run(&mut queue, 1)[0];
        queue.update_source(without(4, &[current]));
        let mut state = queue.state();
        state.deck.as_mut().unwrap().order.clear();
        let mut restored = Queue::restore(state, fastrand::Rng::with_seed(3));
        let mut heard = run(&mut restored, 3);
        heard.sort_unstable();
        let expected: Vec<u64> = (1..=4).filter(|id| *id != current).collect();
        assert_eq!(heard, expected);
    }

    #[test]
    fn changes_name_what_to_rewrite() {
        let none = Changes::default();
        let mut queue = Queue::new(fastrand::Rng::with_seed(1));
        queue.replace(entries(2), None);
        assert_eq!(queue.take_changes(), Changes { entries: true, ..none });
        assert_eq!(queue.take_changes(), none);

        let first = queue.manual_next().unwrap();
        queue.advance_to(&first);
        assert_eq!(queue.take_changes(), none, "a sequential commit");

        let id = queue.push_next(track(9));
        assert_eq!(queue.take_changes(), Changes { stack: true, ..none });
        queue.move_next(id, 0);
        assert_eq!(queue.take_changes(), Changes { stack: true, ..none });
        let top = queue.manual_next().unwrap();
        queue.advance_to(&top);
        assert_eq!(queue.take_changes(), Changes { stack: true, ..none });
        let id = queue.push_next(track(9));
        queue.remove_next(id);
        assert_eq!(queue.take_changes(), Changes { stack: true, ..none });

        queue.set_shuffle(true);
        assert_eq!(queue.take_changes(), Changes { deck: true, ..none });
        queue.pick(EntryId(2));
        assert_eq!(queue.take_changes(), Changes { deck: true, ..none });
        queue.update_source(entries(3));
        assert_eq!(queue.take_changes(), Changes { entries: true, deck: true, ..none });
        queue.replace(entries(2), None);
        assert_eq!(queue.take_changes(), Changes { entries: true, deck: true, ..none });

        // Playing through the deck wraps into a new one.
        let mut wrapped = false;
        for _ in 0..3 {
            let next = queue.manual_next().unwrap();
            queue.advance_to(&next);
            wrapped |= queue.take_changes().deck;
        }
        assert!(wrapped, "a deck wrap");
    }

    #[test]
    fn retarget_replaces_a_track_everywhere() {
        let mut queue = playing(2);
        queue.push_next(track(1));
        let (from, to) = (track(1), track(7));
        queue.take_changes();
        queue.retarget(&track(9), &to);
        assert_eq!(queue.take_changes(), Changes::default(), "nothing named it");
        queue.retarget(&from, &to);
        assert_eq!(
            queue.take_changes(),
            Changes { entries: true, stack: true, deck: false, skipped: false }
        );
        let state = queue.state();
        assert_eq!(state.entries[0].track, to);
        assert_eq!(state.stack, vec![to.clone()]);
        assert_eq!(state.current.unwrap().track, to);
        assert_eq!(queue.current().unwrap().track, to);
    }

    fn order_ids(queue: &Queue) -> Vec<u64> {
        let order = queue.play_order();
        (0..order.len()).map(|at| order.get(at).unwrap().id.0).collect()
    }

    #[test]
    fn play_order_marks_played_and_current() {
        let mut queue = playing(4);
        let next = queue.manual_next();
        play(&mut queue, next);
        let order = queue.play_order();
        assert_eq!(order_ids(&queue), [1, 2, 3, 4]);
        assert_eq!((order.played, order.current), (2, Some(1)));
        assert_eq!(order.position(EntryId(3)), Some(2));

        // A stack track is current: the cursor entry counts as played, nothing as current.
        queue.push_next(track(9));
        let next = queue.manual_next();
        play(&mut queue, next);
        let order = queue.play_order();
        assert_eq!((order.played, order.current), (2, None));
    }

    #[test]
    fn play_order_follows_the_deck() {
        let mut queue = shuffled(6);
        let next = queue.manual_next();
        play(&mut queue, next);
        let deck = queue.state().deck.unwrap().order;
        assert_eq!(order_ids(&queue), deck.iter().map(|id| id.0).collect::<Vec<_>>());
        let order = queue.play_order();
        assert_eq!(order.current, queue.state().deck.unwrap().cursor);
        let current = order.get(order.current.unwrap()).unwrap().id;
        assert_eq!(queue.current().unwrap().origin, Origin::Source(current));
    }

    #[test]
    fn play_order_without_removed_current_entry() {
        let mut queue = playing(4);
        let next = queue.manual_next();
        play(&mut queue, next);
        queue.update_source(without(4, &[2]));
        let order = queue.play_order();
        assert_eq!(order_ids(&queue), [1, 3, 4]);
        assert_eq!((order.played, order.current), (1, None));
    }
    fn ahead_ids(queue: &Queue, n: usize) -> (Vec<u64>, Vec<u64>) {
        let ahead = queue.ahead(n);
        let ids = |entries: Vec<&SourceEntry>| entries.iter().map(|entry| entry.id.0).collect();
        (ids(ahead.this_pass), ids(ahead.next_pass))
    }

    #[test]
    fn skipped_entries_are_passed_over_until_the_next_pass() {
        let mut queue = playing(4);
        queue.set_repeat(Repeat::All);
        assert!(queue.skip(EntryId(2)));
        let ahead = (vec![3, 4], vec![1, 2, 3]);
        assert_eq!(ahead_ids(&queue, 5), ahead, "the next pass skips nothing");
        assert!(queue.passed(EntryId(2)) && !queue.passed(EntryId(3)));
        let next = queue.manual_next();
        assert_eq!(play(&mut queue, next), source(3));
        let prev = queue.prev();
        assert_eq!(play(&mut queue, prev), source(1), "prev passes over it too");
        for _ in 0..2 {
            let next = queue.manual_next();
            play(&mut queue, next);
        }
        assert_eq!(queue.current().unwrap().origin, Origin::Source(EntryId(4)));
        let next = queue.manual_next();
        assert_eq!(play(&mut queue, next), source(1));
        assert!(!queue.passed(EntryId(2)), "a new pass clears the skips");
        queue.skip(EntryId(3));
        let pick = queue.pick(EntryId(3));
        assert_eq!(play(&mut queue, pick), source(3), "a pick unskips");
        assert!(!queue.passed(EntryId(4)));
    }

    #[test]
    fn passed_over_picks_leave_the_current_one() {
        let mut queue = playing(3);
        queue.set_repeat(Repeat::All);
        let stacked = queue.push_next(track(10));
        for expected in [Origin::Stack(stacked), Origin::Source(EntryId(2))] {
            let next = queue.upcoming().unwrap();
            assert_eq!(next.origin, expected);
            queue.pass_over(&next);
            assert_eq!(queue.current().unwrap().origin, Origin::Source(EntryId(1)));
        }
        assert!(queue.stack().is_empty() && queue.passed(EntryId(2)) && queue.failed(EntryId(2)));
        assert!(queue.state().skipped.is_empty(), "a failure is no skip");
        let next = queue.manual_next();
        assert_eq!(play(&mut queue, next), source(3));
        // The first track of the next pass, passed over: that pass goes on without it.
        let next = queue.upcoming().unwrap();
        assert_eq!(next.origin, Origin::Source(EntryId(1)));
        queue.pass_over(&next);
        assert_eq!(queue.current().unwrap().origin, Origin::Source(EntryId(3)));
        assert!(queue.failed(EntryId(1)));
        assert_eq!(ahead_ids(&queue, 2), (vec![], vec![2, 3]));
        let next = queue.manual_next();
        assert_eq!(play(&mut queue, next), source(2));
        assert!(queue.failed(EntryId(1)) && !queue.failed(EntryId(2)), "the new pass tries 2");
        assert!(queue.passed(EntryId(1)) && !queue.passed(EntryId(3)));
    }

    #[test]
    fn next_pass_failures_hold_only_at_the_boundary() {
        let mut queue = shuffled(3);
        queue.set_repeat(Repeat::All);
        run(&mut queue, 2);
        let opening = queue.upcoming().unwrap();
        queue.pass_over(&opening);
        let Origin::Source(failed) = opening.origin else { panic!("{opening:?}") };
        let (_, next_pass) = ahead_ids(&queue, 3);
        assert_eq!(next_pass.len(), 2, "the next deck goes on without {failed:?}");
        assert!(!next_pass.contains(&failed.0));
        let next = queue.manual_next();
        assert!(play(&mut queue, next).is_some_and(|origin| origin != opening.origin));
        assert!(queue.failed(failed), "carried into the pass it failed for");

        // Moving back within the pass drops what failed for the next one.
        let mut queue = playing(4);
        queue.set_repeat(Repeat::All);
        let last = queue.pick(EntryId(4));
        play(&mut queue, last);
        for _ in 0..2 {
            let next = queue.manual_next().unwrap();
            queue.pass_over(&next);
        }
        let first = queue.pick(EntryId(1));
        play(&mut queue, first);
        assert!(!queue.failed(EntryId(2)));
        assert_eq!(queue.upcoming().map(|pick| pick.origin), source(2));
    }

    #[test]
    fn shuffled_ahead_skips_and_runs_into_the_next_deck() {
        let mut queue = shuffled(4);
        let deck = queue.state().deck.unwrap().order;
        queue.skip(deck[1]);
        let (this_pass, next_pass) = ahead_ids(&queue, 4);
        assert_eq!(this_pass, [deck[2].0, deck[3].0]);
        assert_eq!(next_pass.len(), 2, "the next deck follows");
        let next = queue.manual_next();
        assert_eq!(play(&mut queue, next), Some(Origin::Source(deck[2])));
        let prev = queue.prev();
        assert_eq!(play(&mut queue, prev), Some(Origin::Source(deck[0])));
    }
}
