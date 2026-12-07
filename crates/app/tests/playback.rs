//! A fixture library played through the queue, the local provider and the engine's test output.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::player::{Notice, Player, PlayerEvent, Providers};
use app::queue::{Current, EntryId, Queue, QueueState, Repeat, SourceEntry};
use app::store::{Store, open, open_reader};
use app::{LocalProvider, path_blob, sync};
use engine::{Engine, Event, TestOutput};
use provider::{BoxFuture, Input, Playback, Provider, ReplayGain, Source, TrackRef};

const RATE: u32 = 44_100;
/// Frames rendered between event pumps; `Ended` is located to within one chunk.
const CHUNK: usize = 64;
/// Frames of the engine's sine fixture, and where its two cut halves meet.
const SINE: usize = 26_460;
const CUT: usize = 11_964;
/// The second CUE track starts at 00:00:15, i.e. 200 ms.
const SEGMENT: usize = 8_820;
/// Bounds a test's wait for a resolve; scripted slow ones take `SLOW`.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
const SLOW: Duration = Duration::from_millis(100);
const SHEET: &str = "FILE \"img.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n  \
                     TRACK 02 AUDIO\n    INDEX 01 00:00:15\n";

fn engine_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/fixtures").join(name)
}

fn app_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio").join(name)
}

/// A synced library in a temp dir; `gone` files are deleted after the sync.
struct Library {
    dir: tempfile::TempDir,
    root: PathBuf,
    _store: Store,
}

impl Library {
    fn new(files: &[(&str, PathBuf)], gone: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        fs::create_dir(&root).unwrap();
        for (name, from) in files {
            fs::copy(from, root.join(name)).unwrap();
        }
        fs::write(root.join("img.cue"), SHEET).unwrap();
        let store = Store::spawn(open(&dir.path().join("store.db")).unwrap()).unwrap();
        let roots = [root.clone()];
        sync(&store.handle(), &roots, &[], &AtomicBool::new(false)).unwrap().unwrap();
        for name in gone {
            fs::remove_file(root.join(name)).unwrap();
        }
        Self { dir, root, _store: store }
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("store.db")
    }

    /// Source entries for `(file, CUE track)` pairs, numbered from 1.
    fn entries(&self, tracks: &[(&str, u32)]) -> Vec<SourceEntry> {
        let conn = open_reader(&self.db()).unwrap();
        (1..)
            .zip(tracks)
            .map(|(n, &(name, cue_track))| {
                let path = path_blob(&self.root.join(name)).unwrap();
                let id: i64 = conn
                    .query_row(
                        "SELECT id FROM tracks WHERE path = ?1 AND cue_track = ?2",
                        rusqlite::params![path, cue_track],
                        |row| row.get(0),
                    )
                    .unwrap();
                let track = TrackRef { provider: "local".into(), id: id.to_string() };
                SourceEntry { id: EntryId(n), track }
            })
            .collect()
    }
}

#[derive(Debug)]
enum Logged {
    Started,
    Ended,
    Notice(Notice),
}

struct Rig {
    player: Player,
    output: TestOutput,
    events: Receiver<PlayerEvent>,
    /// Frames rendered so far, and what happened by then.
    frame: usize,
    log: Vec<(usize, Logged)>,
    audio: Vec<f32>,
    _runtime: tokio::runtime::Runtime,
}

impl Rig {
    fn new(library: &Library) -> Self {
        let local: Arc<dyn Provider> =
            Arc::new(LocalProvider::new(open_reader(&library.db()).unwrap()));
        Self::with(local)
    }

    fn with(provider: Arc<dyn Provider>) -> Self {
        let (tx, events) = mpsc::channel();
        let engine_tx = Mutex::new(tx.clone());
        let (engine, output) = Engine::with_test_output(RATE, move |event| {
            let _ = engine_tx.lock().unwrap().send(PlayerEvent::Engine(event));
        })
        .unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let providers = Providers::from([(provider.name(), provider)]);
        let tx = Mutex::new(tx);
        let feed = Arc::new(move |event| {
            let _ = tx.lock().unwrap().send(event);
        });
        let player = Player::new(
            engine,
            providers,
            runtime.handle().clone(),
            feed,
            fastrand::Rng::with_seed(1),
        );
        Self {
            player,
            output,
            events,
            frame: 0,
            log: Vec::new(),
            audio: Vec::new(),
            _runtime: runtime,
        }
    }

    /// Hands every event to the player until no resolve is pending.
    fn pump(&mut self) {
        self.pump_until(|player| !player.resolving());
    }

    /// Hands over the events already sent, leaving pending resolves to come later.
    fn pump_ready(&mut self) {
        self.pump_until(|_| true);
    }

    fn pump_until(&mut self, settled: fn(&Player) -> bool) {
        loop {
            let wait = if settled(&self.player) { Duration::ZERO } else { RESOLVE_TIMEOUT };
            match self.events.recv_timeout(wait) {
                Ok(event) => {
                    match &event {
                        PlayerEvent::Engine(Event::Started { .. }) => {
                            self.log.push((self.frame, Logged::Started));
                        }
                        PlayerEvent::Engine(Event::Ended { .. }) => {
                            self.log.push((self.frame, Logged::Ended));
                        }
                        _ => {}
                    }
                    for notice in self.player.handle(event) {
                        self.log.push((self.frame, Logged::Notice(notice)));
                    }
                }
                Err(_) if settled(&self.player) => return,
                Err(_) => panic!("a resolve never came back"),
            }
        }
    }

    fn render(&mut self, frames: usize) {
        self.pump();
        for _ in 0..frames.div_ceil(CHUNK) {
            self.audio.extend(self.output.render(CHUNK));
            self.frame += CHUNK;
            self.pump();
        }
    }

    /// Renders without waiting for resolves, as a slow provider would let playback run on.
    fn render_raw(&mut self, frames: usize) {
        for _ in 0..frames.div_ceil(CHUNK) {
            self.audio.extend(self.output.render(CHUNK));
            self.frame += CHUNK;
            self.pump_ready();
        }
    }

    fn started(&self) -> usize {
        self.frames_of(|logged| matches!(logged, Logged::Started)).len()
    }

    fn notices(&self) -> Vec<&Notice> {
        self.log
            .iter()
            .filter_map(|(_, logged)| match logged {
                Logged::Notice(notice) => Some(notice),
                _ => None,
            })
            .collect()
    }

    fn frames_of(&self, what: fn(&Logged) -> bool) -> Vec<usize> {
        self.log.iter().filter(|(_, logged)| what(logged)).map(|&(frame, _)| frame).collect()
    }
}

/// The engine's sine fixture, uncut, as interleaved stereo.
fn reference() -> Vec<f32> {
    let (mut engine, mut output) = Engine::with_test_output(RATE, |_| {}).unwrap();
    let path = engine_fixture("sine.flac");
    engine.load(Source { input: Input::File(path), segment: None, gain: ReplayGain::default() });
    output.render_to_end()
}

fn assert_matches(got: &[f32], expected: &[f32], what: &str) {
    assert!(
        got.len() >= expected.len(),
        "{what}: {} samples, expected {}",
        got.len(),
        expected.len()
    );
    for (i, (got, expected)) in got.iter().zip(expected).enumerate() {
        assert!((got - expected).abs() < 1e-6, "{what}: sample {i} is {got}, expected {expected}");
    }
}

/// Asserts that each frame lies within the chunk ending at or after `at`.
fn assert_near(frames: &[usize], at: &[usize], what: &str) {
    assert_eq!(frames.len(), at.len(), "{what}: {frames:?}");
    for (&frame, &at) in frames.iter().zip(at) {
        assert!((at..at + CHUNK).contains(&frame), "{what}: at {frame}, expected {at}");
    }
}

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

/// How a scripted id resolves.
#[derive(Clone)]
struct Script {
    path: PathBuf,
    /// Resolves from this one on (counted from 0) fail.
    fail_from: usize,
    slow: bool,
}

fn ok(path: PathBuf) -> Script {
    Script { path, fail_from: usize::MAX, slow: false }
}

fn broken() -> Script {
    Script { path: PathBuf::new(), fail_from: 0, slow: false }
}

/// A provider whose ids resolve, fail or lag as scripted.
struct Scripted {
    scripts: HashMap<String, Script>,
    resolved: Mutex<HashMap<String, usize>>,
}

impl Scripted {
    fn provider(scripts: &[(&str, Script)]) -> Arc<dyn Provider> {
        let scripts = scripts.iter().map(|(id, script)| ((*id).to_owned(), script.clone()));
        Arc::new(Self { scripts: scripts.collect(), resolved: Mutex::default() })
    }
}

impl Provider for Scripted {
    fn name(&self) -> &'static str {
        "script"
    }

    fn resolve<'a>(
        &'a self,
        track_id: &'a str,
    ) -> BoxFuture<'a, Result<Playback, provider::Error>> {
        Box::pin(async move {
            let script = self.scripts[track_id].clone();
            if script.slow {
                tokio::task::spawn_blocking(|| std::thread::sleep(SLOW)).await.unwrap();
            }
            let count = {
                let mut resolved = self.resolved.lock().unwrap();
                let count = resolved.entry(track_id.to_owned()).or_default();
                *count += 1;
                *count - 1
            };
            if count >= script.fail_from {
                return Err(provider::Error::Unplayable("scripted".into()));
            }
            let input = Input::File(script.path);
            Ok(Playback::Engine(Source { input, segment: None, gain: ReplayGain::default() }))
        })
    }
}

/// Source entries for scripted ids, numbered from 1.
fn scripted(ids: &[&str]) -> Vec<SourceEntry> {
    (1..).zip(ids).map(|(n, id)| SourceEntry { id: EntryId(n), track: script_track(id) }).collect()
}

fn script_track(id: &str) -> TrackRef {
    TrackRef { provider: "script".into(), id: (*id).to_owned() }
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
    assert!(rig.player.engine().is_paused());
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
    assert_eq!(rig.player.position(), None);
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
