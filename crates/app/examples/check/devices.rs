//! Switching and removing output devices. Which device plays is heard by recording all of them,
//! which cpal offers on every platform: no need to know which one is the default.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, StreamConfig};
use engine::{Engine, Event, OutputConfig};
use provider::{Input, ReplayGain, Source};

use crate::desk::{Desk, Verdict};
use crate::fixture;

const TONE_HZ: f64 = 440.0;
/// Longer than anyone takes for the steps.
const TONE_SECS: u32 = 900;
/// How long the devices are recorded, and how much of the end is judged: a recording can start
/// with silence.
const LISTEN: Duration = Duration::from_millis(800);
const JUDGED: f64 = 0.3;
/// Share of the recorded energy that the tone has to make up, and the least amplitude.
const TONE_SHARE: f64 = 0.5;
const TONE_LEVEL: f64 = 1e-3;
/// Time for a stream to start, and to tell a position that stands from one that moves.
const SETTLE: Duration = Duration::from_millis(1500);
/// By then a removal has been told by every host that tells it.
const LOSS_TOLD: Duration = Duration::from_secs(3);

/// Names devices alike whichever host lists them: an id starts with its host.
type Names = BTreeSet<String>;

fn name(id: &str) -> String {
    id.split_once(':').map_or(id, |(_, name)| name).to_owned()
}

pub fn run(desk: &mut Desk, host: Option<String>) -> Result<()> {
    let hosts = engine::hosts();
    println!("audio hosts: {}", hosts.join(", "));
    let host = host.or_else(|| hosts.first().map(|&host| host.to_owned()));
    // PulseAudio moves a stream to another device without a word.
    let tells_loss = host.as_deref().is_none_or(|host| !host.eq_ignore_ascii_case("PulseAudio"));
    println!("playing through {}", host.as_deref().unwrap_or("the default host"));
    println!("You need a removable output device, such as headphones, connected now.");

    let dir = tempfile::tempdir()?;
    let file = dir.path().join("tone.wav");
    fixture::tone(&file, TONE_HZ, TONE_SECS)?;
    let mut tone = Tone::start(&file, host.clone(), None)?;
    let started = playing()?;
    let heard = if started.is_empty() {
        Verdict::Failed("no device plays the tone; is this program allowed to record?".into())
    } else {
        Verdict::Passed
    };
    if !desk.verify("the default device plays", heard) {
        return Ok(());
    }

    println!("\nthe tone plays on {started:?}");
    desk.act(
        "playback follows the default device",
        "In the system's sound settings, make another device the default output, if possible \
         from the built-in one to the removable one.",
        || {
            if let Some(why) = tone.lost() {
                return Some(Verdict::Failed(format!("taken for a removal: {why}")));
            }
            let now = playing().ok()?;
            (!now.is_empty() && now != started).then_some(Verdict::Passed)
        },
    );

    let Some(removed) = remove(desk, &mut tone, tells_loss, "the default device")? else {
        return Ok(());
    };
    let back = desk.act(
        "a device that comes back does not disturb playback",
        "Connect the device again, then make the built-in one the default output.",
        || {
            if let Some(why) = tone.lost() {
                return Some(Verdict::Failed(format!("playback stopped: {why}")));
            }
            let listed = ids(tone.host.as_deref()).ok()?;
            let now = playing().ok()?;
            (listed.iter().any(|id| *id == removed)
                && !now.is_empty()
                && !now.contains(&name(&removed)))
            .then_some(Verdict::Passed)
        },
    );
    if !back {
        return Ok(());
    }

    drop(tone);
    let mut tone = Tone::start(&file, host, Some(removed.clone()))?;
    let now = playing()?;
    let verdict = if now.contains(&name(&removed)) {
        Verdict::Passed
    } else {
        Verdict::Failed(format!("asked for {removed}, the tone plays on {now:?}"))
    };
    if desk.verify("a chosen device plays though it is not the default", verdict) {
        remove(desk, &mut tone, tells_loss, "the chosen device")?;
    }
    Ok(())
}

/// Has the device that plays removed. Returns its id, `None` unless one went.
fn remove(
    desk: &mut Desk,
    tone: &mut Tone,
    tells_loss: bool,
    what: &str,
) -> Result<Option<String>> {
    let before = ids(tone.host.as_deref())?;
    let playing_before = playing()?;
    let mut gone = None;
    let mut gone_at = None;
    desk.act(
        &format!("removing {what} {}", if tells_loss { "pauses" } else { "moves playback on" }),
        &format!("Unplug or disconnect the device that plays now: {playing_before:?}."),
        || {
            if gone.is_none() {
                let listed = ids(tone.host.as_deref()).ok()?;
                let mut left = before.iter().filter(|id| !listed.contains(*id));
                gone = left.find(|id| playing_before.contains(&name(id))).cloned();
                gone_at = gone.as_ref().map(|_| std::time::Instant::now());
            }
            // The loss can be told before the list changes; the id is needed either way.
            let waited = gone_at?.elapsed();
            match tone.lost() {
                Some(_) if tells_loss => Some(Verdict::Passed),
                Some(why) => Some(Verdict::Failed(format!("playback paused: {why}"))),
                None if waited < LOSS_TOLD => None,
                None if tells_loss => Some(Verdict::Failed("the device left unnoticed".into())),
                None if playing().ok()?.is_empty() => {
                    Some(Verdict::Failed("no device plays the tone".into()))
                }
                None => Some(Verdict::Passed),
            }
        },
    );
    if gone.is_none() || !tells_loss {
        return Ok(gone);
    }

    let held = tone.at()?;
    std::thread::sleep(SETTLE);
    let (later, heard) = (tone.at()?, playing()?);
    let stands = if !tone.engine.is_paused() || held != later {
        Verdict::Failed(format!("the position went from {held:?} to {later:?}"))
    } else if !heard.is_empty() {
        Verdict::Failed(format!("the tone still plays on {heard:?}"))
    } else {
        Verdict::Passed
    };
    desk.verify(&format!("{what} gone: silent, and the position stands"), stands);

    tone.engine.play();
    std::thread::sleep(SETTLE);
    let now = tone.at()?;
    // Read before recording, which takes time of its own.
    let ahead = now.saturating_sub(held);
    let heard = playing()?;
    let resumes = if heard.is_empty() {
        Verdict::Failed("no device plays the tone".into())
    } else if ahead.is_zero() || ahead > SETTLE * 2 {
        Verdict::Failed(format!("the position went from {held:?} to {now:?}"))
    } else {
        Verdict::Passed
    };
    desk.verify(&format!("{what} gone: playing again goes on from there"), resumes);
    Ok(gone)
}

struct Tone {
    engine: Engine,
    events: Receiver<Event>,
    host: Option<String>,
}

impl Tone {
    fn start(file: &Path, host: Option<String>, device: Option<String>) -> Result<Self> {
        let (tx, events) = mpsc::channel();
        let config = OutputConfig { host: host.clone(), device };
        let mut engine = Engine::start(&config, move |event| {
            let _ = tx.send(event);
        })?;
        let input = Input::File(PathBuf::from(file));
        engine.load(Source { input, segment: None, gain: ReplayGain::default() });
        std::thread::sleep(SETTLE);
        Ok(Self { engine, events, host })
    }

    /// Why the output was lost, once for each loss.
    fn lost(&self) -> Option<String> {
        self.events.try_iter().find_map(|event| match event {
            Event::DeviceLost { reason } => Some(reason),
            _ => None,
        })
    }

    fn at(&self) -> Result<Duration> {
        Ok(self.engine.position().context("the tone is not loaded")?.at)
    }
}

fn ids(host: Option<&str>) -> Result<BTreeSet<String>> {
    Ok(engine::devices(host)?.into_iter().map(|device| device.id).collect())
}

/// The devices that play the tone. The recording is made on the platform's first host, whichever
/// plays: not every host records what a device plays.
fn playing() -> Result<Names> {
    let host = cpal::default_host();
    let mut recordings = Vec::new();
    let mut refused = None;
    for id in ids(None)? {
        let device = id.parse().ok().and_then(|id| host.device_by_id(&id));
        let Some(device) = device else { continue };
        match record(&device) {
            Ok(recording) => recordings.push((name(&id), recording)),
            Err(err) => refused = Some(err),
        }
    }
    if let Some(err) = refused.filter(|_| recordings.is_empty()) {
        return Err(err.context("no output device can be recorded"));
    }
    std::thread::sleep(LISTEN);
    Ok(recordings
        .into_iter()
        .filter(|(_, recording)| recording.has_tone())
        .map(|(name, _)| name)
        .collect())
}

struct Recording {
    samples: Arc<Mutex<Vec<f32>>>,
    rate: u32,
    _stream: cpal::Stream,
}

fn record(device: &cpal::Device) -> Result<Recording> {
    let config = device.default_output_config()?;
    let (channels, rate) = (config.channels(), config.sample_rate());
    ensure!(channels > 0, "a device without channels");
    let samples = Arc::<Mutex<Vec<f32>>>::default();
    let sink = Arc::clone(&samples);
    let stream = device.build_input_stream(
        StreamConfig { channels, sample_rate: rate, buffer_size: BufferSize::Default },
        move |data: &[f32], _: &cpal::InputCallbackInfo| {
            sink.lock().unwrap().extend(data.iter().step_by(channels.into()));
        },
        // A device that leaves while recorded plays nothing.
        |_| {},
        None,
    )?;
    stream.play()?;
    Ok(Recording { samples, rate, _stream: stream })
}

impl Recording {
    fn has_tone(&self) -> bool {
        let samples = self.samples.lock().unwrap();
        let judged = (f64::from(self.rate) * JUDGED) as usize;
        let Some(start) = samples.len().checked_sub(judged) else { return false };
        let step = std::f64::consts::TAU * TONE_HZ / f64::from(self.rate);
        let (mut re, mut im, mut energy) = (0.0, 0.0, 0.0);
        for (n, &sample) in samples[start..].iter().enumerate() {
            let (sample, phase) = (f64::from(sample), step * n as f64);
            re += sample * phase.cos();
            im += sample * phase.sin();
            energy += sample * sample;
        }
        let amplitude = 2.0 * re.hypot(im) / judged as f64;
        let share = amplitude * amplitude / 2.0 / (energy / judged as f64);
        amplitude > TONE_LEVEL && share > TONE_SHARE
    }
}
