//! Tunable constants, grouped by purpose.

use std::f32::consts::FRAC_1_SQRT_2;
use std::time::Duration;

// Output
/// Channels the engine renders; every source is downmixed or spread to this count.
pub const OUTPUT_CHANNELS: usize = 2;
/// Callback period requested from every host, in frames (~21 ms at 48 kHz).
///
/// The host default is unsafe: PulseAudio then asks for ~2 s at once, more than the ring holds.
pub const PERIOD_FRAMES: u32 = 1024;
/// Id of cpal's synthetic PipeWire device that follows the default sink; never listed.
pub const PIPEWIRE_DEFAULT_SINK: &str = "sink_default";

// Ring buffer
/// Decoded audio held between the decode thread and the output.
pub const RING_CAPACITY: Duration = Duration::from_millis(500);
/// Decode thread sleep while the ring is full; also bounds its command latency.
pub const RING_FULL_BACKOFF: Duration = Duration::from_millis(5);

// Resampling
/// Fixed input chunk of the synchronous FFT resampler, in frames.
pub const RESAMPLE_CHUNK_FRAMES: usize = 1024;

// Volume
/// Length of the linear volume ramp; avoids clicks on change.
pub const VOLUME_RAMP: Duration = Duration::from_millis(10);

// Events
/// How often playback is checked for crossing a track boundary.
pub const REPORT_INTERVAL: Duration = Duration::from_millis(10);

// Live bitrate
/// Stretch of heard audio the live bitrate averages over.
pub const BITRATE_WINDOW: Duration = Duration::from_secs(1);
/// Heard audio needed before a bitrate is reported; shorter spans are too noisy.
pub const BITRATE_MIN_SPAN: Duration = Duration::from_millis(100);

// Probe
/// Longest Matroska segment title read; anything longer is not a title.
pub const MATROSKA_TITLE_MAX_BYTES: u64 = 64 * 1024;

// Downmix levels per speaker group (reference: PipeWire `channelmix-ops.c`).
pub const FRONT_LEVEL: f32 = 1.0;
/// Rear, side and rear center speakers: -3 dB.
pub const SURROUND_LEVEL: f32 = FRAC_1_SQRT_2;
/// Height speakers: -6 dB.
pub const TOP_LEVEL: f32 = 0.5;
pub const LFE_LEVEL: f32 = 0.5;
/// A centered speaker goes to both sides at its group level times this (-3 dB).
pub const CENTER_SPLIT: f32 = FRAC_1_SQRT_2;

// Test output
#[cfg(any(test, feature = "test-output"))]
pub const TEST_POLL: Duration = Duration::from_millis(1);
