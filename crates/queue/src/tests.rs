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
    let restore = |state: QueueState| Queue::restore(state, fastrand::Rng::with_seed(2)).state();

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
