//! Values that span domains; everything else lives with the module it tunes.

use std::time::Duration;

// Identity: the only place the project name appears in code.
pub const APP_NAME: &str = "vinylfox";
pub const LOG_ENV_VAR: &str = "VINYLFOX_LOG";

// Data directory and config file names
pub const CONFIG_FILE_NAME: &str = "config.toml";
pub const LOCK_FILE_NAME: &str = "lock";
#[cfg(unix)]
pub const SOCKET_FILE_NAME: &str = "socket";
pub const DB_FILE_NAME: &str = "store.db";
pub const COVER_DIR_NAME: &str = "now-playing";
pub const CREDENTIALS_DIR_NAME: &str = "credentials";
pub const CACHE_DIR_NAME: &str = "cache";
pub const LOG_DIR_NAME: &str = "log";

/// The application registered with Discord; public, as every client sees it.
pub const DISCORD_APP_ID: &str = "1584707326672117790";

/// Report overruns through store close and terminal restoration. Pending writes drain even past
/// this budget.
pub const QUIT_BUDGET: Duration = Duration::from_millis(300);
/// Input thread poll timeout; bounds how long shutdown waits for that thread.
pub const INPUT_POLL: Duration = Duration::from_millis(100);
/// Shared join window: one `INPUT_POLL` plus slack. Starts after draining commands, as a worker
/// can itself be waiting on the writer.
pub const THREAD_JOIN_TIMEOUT: Duration = Duration::from_millis(150);
/// Grace period for runtime tasks while the writer finishes the final save.
pub const RUNTIME_SHUTDOWN: Duration = Duration::from_millis(100);
/// Guard against stuck workers in shutdown tests, independent of the quit budget.
#[cfg(test)]
pub const TEST_WAIT: Duration = Duration::from_secs(5);

pub const REPOSITORY: &str = "https://github.com/Uyanide/vinylfox";
