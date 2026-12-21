//! Plays the queue on the engine: resolves picks through providers, lines up the next track
//! and skips what cannot play.

use std::sync::Arc;
use std::time::Duration;

use crate::cache::{Cache, Resolution};
use engine::{Engine, Event, Prepared, Token, TrackInfo};
use provider::{Providers, TrackRef};
use tokio::runtime::Handle;

use queue::{Changes, EntryId, Origin, Pick, Queue, Repeat, SourceEntry, StackId};

/// Feeds resolve results back to the loop that calls `Player::handle`.
pub type Feed = Arc<dyn Fn(PlayerEvent) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestId(u64);

#[derive(Debug)]
pub enum PlayerEvent {
    Engine(Event),
    Batch {
        request: RequestId,
        epoch: u64,
        result: Result<Vec<provider::SearchTrack>, provider::Error>,
    },
    Resolved {
        request: RequestId,
        result: Result<Prepared, provider::Error>,
    },
}

/// What the user should be told.
///
/// A `reason` is a lower layer's error text, kept for the log; the UI tells what happened
/// in its own words and never shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    StationUnavailable,
    PersonalizationDisabled,
    SignInRequired {
        provider: String,
        epoch: u64,
    },
    Unreachable,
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

enum Start {
    Play,
    Paused,
    Reload,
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
    resolution: Arc<Resolution>,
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
    withdrawn: Vec<(Token, Pick, Arc<Resolution>)>,
    /// Told when the heard track ends, where a skipped next track would have started.
    held: Vec<Notice>,
}

/// The track the engine plays.
struct Heard {
    resolution: Arc<Resolution>,
    token: Token,
    /// What the engine measured when it opened the track.
    info: TrackInfo,
    /// The track as it went into the engine.
    track: TrackRef,
}

/// The track lined up to follow the one heard.
struct Lined {
    resolution: Arc<Resolution>,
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
    cache: Option<Cache>,
    unreachable: bool,
    login_notices: std::collections::HashMap<String, u64>,
    next_request: u64,
    /// Resolves sent and not handled yet.
    in_flight: usize,
    pub(crate) refilling: bool,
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
            cache: None,
            unreachable: false,
            login_notices: Default::default(),
            next_request: 0,
            in_flight: 0,
            refilling: false,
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
            self.begin(pick, Direction::Stay, Some(at), Start::Paused);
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
                self.begin(pick, Direction::Stay, parked, Start::Play);
            }
            None => match self.queue.manual_next() {
                Some(pick) => self.navigate(pick, Direction::Forward),
                None => engine.play(),
            },
        }
    }

    /// Restart the current remote track with a fresh request. The previous
    /// download stays available for ordinary replay if this request fails.
    pub fn reload_audio(&mut self) {
        if let Some(pick) = self.queue.resume_pick()
            && pick.track.provider != store::LOCAL_PROVIDER
            && self.engine.is_some()
        {
            self.failures = 0;
            self.begin(pick, Direction::Stay, None, Start::Reload);
        }
    }

    pub fn with_cache(mut self, cache: Option<Cache>) -> Self {
        self.cache = cache;
        self
    }

    pub fn buffering(&self) -> bool {
        match &self.current {
            Current::Loading(loading) => loading.resolution.stream.buffering(),
            Current::Running(running) => running
                .heard
                .as_ref()
                .map(|h| &h.resolution)
                .or_else(|| running.lined.as_ref().map(|l| &l.resolution))
                .is_some_and(|r| r.stream.buffering()),
            _ => false,
        }
    }

    fn cancel_pending(&self) {
        match &self.current {
            Current::Loading(loading) if matches!(loading.stage, Stage::Resolving(_)) => {
                loading.resolution.cancel()
            }
            Current::Running(running) => {
                if let Some(lined) = &running.lined
                    && lined.token.is_none()
                {
                    lined.resolution.cancel();
                }
            }
            _ => {}
        }
    }

    pub(crate) fn streaming(&mut self, on: bool) {
        self.queue.set_streaming(on);
        self.refilling = false;
    }

    pub(crate) fn end_stream(&mut self, shuffle: bool) {
        if self.waiting() {
            self.stop();
        }
        self.streaming(false);
        self.queue.set_shuffle(shuffle);
    }

    pub(crate) fn epoch(&self, id: &str) -> u64 {
        self.providers.get(id).map_or(0, |p| p.account_epoch())
    }

    pub(crate) fn batch(
        &mut self,
        provider: &str,
        id: String,
        seed: Option<TrackRef>,
    ) -> RequestId {
        let request = RequestId(self.next_request);
        self.next_request += 1;
        let epoch = self.epoch(provider);
        let provider = self.providers.get(provider).cloned();
        let feed = self.feed.clone();
        self.runtime.spawn(async move {
            let result = match provider.as_ref().and_then(|p| p.stations()) {
                Some(stations) => stations.batch(&id, seed.as_ref()).await,
                None => Err(provider::Error::Other("station unavailable".into())),
            };
            feed(PlayerEvent::Batch { request, epoch, result });
        });
        request
    }

    pub(crate) fn waiting(&self) -> bool {
        self.refilling
            && matches!(&self.current,Current::Running(r) if r.heard.is_none() && r.lined.is_none())
    }

    pub(crate) fn resume_stream(&mut self) {
        if let Some(pick) = self.queue.manual_next() {
            self.begin(pick, Direction::Forward, None, Start::Paused);
        }
    }

    pub fn phase(&self) -> Phase {
        if self.waiting() {
            return Phase::Loading;
        }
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

    pub fn heard_token(&self) -> Option<Token> {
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

    /// The track being prepared to follow the one heard; `None` while a choice loads.
    pub fn lined_up(&self) -> Option<&TrackRef> {
        match &self.current {
            Current::Running(running) => running.lined.as_ref().map(|lined| &lined.pick.track),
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
                tracks.extend(running.withdrawn.iter_mut().map(|(_, pick, _)| &mut pick.track));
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

    pub fn can_next(&self) -> bool {
        self.engine.is_some() && (self.refilling || self.queue.can_advance())
    }

    /// Past the last entry in sequential order, playback stops unless a batch is pending.
    pub fn next(&mut self) {
        if self.engine.is_none() {
            return;
        }
        match self.queue.manual_next() {
            Some(pick) => self.navigate(pick, Direction::Forward),
            None if self.refilling => {
                self.stop();
                self.engine.as_ref().unwrap().play();
                self.current = Current::Running(Running::default());
            }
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
        if self.waiting() {
            self.resume_stream();
        } else {
            self.line_up();
        }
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
        self.cancel_pending();
        self.unreachable = false;
        self.login_notices.clear();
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
            PlayerEvent::Batch { .. } => {}
            PlayerEvent::Engine(event) => self.engine_event(event, &mut notices),
        }
        notices.retain(
            |n| !matches!(n,Notice::SignInRequired{provider,epoch} if self.epoch(provider)!=*epoch),
        );
        notices
    }

    /// A user's choice: a fresh run of failures; it plays, also when paused.
    fn navigate(&mut self, pick: Pick, direction: Direction) {
        self.failures = 0;
        self.begin(pick, direction, None, Start::Play);
    }

    /// Makes `pick` current at once: the queue commits it and what played stops, so
    /// everything showing the current track moves with the choice, before it is heard.
    fn begin(
        &mut self,
        pick: Pick,
        direction: Direction,
        start_at: Option<Duration>,
        start: Start,
    ) {
        let lined = matches!(start, Start::Play).then(|| self.take_lined(&pick.track)).flatten();
        self.cancel_pending();
        if self.failures == 0 {
            self.unreachable = false;
            self.login_notices.clear();
        }
        self.queue.advance_to(&pick);
        let Some(engine) = &self.engine else {
            self.current = Current::Stopped;
            return;
        };
        match &lined {
            Some(Lined { token: Some(token), .. }) => {
                engine.skip_to(*token);
                if let Some(at) = start_at {
                    engine.seek(at);
                }
            }
            _ => engine.stop(),
        }
        if !matches!(start, Start::Paused) {
            engine.play();
        }
        let (stage, resolution) = match lined {
            Some(Lined { token: Some(token), resolution, .. }) => {
                (Stage::Opening(token), resolution)
            }
            Some(Lined { request, resolution, .. }) => (Stage::Resolving(request), resolution),
            None => {
                let (request, resolution) = self.resolve(&pick, matches!(start, Start::Reload));
                (Stage::Resolving(request), resolution)
            }
        };
        self.current = Current::Loading(Loading { resolution, pick, direction, stage, start_at });
    }

    /// Takes over the lined-up track when it is `track`, with the download it runs.
    fn take_lined(&mut self, track: &TrackRef) -> Option<Lined> {
        let Current::Running(running) = &mut self.current else { return None };
        running.lined.take_if(|lined| lined.pick.track == *track)
    }

    fn resolve(&mut self, pick: &Pick, reload: bool) -> (RequestId, Arc<Resolution>) {
        let request = RequestId(self.next_request);
        self.next_request += 1;
        self.in_flight += 1;
        let provider = self.providers.get(pick.track.provider.as_str()).cloned();
        let track = pick.track.clone();
        let cache = self.cache.clone();
        let resolution = Arc::new(Resolution::new(reload, self.epoch(&track.provider)));
        let handle = resolution.clone();
        let feed = Arc::clone(&self.feed);
        self.runtime.spawn(async move {
            let result = match provider {
                Some(provider) => crate::cache::resolve(cache, provider, track, resolution).await,
                None => Err(provider::Error::Unplayable("unknown provider".into())),
            };
            feed(PlayerEvent::Resolved { request, result });
        });
        (request, handle)
    }

    /// A result for anything but the current load or the lined-up track is stale and dropped.
    fn resolved(
        &mut self,
        request: RequestId,
        result: Result<Prepared, provider::Error>,
        notices: &mut Vec<Notice>,
    ) {
        let (pick, resolution) = match &self.current {
            Current::Loading(l) if matches!(l.stage,Stage::Resolving(id) if id==request) => {
                (&l.pick, &l.resolution)
            }
            Current::Running(r) => {
                let Some(l) =
                    r.lined.as_ref().filter(|l| l.request == request && l.token.is_none())
                else {
                    return;
                };
                (&l.pick, &l.resolution)
            }
            _ => return,
        };
        let epoch = provider::response_epoch(resolution.epoch, &result);
        if self.epoch(&pick.track.provider) != epoch {
            resolution.cancel();
            let (request, resolution) = self.resolve(&pick.clone(), resolution.reload);
            match &mut self.current {
                Current::Loading(l) => {
                    l.stage = Stage::Resolving(request);
                    l.resolution = resolution;
                }
                Current::Running(r) => {
                    let l = r.lined.as_mut().unwrap();
                    l.request = request;
                    l.resolution = resolution;
                }
                _ => unreachable!(),
            }
            return;
        }
        let Some(engine) = &mut self.engine else { return };
        match &mut self.current {
            Current::Loading(loading) => match result {
                Ok(source) => {
                    let token = engine.load(source);
                    if let Some(at) = loading.start_at {
                        engine.seek(at);
                    }
                    loading.stage = Stage::Opening(token);
                }
                Err(error) => self.load_failed(error, notices),
            },
            Current::Running(running) => {
                let lined = running.lined.as_mut().unwrap();
                match result {
                    Ok(source) => lined.token = Some(engine.set_next(source)),
                    Err(error) => {
                        let lined = running.lined.take().expect("checked");
                        self.next_failed(lined.pick, error, notices);
                    }
                }
            }
            _ => unreachable!(),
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
            Event::Failed { token, error } => {
                let resolution = match &self.current {
                    Current::Loading(loading) => Some(&loading.resolution),
                    Current::Running(running) => running
                        .heard
                        .as_ref()
                        .filter(|h| h.token == token)
                        .map(|h| &h.resolution)
                        .or_else(|| running.lined.as_ref().map(|l| &l.resolution)),
                    _ => None,
                };
                let error = if resolution.is_some_and(|r| r.stream.transient()) {
                    provider::Error::Transient(Box::new(error))
                } else {
                    provider::Error::Unplayable(error.to_string())
                };
                self.failed(token, error, notices);
            }
            Event::DeviceFallback { requested } => {
                notices.push(Notice::DeviceMissing { requested });
            }
            Event::DeviceLost { reason } => notices.push(Notice::DeviceLost { reason }),
        }
    }

    fn failed(&mut self, token: Token, error: provider::Error, notices: &mut Vec<Notice>) {
        match &mut self.current {
            Current::Loading(loading) if matches!(loading.stage, Stage::Opening(t) if t == token) =>
            {
                self.load_failed(error, notices);
            }
            Current::Running(running) => {
                if running.lined.as_ref().is_some_and(|lined| lined.token == Some(token)) {
                    let lined = running.lined.take().expect("checked");
                    self.next_failed(lined.pick, error, notices);
                } else if running.heard.as_ref().is_some_and(|heard| heard.token == token) {
                    // The engine goes on into the next track, if one is lined up.
                    running.heard = None;
                    notices.append(&mut running.held);
                    self.queue.current_failed();
                    let track = self.queue.current().map(|pick| pick.track.clone());
                    if let Some(track) = track {
                        notices.extend(self.failure_notice(track, error));
                    }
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
                let heard = Some(Heard {
                    resolution: loading.resolution.clone(),
                    token,
                    info,
                    track: loading.pick.track.clone(),
                });
                self.current = Current::Running(Running { heard, ..Running::default() });
            }
            Current::Running(running) => {
                let pick = if let Some(lined) =
                    running.lined.take_if(|lined| lined.token == Some(token))
                {
                    Some((lined.pick, lined.resolution))
                } else {
                    let at =
                        running.withdrawn.iter().position(|(withdrawn, _, _)| *withdrawn == token);
                    at.map(|at| {
                        let (_, pick, resolution) = running.withdrawn.swap_remove(at);
                        (pick, resolution)
                    })
                };
                running.withdrawn.clear();
                let Some((pick, resolution)) = pick else { return };
                running.heard = Some(Heard { resolution, token, info, track: pick.track.clone() });
                self.queue.advance_to(&pick);
            }
            Current::Stopped | Current::Parked(_) | Current::Loading(_) => return,
        }
        if let Current::Running(Running { heard: Some(heard), .. }) = &self.current {
            heard.resolution.started(&self.runtime);
        }
        self.unreachable = false;
        self.login_notices.clear();
        self.queue.current_plays();
        self.failures = 0;
        self.line_up();
    }

    /// Lines up what follows the heard track, replacing a stale choice; a pending load lines
    /// up once it starts.
    pub(crate) fn line_up(&mut self) {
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
        self.cancel_pending();
        let lined = want.map(|pick| {
            let (request, resolution) = self.resolve(&pick, false);
            Lined { resolution, pick, request, token: None }
        });
        let Current::Running(running) = &mut self.current else { return };
        // Taken back at once, so a slow replacement cannot let it play.
        if let Some(Lined { resolution, pick, token: Some(token), .. }) =
            std::mem::replace(&mut running.lined, lined)
        {
            if let Some(engine) = &self.engine {
                engine.clear_next();
            }
            running.withdrawn.push((token, pick, resolution));
        }
    }

    fn failure_notice(&mut self, track: TrackRef, error: provider::Error) -> Option<Notice> {
        if matches!(error, provider::Error::SignInRequired | provider::Error::Expired(_)) {
            let provider = track.provider;
            let epoch = match error {
                provider::Error::Expired(e) => e,
                _ => self.epoch(&provider),
            };
            if self.epoch(&provider) != epoch
                || self.login_notices.insert(provider.clone(), epoch) == Some(epoch)
            {
                return None;
            }
            return Some(Notice::SignInRequired { provider, epoch });
        }
        if matches!(error, provider::Error::Transient(_)) {
            tracing::warn!(?track, "provider unavailable");
            return (!std::mem::replace(&mut self.unreachable, true))
                .then_some(Notice::Unreachable);
        }
        Some(Notice::Unplayable { track, reason: error.to_string() })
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
    fn next_failed(&mut self, pick: Pick, error: provider::Error, notices: &mut Vec<Notice>) {
        let mut told: Vec<_> = self.failure_notice(pick.track.clone(), error).into_iter().collect();
        self.queue.pass_over(&pick);
        let more = self.count_failure();
        if !more {
            if !self.unreachable && self.login_notices.is_empty() {
                told.push(Notice::NothingPlayable);
            }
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
    fn load_failed(&mut self, error: provider::Error, notices: &mut Vec<Notice>) {
        let Current::Loading(Loading { pick, direction, start_at, .. }) =
            std::mem::replace(&mut self.current, Current::Stopped)
        else {
            return;
        };
        self.queue.current_failed();
        notices.extend(self.failure_notice(pick.track, error));
        if direction == Direction::Stay {
            self.stop();
            if let Some(at) = start_at {
                self.current = Current::Parked(at);
            }
            return;
        }
        if !self.count_failure() {
            if !self.unreachable && self.login_notices.is_empty() {
                notices.push(Notice::NothingPlayable);
            }
            self.stop();
            return;
        }
        let skip = match direction {
            Direction::Forward => self.queue.manual_next(),
            Direction::Backward | Direction::Stay => self.queue.prev(),
        };
        match skip {
            Some(next) if next.origin != Origin::Again => {
                self.begin(next, direction, None, Start::Play)
            }
            _ => self.stop(),
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.cancel_pending();
    }
}
