//! Terminal music player for local files and streaming providers.

mod app;
mod cli;
mod config;
mod consts;
mod event;
// Not wired into the app until the startup sync lands (M1.4).
#[allow(dead_code)]
mod library;
mod logging;
mod panic;
mod paths;
mod store;
mod terminal;

use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::Parser;

use crate::cli::Cli;
use crate::consts::{DB_FILE_NAME, LOG_DIR_NAME};
use crate::paths::Paths;

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            terminal::report(&format!("{err:#}"));
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let paths = Paths::resolve(&cli)?;
    let _lock = paths::lock_data_dir(&paths.data_dir)?;
    let loaded = config::load(&paths.config_file, paths.config_explicit)?;
    let log_dir = paths.data_dir.join(LOG_DIR_NAME);
    let log_file = logging::rotate(&log_dir)
        .with_context(|| format!("cannot rotate logs in {}", log_dir.display()))?;
    logging::init(&log_file, loaded.config.log.level.map(config::LogLevel::as_str))?;
    for warning in &loaded.warnings {
        terminal::report(warning);
        tracing::warn!("{warning}");
    }
    panic::install();
    tracing::info!(data_dir = %paths.data_dir.display(), "started");
    let store = store::Store::spawn(store::open(&paths.data_dir.join(DB_FILE_NAME))?)?;

    #[cfg(debug_assertions)]
    if cli.debug_panic {
        spawn_debug_panic();
    }
    app::run(store)
}

#[cfg(debug_assertions)]
fn spawn_debug_panic() {
    std::thread::Builder::new()
        .name("debug-panic".into())
        .spawn(|| {
            std::thread::sleep(consts::DEBUG_PANIC_DELAY);
            panic!("panic requested by --debug-panic");
        })
        .expect("spawning a thread must succeed");
}
