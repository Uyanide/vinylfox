//! cpal output on its own thread, which owns the stream (not `Send` on every host) and
//! rebuilds it when its device goes away.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, DeviceDirection, DeviceId, ErrorKind, OutputCallbackInfo, StreamConfig};

use crate::consts::OUTPUT_CHANNELS;
use crate::shared::{Renderer, Shared};
use crate::{Error, Event};

/// Callback period requested from every host, in frames (~21 ms at 48 kHz).
///
/// The host default is unsafe: PulseAudio then asks for ~2 s at once, more than the ring holds.
pub const PERIOD_FRAMES: u32 = 1024;
/// Id of cpal's synthetic PipeWire device that follows the default sink; excluded from the device list.
const PIPEWIRE_DEFAULT_SINK: &str = "sink_default";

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
const REBUILD_RETRY: Duration = Duration::from_secs(1);

/// Where the engine plays.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutputConfig {
    /// One of `hosts()`, case-insensitive; `None` for the platform's preferred one.
    pub host: Option<String>,
    /// An `OutputDevice::id`; `None` for the host's default device.
    pub device: Option<String>,
}

/// An output device as its host lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputDevice {
    /// Stable across restarts, so it can be configured.
    pub id: String,
    /// Human-readable description.
    pub name: String,
}

/// Names of the audio hosts this build can use, e.g. `PipeWire`.
pub fn hosts() -> Vec<&'static str> {
    cpal::available_hosts().into_iter().map(|id| id.name()).collect()
}

/// Output devices of `host` (see `OutputConfig::host`).
///
/// Following the default device is not listed: it is `OutputConfig::device` set to `None`.
pub fn devices(host: Option<&str>) -> Result<Vec<OutputDevice>, Error> {
    let host = open_host(host)?;
    Ok(listed(&host)?
        .into_iter()
        .map(|(id, device)| {
            let name = device.description().map(|d| d.name().to_owned()).unwrap_or_default();
            OutputDevice { id: id.to_string(), name }
        })
        .collect())
}

/// Devices a stream can be pinned to, with their ids.
fn listed(host: &cpal::Host) -> Result<Vec<(DeviceId, cpal::Device)>, Error> {
    let devices = host.output_devices().map_err(|err| Error::Output(err.to_string()))?;
    let pipewire = is_pipewire(host);
    Ok(devices
        .filter_map(|device| {
            let id = device.id().ok()?;
            let direction = device.description().ok()?.direction();
            // PipeWire also lists other programs' playback streams (`Output`) and two
            // synthetic default devices; sinks are `Duplex` (cpal `pipewire/device.rs:916`).
            let skip = pipewire
                && (direction != DeviceDirection::Duplex || id.id() == PIPEWIRE_DEFAULT_SINK);
            (!skip).then_some((id, device))
        })
        .collect())
}

/// cpal has the PipeWire host only on these targets.
#[cfg(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd"
))]
fn is_pipewire(host: &cpal::Host) -> bool {
    host.id() == cpal::HostId::PipeWire
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "dragonfly",
    target_os = "freebsd",
    target_os = "netbsd"
)))]
fn is_pipewire(_host: &cpal::Host) -> bool {
    false
}

/// The device a stream is built on and the rate it runs at, settled once at start.
#[derive(Debug, Clone)]
pub struct Target {
    pub host: Option<String>,
    /// `None` follows the host's default device.
    pub device: Option<String>,
    pub rate: u32,
}

/// Picks the configured device, or the default one when it is missing; returns the missing id.
pub fn select(config: &OutputConfig) -> Result<(Target, Option<String>), Error> {
    let host = open_host(config.host.as_deref())?;
    let pinned = config.device.as_deref().and_then(|id| Some((id.to_owned(), find(&host, id)?)));
    let missing = if pinned.is_none() { config.device.clone() } else { None };
    let (device, chosen) = match pinned {
        Some((id, device)) => (Some(id), device),
        None => (None, default_device(&host)?),
    };
    let rate =
        chosen.default_output_config().map_err(|err| Error::Output(err.to_string()))?.sample_rate();
    Ok((Target { host: config.host.clone(), device, rate }, missing))
}

/// A fresh host every time: some hosts list devices only as of their creation.
fn open_host(name: Option<&str>) -> Result<cpal::Host, Error> {
    let Some(name) = name else { return Ok(cpal::default_host()) };
    let id = cpal::available_hosts()
        .into_iter()
        .find(|id| id.name().eq_ignore_ascii_case(name))
        .ok_or_else(|| Error::Output(format!("unknown audio host {name}")))?;
    cpal::host_from_id(id).map_err(|err| Error::Output(err.to_string()))
}

fn find(host: &cpal::Host, id: &str) -> Option<cpal::Device> {
    let id: DeviceId = id.parse().ok()?;
    let listed = listed(host).ok()?;
    listed.into_iter().find_map(|(listed, device)| (listed == id).then_some(device))
}

fn default_device(host: &cpal::Host) -> Result<cpal::Device, Error> {
    host.default_output_device().ok_or_else(|| Error::Output("no output device".into()))
}

/// Keeps the stream alive and watched until dropped.
pub struct Output {
    notices: Sender<Notice>,
    thread: Option<JoinHandle<()>>,
}

enum Notice {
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
        let (ready_tx, ready_rx) = mpsc::channel();
        let (notices, rx) = mpsc::channel();
        let mut supervisor = Supervisor::new(target, shared, notices.clone());
        let thread = std::thread::Builder::new()
            .name("output".into())
            .spawn(move || match supervisor.build() {
                Ok(()) => {
                    let _ = ready_tx.send(Ok(()));
                    supervisor.run(&rx);
                }
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                }
            })
            .map_err(|err| Error::Output(err.to_string()))?;
        let output = Self { notices, thread: Some(thread) };
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(output),
            Ok(Err(err)) => Err(err),
            Err(_) => Err(Error::Output("output thread died".into())),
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
        }
    }

    fn run(&mut self, notices: &Receiver<Notice>) {
        loop {
            let poll = if self.watch.is_checking() { DEVICE_SETTLE_POLL } else { WATCHDOG_POLL };
            match notices.recv_timeout(poll) {
                Ok(Notice::Error { generation, kind, message }) => {
                    if generation == self.generation && self.stream.is_some() {
                        self.on_error(kind, message);
                    }
                }
                Ok(Notice::Quit) | Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {}
            }
            let now = Instant::now();
            self.refresh(now);
            self.check_default(now);
            self.check_callbacks(now);
            self.retry(now);
        }
    }

    fn on_error(&mut self, kind: ErrorKind, message: String) {
        match kind {
            ErrorKind::DeviceChanged => {
                self.watch.changed(Instant::now(), self.consumed());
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
            Check::Pending => {}
            Check::Switched => tracing::info!("default output device switched, following"),
            Check::Vanished { ids, consumed } => {
                // The stream already follows the new default; only playback stops.
                self.pause(format!("{} went away", ids.join(", ")), consumed);
            }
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
            Err(err) => {
                match self.failing {
                    false => tracing::warn!("cannot rebuild output, retrying: {err}"),
                    true => tracing::debug!("cannot rebuild output: {err}"),
                }
                self.failing = true;
                self.retry_at = now + REBUILD_RETRY;
            }
        }
    }

    /// Pauses, drops the stream and schedules a rebuild on the default device.
    fn lose(&mut self, why: String, consumed: u64) {
        self.pause(why, consumed);
        self.stream = None;
        self.watch.cancel();
        self.target.device = None;
        self.retry_at = Instant::now() + REBUILD_DELAY;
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
        let stream = device
            .build_output_stream(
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
            )
            .map_err(|err| Error::Output(err.to_string()))?;
        stream.play().map_err(|err| Error::Output(err.to_string()))?;
        let name = device.description().map(|d| d.to_string()).unwrap_or_default();
        tracing::info!("output on {name} at {} Hz", self.shared.rate);
        self.built = Instant::now();
        self.stream = Some(stream);
        self.watch.reset(device_ids(&host).unwrap_or_default());
        self.refresh_at = self.built + DEVICE_REFRESH;
        Ok(())
    }
}

fn device_ids(host: &cpal::Host) -> Option<HashSet<String>> {
    let listed = listed(host).ok()?;
    Some(listed.into_iter().map(|(id, _)| id.to_string()).collect())
}

/// Tells a switch of the default device from its removal: cpal reports both as `DeviceChanged`.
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
