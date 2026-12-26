//! Terminal music player for local files and streaming providers.

pub mod action;
mod app;
mod artwork;
mod cli;
mod consts;
mod cover;
mod credentials;
#[cfg(unix)]
mod daemon;
mod event;
mod front;
#[cfg(windows)]
mod hidden_window;
mod http;
mod link;
mod logging;
mod media;
mod model;
mod panic;
mod paths;
mod reader;
#[cfg(windows)]
mod session_end;
mod settings;
mod terminal;
mod words;
mod worker;

use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::Parser;

use provider::settings::Section;

use crate::cli::{Cli, Verb};
use crate::consts::{DB_FILE_NAME, LOG_DIR_NAME};
use crate::paths::Paths;

const SECTIONS: &[Section] = &[
    #[cfg(feature = "ncm")]
    Section::Active(&ncm::SCHEMA),
    #[cfg(not(feature = "ncm"))]
    Section::Reserved("ncm"),
];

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
    #[cfg(unix)]
    let exe = daemon::ExeId::current().context("cannot identify this program")?;
    #[cfg(unix)]
    if cli.verb.is_none() && daemon::client::attach(&paths, &exe)? {
        return Ok(());
    }
    let lock = paths::lock_data_dir(&paths.data_dir)?;
    let loaded = config::load(&paths.config_file, paths.config_explicit, SECTIONS)?;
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
    let conn = store::open(&db)?;

    #[cfg(debug_assertions)]
    if cli.debug_panic {
        spawn_debug_panic();
    }
    let (terminal, play) = match cli.verb {
        None => (true, false),
        Some(Verb::Headless { play }) => (false, play),
    };
    let start = app::Start {
        lock,
        terminal,
        play,
        #[cfg(unix)]
        serve: (!terminal)
            .then(|| daemon::server::Identity { exe, config_file: paths.config_file.clone() }),
    };
    app::run(conn, &db, loaded.config, &paths.config_file, start)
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

#[test]
fn provider_settings() {
    use config::{Setting, Value};
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config.toml");
    let read = || config::load(&file, true, SECTIONS);
    let bad = "[ncm]\nquality='bad' # keep\n";
    fs::write(&file, bad).unwrap();
    #[cfg(not(feature = "ncm"))]
    {
        let mut loaded = read().unwrap();
        assert!(loaded.warnings.is_empty());
        Setting::Spectrum.save(&mut loaded.config, &file, Value::Toggle(false)).unwrap();
        assert!(fs::read_to_string(&file).unwrap().contains(bad));
    }
    #[cfg(feature = "ncm")]
    {
        assert!(read().unwrap_err().to_string().contains(":2: key `ncm.quality`"));
        fs::write(&file, "ncm={quality='hires',real_ip='192.0.2.1'}").unwrap();
        let mut cfg = read().unwrap().config;
        let ip = Setting::Provider("ncm", &ncm::SCHEMA.fields[2]);
        ip.save(&mut cfg, &file, Value::Ip(None)).unwrap();
        assert_eq!(ncm::NcmConfig::from(&read().unwrap().config.providers).real_ip, None);
        fs::write(&file, bad).unwrap();
        assert!(Setting::Spectrum.save(&mut cfg, &file, Value::Toggle(false)).is_err());
        assert_eq!(ncm::NcmConfig::from(&cfg.providers).quality, ncm::NcmQuality::Hires);
        assert_eq!(fs::read_to_string(file).unwrap(), bad);
    }
}
