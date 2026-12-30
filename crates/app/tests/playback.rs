//! Playback through the queue, providers and the engine's test output.

mod common;

use std::fs;
use std::time::Duration;

use common::*;
use playback::player::{Notice, Phase};
use queue::{Current, EntryId, Queue, QueueState, Repeat};

fn sine_library(gone: &[&str]) -> Library {
    Library::new(
        &[
            ("1.flac", engine_fixture("sine-a.flac")),
            ("2.flac", app_fixture("flac16.flac")),
            ("3.flac", engine_fixture("sine-b.flac")),
            ("img.flac", engine_fixture("sine.flac")),
            ("long.flac", engine_fixture("sine.flac")),
        ],
        gone,
    )
}

#[test]
fn plays_a_library_source_in_order() {
    let library = sine_library(&["2.flac"]);
    let mut rig = Rig::new(&library);
    let entries = library.entries(&[
        ("1.flac", 0),
        ("2.flac", 0),
        ("3.flac", 0),
        ("img.flac", 1),
        ("img.flac", 2),
    ]);
    rig.player.play_source(entries, None);
    rig.render(2 * SINE + 4 * CHUNK);

    let reference = reference();
    let twice = [reference.clone(), reference].concat();
    assert_matches(&rig.audio, &twice, "gapless joins, skip and segments");
    assert!(rig.audio[twice.len()..].iter().all(|&sample| sample == 0.0), "stops after the source");
    assert_near(
        &rig.frames_of(|logged| matches!(logged, Logged::Ended)),
        &[CUT, SINE, SINE + SEGMENT, 2 * SINE],
        "ended",
    );
    let skipped = |logged: &Logged| matches!(logged, Logged::Notice(Notice::Unplayable { .. }));
    assert_near(&rig.frames_of(skipped), &[CUT], "notice where the missing track would start");
}

/// The first track outlasts the engine's ring buffer, so changing its successor early costs
/// no dropout.
#[test]
fn pushed_track_plays_next_without_a_gap() {
    let library = sine_library(&[]);
    let mut rig = Rig::new(&library);
    let entries = library.entries(&[("long.flac", 0), ("img.flac", 2)]);
    let pushed = library.entries(&[("3.flac", 0)]).remove(0).track;
    rig.player.play_source(entries, None);
    rig.render(CHUNK);
    rig.player.push_next(pushed);
    rig.render(2 * SINE);
    let reference = reference();
    let expected = [&reference[..], &reference[2 * CUT..]].concat();
    assert_matches(&rig.audio, &expected, "the stack track follows at once");
}

#[test]
fn all_unplayable_stops_after_one_pass() {
    let library = sine_library(&["1.flac", "2.flac", "3.flac"]);
    let mut rig = Rig::new(&library);
    rig.player.set_repeat(Repeat::All);
    rig.player.play_source(library.entries(&[("1.flac", 0), ("2.flac", 0), ("3.flac", 0)]), None);
    rig.render(8 * CHUNK);
    let nothing = |logged: &Logged| matches!(logged, Logged::Notice(Notice::NothingPlayable));
    assert_eq!(rig.frames_of(nothing).len(), 1, "{:?}", rig.log);
    assert!(rig.frames_of(|logged| matches!(logged, Logged::Started)).is_empty());
}

#[test]
fn pick_during_pending_resolve_wins() {
    let library = sine_library(&[]);
    let mut rig = Rig::new(&library);
    rig.player.play_source(library.entries(&[("1.flac", 0), ("3.flac", 0)]), Some(EntryId(1)));
    rig.player.pick(EntryId(2));
    rig.render(SINE);
    assert_eq!(rig.frames_of(|logged| matches!(logged, Logged::Started)).len(), 1, "{:?}", rig.log);
    assert_matches(&rig.audio, &reference()[2 * CUT..], "only the picked track plays");
}

/// A choice is current at once: the queue moves and the old track falls silent while the
/// new one resolves, so further navigation counts from the choice.
#[test]
fn a_choice_is_current_before_it_is_heard() {
    let mut rig = Rig::with(Scripted::provider(&[
        ("a", ok(engine_fixture("sine.flac"))),
        ("b", Script { slow: true, ..ok(engine_fixture("sine-a.flac")) }),
        ("c", Script { slow: true, ..ok(engine_fixture("sine-b.flac")) }),
        ("ready", ok(engine_fixture("sine.flac"))),
    ]));
    rig.player.play_source(scripted(&["a", "ready", "b", "c"]), None);
    rig.render(SEGMENT);
    let current = |rig: &Rig| rig.player.queue().current().map(|pick| pick.track.id.clone());

    // Past the lined-up track, which would play at once.
    rig.player.pick(EntryId(3));
    assert_eq!(current(&rig).as_deref(), Some("b"));
    assert_eq!(rig.player.phase(), Phase::Loading);
    assert_eq!(rig.player.position(), Some(Duration::ZERO));
    rig.render_raw(4 * CHUNK);
    let tail = &rig.audio[rig.audio.len() - 2 * CHUNK..];
    assert!(tail.iter().all(|&sample| sample == 0.0), "the old track stopped");

    rig.player.next();
    assert_eq!(current(&rig).as_deref(), Some("c"), "counted from the choice");
    rig.player.prev();
    rig.render(CHUNK);
    assert_eq!(current(&rig).as_deref(), Some("b"));
    assert_eq!(rig.player.phase(), Phase::Loaded);
}

fn nothing_playable(rig: &Rig) -> usize {
    rig.notices().iter().filter(|notice| matches!(notice, Notice::NothingPlayable)).count()
}

#[test]
fn failures_count_afresh_for_a_new_source() {
    let mut rig = Rig::with(Scripted::provider(&[
        ("x", broken()),
        ("y", broken()),
        ("ok", ok(engine_fixture("sine-a.flac"))),
    ]));
    rig.player.play_source(scripted(&["x", "y"]), None);
    rig.pump();
    assert_eq!(nothing_playable(&rig), 1);
    rig.player.play_source(scripted(&["x", "ok"]), None);
    rig.render(CHUNK);
    assert_eq!(rig.started(), 1, "{:?}", rig.log);
}

#[test]
fn repeat_one_moves_past_failing_tracks() {
    let mut rig = Rig::with(Scripted::provider(&[
        ("a", Script { fail_from: 1, ..ok(engine_fixture("sine-a.flac")) }),
        ("b", broken()),
        ("c", ok(engine_fixture("sine-b.flac"))),
    ]));
    rig.player.set_repeat(Repeat::One);
    rig.player.play_source(scripted(&["a", "b", "c"]), None);
    rig.render(SINE);
    assert_matches(&rig.audio, &reference(), "a, then c past the failing repeat and b");
    assert_eq!(nothing_playable(&rig), 0, "{:?}", rig.log);
}

#[test]
fn failed_stack_entries_keep_the_pass_budget() {
    let mut rig = Rig::with(Scripted::provider(&[
        ("x", broken()),
        ("y", broken()),
        ("ok", ok(engine_fixture("sine-a.flac"))),
    ]));
    // Popped stack entries leave the queue; the pass still covers what was there at its start.
    rig.player.push_next(script_track("x"));
    rig.player.push_next(script_track("x"));
    rig.player.play_source(scripted(&["y", "ok"]), None);
    rig.render(CHUNK);
    assert_eq!(rig.started(), 1, "{:?}", rig.log);
}

#[test]
fn late_failure_of_the_next_track_is_still_told() {
    let mut rig = Rig::with(Scripted::provider(&[
        ("a", ok(engine_fixture("sine-a.flac"))),
        ("b", Script { slow: true, ..broken() }),
    ]));
    rig.player.play_source(scripted(&["a", "b"]), None);
    rig.pump();
    rig.render_raw(CUT + 4 * CHUNK);
    rig.pump();
    let told = rig.notices();
    assert!(matches!(told[..], [Notice::Unplayable { .. }]), "{told:?}");
}

/// Every entry failing as the next pass's opening ends the run without leaving the next pass
/// empty: a later next or play tries them again.
#[test]
fn a_next_pass_that_failed_whole_is_tried_again() {
    let mut rig = Rig::with(Scripted::provider(&[(
        "a",
        Script { fail_from: 1, ..ok(engine_fixture("sine-a.flac")) },
    )]));
    rig.player.set_repeat(Repeat::All);
    rig.player.play_source(scripted(&["a"]), None);
    rig.render(CHUNK);
    assert_eq!(nothing_playable(&rig), 0, "told only where it would have played");
    assert_eq!(rig.player.queue().ahead(1).next_pass.len(), 1);
}

#[test]
fn failed_direct_pick_only_says_so() {
    let mut rig = Rig::with(Scripted::provider(&[("x", broken())]));
    rig.player.play_source(scripted(&["x"]), Some(EntryId(1)));
    rig.render(CHUNK);
    let told = rig.notices();
    assert!(matches!(told[..], [Notice::Unplayable { .. }]), "{told:?}");
}

#[test]
fn stale_failure_of_a_withdrawn_next_track_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.flac");
    fs::write(&bad, b"not audio").unwrap();
    let mut rig = Rig::with(Scripted::provider(&[
        ("a", ok(engine_fixture("sine.flac"))),
        ("bad", ok(bad)),
        ("c", ok(engine_fixture("sine-b.flac"))),
    ]));
    rig.player.play_source(scripted(&["a", "bad", "c"]), None);
    // The next track fails to open while this chunk plays; its event comes with the next one.
    rig.render(CHUNK);
    rig.player.pick(EntryId(1));
    rig.render(SINE);
    assert_matches(&rig.audio[2 * CHUNK..], &reference(), "the picked track plays from its start");
    // `bad` is told only where it would follow the restarted track, not when withdrawn.
    let ended = rig.frames_of(|logged| matches!(logged, Logged::Ended))[0];
    let told = rig.frames_of(|logged| matches!(logged, Logged::Notice(_)));
    assert!(told.iter().all(|&frame| frame >= ended), "{:?}", rig.log);
}

#[test]
fn stack_change_during_a_load_lines_up_after_it() {
    let mut rig = Rig::with(Scripted::provider(&[
        ("a", ok(engine_fixture("sine.flac"))),
        ("s", Script { slow: true, ..ok(engine_fixture("sine-a.flac")) }),
        ("x", ok(engine_fixture("sine-b.flac"))),
    ]));
    rig.player.play_source(scripted(&["a", "s"]), None);
    rig.render(CHUNK);
    rig.player.pick(EntryId(2));
    rig.player.push_next(script_track("x"));
    rig.render(2 * SINE);
    assert_eq!(rig.started(), 3, "{:?}", rig.log);
}

/// A queue over scripted ids whose current track is the first, as a restart finds it.
fn restored(ids: &[&str]) -> Queue {
    let current = Current { track: script_track(ids[0]), entry: Some(EntryId(1)) };
    let state = QueueState {
        entries: scripted(ids),
        cursor: Some(0),
        current: Some(current),
        ..QueueState::default()
    };
    Queue::restore(state, fastrand::Rng::with_seed(1))
}

#[test]
fn restore_loads_paused_at_the_saved_position() {
    let mut rig = Rig::with(Scripted::provider(&[
        ("a", ok(engine_fixture("sine.flac"))),
        ("b", ok(engine_fixture("sine-b.flac"))),
    ]));
    rig.player.restore(restored(&["a", "b"]), Duration::from_millis(200));
    rig.render(CHUNK);
    assert!(rig.player.engine().unwrap().is_paused());
    assert!(rig.audio.iter().all(|&sample| sample == 0.0), "nothing heard while paused");
    let at = rig.player.position().unwrap();
    assert!(at.abs_diff(Duration::from_millis(200)) < Duration::from_millis(1), "at {at:?}");
    rig.player.play();
    rig.render(4 * CHUNK);
    let from = 2 * SEGMENT;
    assert_matches(&rig.audio[2 * CHUNK..], &reference()[from..from + 6 * CHUNK], "resumes there");
}

#[test]
fn position_before_started_is_the_resume_target() {
    let mut rig = Rig::with(Scripted::provider(&[(
        "a",
        Script { slow: true, ..ok(engine_fixture("sine.flac")) },
    )]));
    rig.player.restore(restored(&["a"]), Duration::from_millis(300));
    assert_eq!(rig.player.position(), Some(Duration::from_millis(300)));
}

#[test]
fn unplayable_restored_track_stops_with_one_notice() {
    let mut rig = Rig::with(Scripted::provider(&[("a", broken()), ("b", broken())]));
    let queue = restored(&["a", "b"]);
    let state = queue.state();
    rig.player.restore(queue, Duration::from_millis(300));
    rig.render(CHUNK);
    let told = rig.notices();
    assert!(
        matches!(told[..], [Notice::Unplayable { track, .. }] if *track == script_track("a")),
        "{told:?}"
    );
    assert_eq!(rig.player.engine().unwrap().position(), None, "nothing loaded");
    assert_eq!(rig.player.queue().state(), state);
}

#[test]
fn play_after_a_sequential_end_replays_the_current_pick() {
    let mut rig = Rig::with(Scripted::provider(&[
        ("a", ok(engine_fixture("sine-a.flac"))),
        ("b", ok(engine_fixture("sine-b.flac"))),
    ]));
    rig.player.play_source(scripted(&["a", "b"]), None);
    rig.render(SINE + 4 * CHUNK);
    assert_eq!(rig.started(), 2, "{:?}", rig.log);
    rig.player.play();
    rig.render(4 * CHUNK);
    assert_eq!(rig.started(), 3, "{:?}", rig.log);
    let current = rig.player.queue().current().map(|pick| pick.track.clone());
    assert_eq!(current, Some(script_track("b")));
}

#[test]
fn failed_restore_keeps_the_position_for_play() {
    let dir = tempfile::tempdir().unwrap();
    let late = dir.path().join("late.flac");
    let mut rig = Rig::with(Scripted::provider(&[("a", ok(late.clone()))]));
    rig.player.restore(restored(&["a"]), Duration::from_millis(200));
    rig.render(CHUNK);
    assert_eq!(rig.notices().len(), 1, "{:?}", rig.log);
    assert_eq!(rig.player.position(), Some(Duration::from_millis(200)), "kept to be saved");
    assert!(rig.player.queue().failed(EntryId(1)));
    fs::copy(engine_fixture("sine.flac"), &late).unwrap();
    rig.player.play();
    rig.render(4 * CHUNK);
    assert!(!rig.player.queue().failed(EntryId(1)), "it played on the retry");
    let from = 2 * SEGMENT;
    let heard = &rig.audio[2 * CHUNK..];
    assert_matches(heard, &reference()[from..from + 6 * CHUNK], "plays from the saved position");
}

#[test]
fn lyric_clock_follows_pause_seek_and_gapless_repeat() {
    let library = sine_library(&[]);
    let mut rig = Rig::new(&library);
    let lyrics = lyrics::parse("[0:00]first\n[0:00.1]second", None).unwrap();
    let line = |rig: &Rig| lyrics.current(rig.player.position(), 0);
    rig.player.set_repeat(Repeat::One);
    rig.player.play_source(library.entries(&[("long.flac", 0)]), None);
    rig.render(SEGMENT);
    assert_eq!(line(&rig), Some(1));
    rig.player.engine().unwrap().pause();
    rig.render(SEGMENT);
    assert_eq!(line(&rig), Some(1));
    let before = rig.player.clock();
    rig.player.seek(Duration::ZERO);
    rig.player.play();
    rig.render(CHUNK * 4);
    let after = rig.player.clock();
    assert_eq!(after.seeks, before.seeks + 1);
    assert!(!after.seeking);
    assert_eq!(line(&rig), Some(0));
    for _ in 0..SINE.div_ceil(CHUNK) {
        rig.render(CHUNK);
        if rig.started() == 2 {
            break;
        }
    }
    assert_eq!(rig.started(), 2);
    assert_eq!(line(&rig), Some(0));
}
