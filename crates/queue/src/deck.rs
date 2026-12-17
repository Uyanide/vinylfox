//! The shuffled play order of a source: played through, then shuffled anew.

use std::collections::{HashMap, HashSet};

use super::state::{DeckState, valid_cursor};
use super::{EntryId, LeftOut, relocate};

/// A new shuffle deck opens with `n / SHUFFLE_GUARD_DIVISOR` entries (at least 1, at most
/// `SHUFFLE_GUARD_MAX`) that were not among the old deck's last as many.
const SHUFFLE_GUARD_DIVISOR: usize = 4;
const SHUFFLE_GUARD_MAX: usize = 50;

/// A position in one deck; a new deck or a reorder starts a new generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    generation: u64,
    index: usize,
}

#[derive(Debug)]
pub(super) struct Deck {
    order: Vec<EntryId>,
    /// Index of the entry playing; `None` before the first one starts.
    cursor: Option<usize>,
    /// The entry playing was removed; `cursor` is where the rest resumes.
    detached: bool,
    /// The deck after this one; dropped when this one changes, dealt again on asking.
    pending: Option<Vec<EntryId>>,
    generation: u64,
}

impl Deck {
    /// Shuffles `ids` with `first` at the front, playing it when `playing`; a `first` not in
    /// `ids` leaves the whole deck unplayed.
    pub fn new(
        mut ids: Vec<EntryId>,
        first: Option<EntryId>,
        playing: bool,
        rng: &mut fastrand::Rng,
    ) -> Self {
        rng.shuffle(&mut ids);
        let at = first.and_then(|first| ids.iter().position(|&id| id == first));
        if let Some(at) = at {
            ids.swap(0, at);
        }
        let cursor = (playing && at.is_some()).then_some(0);
        Self { order: ids, cursor, detached: false, pending: None, generation: 0 }
    }

    /// A saved deck; one whose order is not the source's ids must not get here.
    pub fn restore(state: DeckState) -> Self {
        let (cursor, detached) = valid_cursor(state.cursor, state.detached, state.order.len());
        Self { order: state.order, cursor, detached, pending: None, generation: 0 }
    }

    pub fn state(&self) -> DeckState {
        DeckState { order: self.order.clone(), cursor: self.cursor, detached: self.detached }
    }

    pub fn order(&self) -> &[EntryId] {
        &self.order
    }

    /// The cursor and whether its entry was removed.
    pub fn cursor(&self) -> (Option<usize>, bool) {
        (self.cursor, self.detached)
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn slot(&self, index: usize) -> (Slot, EntryId) {
        (Slot { generation: self.generation, index }, self.order[index])
    }

    pub fn current(&self) -> Option<(Slot, EntryId)> {
        self.cursor.filter(|_| !self.detached).map(|at| self.slot(at))
    }

    /// Index of the first entry not played yet.
    fn unplayed(&self) -> usize {
        self.cursor.map_or(0, |at| if self.detached { at } else { at + 1 })
    }

    /// The first entry after the cursor not left out; past the end, the first of the next
    /// deck not in `failed_next`.
    pub fn next(
        &mut self,
        rng: &mut fastrand::Rng,
        left_out: &HashMap<EntryId, LeftOut>,
        failed_next: &HashSet<EntryId>,
    ) -> Option<(Slot, EntryId)> {
        let kept =
            (self.unplayed()..self.order.len()).find(|&at| !left_out.contains_key(&self.order[at]));
        if let Some(at) = kept {
            return Some(self.slot(at));
        }
        let generation = self.generation + 1;
        let next = self.deal_next(rng);
        let index = next.iter().position(|id| !failed_next.contains(id))?;
        Some((Slot { generation, index }, next[index]))
    }

    /// The last entry before the cursor not left out; `None` at the start of the deck.
    pub fn prev(&self, left_out: &HashMap<EntryId, LeftOut>) -> Option<(Slot, EntryId)> {
        let at = (0..self.cursor?).rev().find(|&at| !left_out.contains_key(&self.order[at]))?;
        Some(self.slot(at))
    }

    /// The deck after this one, shuffled now if it was not yet.
    pub fn deal_next(&mut self, rng: &mut fastrand::Rng) -> &[EntryId] {
        self.pending.get_or_insert_with(|| reshuffled(&self.order, rng))
    }

    /// The deck after this one, once dealt.
    pub fn next_order(&self) -> &[EntryId] {
        self.pending.as_deref().unwrap_or_default()
    }

    /// Whether `slot` lies in the deck after this one.
    pub fn is_next(&self, slot: Slot) -> bool {
        slot.generation > self.generation
    }

    /// Moves the cursor to `slot`, falling back to wherever `id` is now; `false` if gone.
    pub fn commit(&mut self, slot: Option<Slot>, id: EntryId) -> bool {
        if let Some(slot) = slot {
            if slot.generation == self.generation && self.order.get(slot.index) == Some(&id) {
                self.cursor = Some(slot.index);
                self.detached = false;
                return true;
            }
            if slot.generation == self.generation + 1
                && let Some(next) = self.pending.take_if(|next| next.get(slot.index) == Some(&id))
            {
                self.order = next;
                self.generation += 1;
                self.cursor = Some(slot.index);
                self.detached = false;
                return true;
            }
        }
        let Some(at) = self.order.iter().position(|&entry| entry == id) else { return false };
        self.cursor = Some(at);
        self.detached = false;
        true
    }

    /// Moves `id` right after the played part and reshuffles what follows it.
    pub fn pick(&mut self, id: EntryId, rng: &mut fastrand::Rng) -> Option<Slot> {
        let at = self.order.iter().position(|&entry| entry == id)?;
        let mut played = self.unplayed();
        if at < played {
            played -= 1;
        }
        self.order.remove(at);
        self.order.insert(played, id);
        rng.shuffle(&mut self.order[played + 1..]);
        self.cursor = played.checked_sub(1);
        self.detached = false;
        self.pending = None;
        self.generation += 1;
        Some(Slot { generation: self.generation, index: played })
    }

    /// Follows the source's new entries: removed ones leave, added ones land at random in the
    /// unplayed part. A removed current entry leaves the cursor where the rest resumes.
    pub fn update(&mut self, ids: &[EntryId], rng: &mut fastrand::Rng) {
        let kept: HashSet<EntryId> = ids.iter().copied().collect();
        let old = std::mem::take(&mut self.order);
        self.order = old.iter().copied().filter(|id| kept.contains(id)).collect();
        (self.cursor, self.detached) = relocate(&old, &self.order, self.cursor, self.detached);
        let known: HashSet<EntryId> = old.into_iter().collect();
        for &id in ids.iter().filter(|id| !known.contains(id)) {
            let at = rng.usize(self.unplayed()..=self.order.len());
            self.order.insert(at, id);
        }
        self.pending = None;
        self.generation += 1;
    }
}

/// Entries at the head of a new deck that must not repeat the old deck's tail.
fn guard_len(n: usize) -> usize {
    if n < 2 { 0 } else { (n / SHUFFLE_GUARD_DIVISOR).clamp(1, SHUFFLE_GUARD_MAX) }
}

/// A new deck whose first `guard_len` entries avoid the last `guard_len` of `old`.
fn reshuffled(old: &[EntryId], rng: &mut fastrand::Rng) -> Vec<EntryId> {
    let n = old.len();
    let k = guard_len(n);
    let banned: HashSet<EntryId> = old[n - k..].iter().copied().collect();
    let mut deck = old.to_vec();
    rng.shuffle(&mut deck);
    for i in 0..k {
        if banned.contains(&deck[i]) {
            // k <= n / 2 leaves at least as many allowed entries behind the head as banned in it.
            let allowed: Vec<usize> = (k..n).filter(|&j| !banned.contains(&deck[j])).collect();
            deck.swap(i, allowed[rng.usize(..allowed.len())]);
        }
    }
    deck
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reshuffle_avoids_previous_tail() {
        for n in [2, 3, 5, 8, 400] {
            for seed in 0..50 {
                let mut rng = fastrand::Rng::with_seed(seed);
                let mut old: Vec<EntryId> = (0..n).map(EntryId).collect();
                for _ in 0..3 {
                    let new = reshuffled(&old, &mut rng);
                    let mut sorted = new.clone();
                    sorted.sort_by_key(|id| id.0);
                    assert_eq!(sorted, (0..n).map(EntryId).collect::<Vec<_>>(), "permutation");
                    let k = guard_len(n as usize);
                    assert!(k >= 1);
                    let tail = &old[old.len() - k..];
                    assert!(new[..k].iter().all(|id| !tail.contains(id)), "n {n} seed {seed}");
                    old = new;
                }
            }
        }
    }
}
