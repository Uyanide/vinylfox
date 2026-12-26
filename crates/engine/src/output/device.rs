use crate::Error;
use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{DeviceDirection, DeviceId};
use std::collections::HashSet;

/// Id of cpal's synthetic PipeWire device that follows the default sink; excluded from the device list.
const PIPEWIRE_DEFAULT_SINK: &str = "sink_default";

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
    let devices = host.output_devices()?;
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
    /// Kept when the stream is rebuilt, as the ring and the resampler are sized for it; the host
    /// converts for a device at another rate.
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
    let rate = chosen.default_output_config()?.sample_rate();
    Ok((Target { host: config.host.clone(), device, rate }, missing))
}

/// A fresh host every time: some hosts list devices only as of their creation.
pub(super) fn open_host(name: Option<&str>) -> Result<cpal::Host, Error> {
    let Some(name) = name else {
        // cpal 0.18 caches even an absent PipeWire socket. Opening the host directly
        // lets libpipewire find a server started since that first lookup.
        #[cfg(any(
            target_os = "linux",
            target_os = "dragonfly",
            target_os = "freebsd",
            target_os = "netbsd"
        ))]
        if !cpal::platform::PipeWireHost::is_available()
            && let Ok(host) = cpal::host_from_id(cpal::HostId::PipeWire)
        {
            return Ok(host);
        }
        return Ok(cpal::default_host());
    };
    let id = cpal::available_hosts()
        .into_iter()
        .find(|id| id.name().eq_ignore_ascii_case(name))
        .ok_or_else(|| Error::Output(format!("unknown audio host {name}")))?;
    Ok(cpal::host_from_id(id)?)
}

pub(super) fn find(host: &cpal::Host, id: &str) -> Option<cpal::Device> {
    let id: DeviceId = id.parse().ok()?;
    let listed = listed(host).ok()?;
    listed.into_iter().find_map(|(listed, device)| (listed == id).then_some(device))
}

pub(super) fn default_device(host: &cpal::Host) -> Result<cpal::Device, Error> {
    host.default_output_device().ok_or_else(|| Error::Output("no output device".into()))
}

pub(super) fn device_ids(host: &cpal::Host) -> Option<HashSet<String>> {
    let listed = listed(host).ok()?;
    Some(listed.into_iter().map(|(id, _)| id.to_string()).collect())
}
