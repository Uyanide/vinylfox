//! Terminal music player for local files and streaming providers.

pub mod action;
mod app;
mod cli;
use config;
mod consts;
mod event;
use library;
mod logging;
mod nowplaying;
mod panic;
mod paths;
pub use playback::player;
pub use queue;
pub use store::playlists;
use store::refs;
mod rows;
mod search;
pub use playback::session;
mod spectrum;
pub use playback::state;
pub use store;
mod terminal;

mod ui;
mod worker;

pub use library::filter::FilterSet;
pub use library::index::path_blob;
pub use library::local::LocalProvider;
pub use library::sync;
pub use refs::TrackInfo;

use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::Parser;

use crate::cli::Cli;
use crate::consts::{DB_FILE_NAME, LOG_DIR_NAME};
use crate::paths::Paths;

#[cfg(debug_assertions)]
const DEBUG_PANIC_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

/// Runs the player; the binary is a thin wrapper around it.
pub fn main() -> ExitCode {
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
    let db = paths.data_dir.join(DB_FILE_NAME);
    let store = store::Store::spawn(store::open(&db)?)?;

    #[cfg(debug_assertions)]
    if cli.debug_panic {
        spawn_debug_panic();
    }
    app::run(store, &db, loaded.config, &paths.config_file)
}

#[cfg(debug_assertions)]
fn spawn_debug_panic() {
    std::thread::Builder::new()
        .name("debug-panic".into())
        .spawn(|| {
            std::thread::sleep(DEBUG_PANIC_DELAY);
            panic!("panic requested by --debug-panic");
        })
        .expect("spawning a thread must succeed");
}
