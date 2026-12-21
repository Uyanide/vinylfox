//! A fixture library played through the queue, the local provider and the engine's test output.
#![allow(dead_code, reason = "each test crate uses its own part")]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use engine::{Engine, Event, TestOutput};
use library::{local::LocalProvider, sync};
use playback::player::{Notice, Player, PlayerEvent};
use playback::session::Session;
use provider::Providers;
use provider::{BoxFuture, Input, Playback, Provider, ReplayGain, Source, TrackRef};
use queue::{EntryId, SourceEntry};
use store::path::path_blob;
use store::{Store, StoreHandle, open, open_reader};

pub const RATE: u32 = 44_100;
/// Frames rendered between event pumps; `Ended` is located to within one chunk.
pub const CHUNK: usize = 64;
/// Frames of the engine's sine fixture, and where its two cut halves meet.
pub const SINE: usize = 26_460;
pub const CUT: usize = 11_964;
/// The second CUE track starts at 00:00:15, i.e. 200 ms.
pub const SEGMENT: usize = 8_820;
/// Bounds a test's wait for a resolve; scripted slow ones take `SLOW`.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
const SLOW: Duration = Duration::from_millis(100);
const SHEET: &str = "FILE \"img.flac\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n  \
                     TRACK 02 AUDIO\n    INDEX 01 00:00:15\n";

/// What the rig hands engine and resolve events to.
pub trait Drive {
    fn handle(&mut self, event: PlayerEvent) -> Vec<Notice>;
    fn resolving(&self) -> bool;
    fn player(&self) -> &Player;
}

impl Drive for Player {
    fn handle(&mut self, event: PlayerEvent) -> Vec<Notice> {
        Player::handle(self, event)
    }

    fn resolving(&self) -> bool {
        Player::resolving(self)
    }

    fn player(&self) -> &Player {
        self
    }
}

impl Drive for Session {
    fn handle(&mut self, event: PlayerEvent) -> Vec<Notice> {
        Session::handle(self, event)
    }

    fn resolving(&self) -> bool {
        self.player().resolving()
    }

    fn player(&self) -> &Player {
        Session::player(self)
    }
}

pub fn engine_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/fixtures").join(name)
}

pub fn app_fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio").join(name)
}

/// A synced library in a temp dir; `gone` files are deleted after the sync.
pub struct Library {
    dir: tempfile::TempDir,
    pub root: PathBuf,
    store: Store,
}

impl Library {
    pub fn new(files: &[(&str, PathBuf)], gone: &[&str]) -> Self {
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
        Self { dir, root, store }
    }

    pub fn db(&self) -> PathBuf {
        self.dir.path().join("store.db")
    }

    pub fn store(&self) -> StoreHandle {
        self.store.handle()
    }

    /// Deletes `name` from the library root and syncs again.
    pub fn remove(&self, name: &str) {
        fs::remove_file(self.root.join(name)).unwrap();
        let roots = [self.root.clone()];
        sync(&self.store.handle(), &roots, &[], &AtomicBool::new(false)).unwrap().unwrap();
    }

    /// Source entries for `(file, CUE track)` pairs, numbered from 1.
    pub fn entries(&self, tracks: &[(&str, u32)]) -> Vec<SourceEntry> {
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
pub enum Logged {
    Started,
    Ended,
    Notice(Notice),
}

pub struct Rig<T = Player> {
    pub player: T,
    output: TestOutput,
    pub events: Receiver<PlayerEvent>,
    /// Frames rendered so far, and what happened by then.
    pub frame: usize,
    pub log: Vec<(usize, Logged)>,
    pub audio: Vec<f32>,
    _runtime: tokio::runtime::Runtime,
}

impl Rig {
    pub fn new(library: &Library) -> Self {
        let local: Arc<dyn Provider> =
            Arc::new(LocalProvider::new(open_reader(&library.db()).unwrap()));
        Self::with(local)
    }

    pub fn with(provider: Arc<dyn Provider>) -> Self {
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
        let providers = Providers::from([(provider.id(), provider)]);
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
}

impl<T: Drive> Rig<T> {
    /// The same rig driving what `wrap` makes of its player.
    pub fn map<U>(self, wrap: impl FnOnce(T) -> U) -> Rig<U> {
        let Self { player, output, events, frame, log, audio, _runtime } = self;
        Rig { player: wrap(player), output, events, frame, log, audio, _runtime }
    }

    /// Hands every event to the player until no resolve is pending.
    pub fn pump(&mut self) {
        self.pump_until(|player| !player.resolving());
    }

    /// Hands over the events already sent, leaving pending resolves to come later.
    pub fn pump_ready(&mut self) {
        self.pump_until(|_| true);
    }

    fn pump_until(&mut self, settled: fn(&T) -> bool) {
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
                    let player = self.player.player();
                    if let Some(heard) = player.heard_track() {
                        let current = player.queue().current().map(|pick| &pick.track);
                        assert_eq!(current, Some(heard), "the current track is the one heard");
                    }
                }
                Err(_) if settled(&self.player) => return,
                Err(_) => panic!("a resolve never came back"),
            }
        }
    }

    pub fn render(&mut self, frames: usize) {
        self.pump();
        for _ in 0..frames.div_ceil(CHUNK) {
            self.audio.extend(self.output.render(CHUNK));
            self.frame += CHUNK;
            self.pump();
        }
    }

    /// Renders without waiting for resolves, as a slow provider would let playback run on.
    pub fn render_raw(&mut self, frames: usize) {
        for _ in 0..frames.div_ceil(CHUNK) {
            self.audio.extend(self.output.render(CHUNK));
            self.frame += CHUNK;
            self.pump_ready();
        }
    }

    pub fn started(&self) -> usize {
        self.frames_of(|logged| matches!(logged, Logged::Started)).len()
    }

    pub fn notices(&self) -> Vec<&Notice> {
        self.log
            .iter()
            .filter_map(|(_, logged)| match logged {
                Logged::Notice(notice) => Some(notice),
                _ => None,
            })
            .collect()
    }

    pub fn frames_of(&self, what: fn(&Logged) -> bool) -> Vec<usize> {
        self.log.iter().filter(|(_, logged)| what(logged)).map(|&(frame, _)| frame).collect()
    }
}

/// The engine's sine fixture, uncut, as interleaved stereo.
pub fn reference() -> Vec<f32> {
    let (mut engine, mut output) = Engine::with_test_output(RATE, |_| {}).unwrap();
    let path = engine_fixture("sine.flac");
    engine.load(Source { input: Input::File(path), segment: None, gain: ReplayGain::default() });
    output.render_to_end()
}

pub fn assert_matches(got: &[f32], expected: &[f32], what: &str) {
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
pub fn assert_near(frames: &[usize], at: &[usize], what: &str) {
    assert_eq!(frames.len(), at.len(), "{what}: {frames:?}");
    for (&frame, &at) in frames.iter().zip(at) {
        assert!((at..at + CHUNK).contains(&frame), "{what}: at {frame}, expected {at}");
    }
}

/// How a scripted id resolves.
#[derive(Clone)]
pub struct Script {
    pub path: PathBuf,
    /// Resolves from this one on (counted from 0) fail.
    pub fail_from: usize,
    pub slow: bool,
}

pub fn ok(path: PathBuf) -> Script {
    Script { path, fail_from: usize::MAX, slow: false }
}

pub fn broken() -> Script {
    Script { path: PathBuf::new(), fail_from: 0, slow: false }
}

/// A provider whose ids resolve, fail or lag as scripted.
pub struct Scripted {
    scripts: HashMap<String, Script>,
    resolved: Mutex<HashMap<String, usize>>,
}

impl Scripted {
    pub fn provider(scripts: &[(&str, Script)]) -> Arc<dyn Provider> {
        let scripts = scripts.iter().map(|(id, script)| ((*id).to_owned(), script.clone()));
        Arc::new(Self { scripts: scripts.collect(), resolved: Mutex::default() })
    }
}

impl Provider for Scripted {
    fn id(&self) -> &'static str {
        "script"
    }

    fn name(&self) -> &'static str {
        "脚本"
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
pub fn scripted(ids: &[&str]) -> Vec<SourceEntry> {
    (1..).zip(ids).map(|(n, id)| SourceEntry { id: EntryId(n), track: script_track(id) }).collect()
}

pub fn script_track(id: &str) -> TrackRef {
    TrackRef { provider: "script".into(), id: (*id).to_owned() }
}
