//! cpal output on its own thread, which owns the stream (not `Send` on every host).

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, DeviceDirection, DeviceId, HostId, OutputCallbackInfo, StreamConfig};

use crate::Error;
use crate::consts::{OUTPUT_CHANNELS, PERIOD_FRAMES, PIPEWIRE_DEFAULT_SINK};
use crate::shared::{Renderer, Shared};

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
    let pipewire = host.id() == HostId::PipeWire;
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

/// Keeps the stream alive until dropped.
pub struct Output {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Output {
    pub fn start(target: Target, shared: Arc<Shared>) -> Result<Self, Error> {
        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop, stop_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("output".into())
            .spawn(move || match build(&target, shared) {
                Ok(stream) => {
                    let _ = ready_tx.send(Ok(()));
                    hold(stream, &stop_rx);
                }
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                }
            })
            .map_err(|err| Error::Output(err.to_string()))?;
        let output = Self { stop: Some(stop), thread: Some(thread) };
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(output),
            Ok(Err(err)) => Err(err),
            Err(_) => Err(Error::Output("output thread died".into())),
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn hold(stream: cpal::Stream, stop: &Receiver<()>) {
    // Returns once the sender is dropped.
    let _ = stop.recv();
    drop(stream);
}

fn build(target: &Target, shared: Arc<Shared>) -> Result<cpal::Stream, Error> {
    let host = open_host(target.host.as_deref())?;
    let device = match target.device.as_deref() {
        Some(id) => {
            find(&host, id).ok_or_else(|| Error::Output(format!("output device {id} went away")))?
        }
        None => default_device(&host)?,
    };
    let config = StreamConfig {
        channels: OUTPUT_CHANNELS as u16,
        sample_rate: shared.rate,
        buffer_size: BufferSize::Fixed(PERIOD_FRAMES),
    };
    let mut renderer = Renderer::new(&shared);
    let rate = shared.rate;
    let stream = device
        .build_output_stream(
            config,
            move |data: &mut [f32], _: &OutputCallbackInfo| renderer.render(&shared, data, false),
            |err: cpal::Error| tracing::warn!("output stream error: {err}"),
            None,
        )
        .map_err(|err| Error::Output(err.to_string()))?;
    stream.play().map_err(|err| Error::Output(err.to_string()))?;
    let name = device.description().map(|d| d.to_string()).unwrap_or_default();
    tracing::info!("output on {name} at {rate} Hz");
    Ok(stream)
}
