//! cpal output on its own thread, which owns the stream (not `Send` on every host) and
//! rebuilds it when its device goes away.

mod device;

pub use device::{OutputConfig, OutputDevice, devices, hosts, select};
use device::{Target, default_device, device_ids, find, open_host};

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{BufferSize, ErrorKind, OutputCallbackInfo, StreamConfig};

use crate::consts::OUTPUT_CHANNELS;
use crate::shared::{Renderer, Shared};
use crate::timeline::Activity;
use crate::{Error, Event};

/// Callback period requested from every host, in frames (~21 ms at 48 kHz).
///
/// The host default is unsafe: PulseAudio then asks for ~2 s at once, more than the ring holds.
pub const PERIOD_FRAMES: u32 = 1024;

/// Keep a stream through brief pauses.
const PAUSE_TIMEOUT: Duration = Duration::from_secs(5);
/// The last callback hands frames to the host before the device plays them.
const DRAIN_TIME: Duration = Duration::from_millis(500);

// Device loss
/// Callback silence that counts as a lost pinned device; ALSA bridges can stall silently.
const WATCHDOG_STALL: Duration = Duration::from_millis(500);
/// How often the output thread checks the watchdog.
const WATCHDOG_POLL: Duration = Duration::from_millis(100);
/// How long after a default-device change a vanishing device still counts as its cause.
///
/// The device list lags the change notice by up to a few hundred ms.
const DEVICE_SETTLE: Duration = Duration::from_millis(500);
/// Device list refresh while following the default, so devices removed meanwhile age out.
const DEVICE_REFRESH: Duration = Duration::from_secs(1);
/// Device list polling while a default-device change is checked.
const DEVICE_SETTLE_POLL: Duration = Duration::from_millis(10);
/// Wait before rebuilding a lost stream on the default device.
const REBUILD_DELAY: Duration = Duration::from_millis(100);
/// Wait between rebuild attempts while no device can be opened.
pub const OUTPUT_RETRY: Duration = Duration::from_secs(1);

/// Owns the output thread for the lifetime of the engine.
pub struct Output {
    notices: Sender<Notice>,
    thread: Option<JoinHandle<()>>,
}

enum Notice {
    Activity(Activity),
    /// From the error callback of the stream built as `generation`.
    Error {
        generation: u64,
        kind: ErrorKind,
        message: String,
    },
    Quit,
}

impl Output {
    pub fn start(target: Target, shared: Arc<Shared>) -> Result<Self, Error> {
        let (notices, rx) = mpsc::channel();
        let mut supervisor = Supervisor::new(target, shared, notices.clone());
        let thread = std::thread::Builder::new()
            .name("output".into())
            .spawn(move || supervisor.run(&rx))
            .map_err(|err| Error::Output(err.to_string()))?;
        Ok(Self { notices, thread: Some(thread) })
    }

    pub fn activity_sender(&self) -> impl FnMut(Activity) + use<> {
        let notices = self.notices.clone();
        let mut last = Activity::Idle;
        move |activity| {
            if activity != last {
                last = activity;
                let _ = notices.send(Notice::Activity(activity));
            }
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = self.notices.send(Notice::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Owns the stream on the output thread and rebuilds it when its device goes away.
///
/// A lost device pauses playback; output moves to the default device and stays paused.
struct Supervisor {
    /// The device is dropped once lost: output follows the default from then on.
    target: Target,
    shared: Arc<Shared>,
    notices: Sender<Notice>,
    stream: Option<cpal::Stream>,
    /// Counts builds, so errors of a dropped stream are told apart.
    generation: u64,
    watch: DefaultWatch,
    /// Watchdog baseline: `epoch` plus this many nanoseconds is the last callback.
    beat: Arc<AtomicU64>,
    epoch: Instant,
    /// When the current stream was built; the watchdog baseline until its first callback.
    built: Instant,
    /// Next device list refresh while following the default.
    refresh_at: Instant,
    /// Next rebuild attempt while no stream runs.
    retry_at: Instant,
    /// A rebuild failed since the loss; later failures log quietly.
    failing: bool,
    /// The stream ended with its default device: WASAPI never moves a stream to the next.
    ///
    /// Kept until the change under check settles; a rebuild would restart the check.
    ended: bool,
}

impl Supervisor {
    fn new(target: Target, shared: Arc<Shared>, notices: Sender<Notice>) -> Self {
        let now = Instant::now();
        Self {
            target,
            shared,
            notices,
            stream: None,
            generation: 0,
            watch: DefaultWatch::default(),
            beat: Arc::new(AtomicU64::new(0)),
            epoch: now,
            built: now,
            refresh_at: now,
            retry_at: now,
            failing: false,
            ended: false,
        }
    }

    fn run(&mut self, notices: &Receiver<Notice>) {
        let mut activity = Activity::Idle;
        let mut since = Instant::now();
        loop {
            let poll = if self.watch.is_checking() { DEVICE_SETTLE_POLL } else { WATCHDOG_POLL };
            let notice = if self.stream.is_none() && activity != Activity::Playing {
                notices.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                notices.recv_timeout(poll)
            };
            match notice {
                Ok(Notice::Activity(next)) => {
                    activity = next;
                    since = Instant::now();
                }
                Ok(Notice::Error { generation, kind, message }) => {
                    if generation == self.generation && self.stream.is_some() {
                        self.on_error(kind, message);
                    }
                }
                Ok(Notice::Quit) | Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {}
            }
            let now = Instant::now();
            // Resume can reach the renderer before the next timeline report.
            if release_due(activity, now.duration_since(since))
                && (activity != Activity::Paused || self.shared.paused.load(Ordering::Relaxed))
            {
                self.drop_stream();
                continue;
            }
            self.refresh(now);
            self.check_default(now);
            self.check_callbacks(now);
            if activity == Activity::Playing && !self.shared.paused.load(Ordering::Relaxed) {
                self.retry(now);
            }
        }
    }

    fn on_error(&mut self, kind: ErrorKind, message: String) {
        match kind {
            ErrorKind::DeviceChanged => {
                self.watch.changed(Instant::now(), self.consumed());
            }
            ErrorKind::StreamInvalidated if self.target.device.is_none() => {
                self.watch.changed(Instant::now(), self.consumed());
                self.ended = true;
            }
            ErrorKind::DeviceNotAvailable
            | ErrorKind::StreamInvalidated
            | ErrorKind::HostUnavailable => self.lose(message, self.consumed()),
            _ => tracing::warn!("output stream error: {message}"),
        }
    }

    fn refresh(&mut self, now: Instant) {
        let idle = self.stream.is_some() && !self.watch.is_checking();
        if !idle || self.target.device.is_some() || now < self.refresh_at {
            return;
        }
        self.refresh_at = now + DEVICE_REFRESH;
        if let Some(listed) = self.listed_ids() {
            self.watch.refresh(listed, now);
        }
    }

    /// Settles a pending default-device change once the device list tells why it happened.
    fn check_default(&mut self, now: Instant) {
        if !self.watch.is_checking() {
            return;
        }
        // A failed listing would make every device look gone; the next poll lists again.
        let Some(listed) = self.listed_ids() else { return };
        match self.watch.check(listed, now) {
            Check::Pending => return,
            Check::Switched => tracing::info!("default output device switched, following"),
            Check::Vanished { ids, consumed } => {
                // The stream follows the new default; only playback stops.
                self.pause(format!("{} went away", ids.join(", ")), consumed);
            }
        }
        if std::mem::take(&mut self.ended) {
            self.stream = None;
            self.retry_at = now;
        }
    }

    /// A pinned device that stalls without reporting an error (an ALSA bridge) is caught here.
    ///
    /// Not while following the default: rerouting it after a removal stalls callbacks ~1 s.
    fn check_callbacks(&mut self, now: Instant) {
        if self.stream.is_none() || self.target.device.is_none() {
            return;
        }
        let beat = self.epoch + Duration::from_nanos(self.beat.load(Ordering::Relaxed));
        let silent = now.duration_since(beat.max(self.built));
        if silent > WATCHDOG_STALL {
            let message = format!("no audio callback for {} ms", silent.as_millis());
            self.lose(message, self.consumed());
        }
    }

    fn retry(&mut self, now: Instant) {
        if self.stream.is_some() || now < self.retry_at {
            return;
        }
        match self.build() {
            Ok(()) => self.failing = false,
            Err(err) if self.target.device.is_some() => self.lose(err.to_string(), self.consumed()),
            Err(err) => {
                match self.failing {
                    false => tracing::warn!("cannot rebuild output, retrying: {err}"),
                    true => tracing::debug!("cannot rebuild output: {err}"),
                }
                self.failing = true;
                self.retry_at = now + OUTPUT_RETRY;
            }
        }
    }

    /// Pauses, drops the stream and schedules a rebuild on the default device.
    fn lose(&mut self, why: String, consumed: u64) {
        self.pause(why, consumed);
        self.drop_stream();
        self.target.device = None;
        self.retry_at = Instant::now() + REBUILD_DELAY;
    }

    fn drop_stream(&mut self) {
        self.stream = None;
        self.ended = false;
        self.watch.cancel();
    }

    /// `consumed` is the frame count when the loss was first noticed.
    fn pause(&self, why: String, consumed: u64) {
        self.shared.paused.store(true, Ordering::Relaxed);
        // Audio handed to the device after the loss may have played on another one.
        let leaked = self.consumed().saturating_sub(consumed) as f64 / f64::from(self.shared.rate);
        tracing::warn!(
            "output device lost ({why}), paused; {:.0} ms handed out after the loss",
            leaked * 1e3
        );
        self.shared.emit(Event::DeviceLost { reason: why });
    }

    fn consumed(&self) -> u64 {
        self.shared.consumed.load(Ordering::Acquire)
    }

    fn listed_ids(&self) -> Option<HashSet<String>> {
        device_ids(&open_host(self.target.host.as_deref()).ok()?)
    }

    fn build(&mut self) -> Result<(), Error> {
        let host = open_host(self.target.host.as_deref())?;
        let device = match self.target.device.as_deref() {
            Some(id) => find(&host, id)
                .ok_or_else(|| Error::Output(format!("output device {id} went away")))?,
            None => default_device(&host)?,
        };
        let config = StreamConfig {
            channels: OUTPUT_CHANNELS as u16,
            sample_rate: self.shared.rate,
            buffer_size: BufferSize::Fixed(PERIOD_FRAMES),
        };
        self.generation += 1;
        let generation = self.generation;
        let notices = self.notices.clone();
        let shared = Arc::clone(&self.shared);
        let mut renderer = Renderer::new(&shared);
        let (beat, epoch) = (Arc::clone(&self.beat), self.epoch);
        let stream = device.build_output_stream(
            config,
            move |data: &mut [f32], _: &OutputCallbackInfo| {
                beat.store(epoch.elapsed().as_nanos() as u64, Ordering::Relaxed);
                renderer.render(&shared, data, false);
            },
            move |err: cpal::Error| {
                let (kind, message) = (err.kind(), err.to_string());
                let _ = notices.send(Notice::Error { generation, kind, message });
            },
            None,
        )?;
        stream.play()?;
        let name = device.description().map(|d| d.to_string()).unwrap_or_default();
        tracing::info!("output on {name} at {} Hz", self.shared.rate);
        self.built = Instant::now();
        self.stream = Some(stream);
        self.watch.reset(device_ids(&host).unwrap_or_default());
        self.refresh_at = self.built + DEVICE_REFRESH;
        Ok(())
    }
}

fn release_due(activity: Activity, elapsed: Duration) -> bool {
    match activity {
        Activity::Playing | Activity::Waiting => false,
        Activity::Paused => elapsed >= PAUSE_TIMEOUT,
        Activity::Idle => elapsed >= DRAIN_TIME,
    }
}

/// Tells a switch of the default device from its removal: cpal reports both alike, as
/// `DeviceChanged` where the stream moves along and `StreamInvalidated` where it ends.
///
/// A device that leaves the list within `DEVICE_SETTLE` of the change counts as removed; the
/// list lags the change, so it is polled for that long.
#[derive(Default)]
struct DefaultWatch {
    /// Device ids listed when last settled or refreshed.
    known: HashSet<String>,
    /// Devices a refresh found gone, and when; a change soon after still counts them as removed.
    ///
    /// A refresh can see a removal before its change notice arrives.
    departed: Vec<(String, Instant)>,
    /// When the change under check fired, and the frames consumed by then.
    pending: Option<(Instant, u64)>,
}

#[derive(Debug, PartialEq)]
enum Check {
    Pending,
    Switched,
    Vanished { ids: Vec<String>, consumed: u64 },
}

impl DefaultWatch {
    fn reset(&mut self, listed: HashSet<String>) {
        self.known = listed;
        self.departed.clear();
        self.pending = None;
    }

    /// Adopts the current list while no change is under check.
    fn refresh(&mut self, listed: HashSet<String>, now: Instant) {
        let gone = self.known.difference(&listed).map(|id| (id.clone(), now));
        self.departed.extend(gone);
        self.departed
            .retain(|(id, at)| !listed.contains(id) && now.duration_since(*at) < DEVICE_SETTLE);
        self.known = listed;
    }

    fn cancel(&mut self) {
        self.pending = None;
    }

    /// A change while one is under check extends nothing: the first one bounds the wait.
    fn changed(&mut self, now: Instant, consumed: u64) {
        self.pending.get_or_insert((now, consumed));
    }

    fn is_checking(&self) -> bool {
        self.pending.is_some()
    }

    fn check(&mut self, listed: HashSet<String>, now: Instant) -> Check {
        let Some((since, consumed)) = self.pending else { return Check::Pending };
        let recent =
            self.departed.iter().filter(|(_, at)| since.duration_since(*at) < DEVICE_SETTLE);
        let mut ids: Vec<String> = self.known.difference(&listed).cloned().collect();
        ids.extend(recent.map(|(id, _)| id.clone()));
        if ids.is_empty() && now.duration_since(since) < DEVICE_SETTLE {
            return Check::Pending;
        }
        self.reset(listed);
        if ids.is_empty() {
            return Check::Switched;
        }
        ids.sort();
        Check::Vanished { ids, consumed }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_sustained_pause_or_a_drained_output_releases_the_device() {
        assert!(!release_due(Activity::Paused, PAUSE_TIMEOUT - WATCHDOG_POLL));
        assert!(release_due(Activity::Paused, PAUSE_TIMEOUT));
        assert!(!release_due(Activity::Playing, PAUSE_TIMEOUT));
        assert!(!release_due(Activity::Waiting, PAUSE_TIMEOUT));
        assert!(!release_due(Activity::Idle, Duration::ZERO));
        assert!(release_due(Activity::Idle, DRAIN_TIME));
    }

    fn ids(names: &[&str]) -> HashSet<String> {
        names.iter().map(|&name| name.to_owned()).collect()
    }

    #[test]
    fn a_device_leaving_late_in_the_window_counts_as_removed() {
        let start = Instant::now();
        let mut watch = DefaultWatch::default();
        watch.reset(ids(&["speakers", "headphones"]));
        watch.changed(start, 7);

        let early = start + DEVICE_SETTLE / 10;
        assert_eq!(watch.check(ids(&["speakers", "headphones"]), early), Check::Pending);
        let late = start + DEVICE_SETTLE * 9 / 10;
        let vanished = Check::Vanished { ids: vec!["headphones".into()], consumed: 7 };
        assert_eq!(watch.check(ids(&["speakers"]), late), vanished);
        assert!(!watch.is_checking());
    }

    #[test]
    fn a_switch_adopts_new_devices_so_their_removal_counts_later() {
        let start = Instant::now();
        let mut watch = DefaultWatch::default();
        watch.reset(ids(&["speakers"]));
        watch.changed(start, 0);
        let both = ids(&["speakers", "headphones"]);
        assert_eq!(watch.check(both.clone(), start + DEVICE_SETTLE / 2), Check::Pending);
        assert_eq!(watch.check(both, start + DEVICE_SETTLE), Check::Switched);

        let later = start + DEVICE_SETTLE * 4;
        watch.changed(later, 0);
        let vanished = Check::Vanished { ids: vec!["headphones".into()], consumed: 0 };
        assert_eq!(watch.check(ids(&["speakers"]), later), vanished);
    }

    #[test]
    fn a_refresh_forgets_old_removals_but_not_ones_just_before_a_change() {
        let start = Instant::now();
        let mut watch = DefaultWatch::default();
        watch.reset(ids(&["speakers", "headphones", "dock"]));
        watch.refresh(ids(&["speakers", "headphones"]), start);

        let late = start + DEVICE_SETTLE * 4;
        watch.refresh(ids(&["speakers"]), late);
        watch.changed(late + DEVICE_SETTLE / 10, 0);
        let vanished = Check::Vanished { ids: vec!["headphones".into()], consumed: 0 };
        assert_eq!(watch.check(ids(&["speakers"]), late + DEVICE_SETTLE / 5), vanished);
    }
}
