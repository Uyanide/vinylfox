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
/// Wait for the input thread; one `INPUT_POLL` plus slack.
pub const INPUT_JOIN_TIMEOUT: Duration = Duration::from_millis(150);
/// Grace period for tokio tasks; with `INPUT_JOIN_TIMEOUT` keeps quitting under 300 ms.
pub const RUNTIME_SHUTDOWN: Duration = Duration::from_millis(100);

// Process
/// Exit code of a process ended by a panic on any thread.
pub const PANIC_EXIT_CODE: i32 = 101;

// Debugging
#[cfg(debug_assertions)]
pub const DEBUG_PANIC_DELAY: Duration = Duration::from_millis(500);
