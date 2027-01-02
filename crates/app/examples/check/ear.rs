//! Hears what output devices play, by recording them: cpal offers that on every platform.
//! It is done through the platform's first host, whichever plays: not every host can.

use std::f64::consts::TAU;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, StreamConfig};

/// How long the devices are recorded to find a tone, and how much of the end is judged: a
/// recording can start with silence.
const LISTEN: Duration = Duration::from_millis(800);
const JUDGED: f64 = 0.3;
/// Share of the recorded energy that the tone has to make up, and the least amplitude.
const TONE_SHARE: f64 = 0.5;
const TONE_LEVEL: f64 = 1e-3;

/// Whether recording `device` would take what its own input hears, a microphone perhaps, and not
/// what it plays. cpal decides so on macOS and offers no other way
/// [code: cpal-0.18.2/src/host/coreaudio/macos/device.rs, `build_input_stream_raw`].
fn records_its_input(device: &cpal::Device) -> bool {
    cfg!(target_os = "macos") && device.supports_input()
}

fn find(id: &str) -> Result<cpal::Device> {
    let device = id.parse().ok().and_then(|id| cpal::default_host().device_by_id(&id));
    device.with_context(|| format!("{id} is gone"))
}

/// Tells of the devices that cannot be heard, as steps with them would fail for no fault.
pub fn tell_unheard() -> Result<()> {
    for device in engine::devices(None)? {
        if find(&device.id).is_ok_and(|device| records_its_input(&device)) {
            println!(
                "{} has an input of its own, so this cannot hear what it plays: use another one.",
                device.id
            );
        }
    }
    Ok(())
}

/// The ids of the devices that play a tone of `hz`.
pub fn playing(hz: f64) -> Result<Vec<String>> {
    let mut recordings = Vec::new();
    let mut refused = None;
    for device in engine::devices(None)? {
        match Recording::start(&device.id) {
            Ok(recording) => recordings.push((device.id, recording)),
            Err(err) => refused = Some(err),
        }
    }
    if let Some(err) = refused.filter(|_| recordings.is_empty()) {
        return Err(err.context("no output device can be recorded"));
    }
    std::thread::sleep(LISTEN);
    Ok(recordings
        .into_iter()
        .filter(|(_, recording)| recording.take().ends_with_tone(hz))
        .map(|(id, _)| id)
        .collect())
}

/// A device being recorded until dropped.
pub struct Recording {
    frames: Arc<Mutex<Vec<[f32; 2]>>>,
    rate: u32,
    channels: u16,
    _stream: cpal::Stream,
}

impl Recording {
    pub fn start(id: &str) -> Result<Self> {
        let device = find(id)?;
        ensure!(!records_its_input(&device), "{id} has an input, which would be recorded instead");
        let config = device.default_output_config()?;
        let (channels, rate) = (config.channels(), config.sample_rate());
        ensure!(channels > 0, "a device without channels");
        let frames = Arc::<Mutex<Vec<[f32; 2]>>>::default();
        let sink = Arc::clone(&frames);
        let stream = device.build_input_stream(
            StreamConfig { channels, sample_rate: rate, buffer_size: BufferSize::Default },
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                let frames = data.chunks_exact(channels.into());
                // The first two of any layout are the front left and right.
                sink.lock()
                    .unwrap()
                    .extend(frames.map(|frame| [frame[0], *frame.get(1).unwrap_or(&frame[0])]));
            },
            // A device that leaves while recorded plays nothing.
            |_| {},
            None,
        )?;
        stream.play()?;
        Ok(Self { frames, rate, channels, _stream: stream })
    }

    pub fn is_stereo(&self) -> bool {
        self.channels > 1
    }

    /// What was recorded since the start or the last time.
    pub fn take(&self) -> Sound {
        let frames = std::mem::take(&mut *self.frames.lock().unwrap());
        Sound { frames, rate: f64::from(self.rate) }
    }
}

pub struct Sound {
    frames: Vec<[f32; 2]>,
    rate: f64,
}

/// A sine in part of a sound.
#[derive(Debug, Clone, Copy)]
pub struct Sine {
    pub amplitude: f64,
    /// Share of the energy that is anything but the sine, 0 to 1; 1 in silence.
    pub rest: f64,
}

impl Sound {
    pub fn secs(&self) -> f64 {
        self.frames.len() as f64 / self.rate
    }

    fn ends_with_tone(&self, hz: f64) -> bool {
        let sine = self.sine(0, hz, self.secs() - JUDGED, JUDGED);
        sine.is_some_and(|sine| sine.amplitude > TONE_LEVEL && 1.0 - sine.rest > TONE_SHARE)
    }

    /// The best fit of a sine of `hz` to `secs` of a channel; `None` if they were not recorded.
    pub fn sine(&self, channel: usize, hz: f64, from: f64, secs: f64) -> Option<Sine> {
        let start = (from >= 0.0).then_some((from * self.rate) as usize)?;
        let len = (secs * self.rate) as usize;
        let part = self.frames.get(start..start.checked_add(len)?)?;
        let step = TAU * hz / self.rate;
        // Least squares for `a cos + b sin`, which holds for part of a turn too.
        let (mut cc, mut ss, mut cs, mut xc, mut xs, mut energy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        for (n, frame) in part.iter().enumerate() {
            let (sin, cos) = (step * n as f64).sin_cos();
            let x = f64::from(frame[channel]);
            cc += cos * cos;
            ss += sin * sin;
            cs += cos * sin;
            xc += x * cos;
            xs += x * sin;
            energy += x * x;
        }
        let det = cc * ss - cs * cs;
        let (a, b) = ((xc * ss - xs * cs) / det, (xs * cc - xc * cs) / det);
        let rest = if energy > 0.0 { (1.0 - (a * xc + b * xs) / energy).max(0.0) } else { 1.0 };
        Some(Sine { amplitude: a.hypot(b), rest })
    }

    /// The loudest sample of `secs`.
    pub fn peak(&self, from: f64, secs: f64) -> f32 {
        let start = (from.max(0.0) * self.rate) as usize;
        let len = (secs * self.rate) as usize;
        let part = self.frames.iter().skip(start).take(len);
        part.flatten().fold(0.0, |peak, sample| peak.max(sample.abs()))
    }
}
