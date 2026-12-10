//! Values that span domains; everything else lives with the module it tunes.

use std::time::Duration;

// Identity: the only place the project name appears in code.
pub const APP_NAME: &str = "vinylfox";
pub const LOG_ENV_VAR: &str = "VINYLFOX_LOG";

// Data directory and config file names
pub const CONFIG_FILE_NAME: &str = "config.toml";
pub const LOCK_FILE_NAME: &str = "lock";
pub const DB_FILE_NAME: &str = "store.db";
pub const LOG_DIR_NAME: &str = "log";

/// Provider identity of library tracks, stored in track refs.
pub const LOCAL_PROVIDER: &str = "local";

// Shutdown budget: together these keep quitting under 300 ms.
/// Input thread poll timeout; bounds how long shutdown waits for that thread.
pub const INPUT_POLL: Duration = Duration::from_millis(100);
/// Wait for worker threads, counted from the stop request; one `INPUT_POLL` plus slack.
pub const THREAD_JOIN_TIMEOUT: Duration = Duration::from_millis(150);
/// Grace period for tokio tasks; with `THREAD_JOIN_TIMEOUT`, leaves about 50 ms of the 300 ms
/// quit bar for the final playback save and the engine's threads.
pub const RUNTIME_SHUTDOWN: Duration = Duration::from_millis(100);
