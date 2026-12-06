//! Plays the queue on the engine: resolves picks through providers, lines up the next track
//! and skips what cannot play.

use std::collections::HashMap;
use std::sync::Arc;

use engine::{Engine, Event, Token};
use provider::{Playback, Provider, TrackRef};
use tokio::runtime::Handle;

use crate::queue::{EntryId, Origin, Pick, Queue, Repeat, SourceEntry, StackId};

pub type Providers = HashMap<&'static str, Arc<dyn Provider>>;

/// Feeds resolve results back to the loop that calls `Player::handle`.
pub type Feed = Arc<dyn Fn(PlayerEvent) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestId(u64);

#[derive(Debug)]
pub enum PlayerEvent {
    Engine(Event),
    Resolved { request: RequestId, result: Result<Playback, provider::Error> },
}

/// What the user should be told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    Unplayable {
        track: TrackRef,
        reason: String,
    },
    /// Every entry failed in a row; playback stopped.
    NothingPlayable,
    /// The output device changed under playback.
    Device(String),
}

/// Where to look when a loaded pick fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Forward,
    Backward,
    /// Chosen directly: stay on it rather than play something not chosen.
    Stay,
}

/// The track lined up to follow the one heard.
struct Lined {
    pick: Pick,
    request: RequestId,
    /// Set once the engine took it.
    token: Option<Token>,
}

pub struct Player {
    engine: Engine,
    queue: Queue,
    providers: Providers,
    runtime: Handle,
    feed: Feed,
    next_request: u64,
    /// Resolves sent and not handled yet.
    in_flight: usize,
    /// The latest load being resolved; older results are dropped.
    loading: Option<(RequestId, Pick, Direction)>,
    lined: Option<Lined>,
    /// Picks the engine was given, until they start or fail.
    tokens: HashMap<Token, (Pick, Direction)>,
    heard: Option<Token>,
    /// Told when the heard track ends, where a skipped next track would have started.
    held: Vec<Notice>,
    /// Failures since a track last started.
    failures: usize,
}

impl Player {
    pub fn new(
        engine: Engine,
        providers: Providers,
        runtime: Handle,
        feed: Feed,
        rng: fastrand::Rng,
    ) -> Self {
        Self {
            engine,
            queue: Queue::new(rng),
            providers,
            runtime,
            feed,
            next_request: 0,
            in_flight: 0,
            loading: None,
            lined: None,
            tokens: HashMap::new(),
            heard: None,
            held: Vec::new(),
            failures: 0,
        }
    }

    /// Plays a new source from `start`, or from its first entry (a random one under shuffle).
    pub fn play_source(&mut self, entries: Vec<SourceEntry>, start: Option<EntryId>) {
        let direction = if start.is_some() { Direction::Stay } else { Direction::Forward };
        if let Some(pick) = self.queue.replace(entries, start) {
            self.load(pick, direction);
        }
    }

    pub fn pick(&mut self, id: EntryId) {
        if let Some(pick) = self.queue.pick(id) {
            self.load(pick, Direction::Stay);
        }
    }

    /// Past the last entry in sequential order, playback stops.
    pub fn next(&mut self) {
        match self.queue.manual_next() {
            Some(pick) => self.load(pick, Direction::Forward),
            None => self.stop(),
        }
    }

    pub fn prev(&mut self) {
        if let Some(pick) = self.queue.prev() {
            self.load(pick, Direction::Backward);
        }
    }

    pub fn push_next(&mut self, track: TrackRef) -> StackId {
        let id = self.queue.push_next(track);
        self.line_up();
        id
    }

    pub fn remove_next(&mut self, id: StackId) {
        self.queue.remove_next(id);
        self.line_up();
    }

    pub fn move_next(&mut self, id: StackId, to: usize) {
        self.queue.move_next(id, to);
        self.line_up();
    }

    pub fn set_repeat(&mut self, repeat: Repeat) {
        self.queue.set_repeat(repeat);
        self.line_up();
    }

    pub fn set_shuffle(&mut self, on: bool) {
        self.queue.set_shuffle(on);
        self.line_up();
    }

    pub fn update_source(&mut self, entries: Vec<SourceEntry>) {
        self.queue.update_source(entries);
        self.line_up();
    }

    pub fn stop(&mut self) {
        self.engine.stop();
        self.loading = None;
        self.lined = None;
        self.heard = None;
        self.held.clear();
    }

    /// Transport controls that leave the queue alone: pause, play, seek, volume.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    /// Whether a resolve result is still to come.
    pub fn resolving(&self) -> bool {
        self.in_flight > 0
    }

    pub fn handle(&mut self, event: PlayerEvent) -> Vec<Notice> {
        let mut notices = Vec::new();
        match event {
            PlayerEvent::Resolved { request, result } => {
                self.in_flight -= 1;
                self.resolved(request, result, &mut notices);
            }
            PlayerEvent::Engine(event) => self.engine_event(event, &mut notices),
        }
        notices
    }

    /// Navigation starts playback, also when paused.
    fn load(&mut self, pick: Pick, direction: Direction) {
        self.engine.play();
        self.held.clear();
        self.lined = None;
        let request = self.resolve(&pick);
        self.loading = Some((request, pick, direction));
    }

    fn resolve(&mut self, pick: &Pick) -> RequestId {
        let request = RequestId(self.next_request);
        self.next_request += 1;
        self.in_flight += 1;
        let provider = self.providers.get(pick.track.provider.as_str()).cloned();
        let id = pick.track.id.clone();
        let feed = Arc::clone(&self.feed);
        self.runtime.spawn(async move {
            let result = match provider {
                Some(provider) => provider.resolve(&id).await,
                None => Err(provider::Error::Unplayable("unknown provider".into())),
            };
            feed(PlayerEvent::Resolved { request, result });
        });
        request
    }

    fn resolved(
        &mut self,
        request: RequestId,
        result: Result<Playback, provider::Error>,
        notices: &mut Vec<Notice>,
    ) {
        let source = match result {
            Ok(Playback::Engine(source)) => Ok(source),
            Ok(Playback::Remote) => Err("remote playback is not supported".to_owned()),
            Err(error) => Err(error.to_string()),
        };
        if self.loading.as_ref().is_some_and(|(id, ..)| *id == request) {
            let (_, pick, direction) = self.loading.take().expect("checked");
            match source {
                Ok(source) => {
                    let token = self.engine.load(source);
                    self.tokens.insert(token, (pick, direction));
                }
                Err(reason) => self.load_failed(pick, direction, reason, notices),
            }
        } else if self.lined.as_ref().is_some_and(|lined| lined.request == request) {
            match source {
                Ok(source) => {
                    let token = self.engine.set_next(source);
                    let lined = self.lined.as_mut().expect("checked");
                    lined.token = Some(token);
                    self.tokens.insert(token, (lined.pick.clone(), Direction::Forward));
                }
                Err(reason) => {
                    let lined = self.lined.take().expect("checked");
                    self.next_failed(lined.pick, reason);
                }
            }
        }
    }

    fn engine_event(&mut self, event: Event, notices: &mut Vec<Notice>) {
        match event {
            Event::Started { token, .. } => {
                self.heard = Some(token);
                if self.lined.as_ref().is_some_and(|lined| lined.token == Some(token)) {
                    self.lined = None;
                }
                if let Some((pick, _)) = self.tokens.remove(&token) {
                    self.queue.advance_to(&pick);
                    self.failures = 0;
                    self.line_up();
                }
            }
            Event::Ended { token } => {
                notices.append(&mut self.held);
                if self.heard == Some(token) {
                    self.heard = None;
                }
            }
            Event::Failed { token, error } => {
                let reason = error.to_string();
                if self.lined.as_ref().is_some_and(|lined| lined.token == Some(token)) {
                    let lined = self.lined.take().expect("checked");
                    self.tokens.remove(&token);
                    self.next_failed(lined.pick, reason);
                } else if let Some((pick, direction)) = self.tokens.remove(&token) {
                    self.load_failed(pick, direction, reason, notices);
                } else if self.heard == Some(token) {
                    // The engine goes on into the next track, if one is lined up.
                    self.heard = None;
                    let track = self.queue.current().map(|pick| pick.track.clone());
                    notices.extend(track.map(|track| Notice::Unplayable { track, reason }));
                }
            }
            Event::DeviceFallback { requested } => {
                notices.push(Notice::Device(format!("{requested} not found, using the default")));
            }
            Event::DeviceLost { reason } => notices.push(Notice::Device(reason)),
        }
    }

    /// Lines up what follows the heard track, replacing a stale choice.
    fn line_up(&mut self) {
        if self.heard.is_none() {
            return;
        }
        let want = self.queue.upcoming();
        self.line_up_pick(want);
    }

    fn line_up_pick(&mut self, want: Option<Pick>) {
        if self.lined.as_ref().map(|lined| &lined.pick) == want.as_ref() {
            return;
        }
        if let Some(Lined { token: Some(token), .. }) = self.lined.take() {
            self.tokens.remove(&token);
            self.engine.clear_next();
        }
        if let Some(pick) = want {
            let request = self.resolve(&pick);
            self.lined = Some(Lined { pick, request, token: None });
        }
    }

    /// Counts a failure; `false` once every entry failed in a row.
    fn count_failure(&mut self) -> bool {
        self.failures += 1;
        self.failures < self.queue.len().max(1)
    }

    /// The pick lined up next cannot play: it counts as passed at once, so the one after it is
    /// lined up in its place and the skip stays gapless.
    fn next_failed(&mut self, pick: Pick, reason: String) {
        self.held.push(Notice::Unplayable { track: pick.track.clone(), reason });
        if !self.count_failure() {
            self.held.push(Notice::NothingPlayable);
            return;
        }
        self.queue.advance_to(&pick);
        // Under repeat-one a failing track moves on instead of retrying forever.
        let want = if pick.origin == Origin::Again {
            self.queue.manual_next()
        } else {
            self.queue.upcoming()
        };
        self.line_up_pick(want);
    }

    fn load_failed(
        &mut self,
        pick: Pick,
        direction: Direction,
        reason: String,
        notices: &mut Vec<Notice>,
    ) {
        notices.push(Notice::Unplayable { track: pick.track.clone(), reason });
        if !self.count_failure() {
            self.stop();
            notices.push(Notice::NothingPlayable);
            return;
        }
        self.queue.advance_to(&pick);
        let skip = match direction {
            Direction::Forward => self.queue.manual_next(),
            Direction::Backward => self.queue.prev(),
            Direction::Stay => None,
        };
        match skip {
            Some(next) if next.origin != Origin::Again => self.load(next, direction),
            _ => self.stop(),
        }
    }
}
