//! Plays the queue on the engine: resolves picks through providers, lines up the next track
//! and skips what cannot play.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use engine::{Engine, Event, Token};
use provider::{Playback, Provider, TrackRef};
use tokio::runtime::Handle;

use crate::queue::{Changes, EntryId, Origin, Pick, Queue, Repeat, SourceEntry, StackId};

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
///
/// A `reason` is a lower layer's error text, kept for the log; the UI tells what happened
/// in its own words and never shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    Unplayable {
        track: TrackRef,
        reason: String,
    },
    /// Every entry failed in a row; playback stopped.
    NothingPlayable,
    /// The configured output device was missing at start; the default device plays instead.
    DeviceMissing {
        requested: String,
    },
    /// The output device went away: playback paused and moved to the default device.
    DeviceLost {
        reason: String,
    },
}

/// Where to look when a loaded pick fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Forward,
    Backward,
    /// Chosen directly: stay on it rather than play something not chosen.
    Stay,
}

/// A pick being resolved to load.
struct Loading {
    request: RequestId,
    pick: Pick,
    direction: Direction,
    /// Where the track starts, past its beginning: a restored or parked position, or a seek
    /// made before it started. Whether it loads paused is up to `load`.
    resume: Option<Duration>,
}

/// A pick the engine was told to load.
struct Loaded {
    token: Token,
    pick: Pick,
    direction: Direction,
    resume: Option<Duration>,
}

/// The track lined up to follow the one heard.
struct Lined {
    pick: Pick,
    request: RequestId,
    /// Set once the engine took it.
    token: Option<Token>,
}

struct Heard {
    token: Token,
    track: TrackRef,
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
    loading: Option<Loading>,
    loaded: Option<Loaded>,
    lined: Option<Lined>,
    /// Next tracks taken back from the engine, which may have started before it got the word.
    ///
    /// Only their `Started` counts; cleared once any track starts.
    withdrawn: Vec<(Token, Pick)>,
    heard: Option<Heard>,
    /// Told when the heard track ends, where a skipped next track would have started.
    held: Vec<Notice>,
    /// Failures since a track last started, and how many end the run: the queue's length when
    /// the run began, since failed stack entries leave the queue.
    failures: usize,
    failure_limit: usize,
    /// Where a track that could not load would have started, if past its beginning; kept for
    /// saving and for the next play.
    parked: Option<Duration>,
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
            loaded: None,
            lined: None,
            withdrawn: Vec::new(),
            heard: None,
            held: Vec::new(),
            failures: 0,
            failure_limit: 0,
            parked: None,
        }
    }

    /// Plays a new source from `start`, or from its first entry (a random one under shuffle).
    ///
    /// A source with nothing to start from stops playback.
    pub fn play_source(&mut self, entries: Vec<SourceEntry>, start: Option<EntryId>) {
        let direction = if start.is_some() { Direction::Stay } else { Direction::Forward };
        match self.queue.replace(entries, start) {
            Some(pick) => self.navigate(pick, direction),
            None => self.stop(),
        }
    }

    /// Takes a saved queue and loads its current track paused at `at`; one that cannot play
    /// is told and stops, keeping the queue.
    pub fn restore(&mut self, queue: Queue, at: Duration) {
        self.stop();
        self.queue = queue;
        self.engine.pause();
        if let Some(pick) = self.queue.resume_pick() {
            self.failures = 0;
            self.load(pick, Direction::Stay, Some(at));
        }
    }

    /// Resumes; with nothing loaded (stopped, or past a sequential end), loads the current
    /// pick, else the first.
    pub fn play(&mut self) {
        if !self.is_idle() {
            self.engine.play();
            return;
        }
        match self.queue.resume_pick() {
            Some(pick) => {
                let parked = self.parked.take();
                self.navigate(pick, Direction::Stay);
                if let Some(at) = parked
                    && let Some(loading) = &mut self.loading
                {
                    loading.resume = Some(at);
                }
            }
            None => match self.queue.manual_next() {
                Some(pick) => self.navigate(pick, Direction::Forward),
                None => self.engine.play(),
            },
        }
    }

    /// Nothing loaded: stopped, past a sequential end, or after a chosen track failed to load.
    pub fn is_idle(&self) -> bool {
        self.heard.is_none()
            && self.loading.is_none()
            && self.loaded.is_none()
            && self.lined.is_none()
    }

    /// Position in the current track; before a restored track starts, where it will.
    pub fn position(&self) -> Option<Duration> {
        let heard = self.heard.as_ref().and_then(|heard| {
            self.engine.position().filter(|position| position.token == heard.token)
        });
        if let Some(position) = heard {
            return Some(position.at);
        }
        let loading = self.loading.as_ref().and_then(|loading| loading.resume);
        loading.or_else(|| self.loaded.as_ref().and_then(|loaded| loaded.resume)).or(self.parked)
    }

    pub fn take_changes(&mut self) -> Changes {
        self.queue.take_changes()
    }

    pub fn peek_changes(&self) -> Changes {
        self.queue.peek_changes()
    }

    /// Points every use of `from` in the queue at `to`, e.g. a relinked library track.
    pub fn retarget(&mut self, from: &TrackRef, to: &TrackRef) {
        self.queue.retarget(from, to);
        self.line_up();
    }

    pub fn pick(&mut self, id: EntryId) {
        if let Some(pick) = self.queue.pick(id) {
            self.navigate(pick, Direction::Stay);
        }
    }

    /// Past the last entry in sequential order, playback stops.
    pub fn next(&mut self) {
        match self.queue.manual_next() {
            Some(pick) => self.navigate(pick, Direction::Forward),
            None => self.stop(),
        }
    }

    pub fn prev(&mut self) {
        if let Some(pick) = self.queue.prev() {
            self.navigate(pick, Direction::Backward);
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
        self.loaded = None;
        self.lined = None;
        self.withdrawn.clear();
        self.heard = None;
        self.held.clear();
        self.failures = 0;
        self.parked = None;
    }

    /// Seeks the current track; one not started yet starts there, a parked one plays from
    /// there next.
    pub fn seek(&mut self, to: Duration) {
        if let Some(at) = &mut self.parked {
            *at = to;
            return;
        }
        // The resolve seeks to `resume` once the engine has the track.
        if let Some(loading) = &mut self.loading {
            loading.resume = Some(to);
            return;
        }
        if let Some(loaded) = &mut self.loaded {
            loaded.resume = Some(to);
        }
        self.engine.seek(to);
    }

    /// Transport controls that leave the queue alone: pause, play, volume.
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
                self.in_flight = self.in_flight.saturating_sub(1);
                self.resolved(request, result, &mut notices);
            }
            PlayerEvent::Engine(event) => self.engine_event(event, &mut notices),
        }
        notices
    }

    /// A user's choice: a fresh run of failures.
    fn navigate(&mut self, pick: Pick, direction: Direction) {
        self.failures = 0;
        self.load(pick, direction, None);
    }

    /// Navigation starts playback, also when paused; a restore (`resume`) keeps it paused.
    fn load(&mut self, pick: Pick, direction: Direction, resume: Option<Duration>) {
        if resume.is_none() {
            self.engine.play();
        }
        self.held.clear();
        self.parked = None;
        self.withdraw_lined();
        self.loaded = None;
        let request = self.resolve(&pick);
        self.loading = Some(Loading { request, pick, direction, resume });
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
        if let Some(Loading { pick, direction, resume, .. }) =
            self.loading.take_if(|loading| loading.request == request)
        {
            match source {
                Ok(source) => {
                    let token = self.engine.load(source);
                    if let Some(at) = resume {
                        self.engine.seek(at);
                    }
                    self.loaded = Some(Loaded { token, pick, direction, resume });
                }
                Err(reason) => self.load_failed(pick, direction, resume, reason, notices),
            }
        } else if let Some(lined) = self.lined.as_mut().filter(|lined| lined.request == request) {
            match source {
                Ok(source) => lined.token = Some(self.engine.set_next(source)),
                Err(reason) => {
                    let lined = self.lined.take().expect("checked");
                    self.next_failed(lined.pick, reason, notices);
                }
            }
        }
    }

    fn engine_event(&mut self, event: Event, notices: &mut Vec<Notice>) {
        match event {
            Event::Started { token, .. } => self.started(token),
            Event::Ended { token } => {
                if self.heard.as_ref().is_some_and(|heard| heard.token == token) {
                    self.heard = None;
                    notices.append(&mut self.held);
                }
            }
            Event::Failed { token, error } => {
                let reason = error.to_string();
                if self.lined.as_ref().is_some_and(|lined| lined.token == Some(token)) {
                    let lined = self.lined.take().expect("checked");
                    self.next_failed(lined.pick, reason, notices);
                } else if let Some(loaded) = self.loaded.take_if(|loaded| loaded.token == token) {
                    self.load_failed(loaded.pick, loaded.direction, loaded.resume, reason, notices);
                } else if let Some(heard) = self.heard.take_if(|heard| heard.token == token) {
                    // The engine goes on into the next track, if one is lined up.
                    notices.append(&mut self.held);
                    notices.push(Notice::Unplayable { track: heard.track, reason });
                }
            }
            Event::DeviceFallback { requested } => {
                notices.push(Notice::DeviceMissing { requested })
            }
            Event::DeviceLost { reason } => notices.push(Notice::DeviceLost { reason }),
        }
    }

    /// A track we did not ask for (or no longer track) starting is ignored.
    fn started(&mut self, token: Token) {
        let pick = if let Some(loaded) = self.loaded.take_if(|loaded| loaded.token == token) {
            Some(loaded.pick)
        } else if let Some(lined) = self.lined.take_if(|lined| lined.token == Some(token)) {
            Some(lined.pick)
        } else {
            let at = self.withdrawn.iter().position(|(withdrawn, _)| *withdrawn == token);
            at.map(|at| self.withdrawn.swap_remove(at).1)
        };
        self.withdrawn.clear();
        let Some(pick) = pick else { return };
        self.queue.advance_to(&pick);
        self.failures = 0;
        self.heard = Some(Heard { token, track: pick.track });
        self.line_up();
    }

    /// Lines up what follows the heard track, replacing a stale choice; a pending load lines
    /// up once it starts.
    fn line_up(&mut self) {
        if self.heard.is_none() || self.loading.is_some() {
            return;
        }
        let want = self.queue.upcoming();
        self.line_up_pick(want);
    }

    fn line_up_pick(&mut self, want: Option<Pick>) {
        if self.lined.as_ref().map(|lined| &lined.pick) == want.as_ref() {
            return;
        }
        self.withdraw_lined();
        if let Some(pick) = want {
            let request = self.resolve(&pick);
            self.lined = Some(Lined { pick, request, token: None });
        }
    }

    /// Takes the lined-up track back from the engine at once, so a slow replacement cannot
    /// let it play.
    fn withdraw_lined(&mut self) {
        if let Some(Lined { pick, token: Some(token), .. }) = self.lined.take() {
            self.engine.clear_next();
            self.withdrawn.push((token, pick));
        }
    }

    /// Counts a failure; `false` once a whole pass over the queue failed in a row.
    fn count_failure(&mut self) -> bool {
        if self.failures == 0 {
            self.failure_limit = self.queue.len().max(1);
        }
        self.failures += 1;
        self.failures < self.failure_limit
    }

    /// The pick lined up next cannot play: it counts as passed at once, so the one after it is
    /// lined up in its place and the skip stays gapless.
    ///
    /// Its notice waits for the heard track's end, or goes out now when nothing is heard.
    fn next_failed(&mut self, pick: Pick, reason: String, notices: &mut Vec<Notice>) {
        let mut told = vec![Notice::Unplayable { track: pick.track.clone(), reason }];
        self.queue.advance_to(&pick);
        let more = self.count_failure();
        if !more {
            told.push(Notice::NothingPlayable);
        }
        if self.heard.is_some() { &mut self.held } else { notices }.append(&mut told);
        if !more {
            return;
        }
        // Manual next also under repeat-one: a failing track moves on instead of retrying.
        let want = self.queue.manual_next();
        self.line_up_pick(want);
    }

    fn load_failed(
        &mut self,
        pick: Pick,
        direction: Direction,
        resume: Option<Duration>,
        reason: String,
        notices: &mut Vec<Notice>,
    ) {
        notices.push(Notice::Unplayable { track: pick.track.clone(), reason });
        self.queue.advance_to(&pick);
        if direction == Direction::Stay {
            self.stop();
            self.parked = resume;
            return;
        }
        if !self.count_failure() {
            self.stop();
            notices.push(Notice::NothingPlayable);
            return;
        }
        let skip = match direction {
            Direction::Forward => self.queue.manual_next(),
            Direction::Backward | Direction::Stay => self.queue.prev(),
        };
        match skip {
            Some(next) if next.origin != Origin::Again => self.load(next, direction, None),
            _ => self.stop(),
        }
    }
}
