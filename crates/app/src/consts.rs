//! Tunable constants, grouped by purpose.

use std::time::Duration;

// Identity: the only place the project name appears in code.
pub const APP_NAME: &str = "vinylfox";
pub const LOG_ENV_VAR: &str = "VINYLFOX_LOG";

// Paths
pub const CONFIG_FILE_NAME: &str = "config.toml";
pub const LOCK_FILE_NAME: &str = "lock";

// Storage
pub const DB_FILE_NAME: &str = "store.db";
/// Only this process writes, so waiting on a lock means a stuck statement.
pub const DB_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// Joins the artist names of a stored track snapshot; never part of a name.
pub const REF_ARTIST_SEPARATOR: char = '\u{1f}';

// Library
/// Extensions the decoder stack plays; lowercase.
/// `.mkv` is left out: it is mostly video, whose audio would list as tracks.
pub const DECODABLE_EXTENSIONS: &[&str] = &[
    "flac", "mp3", "mp2", "mp1", "m4a", "m4b", "mp4", "aac", "ogg", "oga", "opus", "wav", "wave",
    "aif", "aiff", "aifc", "caf", "mka", "webm", "weba",
];
/// Decodable extensions `lofty` has no reader for; the engine probe reads their headers.
/// Not left to `lofty`'s content sniffing, which takes Matroska for AAC (measured).
pub const PROBED_EXTENSIONS: &[&str] = &["caf", "mka", "webm", "weba"];
/// Known audio formats the decoder stack cannot play; indexed and marked unsupported.
pub const UNSUPPORTED_EXTENSIONS: &[&str] =
    &["ape", "wv", "tta", "dsf", "dff", "wma", "mpc", "mp+", "mpp"];
/// CUE sheets split an audio file into virtual tracks; lowercase.
pub const CUE_EXTENSION: &str = "cue";

/// Provider identity of library tracks, stored in track refs.
pub const LOCAL_PROVIDER: &str = "local";

/// Rows per write transaction while syncing; bounds how long other store jobs wait.
pub const SYNC_BATCH: usize = 256;
/// Split points inside artist tags; never a comma ("Earth, Wind & Fire").
/// Reference: mygo-music `internal/local/catalog.go:98-100`.
pub const DEFAULT_ARTIST_SEPARATORS: &[&str] = &[" / ", ";", "、", " feat. ", " ft. "];
/// Lossy bitrates (kbps) offered as quality choices: MPEG-1 Layer III (ISO/IEC 11172-3).
/// Measured bitrates snap to the nearest, so VBR averages do not scatter.
pub const LOSSY_BITRATE_STEPS: &[u32] =
    &[32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
/// Quiet period after the last file change before a rescan; a file still being copied waits.
pub const WATCH_DEBOUNCE: Duration = Duration::from_millis(500);

// Playback
/// Accepted ReplayGain preamp and untagged gain; beyond it a typo could blast the speakers.
pub const REPLAYGAIN_DB_RANGE: std::ops::RangeInclusive<f32> = -20.0..=20.0;

// Queue
/// A new shuffle deck opens with `n / SHUFFLE_GUARD_DIVISOR` entries (at least 1, at most
/// `SHUFFLE_GUARD_MAX`) that were not among the old deck's last as many.
pub const SHUFFLE_GUARD_DIVISOR: usize = 4;
pub const SHUFFLE_GUARD_MAX: usize = 50;

// Playback state
/// Volume before anything was saved: the user-facing level, `0.0..=1.0`.
pub const DEFAULT_VOLUME: f32 = 1.0;
/// Longest a change of position or cursor waits to be written; what `kill -9` can lose.
pub const STATE_FLUSH_INTERVAL: Duration = Duration::from_secs(5);

// Logging
pub const LOG_DIR_NAME: &str = "log";
pub const LOG_FILE_NAME: &str = "latest.log";
pub const LOG_PREVIOUS_FILE_NAME: &str = "previous.log";
pub const DEFAULT_LOG_LEVEL: &str = "info";

// Event loop
/// Upper bound on main loop sleep; macOS media controls need regular run loop ticks.
pub const LOOP_TICK: Duration = Duration::from_millis(50);
/// Input thread poll timeout; bounds how long shutdown waits for that thread.
pub const INPUT_POLL: Duration = Duration::from_millis(100);
pub const RUNTIME_WORKERS: usize = 2;
pub const QUIT_KEY: char = 'q';

// Shutdown
/// Wait for worker threads, counted from the stop request; one `INPUT_POLL` plus slack.
pub const THREAD_JOIN_TIMEOUT: Duration = Duration::from_millis(150);
/// Grace period for tokio tasks; with `THREAD_JOIN_TIMEOUT`, leaves about 50 ms of the 300 ms
/// quit bar for the final playback save and the engine's threads.
pub const RUNTIME_SHUTDOWN: Duration = Duration::from_millis(100);

// Process
/// Exit code of a process ended by a panic on any thread.
pub const PANIC_EXIT_CODE: i32 = 101;

// Debugging
#[cfg(debug_assertions)]
pub const DEBUG_PANIC_DELAY: Duration = Duration::from_millis(500);
