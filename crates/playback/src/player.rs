//! Plays the queue on the engine: resolves picks through providers, lines up the next track
//! and skips what cannot play.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use engine::{Engine, Event, Token, TrackInfo};
use provider::{Playback, Provider, TrackRef};
use tokio::runtime::Handle;

use queue::{Changes, EntryId, Origin, Pick, Queue, Repeat, SourceEntry, StackId};

/// The providers this build has, by id.
pub type Providers = HashMap<&'static str, Arc<dyn Provider>>;
/// Their names as the UI shows them, by id.
pub type ProviderNames = HashMap<&'static str, &'static str>;

pub fn provider_names(providers: &Providers) -> ProviderNames {
    providers.iter().map(|(&id, provider)| (id, provider.name())).collect()
}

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

/// The track the queue holds as current, as far as playback got with it.
enum Current {
    Stopped,
    /// A direct choice that could not load, and where it would have started; kept for saving
    /// and for the next play.
    Parked(Duration),
    Loading(Loading),
    Running(Running),
}

/// A choice on its way into the engine; nothing else plays meanwhile.
struct Loading {
    pick: Pick,
    direction: Direction,
    stage: Stage,
    /// Where the track starts, past its beginning: a restored or parked position, or a seek
    /// made before it started.
    start_at: Option<Duration>,
}

enum Stage {
    Resolving(RequestId),
    /// The engine has it; its `Started` makes it heard.
    Opening(Token),
}

/// The engine plays the queue on its own: a track is heard, or the heard one ended and
/// playback goes on only into one lined up.
#[derive(Default)]
struct Running {
    heard: Option<Heard>,
    lined: Option<Lined>,
    /// Next tracks taken back from the engine, which may have started before it got the word.
    ///
    /// Only their `Started` counts; cleared once any track starts.
    withdrawn: Vec<(Token, Pick)>,
    /// Told when the heard track ends, where a skipped next track would have started.
    held: Vec<Notice>,
}

/// The track the engine plays.
struct Heard {
    token: Token,
    /// What the engine measured when it opened the track.
    info: TrackInfo,
    /// The track as it went into the engine.
    track: TrackRef,
}

/// The track lined up to follow the one heard.
struct Lined {
    pick: Pick,
    request: RequestId,
    /// Set once the engine took it.
    token: Option<Token>,
}

/// How far playback got with the current track; playing or paused is the engine's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Nothing loaded: stopped, past a sequential end, or after a direct choice failed.
    Idle,
    /// Chosen and not heard yet; silent meanwhile.
    Loading,
    Loaded,
}

pub struct Player {
    engine: Option<Engine>,
    queue: Queue,
    providers: Providers,
    runtime: Handle,
    feed: Feed,
    next_request: u64,
    /// Resolves sent and not handled yet.
    in_flight: usize,
    current: Current,
    /// Failures since a track last started, and how many end the run: the queue's length when
    /// the run began, since failed stack entries leave the queue.
    failures: usize,
    failure_limit: usize,
}

impl Player {
    pub fn new(
        engine: impl Into<Option<Engine>>,
        providers: Providers,
        runtime: Handle,
        feed: Feed,
        rng: fastrand::Rng,
    ) -> Self {
        Self {
            engine: engine.into(),
            queue: Queue::new(rng),
            providers,
            runtime,
            feed,
            next_request: 0,
            in_flight: 0,
            current: Current::Stopped,
            failures: 0,
            failure_limit: 0,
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
        let Some(engine) = &self.engine else {
            if self.queue.current().is_some() {
                self.current = Current::Parked(at);
            }
            return;
        };
        engine.pause();
        if let Some(pick) = self.queue.resume_pick() {
            self.begin(pick, Direction::Stay, Some(at), false);
        }
    }

    /// Resumes; with nothing loaded (stopped, or past a sequential end), loads the current
    /// pick, from where it parked, else the first.
    pub fn play(&mut self) {
        let Some(engine) = &self.engine else {
            return;
        };
        if self.phase() != Phase::Idle {
            engine.play();
            return;
        }
        match self.queue.resume_pick() {
            Some(pick) => {
                let parked = match self.current {
                    Current::Parked(at) => Some(at),
                    _ => None,
                };
                self.failures = 0;
                self.begin(pick, Direction::Stay, parked, true);
            }
            None => match self.queue.manual_next() {
                Some(pick) => self.navigate(pick, Direction::Forward),
                None => engine.play(),
            },
        }
    }

    pub fn phase(&self) -> Phase {
        match &self.current {
            Current::Stopped | Current::Parked(_) => Phase::Idle,
            Current::Loading(_) => Phase::Loading,
            Current::Running(Running { heard: Some(_), .. }) => Phase::Loaded,
            Current::Running(Running { heard: None, lined: Some(_), .. }) => Phase::Loading,
            Current::Running(Running { heard: None, lined: None, .. }) => Phase::Idle,
        }
    }

    /// Playback goes on, or a track is on its way in and will play: play/pause pauses.
    pub fn is_running(&self) -> bool {
        self.phase() != Phase::Idle && self.engine.as_ref().is_some_and(|e| !e.is_paused())
    }

    /// Position in the current track; before it is heard, where it will start.
    pub fn position(&self) -> Option<Duration> {
        match &self.current {
            Current::Stopped => None,
            Current::Parked(at) => Some(*at),
            Current::Loading(loading) => Some(loading.start_at.unwrap_or_default()),
            Current::Running(_) => self.heard_position().map(|position| position.at),
        }
    }

    /// Compressed bitrate of the last second of the current track heard.
    pub fn bitrate(&self) -> Option<u32> {
        self.heard_position()?.bitrate_kbps
    }

    pub(crate) fn heard_token(&self) -> Option<Token> {
        match &self.current {
            Current::Running(Running { heard: Some(heard), .. }) => Some(heard.token),
            _ => None,
        }
    }

    /// The engine's position while it is in the heard track; just past a gapless change it is
    /// in the next one before its `Started` arrives.
    fn heard_position(&self) -> Option<engine::Position> {
        let token = self.heard_token()?;
        self.engine.as_ref()?.position().filter(|position| position.token == token)
    }

    /// What the engine measured on opening the current track, once it is heard.
    pub fn heard_info(&self) -> Option<&TrackInfo> {
        match &self.current {
            Current::Running(Running { heard: Some(heard), .. }) => Some(&heard.info),
            _ => None,
        }
    }

    /// The track the engine plays, as it went in, while one is heard; the queue's current
    /// track must be this one.
    pub fn heard_track(&self) -> Option<&TrackRef> {
        match &self.current {
            Current::Running(Running { heard: Some(heard), .. }) => Some(&heard.track),
            _ => None,
        }
    }

    pub fn take_changes(&mut self) -> Changes {
        self.queue.take_changes()
    }

    pub fn peek_changes(&self) -> Changes {
        self.queue.peek_changes()
    }

    /// Points every use of `from` at `to`, e.g. a relinked library track: in the queue and in
    /// every pick on its way through the engine, so the queue commits them as it holds them.
    pub fn retarget(&mut self, from: &TrackRef, to: &TrackRef) {
        self.queue.retarget(from, to);
        let mut tracks: Vec<&mut TrackRef> = Vec::new();
        match &mut self.current {
            Current::Loading(loading) => tracks.push(&mut loading.pick.track),
            Current::Running(running) => {
                tracks.extend(running.heard.as_mut().map(|heard| &mut heard.track));
                tracks.extend(running.withdrawn.iter_mut().map(|(_, pick)| &mut pick.track));
            }
            Current::Stopped | Current::Parked(_) => {}
        }
        for track in tracks.into_iter().filter(|track| **track == *from) {
            *track = to.clone();
        }
        self.line_up();
    }

    pub fn pick(&mut self, id: EntryId) {
        if let Some(pick) = self.queue.pick(id) {
            self.navigate(pick, Direction::Stay);
        }
    }

    /// Past the last entry in sequential order, playback stops.
    pub fn next(&mut self) {
        if self.engine.is_none() {
            return;
        }
        match self.queue.manual_next() {
            Some(pick) => self.navigate(pick, Direction::Forward),
            None => self.stop(),
        }
    }

    pub fn prev(&mut self) {
        if self.engine.is_none() {
            return;
        }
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

    pub fn skip(&mut self, id: EntryId) {
        if self.queue.skip(id) {
            self.line_up();
        }
    }

    /// Moves a stack entry to play order index `to`; `false` when it is not in the stack.
    pub fn move_next(&mut self, id: StackId, to: usize) -> bool {
        let moved = self.queue.move_next(id, to);
        self.line_up();
        moved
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

    /// Empties the queue and stops.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.stop();
    }

    pub fn stop(&mut self) {
        if let Some(engine) = &self.engine {
            engine.stop();
        }
        self.current = Current::Stopped;
        self.failures = 0;
    }

    /// Seeks the current track; one not heard yet starts there, a parked one plays from
    /// there next.
    pub fn seek(&mut self, to: Duration) {
        let Some(engine) = &self.engine else {
            return;
        };
        match &mut self.current {
            Current::Stopped => {}
            Current::Parked(at) => *at = to,
            Current::Loading(loading) => {
                loading.start_at = Some(to);
                // Once resolved, the start is the engine's; until then the resolve seeks.
                if let Stage::Opening(_) = loading.stage {
                    engine.seek(to);
                }
            }
            Current::Running(_) => engine.seek(to),
        }
    }

    /// Transport controls that leave the queue alone: pause, play, volume.
    pub fn engine(&self) -> Option<&Engine> {
        self.engine.as_ref()
    }

    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    /// The name of the provider `id`; `None` for one this build does not have.
    pub fn provider_name(&self, id: &str) -> Option<&'static str> {
        self.providers.get(id).map(|provider| provider.name())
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

    /// A user's choice: a fresh run of failures; it plays, also when paused.
    fn navigate(&mut self, pick: Pick, direction: Direction) {
        self.failures = 0;
        self.begin(pick, direction, None, true);
    }

    /// Makes `pick` current at once: the queue commits it and what played stops, so
    /// everything showing the current track moves with the choice, before it is heard.
    fn begin(&mut self, pick: Pick, direction: Direction, start_at: Option<Duration>, play: bool) {
        self.queue.advance_to(&pick);
        let Some(engine) = &self.engine else {
            self.current = Current::Stopped;
            return;
        };
        engine.stop();
        if play {
            engine.play();
        }
        let request = self.resolve(&pick);
        let stage = Stage::Resolving(request);
        self.current = Current::Loading(Loading { pick, direction, stage, start_at });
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

    /// A result for anything but the current load or the lined-up track is stale and dropped.
    fn resolved(
        &mut self,
        request: RequestId,
        result: Result<Playback, provider::Error>,
        notices: &mut Vec<Notice>,
    ) {
        let Some(engine) = &mut self.engine else {
            return;
        };
        let source = match result {
            Ok(Playback::Engine(source)) => Ok(source),
            Ok(Playback::Remote) => Err("remote playback is not supported".to_owned()),
            Err(error) => Err(error.to_string()),
        };
        match &mut self.current {
            Current::Loading(loading) if matches!(loading.stage, Stage::Resolving(r) if r == request) => {
                match source {
                    Ok(source) => {
                        let token = engine.load(source);
                        if let Some(at) = loading.start_at {
                            engine.seek(at);
                        }
                        loading.stage = Stage::Opening(token);
                    }
                    Err(reason) => self.load_failed(reason, notices),
                }
            }
            Current::Running(running) => {
                let Some(lined) = running.lined.as_mut().filter(|lined| lined.request == request)
                else {
                    return;
                };
                match source {
                    Ok(source) => lined.token = Some(engine.set_next(source)),
                    Err(reason) => {
                        let lined = running.lined.take().expect("checked");
                        self.next_failed(lined.pick, reason, notices);
                    }
                }
            }
            Current::Stopped | Current::Parked(_) | Current::Loading(_) => {}
        }
    }

    fn engine_event(&mut self, event: Event, notices: &mut Vec<Notice>) {
        match event {
            Event::Started { token, info } => self.started(token, info),
            Event::Ended { token } => {
                if let Current::Running(running) = &mut self.current
                    && running.heard.as_ref().is_some_and(|heard| heard.token == token)
                {
                    running.heard = None;
                    notices.append(&mut running.held);
                }
            }
            Event::Failed { token, error } => self.failed(token, error.to_string(), notices),
            Event::DeviceFallback { requested } => {
                notices.push(Notice::DeviceMissing { requested });
            }
            Event::DeviceLost { reason } => notices.push(Notice::DeviceLost { reason }),
        }
    }

    fn failed(&mut self, token: Token, reason: String, notices: &mut Vec<Notice>) {
        match &mut self.current {
            Current::Loading(loading) if matches!(loading.stage, Stage::Opening(t) if t == token) =>
            {
                self.load_failed(reason, notices);
            }
            Current::Running(running) => {
                if running.lined.as_ref().is_some_and(|lined| lined.token == Some(token)) {
                    let lined = running.lined.take().expect("checked");
                    self.next_failed(lined.pick, reason, notices);
                } else if running.heard.as_ref().is_some_and(|heard| heard.token == token) {
                    // The engine goes on into the next track, if one is lined up.
                    running.heard = None;
                    notices.append(&mut running.held);
                    self.queue.current_failed();
                    let track = self.queue.current().map(|pick| pick.track.clone());
                    notices.extend(track.map(|track| Notice::Unplayable { track, reason }));
                }
            }
            Current::Stopped | Current::Parked(_) | Current::Loading(_) => {}
        }
    }

    /// The current load, or a track the engine moved on to by itself, became heard; anything
    /// else starting is stale and ignored.
    ///
    /// Only a track the engine moved on to commits here: a choice was committed when made.
    fn started(&mut self, token: Token, info: TrackInfo) {
        match &mut self.current {
            Current::Loading(loading) if matches!(loading.stage, Stage::Opening(t) if t == token) =>
            {
                let heard = Some(Heard { token, info, track: loading.pick.track.clone() });
                self.current = Current::Running(Running { heard, ..Running::default() });
            }
            Current::Running(running) => {
                let pick = if let Some(lined) =
                    running.lined.take_if(|lined| lined.token == Some(token))
                {
                    Some(lined.pick)
                } else {
                    let at =
                        running.withdrawn.iter().position(|(withdrawn, _)| *withdrawn == token);
                    at.map(|at| running.withdrawn.swap_remove(at).1)
                };
                running.withdrawn.clear();
                let Some(pick) = pick else { return };
                running.heard = Some(Heard { token, info, track: pick.track.clone() });
                self.queue.advance_to(&pick);
            }
            Current::Stopped | Current::Parked(_) | Current::Loading(_) => return,
        }
        self.queue.current_plays();
        self.failures = 0;
        self.line_up();
    }

    /// Lines up what follows the heard track, replacing a stale choice; a pending load lines
    /// up once it starts.
    fn line_up(&mut self) {
        let Current::Running(Running { heard: Some(_), .. }) = self.current else { return };
        let want = self.queue.upcoming();
        self.line_up_pick(want);
    }

    /// Only while running: nothing is lined up during a load.
    fn line_up_pick(&mut self, want: Option<Pick>) {
        let Current::Running(running) = &self.current else { return };
        if running.lined.as_ref().map(|lined| &lined.pick) == want.as_ref() {
            return;
        }
        let lined = want.map(|pick| {
            let request = self.resolve(&pick);
            Lined { pick, request, token: None }
        });
        let Current::Running(running) = &mut self.current else { return };
        // Taken back at once, so a slow replacement cannot let it play.
        if let Some(Lined { pick, token: Some(token), .. }) =
            std::mem::replace(&mut running.lined, lined)
        {
            if let Some(engine) = &self.engine {
                engine.clear_next();
            }
            running.withdrawn.push((token, pick));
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
    /// It never becomes current: the track before it is still heard.
    ///
    /// Its notice waits for the heard track's end, or goes out now when nothing is heard.
    fn next_failed(&mut self, pick: Pick, reason: String, notices: &mut Vec<Notice>) {
        let mut told = vec![Notice::Unplayable { track: pick.track.clone(), reason }];
        self.queue.pass_over(&pick);
        let more = self.count_failure();
        if !more {
            told.push(Notice::NothingPlayable);
            // Otherwise a next pass whose every entry failed is left with nothing to play.
            self.queue.retry_next_pass();
        }
        match &mut self.current {
            Current::Running(running) if running.heard.is_some() => &mut running.held,
            _ => notices,
        }
        .append(&mut told);
        if !more {
            return;
        }
        // Manual next also under repeat-one: a failing track moves on instead of retrying.
        let want = self.queue.manual_next();
        self.line_up_pick(want);
    }

    /// The current load cannot play: a direct choice stays and parks, anything else skips on
    /// in its direction.
    fn load_failed(&mut self, reason: String, notices: &mut Vec<Notice>) {
        let Current::Loading(Loading { pick, direction, start_at, .. }) =
            std::mem::replace(&mut self.current, Current::Stopped)
        else {
            return;
        };
        self.queue.current_failed();
        notices.push(Notice::Unplayable { track: pick.track, reason });
        if direction == Direction::Stay {
            self.stop();
            if let Some(at) = start_at {
                self.current = Current::Parked(at);
            }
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
            Some(next) if next.origin != Origin::Again => self.begin(next, direction, None, true),
            _ => self.stop(),
        }
    }
}
