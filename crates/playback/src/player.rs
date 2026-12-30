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
    PersonalizationDisabled {
        provider: String,
    },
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
    /// The output device is unavailable: playback paused and moved to the default device.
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
    load: Load,
    direction: Direction,
    /// Where the track starts, past its beginning: a restored or parked position, or a seek
    /// made before it started.
    start_at: Option<Duration>,
}

enum Completion {
    Resolved(RequestId, Result<Prepared, provider::Error>),
    Failed(Token, engine::Error),
}

#[derive(Clone, Copy)]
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
    lined: Option<Load>,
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

/// Promotion to current preserves the request or the engine token, whichever owns the load.
struct Load {
    resolution: Arc<Resolution>,
    pick: Pick,
    stage: Stage,
}

impl Current {
    fn pending(&self) -> Option<&Load> {
        match self {
            Self::Loading(loading) => Some(&loading.load),
            Self::Running(running) => running.lined.as_ref(),
            Self::Stopped | Self::Parked(_) => None,
        }
    }
}

impl Running {
    fn started(&mut self, token: Token) -> Option<(Pick, Arc<Resolution>)> {
        let withdrawn = std::mem::take(&mut self.withdrawn);
        if let Some(load) = self.lined.take_if(|l| matches!(l.stage,Stage::Opening(t) if t==token))
        {
            return Some((load.pick, load.resolution));
        }
        withdrawn
            .into_iter()
            .find(|(t, _, _)| *t == token)
            .map(|(_, pick, resolution)| (pick, resolution))
    }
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

/// One sample of playback, so a seek cannot land between reading the position and its revision.
#[derive(Clone, Copy, Default)]
pub struct Clock {
    pub at: Option<Duration>,
    pub seeks: u64,
    pub seeking: bool,
}

pub struct Player {
    start_seeks: u64,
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
    refill: Option<RequestId>,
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
            start_seeks: 0,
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
            refill: None,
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

    pub fn can_reload_audio(&self) -> bool {
        self.engine.is_some()
            && self.queue.current().is_some_and(|pick| {
                self.providers
                    .get(pick.track.provider.as_str())
                    .is_some_and(|p| p.can_reload(&pick.track.id))
            })
    }

    /// Restart the current track with a fresh request. The previous
    /// download stays available for ordinary replay if this request fails.
    pub fn reload_audio(&mut self) {
        if self.can_reload_audio()
            && let Some(pick) = self.queue.resume_pick()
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
            Current::Loading(loading) => loading.load.resolution.stream.buffering(),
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
        if let Some(Load { stage: Stage::Resolving(_), resolution, .. }) = self.current.pending() {
            resolution.cancel();
        }
    }

    pub(crate) fn streaming(&mut self, on: bool) {
        self.queue.set_streaming(on);
        self.refill = None;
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

    pub(crate) fn refill(&mut self, provider: &str, id: &str, seed: Option<TrackRef>) {
        if self.refill.is_none() {
            self.refill = Some(self.batch(provider, id.to_owned(), seed));
        }
    }

    /// A matching batch can arrive before the tail ends or while waiting there.
    pub(crate) fn finish_refill(&mut self, request: RequestId) -> Option<bool> {
        let waiting = self.waiting();
        self.refill.take_if(|id| *id == request).map(|_| waiting)
    }

    fn waiting(&self) -> bool {
        self.refill.is_some()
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
        self.clock().at
    }

    pub fn clock(&self) -> Clock {
        let mut clock = Clock { seeks: self.start_seeks, ..Clock::default() };
        clock.at = match &self.current {
            Current::Stopped => None,
            Current::Parked(at) => Some(*at),
            Current::Loading(loading) => Some(loading.start_at.unwrap_or_default()),
            Current::Running(_) => self.heard_position().map(|position| {
                clock.seeks += position.seeks;
                clock.seeking = position.seeking;
                position.at
            }),
        };
        clock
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

    pub(crate) fn mark_all_changed(&mut self) {
        self.queue.mark_all_changed();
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
            Current::Loading(loading) => tracks.push(&mut loading.load.pick.track),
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
        self.engine.is_some() && (self.refill.is_some() || self.queue.can_advance())
    }

    /// Past the last entry in sequential order, playback stops unless a batch is pending.
    pub fn next(&mut self) {
        if self.engine.is_none() {
            return;
        }
        match self.queue.manual_next() {
            Some(pick) => self.navigate(pick, Direction::Forward),
            None if self.refill.is_some() => {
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
            Current::Parked(at) => {
                self.start_seeks += 1;
                *at = to;
            }
            Current::Loading(loading) => {
                self.start_seeks += 1;
                loading.start_at = Some(to);
                // Once resolved, the start is the engine's; until then the resolve seeks.
                if let Stage::Opening(_) = loading.load.stage {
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

    pub fn providers(&self) -> &Providers {
        &self.providers
    }

    /// Whether a resolve result is still to come.
    pub fn resolving(&self) -> bool {
        self.in_flight > 0
    }
}

mod load;

impl Drop for Player {
    fn drop(&mut self) {
        self.cancel_pending();
    }
}
