//! Every tunable of the prototype, grouped by purpose.

use std::time::Duration;

/// Ring buffer between the decode thread and the audio callback.
pub mod ring {
    use super::Duration;

    /// Audio held between the decode thread and the callback.
    pub const CAPACITY: Duration = Duration::from_millis(500);
    /// Producer sleep while the ring is full.
    pub const FULL_BACKOFF: Duration = Duration::from_millis(5);
}

pub mod resample {
    /// Fixed input chunk of the synchronous FFT resampler, in frames.
    pub const CHUNK_FRAMES: usize = 1024;
}

pub mod dsp {
    /// Length of the linear volume ramp, in output frames.
    pub const VOLUME_RAMP_FRAMES: usize = 480;
}

pub mod output {
    use super::Duration;

    /// Callback period requested from every host (~21 ms at 48 kHz).
    ///
    /// The host default is unsafe: PulseAudio then asks for ~2 s at once,
    /// more than the ring holds, and plays a gap at stream start.
    pub const PERIOD_FRAMES: u32 = 1024;
    /// Channels the engine renders; sources are mapped to this count.
    pub const CHANNELS: u16 = 2;
    /// Callback silence that counts as a dead device.
    pub const WATCHDOG_STALL: Duration = Duration::from_millis(500);
    /// How often the output thread checks the watchdog.
    pub const WATCHDOG_POLL: Duration = Duration::from_millis(100);
    /// How long a default-device change is checked for a vanished device.
    pub const DEVICE_SETTLE: Duration = Duration::from_millis(500);
    pub const DEVICE_SETTLE_POLL: Duration = Duration::from_millis(10);
    /// Wait before rebuilding a lost stream.
    pub const REBUILD_DELAY: Duration = Duration::from_millis(100);
}

pub mod download {
    use super::Duration;

    /// Re-resolve attempts per request when the URL was rejected.
    pub const RESOLVE_ATTEMPTS: u32 = 3;
    /// A demanded position this close ahead of the writer waits for the
    /// in-flight request instead of opening a new one.
    pub const AHEAD_TOLERANCE: u64 = 256 * 1024;
    /// Already-downloaded data ahead of the writer that is jumped over rather
    /// than downloaded again (a jump costs one round trip).
    pub const SKIP_THRESHOLD: u64 = 512 * 1024;
    /// No data for this long means the connection is dead.
    pub const STALL_TIMEOUT: Duration = Duration::from_secs(5);
    /// Consecutive failed requests before the download gives up.
    pub const MAX_FAILURES: u32 = 5;
    pub const RETRY_BACKOFF: Duration = Duration::from_millis(500);
}

pub mod server {
    use super::Duration;

    /// Write granularity of the throttled test server.
    pub const CHUNK_BYTES: usize = 8 * 1024;
    /// Default lifetime of a signed URL.
    pub const URL_TTL: Duration = Duration::from_secs(3600);
}

pub mod analyze {
    /// Amplitude below which a sample counts as silence.
    pub const SILENCE_LEVEL: f32 = 1e-4;
    /// Shortest silent run reported as a gap.
    pub const MIN_GAP_MS: f64 = 1.0;
    /// Number of worst discontinuities listed.
    pub const TOP_SPIKES: usize = 5;
}

pub mod status {
    use super::Duration;

    /// Underruns are summed and logged at most this often.
    pub const UNDERRUN_LOG_INTERVAL: Duration = Duration::from_millis(500);
}
