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
    streaming: bool,
    source_generation: u64,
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

/// Identifies a source across edits within one queue, until replacement or clear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceId(u64);

/// Stable across replays. Entry ids are local to a source, stack ids to the whole queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemId {
    Source(u64, EntryId),
    Stack(u64),
}

impl Queue {
    pub fn new(rng: fastrand::Rng) -> Self {
        Self {
            streaming: false,
            source_generation: 0,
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
            streaming: false,
            source_generation: 0,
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
        QueueState { entries: self.entries.clone(), ..self.state_without_entries() }
    }

    /// The cursors and deck still refer to the full source. Incremental saves can
    /// retain its stored entries or supply them directly from a bound playlist.
    pub fn state_without_entries(&self) -> QueueState {
        let current = self.current.as_ref().map(|pick| Current {
            track: pick.track.clone(),
            entry: match pick.origin {
                Origin::Source(id) => Some(id),
                Origin::Stack(_) | Origin::Again => None,
            },
        });
        QueueState {
            entries: Vec::new(),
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

    /// A stream has no next pass. Repeat-one still replays the current entry.
    pub fn set_streaming(&mut self, streaming: bool) {
        self.streaming = streaming;
        if streaming {
            self.set_shuffle(false);
        }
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
        self.source_generation += 1;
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
            None if self.cursor.is_some() && !self.streaming && self.repeat != Repeat::Off => {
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
            len if !self.streaming && self.repeat != Repeat::Off => back(len - 1),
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

    pub fn source_id(&self) -> SourceId {
        SourceId(self.source_generation)
    }

    pub fn current_id(&self) -> Option<ItemId> {
        match self.current()?.origin {
            Origin::Source(id) => Some(ItemId::Source(self.source_generation, id)),
            Origin::Stack(id) => Some(ItemId::Stack(id.0)),
            Origin::Again => unreachable!("replay keeps the committed pick"),
        }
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
        if (on && self.streaming) || on == self.deck.is_some() {
            return;
        }
        self.changes.deck = true;
        // A new pass starts at the current entry, in the new order's terms.
        self.deck = on.then(|| {
            let current = self.cursor.filter(|_| !self.detached).map(|at| self.entries[at].id);
            Deck::new(self.ids(), current, true, &mut self.rng)
        });
        // Played entries are known only by the cursor, which the other order cannot carry over;
        // skipped ones start over with them.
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

    fn remaining(&self) -> impl Iterator<Item = &SourceEntry> {
        let order = self.play_order();
        (order.played..order.len())
            .filter_map(move |at| order.get(at))
            .filter(|entry| !self.left_out.contains_key(&entry.id))
    }

    fn following_pass(&self) -> impl Iterator<Item = &SourceEntry> {
        let shuffled = self.deck.iter().flat_map(Deck::next_order).filter_map(|&id| self.entry(id));
        let wraps = self.deck.is_none()
            && self.cursor.is_some()
            && !self.streaming
            && self.repeat != Repeat::Off;
        let sequential = wraps.then_some(&self.entries).into_iter().flatten();
        shuffled.chain(sequential).filter(|entry| !self.failed_next.contains(&entry.id))
    }

    pub fn can_advance(&self) -> bool {
        !self.stack().is_empty()
            || self.remaining().next().is_some()
            || self.following_pass().next().is_some()
    }

    /// Up to `n` source entries that follow the cursor in play order, as next would reach
    /// them.
    pub fn ahead(&self, n: usize) -> Ahead<'_> {
        let this_pass: Vec<_> = self.remaining().take(n).collect();
        let next_pass = self.following_pass().take(n - this_pass.len()).collect();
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
mod tests;
