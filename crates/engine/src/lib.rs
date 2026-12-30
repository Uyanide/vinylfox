//! Provider-agnostic playback: decode, resample, buffer, output, stream download.
//! Also reads what a file's headers tell, for indexing.
//!
//! The engine plays one track at a time, followed without a gap by the next track if the
//! caller set one; the queue beyond that is the caller's business.
//!
//! Built on symphonia and cpal: libmpv hands out no samples for the spectrum, and rodio decodes
//! in the audio callback, where a network read would stall the output.
//!
//! Commands take effect asynchronously, within milliseconds; events report what was heard.

mod consts;
mod decode;
pub mod download;
mod downmix;
mod error;
mod gain;
mod matroska;
mod measure;
mod output;
mod probe;
mod resample;
mod shared;
mod source;
mod tap;
#[cfg(any(test, feature = "test-support"))]
mod test_output;
#[cfg(test)]
mod tests;
mod timeline;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use provider::{AudioQuality, Source};

pub use error::Error;
pub use gain::{ReplayGainMode, ReplayGainSettings};
pub use measure::measure;
pub use output::{OUTPUT_RETRY, OutputConfig, OutputDevice, devices, hosts};
pub use probe::{Probe, Tags, attached_image, probe};
pub use tap::HEARD_MAX;
#[cfg(any(test, feature = "test-support"))]
pub use test_output::TestOutput;

use consts::OUTPUT_CHANNELS;
use decode::{Command, Decoder};
use output::Output;
use shared::{EventSink, Shared};

/// Decoded audio held between the decode thread and the output.
const RING_CAPACITY: Duration = Duration::from_millis(500);
/// How often playback is checked for crossing a track boundary.
const REPORT_INTERVAL: Duration = Duration::from_millis(10);

/// Names a loaded track in events; assigned by the engine, unique per engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Token(u64);

/// Properties measured when a track is opened.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackInfo {
    /// `None` for codecs outside `provider::Codec`.
    pub quality: Option<AudioQuality>,
    pub duration: Option<Duration>,
    /// Channels of the source, before the downmix to stereo.
    pub channels: Option<usize>,
}

#[derive(Debug)]
pub enum Event {
    /// The track became the current one, as of where its audio begins in the output.
    ///
    /// This also fires while paused; `position` is `Some` from here on.
    Started { token: Token, info: TrackInfo },
    /// The track played to its end.
    ///
    /// A next track's `Started` follows at the same output frame.
    Ended { token: Token },
    /// The track could not be opened, or stopped on an error.
    ///
    /// For a next track that cannot be opened, this fires at once, before the current one ends.
    Failed { token: Token, error: Error },
    /// The configured output device was missing at start; the default device plays instead.
    DeviceFallback { requested: String },
    /// The output device is unavailable: playback paused and moves to the default device,
    /// staying paused until `play`.
    DeviceLost { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub token: Token,
    /// Position within the track, as heard.
    pub at: Duration,
    /// Explicit seeks heard within this load.
    pub seeks: u64,
    pub seeking: bool,
    /// Compressed bitrate of the last second heard; `None` until enough was heard.
    pub bitrate_kbps: Option<u32>,
}

/// Remote probes can span several round trips. Prepare them outside the decode thread.
pub struct Prepared {
    source: Source,
    track: Option<Box<source::Track>>,
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prepared").finish_non_exhaustive()
    }
}

impl From<Source> for Prepared {
    fn from(source: Source) -> Self {
        Self { source, track: None }
    }
}

impl Prepared {
    /// Hold the file open across eviction and measure it before handing it to the decoder.
    pub fn cached(source: Source, extension: Option<&str>) -> Result<Self, Error> {
        let track = source::cached(&source, extension)?;
        Ok(Self { source, track: Some(Box::new(track)) })
    }

    pub fn stream(source: Source, download: download::Download) -> Result<Self, Error> {
        let monitor = download.monitor();
        let mut track = source::stream(&source, download)?;
        track.monitor = Some(monitor);
        Ok(Self { source, track: Some(Box::new(track)) })
    }
}

pub struct Engine {
    shared: Arc<Shared>,
    commands: Sender<Command>,
    next_token: u64,
    decoder: Option<JoinHandle<()>>,
    /// Dropped to stop the reporter thread.
    reporter: Option<(Sender<()>, JoinHandle<()>)>,
    output: Option<Output>,
}

impl Engine {
    /// Selects the output rate and opens the stream on playback; `events` is called from engine
    /// threads.
    pub fn start(
        config: &OutputConfig,
        events: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let (target, missing) = output::select(config)?;
        let (mut engine, producer) = Self::new(target.rate, Arc::new(events));
        let output = Output::start(target, Arc::clone(&engine.shared))?;
        engine.spawn_reporter(&output)?;
        engine.output = Some(output);
        engine.spawn_decoder(producer)?;
        if let Some(requested) = missing {
            tracing::warn!("output device {requested} not found, using the default");
            engine.shared.emit(Event::DeviceFallback { requested });
        }
        Ok(engine)
    }

    /// An engine whose output the caller drives; events fire during `TestOutput::render`.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_test_output(
        rate: u32,
        events: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<(Self, TestOutput), Error> {
        let (mut engine, producer) = Self::new(rate, Arc::new(events));
        engine.spawn_decoder(producer)?;
        let output = TestOutput::new(Arc::clone(&engine.shared));
        Ok((engine, output))
    }

    fn new(rate: u32, events: EventSink) -> (Self, rtrb::Producer<f32>) {
        let capacity = (RING_CAPACITY.as_secs_f64() * f64::from(rate)) as usize * OUTPUT_CHANNELS;
        let (producer, consumer) = rtrb::RingBuffer::new(capacity);
        let shared = Arc::new(Shared::new(consumer, rate, events));
        let (commands, _) = mpsc::channel();
        let engine =
            Self { shared, commands, next_token: 0, decoder: None, reporter: None, output: None };
        (engine, producer)
    }

    fn spawn_decoder(&mut self, producer: rtrb::Producer<f32>) -> Result<(), Error> {
        let (commands, rx) = mpsc::channel();
        let decoder = Decoder::new(Arc::clone(&self.shared), producer, rx);
        let thread = std::thread::Builder::new()
            .name("decode".into())
            .spawn(move || decoder.run())
            .map_err(|err| Error::Output(err.to_string()))?;
        self.commands = commands;
        self.decoder = Some(thread);
        Ok(())
    }

    fn spawn_reporter(&mut self, output: &Output) -> Result<(), Error> {
        let mut update = output.activity_sender();
        let (stop, stop_rx) = mpsc::channel::<()>();
        let shared = Arc::clone(&self.shared);
        let mut underruns = 0;
        let thread = std::thread::Builder::new()
            .name("engine-events".into())
            .spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    stop_rx.recv_timeout(REPORT_INTERVAL)
                {
                    update(shared.report());
                    let total = shared.underrun_frames.load(Ordering::Relaxed);
                    if total != underruns {
                        tracing::debug!("output underrun: {} frames", total - underruns);
                        underruns = total;
                    }
                }
            })
            .map_err(|err| Error::Output(err.to_string()))?;
        self.reporter = Some((stop, thread));
        Ok(())
    }

    fn send(&self, command: Command) {
        if command.interrupts() {
            self.shared.interrupts.fetch_add(1, Ordering::Release);
        }
        self.shared.backlog.fetch_add(1, Ordering::SeqCst);
        if let Err(failed) = self.commands.send(command) {
            if matches!(failed.0, Command::Seek(_)) {
                self.shared.timeline().pending_seeks -= 1;
            }
            self.shared.backlog.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn token(&mut self) -> Token {
        let token = Token(self.next_token);
        self.next_token += 1;
        token
    }

    /// Replaces whatever plays and the next track with `source`; the paused state is kept.
    pub fn load(&mut self, source: impl Into<Prepared>) -> Token {
        let token = self.token();
        self.send(Command::Load(token, Box::new(source.into())));
        token
    }

    /// Plays `source` right after the track being heard, without a gap; replaces an earlier
    /// next track.
    ///
    /// `source` is opened at once. When the heard track already ended, it plays at once;
    /// after `stop` and before any `load`, it is ignored.
    ///
    /// Once the engine decoded into the old next track (over the heard track's last ring
    /// buffer, about half a second), a change costs a short dropout; so does `clear_next`.
    pub fn set_next(&mut self, source: impl Into<Prepared>) -> Token {
        let token = self.token();
        self.send(Command::SetNext(token, Box::new(source.into())));
        token
    }

    /// Drops the next track; playback then stops after the track being heard.
    pub fn clear_next(&self) {
        self.send(Command::ClearNext);
    }

    /// Plays the next track `token` at once, as it was opened by `set_next`; no `Ended` follows
    /// for the track it cuts off. The paused state is kept.
    ///
    /// A `token` that failed to open leaves nothing playing; one already heard plays on.
    pub fn skip_to(&self, token: Token) {
        self.send(Command::SkipTo(token));
    }

    pub fn play(&self) {
        self.shared.paused.store(false, Ordering::Relaxed);
    }

    pub fn pause(&self) {
        self.shared.paused.store(true, Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::Relaxed)
    }

    /// Seeks within the track being heard; past its end, the track ends.
    pub fn seek(&self, to: Duration) {
        self.shared.timeline().pending_seeks += 1;
        self.send(Command::Seek(to));
    }

    /// Linear gain applied at the output, clamped to `0.0..=1.0`; takes effect within a period.
    pub fn set_volume(&self, volume: f32) {
        let volume = if volume.is_nan() { 0.0 } else { volume.clamp(0.0, 1.0) };
        self.shared.volume.store(volume.to_bits(), Ordering::Relaxed);
    }

    /// Picks the gain each track's `Source::gain` turns into; tracks opened since use it at
    /// once, the track being decoded ramps to it (heard after the ring, about half a second).
    pub fn set_replaygain(&self, settings: ReplayGainSettings) {
        self.send(Command::SetReplayGain(settings.sanitized()));
    }

    /// Stops playback and drops the next track; no `Ended` follows.
    pub fn stop(&self) {
        self.send(Command::Stop { replacing: false });
    }

    /// Stops the current track while briefly keeping an open stream for the pending load.
    pub fn stop_for_load(&self) {
        self.send(Command::Stop { replacing: true });
    }

    /// The track being heard and the position within it.
    pub fn position(&self) -> Option<Position> {
        self.shared.position()
    }

    /// Fills `into` with the output frames heard last, left and right, before volume; at most
    /// `HEARD_MAX` of them, silence before that or before anything played.
    ///
    /// While paused nothing more is heard, so the same frames come back.
    pub fn heard(&self, into: &mut [[f32; 2]]) {
        let end = self.shared.consumed.load(Ordering::Acquire);
        self.shared.tap().read(end, into);
    }

    /// Sample rate every track is resampled to.
    pub fn output_rate(&self) -> u32 {
        self.shared.rate
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.send(Command::Quit);
        if let Some(thread) = self.decoder.take() {
            let _ = thread.join();
        }
        if let Some((stop, thread)) = self.reporter.take() {
            drop(stop);
            let _ = thread.join();
        }
        drop(self.output.take());
    }
}
