//! A fixture library played through the queue, the local provider and the engine's test output.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use app::player::{Notice, Player, PlayerEvent, Providers};
use app::queue::{EntryId, Repeat, SourceEntry};
use app::store::{Store, open, open_reader};
use app::{LocalProvider, path_blob, sync};
use engine::{Engine, Event, TestOutput};
use provider::{Input, Provider, ReplayGain, Source, TrackRef};

const RATE: u32 = 44_100;
/// Frames rendered between event pumps; `Ended` is located to within one chunk.
const CHUNK: usize = 64;
/// Frames of the engine's sine fixture, and where its two cut halves meet.
const SINE: usize = 26_460;
const CUT: usize = 11_964;
/// The second CUE track starts at 00:00:15, i.e. 200 ms.
const SEGMENT: usize = 8_820;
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
        let local: Arc<dyn Provider> =
            Arc::new(LocalProvider::new(open_reader(&library.db()).unwrap()));
        let providers = Providers::from([(local.name(), local)]);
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
        loop {
            match self.events.recv_timeout(Duration::from_millis(1)) {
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
                Err(_) if !self.player.resolving() => return,
                Err(_) => {}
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
