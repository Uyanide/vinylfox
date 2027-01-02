//! What is told about playback outside the app: the OS's media controls, which also ask for
//! changes, and Discord.
//!
//! A platform backend only translates [`Snapshot`]s out and [`Request`]s in. Each is written
//! here: souvlaki 0.9 has no shuffle or repeat, and on Linux a missing session bus panics its
//! thread, which ends this app.
// Until every platform has a backend, the parts only a backend reads are unused elsewhere.
#![cfg_attr(
    not(any(target_os = "linux", target_os = "macos", windows)),
    expect(dead_code, reason = "no media control backend on this platform yet")
)]

mod discord;
#[cfg(target_os = "linux")]
mod mpris;
#[cfg(target_os = "macos")]
mod now_playing;
#[cfg(windows)]
mod smtc;

use crate::{
    action::{Command, Playback},
    artwork::Location,
    event::AppEvent,
};
use discord::Discord;
use engine::Token;
use playback::{player::Phase, session::Session};
use provider::{Providers, TrackInfo, TrackRef};
use queue::{ItemId, Repeat};
use std::{
    sync::{Arc, mpsc::Sender},
    time::{Duration, Instant},
};
use store::read::Details;
use tokio::runtime::Handle;
#[cfg(target_os = "linux")]
use tokio::sync::watch;

/// How far the position may stray from the extrapolated clock before it counts as a jump.
/// Covers output buffering and the time between engine position reports.
const SEEK_TOLERANCE: Duration = Duration::from_millis(200);

#[derive(Debug)]
pub enum Request {
    Control(Playback),
    /// Moves from the current position; past the end of the track it acts as next.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "only MPRIS seeks relative to the position")
    )]
    SeekBy {
        by: Duration,
        backward: bool,
    },
    /// Goes to a position of `item`; dropped once another item plays, or past the end.
    SeekTo(ItemId, Duration),
}

impl Request {
    /// The command to run, or `None` when the request does not apply to the current state.
    pub fn command(self, session: &Session, details: Option<&Details>) -> Option<Command> {
        let player = session.player();
        let end = length(session, details);
        let past_end = |to: Duration| end.is_some_and(|end| to > end);
        let action = match self {
            Self::Control(action) => action,
            Self::SeekTo(item, to) => {
                if past_end(to) {
                    return None;
                }
                player.position()?;
                return Some(Command::SeekTo(item, to));
            }
            Self::SeekBy { by, backward } => {
                let at = player.position()?;
                let to = if backward { at.saturating_sub(by) } else { at.saturating_add(by) };
                if !past_end(to) {
                    return Some(Command::SeekTo(player.queue().current_id()?, to));
                }
                Playback::Next
            }
        };
        match action {
            Playback::Play if player.is_running() => None,
            Playback::Pause if !player.is_running() => None,
            Playback::Next if !player.can_next() => None,
            _ => Some(Command::Playback(action)),
        }
    }
}

fn length(session: &Session, details: Option<&Details>) -> Option<Duration> {
    let measured = session.player().heard_info().and_then(|info| info.duration);
    measured.or_else(|| details?.info.as_ref()?.duration)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Status {
    /// Nothing loaded, as the UI shows it.
    #[default]
    Stopped,
    Paused,
    Playing,
}

#[derive(Clone, PartialEq)]
pub struct Track {
    pub item: ItemId,
    pub source: TrackRef,
    pub info: TrackInfo,
    /// See [`Details::title_from_file`].
    pub title_from_file: bool,
    pub cover: Option<Location>,
}

/// What is shown apart from the position.
#[derive(Default, PartialEq)]
pub struct State {
    pub status: Status,
    pub track: Option<Track>,
    pub volume: f32,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub can_next: bool,
    pub can_previous: bool,
    pub can_seek: bool,
    pub can_play: bool,
    pub can_pause: bool,
}

/// The position as last read; what shows it extrapolates while it runs.
pub struct Clock {
    position: Duration,
    read: Instant,
    runs: bool,
}

impl Clock {
    pub fn at(&self, now: Instant) -> Duration {
        let elapsed =
            if self.runs { now.saturating_duration_since(self.read) } else { Duration::ZERO };
        self.position.saturating_add(elapsed)
    }

    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "only MPRIS signals the position of a jump")
    )]
    pub fn position(&self) -> Duration {
        self.position
    }
}

pub struct Snapshot {
    pub state: State,
    pub clock: Clock,
    /// The engine's name for the heard track: a new one on the same item is a restart.
    token: Option<Token>,
    /// Position jumps so far. A backend can miss snapshots, so it compares counts.
    pub jumps: u64,
}

impl Snapshot {
    fn empty() -> Self {
        let clock = Clock { position: Duration::ZERO, read: Instant::now(), runs: false };
        Self { state: State::default(), clock, token: None, jumps: 0 }
    }

    /// `None` while the state is between two stable ones, which would mislead if published:
    /// - a track is lined up but its position is unknown: the token telling a restart is lost;
    /// - the current item's details are still being looked up: it would show without a title.
    fn read(
        session: &Session,
        details: Option<&Details>,
        position: Option<Duration>,
        cover: Option<&Location>,
    ) -> Option<Self> {
        let read = Instant::now();
        let player = session.player();
        let queue = player.queue();
        let phase = player.phase();
        if position.is_none() && phase != Phase::Idle {
            return None;
        }
        let track = match queue.current_id().zip(queue.current()) {
            Some((item, pick)) => {
                let Details { info, title_from_file, .. } = details?;
                let mut info = info.clone().unwrap_or_default();
                info.duration = length(session, details);
                Some(Track {
                    item,
                    source: pick.track.clone(),
                    info,
                    title_from_file: *title_from_file,
                    cover: cover.cloned(),
                })
            }
            None => None,
        };
        let running = player.is_running();
        let status = match phase {
            Phase::Idle => Status::Stopped,
            _ if running => Status::Playing,
            _ => Status::Paused,
        };
        let enabled = player.engine().is_some();
        let can_next = player.can_next();
        let can_previous = enabled && queue.current().is_some();
        let state = State {
            status,
            track,
            volume: session.volume(),
            shuffle: session.shuffle(),
            repeat: queue.repeat(),
            can_next,
            can_previous,
            can_seek: enabled && position.is_some(),
            can_play: can_next || can_previous,
            can_pause: enabled && phase != Phase::Idle,
        };
        let runs = phase == Phase::Loaded && running;
        let clock = Clock { position: position.unwrap_or_default(), read, runs };
        Some(Self { state, clock, token: player.heard_token(), jumps: 0 })
    }

    pub fn item(&self) -> Option<ItemId> {
        self.state.track.as_ref().map(|track| track.item)
    }

    /// Whether playback moved within one item other than by running: a seek from any source,
    /// or a restart under repeat-one.
    fn jumped(&self, old: &Self) -> bool {
        let restarted = matches!((self.token, old.token), (Some(new), Some(was)) if new != was);
        let strayed = if self.clock.runs || old.clock.runs {
            self.clock.position.abs_diff(old.clock.at(self.clock.read)) > SEEK_TOLERANCE
        } else {
            // A clock that stood still on both reads has nothing to absorb.
            self.clock.position != old.clock.position
        };
        self.item().is_some()
            && self.item() == old.item()
            && self.state.can_seek
            && old.state.can_seek
            && (restarted || strayed)
    }
}

#[cfg(target_os = "linux")]
type Backend = watch::Sender<Arc<Snapshot>>;
#[cfg(target_os = "macos")]
type Backend = now_playing::NowPlaying;
#[cfg(windows)]
type Backend = smtc::Smtc;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
type Backend = std::convert::Infallible;

/// Starts the platform's backend; `None` where this platform has none or it cannot start.
fn controls(
    instance: u32,
    current: &Arc<Snapshot>,
    runtime: &Handle,
    tx: Sender<AppEvent>,
) -> Option<Backend> {
    #[cfg(target_os = "linux")]
    {
        let (send, receive) = watch::channel(Arc::clone(current));
        runtime.spawn(async move {
            if let Err(err) = mpris::serve(instance, tx, receive).await {
                tracing::warn!(%err, "MPRIS unavailable");
            }
        });
        Some(send)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (instance, runtime);
        // Shows `current` from the start, as the Linux channel does; the first read can
        // equal it and send nothing.
        now_playing::NowPlaying::start(tx).map(|mut backend| {
            backend.publish(current);
            backend
        })
    }
    #[cfg(windows)]
    {
        let _ = (instance, runtime);
        smtc::Smtc::start(tx).inspect(|backend| backend.publish(current))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (instance, current, runtime, tx);
        None
    }
}

/// Keeps the OS's media controls and Discord told; snapshots go out only when something
/// besides the running position changed, as both extrapolate that themselves.
pub struct Publisher {
    current: Arc<Snapshot>,
    controls: Option<Backend>,
    discord: Discord,
    /// Whether the user has the Discord presence on.
    presence: bool,
}

impl Publisher {
    /// `instance` names the media controls, `None` for none.
    pub fn start(
        instance: Option<u32>,
        providers: Providers,
        runtime: &Handle,
        tx: Sender<AppEvent>,
    ) -> Self {
        let current = Arc::new(Snapshot::empty());
        let controls = instance.and_then(|instance| controls(instance, &current, runtime, tx));
        Self { current, controls, discord: Discord::start(providers, runtime), presence: false }
    }

    /// Whether something shows the cover from its exported file.
    pub fn reads_cover_file(&self) -> bool {
        self.controls.is_some()
    }

    pub fn set_presence(&mut self, on: bool) {
        if on != std::mem::replace(&mut self.presence, on) {
            self.discord.publish(on.then(|| Arc::clone(&self.current)));
        }
    }

    pub fn update(
        &mut self,
        session: &Session,
        details: Option<&Details>,
        position: Option<Duration>,
        cover: Option<&Location>,
    ) {
        let Some(mut new) = Snapshot::read(session, details, position, cover) else { return };
        let old = &self.current;
        let jumped = new.jumped(old);
        // A track that starts being heard keeps its state from loading, where the clock stood.
        if !jumped && new.state == old.state && new.clock.runs == old.clock.runs {
            return;
        }
        new.jumps = old.jumps + u64::from(jumped);
        if self.controls.is_some() {
            let entry = match new.item() {
                Some(ItemId::Source(_, entry)) => Some(entry.0),
                _ => None,
            };
            let (status, at, jumps) = (new.state.status, new.clock.position, new.jumps);
            tracing::debug!(
                ?status,
                entry,
                at = at.as_secs_f64(),
                jumps,
                "told the media controls"
            );
        }
        self.current = Arc::new(new);
        if self.presence {
            self.discord.publish(Some(Arc::clone(&self.current)));
        }
        #[cfg(target_os = "linux")]
        if let Some(controls) = &self.controls {
            controls.send_replace(Arc::clone(&self.current));
        }
        #[cfg(any(target_os = "macos", windows))]
        if let Some(controls) = &mut self.controls {
            controls.publish(&self.current);
        }
    }

    /// Starts taking the app off Discord, which `finish` waits for.
    pub fn stop(&mut self) {
        self.discord.stop();
    }

    /// Takes the app off the OS's media controls and Discord, waiting until `deadline`.
    pub fn finish(self, deadline: Instant) {
        #[cfg(windows)]
        if let Some(controls) = self.controls {
            controls.finish(deadline);
        }
        self.discord.finish(deadline);
    }

    /// Lets the OS deliver what it has queued for the app; called once per main loop turn.
    pub fn pump(&self) {
        #[cfg(target_os = "macos")]
        if let Some(controls) = &self.controls {
            controls.pump();
        }
    }
}
