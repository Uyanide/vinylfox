//! Terminal music player for local files and streaming providers.

pub mod action;
mod app;
mod artwork;
mod cli;
mod config_watch;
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

use provider::settings::Section;

use crate::app::Lifetime;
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
    let cli = Cli::read();
    #[cfg(unix)]
    let result = start(cli);
    #[cfg(not(unix))]
    let result = run_here(&cli);
    match result {
        Ok(code) => code,
        Err(err) => {
            terminal::report(&format!("{err:#}"));
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(unix))]
fn run_here(cli: &Cli) -> Result<ExitCode> {
    let paths = Paths::resolve(cli)?;
    let lock = paths::lock_data_dir(&paths.data_dir)?;
    let (lifetime, play) = match cli.verb {
        None => (Lifetime::OwnTerminal, cli.play),
        Some(Verb::Headless { play }) => (Lifetime::Kept, play),
    };
    run(cli, &paths, app::Start { lock, lifetime, play })?;
    Ok(ExitCode::SUCCESS)
}

/// Runs the player here, or has the one of the data dir do what was asked for.
#[cfg(unix)]
fn start(cli: Cli) -> Result<ExitCode> {
    use daemon::start::{self, Reached};
    use daemon::{ExeId, Request, client, server};

    let paths = Paths::resolve(&cli)?;
    let exe = ExeId::current().context("cannot identify this program")?;
    let reach = |request, play| {
        #[cfg_attr(not(debug_assertions), expect(unused_mut))]
        let mut player = start::player(&paths)?;
        #[cfg(debug_assertions)]
        if cli.debug_panic {
            player.arg("--debug-panic");
        }
        start::reach(&paths, &exe, request, play, player)
    };
    let bind = || server::Listener::bind(&paths.data_dir);
    let wait_for_output = matches!(cli.verb, Some(Verb::Headless { wait_for_output: true, .. }));
    let (lock, listener, lifetime, play) = match cli.verb {
        None => match reach(Request::Attach, cli.play)? {
            Reached::Player(stream) => {
                client::show(stream, &paths, &exe)?;
                return Ok(ExitCode::SUCCESS);
            }
            Reached::Failed => return Ok(ExitCode::FAILURE),
            Reached::NoSocket => {
                (paths::lock_data_dir(&paths.data_dir)?, None, Lifetime::OwnTerminal, cli.play)
            }
        },
        Some(Verb::Background { play }) => match reach(Request::Keep { play }, play)? {
            Reached::Player(_) => return Ok(ExitCode::SUCCESS),
            Reached::Failed => return Ok(ExitCode::FAILURE),
            Reached::NoSocket => {
                // For the reason alone.
                let _lock = paths::lock_data_dir(&paths.data_dir)?;
                bind().map(drop).with_context(|| no_socket(&paths))?;
                anyhow::bail!(no_socket(&paths));
            }
        },
        Some(Verb::Kill) => {
            start::kill(&paths.data_dir)?;
            return Ok(ExitCode::SUCCESS);
        }
        Some(Verb::Check) => {
            config::load(&paths.config_file, paths.config_explicit, SECTIONS)?;
            return Ok(ExitCode::SUCCESS);
        }
        Some(Verb::Headless { play, .. }) => {
            let lock = paths::lock_data_dir(&paths.data_dir)?;
            let listener = bind().with_context(|| no_socket(&paths))?;
            (lock, Some(listener), Lifetime::Kept, play)
        }
        Some(Verb::Player { play }) => {
            start::detach()?;
            let Some(lock) = paths::try_lock_data_dir(&paths.data_dir)? else {
                return Ok(start::TAKEN.into());
            };
            let Ok(listener) = bind() else { return Ok(start::NO_SOCKET.into()) };
            (lock, Some(listener), Lifetime::WhileAttached, play)
        }
    };
    let identity = server::Identity {
        exe,
        config_file: paths.config_file.clone(),
        config_explicit: paths.config_explicit,
    };
    let serve = listener.map(|listener| (listener, identity));
    match run(&cli, &paths, app::Start { lock, lifetime, play, serve, wait_for_output })? {
        Some((restart, lock)) => Err(start::exec(&paths, &restart, lock)),
        None => Ok(ExitCode::SUCCESS),
    }
}

#[cfg(unix)]
fn no_socket(paths: &Paths) -> String {
    format!("cannot open a socket in data dir {}", paths.data_dir.display())
}

fn run(
    #[cfg_attr(not(debug_assertions), expect(unused_variables))] cli: &Cli,
    paths: &Paths,
    start: app::Start,
) -> Result<Option<(app::Restart, paths::DataLock)>> {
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
