use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use tracing_subscriber::EnvFilter;

use crate::consts::{DEFAULT_LOG_LEVEL, LOG_ENV_VAR, LOG_FILE_NAME, LOG_PREVIOUS_FILE_NAME};

/// Keeps the previous run's log as `.1` and returns the path for this run.
pub fn rotate(log_dir: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(log_dir)?;
    let current = log_dir.join(LOG_FILE_NAME);
    match fs::rename(&current, log_dir.join(LOG_PREVIOUS_FILE_NAME)) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(current),
    }
}

/// Logs to `log_file` only; the env var overrides the config level.
///
/// The writer is synchronous so nothing buffered is lost when a panic exits the process.
/// Failed writes are dropped silently.
pub fn init(log_file: &Path, config_level: Option<&str>) -> Result<()> {
    let filter = match std::env::var(LOG_ENV_VAR) {
        Ok(spec) => EnvFilter::try_new(&spec).with_context(|| format!("invalid {LOG_ENV_VAR}"))?,
        Err(_) => EnvFilter::new(config_level.unwrap_or(DEFAULT_LOG_LEVEL)),
    };
    let file = File::create(log_file)
        .with_context(|| format!("cannot create log file {}", log_file.display()))?;
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(Mutex::new(file))
        .with_ansi(false)
        .with_thread_names(true)
        // Its fallback `eprintln!` would draw over the TUI, or panic on a closed tty.
        .log_internal_errors(false)
        .try_init()
        .map_err(|err| anyhow::anyhow!(err))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::consts::{LOG_FILE_NAME, LOG_PREVIOUS_FILE_NAME};

    #[test]
    fn rotate_keeps_previous_run() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(LOG_FILE_NAME), "old").unwrap();
        let path = rotate(dir.path()).unwrap();
        let previous = fs::read_to_string(dir.path().join(LOG_PREVIOUS_FILE_NAME)).unwrap();
        assert_eq!(previous, "old");
        assert!(!path.exists());
    }

    #[test]
    fn rotate_without_previous_log() {
        let dir = tempfile::tempdir().unwrap();
        let log_dir = dir.path().join("log");
        let path = rotate(&log_dir).unwrap();
        assert!(log_dir.is_dir());
        assert_eq!(path, log_dir.join(LOG_FILE_NAME));
    }
}
