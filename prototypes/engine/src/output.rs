//! cpal output: callback, loss detection (error callback + watchdog) and rebuild.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, ErrorKind, HostId, OutputCallbackInfo, StreamConfig};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};

use crate::consts::{dsp, output as k};
use crate::log;
use crate::shared::{Shared, now_ns};

pub enum OutputCmd {
    /// Reported from the error callback.
    StreamError(ErrorKind, String),
    ListDevices,
    /// `None` selects the host default.
    Switch(Option<String>),
    Quit,
}

pub fn host_from_name(name: &str) -> Result<cpal::Host> {
    let id = match name {
        "pipewire" => HostId::PipeWire,
        "pulse" | "pulseaudio" => HostId::PulseAudio,
        "alsa" => HostId::Alsa,
        "default" => return Ok(cpal::default_host()),
        other => return Err(anyhow!("unknown host {other}")),
    };
    cpal::host_from_id(id).context("host unavailable")
}

fn device_label(dev: &cpal::Device) -> String {
    let id = dev.id().map(|i| i.to_string()).unwrap_or_else(|_| "?".into());
    let desc = dev.description().map(|d| d.to_string()).unwrap_or_default();
    format!("{id} ({desc})")
}

fn find_device(host: &cpal::Host, wanted: &Option<String>) -> Option<cpal::Device> {
    let Some(wanted) = wanted else { return host.default_output_device() };
    let found = host
        .output_devices()
        .ok()?
        .find(|d| device_label(d).contains(wanted.as_str()));
    if found.is_none() {
        log!("device {wanted:?} not found, falling back to default");
    }
    found.or_else(|| host.default_output_device())
}

/// Output sample rate: the default device's rate.
pub fn probe_rate(host: &cpal::Host, device: &Option<String>) -> Result<u32> {
    let dev = find_device(host, device).context("no output device")?;
    Ok(dev.default_output_config()?.sample_rate())
}

fn build(
    host: &cpal::Host,
    device: &Option<String>,
    period: Option<u32>,
    shared: &Arc<Shared>,
    tx: &Sender<OutputCmd>,
) -> Result<cpal::Stream> {
    let dev = find_device(host, device).context("no output device")?;
    let config = StreamConfig {
        channels: shared.channels as u16,
        sample_rate: shared.sample_rate,
        buffer_size: period.map_or(BufferSize::Default, BufferSize::Fixed),
    };
    let cb_shared = shared.clone();
    let err_tx = tx.clone();
    let mut volume = shared.volume();
    let stream = dev.build_output_stream(
        config,
        move |data: &mut [f32], _: &OutputCallbackInfo| callback(&cb_shared, &mut volume, data),
        move |err: cpal::Error| {
            let _ = err_tx.try_send(OutputCmd::StreamError(err.kind(), err.to_string()));
        },
        None,
    )?;
    stream.play()?;
    let period = stream.buffer_size().map(|f| f.to_string()).unwrap_or_else(|_| "?".into());
    log!("output on {} @ {} Hz, period {period} frames", device_label(&dev), shared.sample_rate);
    Ok(stream)
}

fn callback(shared: &Shared, volume: &mut f32, data: &mut [f32]) {
    let now = now_ns();
    let last = shared.last_callback_ns.swap(now, Ordering::Relaxed);
    if last != 0 {
        shared.max_callback_gap_ns.fetch_max(now - last, Ordering::Relaxed);
    }
    shared.callbacks.fetch_add(1, Ordering::Relaxed);

    if shared.paused.load(Ordering::Relaxed) {
        data.fill(0.0);
        return;
    }
    // Contended only while the decode thread flushes on seek.
    let Ok(mut consumer) = shared.consumer.try_lock() else {
        data.fill(0.0);
        return;
    };
    let n = consumer.slots().min(data.len());
    let n = n - n % shared.channels;
    if let Ok(chunk) = consumer.read_chunk(n) {
        let (a, b) = chunk.as_slices();
        data[..a.len()].copy_from_slice(a);
        data[a.len()..n].copy_from_slice(b);
        chunk.commit_all();
    }
    shared.consumed.fetch_add((n / shared.channels) as u64, Ordering::Release);
    apply_volume(&mut data[..n], shared.channels, volume, shared.volume());
    if n < data.len() {
        data[n..].fill(0.0);
        if shared.active.load(Ordering::Relaxed) {
            let missing = (data.len() - n) / shared.channels;
            shared.underrun_frames.fetch_add(missing as u64, Ordering::Relaxed);
        }
    }
}

/// Linear ramp towards `target`, so volume changes do not click.
fn apply_volume(data: &mut [f32], channels: usize, current: &mut f32, target: f32) {
    let step = 1.0 / dsp::VOLUME_RAMP_FRAMES as f32;
    for frame in data.chunks_exact_mut(channels) {
        *current += (target - *current).clamp(-step, step);
        for s in frame {
            *s *= *current;
        }
    }
}

/// Owns the stream for its whole life (cpal streams are not `Send` everywhere).
pub fn run(
    host: cpal::Host,
    mut device: Option<String>,
    period: Option<u32>,
    shared: Arc<Shared>,
    tx: Sender<OutputCmd>,
    rx: Receiver<OutputCmd>,
) {
    let mut stream = None;
    let mut lost_at: Option<Instant> = None;
    let mut built_at = 0;
    let mut known = HashSet::new();
    loop {
        if stream.is_none() {
            match build(&fresh(&host), &device, period, &shared, &tx) {
                Ok(s) => {
                    if let Some(t) = lost_at.take() {
                        log!("output recovered after {:.0} ms", t.elapsed().as_secs_f64() * 1e3);
                    }
                    shared.last_callback_ns.store(0, Ordering::Relaxed);
                    built_at = now_ns();
                    known = device_ids(&host);
                    stream = Some(s);
                }
                Err(e) => log!("output build failed: {e:#}"),
            }
        }
        match rx.recv_timeout(k::WATCHDOG_POLL) {
            Ok(OutputCmd::StreamError(kind, msg)) => {
                log!("stream error {kind:?}: {msg}");
                if kind == ErrorKind::DeviceChanged {
                    // cpal does not say why the default changed; a vanished device means a loss.
                    // The device list lags the default switch, so poll it for a while.
                    let consumed = shared.consumed.load(Ordering::Relaxed);
                    let event = Instant::now();
                    let mut polls = 0;
                    let vanished = loop {
                        polls += 1;
                        let now = device_ids(&host);
                        let vanished: Vec<_> = known.difference(&now).cloned().collect();
                        if !vanished.is_empty() || event.elapsed() >= k::DEVICE_SETTLE {
                            known = now;
                            break vanished;
                        }
                        std::thread::sleep(k::DEVICE_SETTLE_POLL);
                    };
                    let waited = event.elapsed().as_secs_f64() * 1e3;
                    if vanished.is_empty() {
                        log!("default device switched, following ({polls} lists in {waited:.0} ms, none vanished)");
                    } else {
                        let why = format!("{vanished:?} vanished, seen after {waited:.0} ms");
                        pause_for_loss(&shared, &why, consumed);
                    }
                } else if matches!(
                    kind,
                    ErrorKind::DeviceNotAvailable
                        | ErrorKind::StreamInvalidated
                        | ErrorKind::HostUnavailable
                ) {
                    pause_for_loss(&shared, &msg, shared.consumed.load(Ordering::Relaxed));
                    lost(&mut stream, &mut lost_at, &mut device);
                }
            }
            Ok(OutputCmd::ListDevices) => {
                for d in fresh(&host).output_devices().into_iter().flatten() {
                    log!("device: {}", device_label(&d));
                }
            }
            Ok(OutputCmd::Switch(d)) => {
                device = d;
                stream = None;
            }
            Ok(OutputCmd::Quit) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                let last = shared.last_callback_ns.load(Ordering::Relaxed);
                let since = if last == 0 { built_at } else { last };
                let stall = now_ns().saturating_sub(since);
                if stream.is_some() && stall > k::WATCHDOG_STALL.as_nanos() as u64 {
                    log!("watchdog: no callback for {} ms", stall / 1_000_000);
                    pause_for_loss(&shared, "callbacks stopped", shared.consumed.load(Ordering::Relaxed));
                    lost(&mut stream, &mut lost_at, &mut device);
                }
            }
        }
    }
}

/// A fresh host: cpal's PipeWire host lists devices as of its creation only.
fn fresh(host: &cpal::Host) -> cpal::Host {
    cpal::host_from_id(host.id()).unwrap_or_else(|_| cpal::default_host())
}

fn device_ids(host: &cpal::Host) -> HashSet<String> {
    let host = fresh(host);
    let devices = host.output_devices().into_iter().flatten();
    devices.filter_map(|d| d.id().ok()).map(|id| id.to_string()).collect()
}

/// Policy: a vanished output pauses playback; the user resumes explicitly.
fn pause_for_loss(shared: &Shared, why: &str, consumed_at_event: u64) {
    shared.paused.store(true, Ordering::Relaxed);
    let leaked = shared.consumed.load(Ordering::Relaxed) - consumed_at_event;
    log!(
        "paused: output device lost ({why}); {:.1} ms handed out after the event",
        leaked as f64 / shared.sample_rate as f64 * 1e3
    );
}

fn lost(stream: &mut Option<cpal::Stream>, lost_at: &mut Option<Instant>, device: &mut Option<String>) {
    log!("rebuilding output on the default device");
    *stream = None;
    lost_at.get_or_insert_with(Instant::now);
    *device = None;
    std::thread::sleep(k::REBUILD_DELAY);
}
