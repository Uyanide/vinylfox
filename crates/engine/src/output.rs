//! cpal output on its own thread, which owns the stream (not `Send` on every host).

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, OutputCallbackInfo, StreamConfig};

use crate::Error;
use crate::consts::{OUTPUT_CHANNELS, PERIOD_FRAMES};
use crate::shared::{Renderer, Shared};

/// Names of the audio hosts this build can use, e.g. `PipeWire`.
pub fn hosts() -> Vec<&'static str> {
    cpal::available_hosts().into_iter().map(|id| id.name()).collect()
}

/// Sample rate of the default output device.
pub fn probe_rate(host: Option<&str>) -> Result<u32, Error> {
    let device = default_device(host)?;
    let config = device.default_output_config().map_err(|err| Error::Output(err.to_string()))?;
    Ok(config.sample_rate())
}

/// `host` names a host case-insensitively; `None` takes cpal's default order.
fn default_device(host: Option<&str>) -> Result<cpal::Device, Error> {
    // A fresh host every time: some hosts list devices only as of their creation.
    let host = match host {
        None => cpal::default_host(),
        Some(name) => {
            let id = cpal::available_hosts()
                .into_iter()
                .find(|id| id.name().eq_ignore_ascii_case(name))
                .ok_or_else(|| Error::Output(format!("unknown audio host {name}")))?;
            cpal::host_from_id(id).map_err(|err| Error::Output(err.to_string()))?
        }
    };
    host.default_output_device().ok_or_else(|| Error::Output("no output device".into()))
}

/// Keeps the stream alive until dropped.
pub struct Output {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Output {
    pub fn start(host: Option<&str>, shared: Arc<Shared>) -> Result<Self, Error> {
        let host = host.map(str::to_owned);
        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop, stop_rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("output".into())
            .spawn(move || match build(host.as_deref(), shared) {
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

fn build(host: Option<&str>, shared: Arc<Shared>) -> Result<cpal::Stream, Error> {
    let device = default_device(host)?;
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
