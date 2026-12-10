//! Main loop and ordered shutdown.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use engine::{Engine, OutputConfig};
use provider::Provider;
use tokio::runtime::Runtime;

use anyhow::{Result, bail};

use crate::action;
use crate::config::{Config, PlaybackConfig};
use crate::consts::{RUNTIME_SHUTDOWN, THREAD_JOIN_TIMEOUT};
use crate::event::{self, AppEvent, QuitReason};
use crate::library::Library;
use crate::library::local::LocalProvider;
use crate::library::search::SearchIndex;
use crate::player::{Player, PlayerEvent, Providers};
use crate::session::Session;
use crate::store::{self, Store};
use crate::terminal::{self, Tui};
use crate::ui::{self, Outcome, Ui, View};

/// Upper bound on main loop sleep; macOS media controls need regular run loop ticks.
const LOOP_TICK: Duration = Duration::from_millis(50);
const RUNTIME_WORKERS: usize = 2;

/// Runs until quit, then shuts down: input and library threads, the final playback save,
/// engine, tokio runtime, terminal, database.
pub fn run(store: Store, db: &Path, config: &Config, config_file: &Path) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(RUNTIME_WORKERS)
        .thread_name("tokio")
        .enable_all()
        .build()?;
    let library = Library::spawn(store.handle(), db, &config.library, tx.clone())?;
    let mut session = start_playback(&store, db, &config.playback, &runtime, &tx);
    let stop = Arc::new(AtomicBool::new(false));
    let result = event::spawn_signals(&runtime, tx.clone())
        .and_then(|()| terminal::enter())
        .and_then(|mut tui| {
            // Input starts only once raw mode is on.
            let result = event::spawn_input(tx, Arc::clone(&stop)).and_then(|input| {
                let mut ui = Ui::new(&config.ui, config.keymap.clone(), config_file);
                let result = event_loop(&mut tui, &mut ui, &rx, session.as_mut(), &library);
                // Both threads stop concurrently and share one join deadline.
                let deadline = Instant::now() + THREAD_JOIN_TIMEOUT;
                stop.store(true, Ordering::SeqCst);
                library.stop();
                input.finish(deadline);
                result
            });
            terminal::release(tui);
            result
        });
    library.finish();
    // Dropping the player stops the engine.
    drop(session.map(Session::shutdown));
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN);
    terminal::restore();
    store.close();
    match &result {
        Ok(reason) => tracing::info!("quit: {reason}"),
        Err(err) => tracing::error!("{err:#}"),
    }
    #[cfg(all(debug_assertions, target_os = "linux"))]
    log_thread_count();
    result.map(|_| ())
}

/// Starts the engine on the default device and restores the saved playback state; without
/// an engine the app runs without playback and leaves that state alone.
fn start_playback(
    store: &Store,
    db: &Path,
    config: &PlaybackConfig,
    runtime: &Runtime,
    tx: &mpsc::Sender<AppEvent>,
) -> Option<Session> {
    let start = || -> Result<Session> {
        let engine_tx = tx.clone();
        let engine = Engine::start(&OutputConfig::default(), move |event| {
            let _ = engine_tx.send(AppEvent::Player(PlayerEvent::Engine(event)));
        })?;
        engine.set_replaygain((&config.replaygain).into());
        let local: Arc<dyn Provider> = Arc::new(LocalProvider::new(store::open_reader(db)?));
        let providers = Providers::from([(local.name(), local)]);
        let feed_tx = tx.clone();
        let feed = Arc::new(move |event| {
            let _ = feed_tx.send(AppEvent::Player(event));
        });
        let player =
            Player::new(engine, providers, runtime.handle().clone(), feed, fastrand::Rng::new());
        Session::restore(player, store.handle())
    };
    start().inspect_err(|err| tracing::error!("playback unavailable: {err:#}")).ok()
}

fn event_loop(
    tui: &mut Tui,
    ui: &mut Ui,
    rx: &Receiver<AppEvent>,
    mut session: Option<&mut Session>,
    library: &Library,
) -> Result<QuitReason> {
    let mut search: Option<Arc<SearchIndex>> = None;
    let mut dirty = true;
    let mut last_frame = None;
    loop {
        if dirty {
            let view = View { tracks: search.as_deref().map(SearchIndex::track_count) };
            terminal::draw(tui, &mut last_frame, |frame| ui.draw(frame, &view))?;
            dirty = false;
        }
        let event = rx.recv_timeout(LOOP_TICK);
        let now = Instant::now();
        if let Some(session) = session.as_deref_mut() {
            session.tick(now);
        }
        dirty |= ui.tick(now);
        match event {
            Ok(AppEvent::Resize) => dirty = true,
            Ok(AppEvent::LibraryChanged(index)) => {
                search = Some(index);
                dirty = true;
            }
            Ok(AppEvent::Key(key)) => match ui.key(key, now) {
                Outcome::Quit => return Ok(QuitReason::Key),
                Outcome::Redraw => dirty = true,
                Outcome::Run(command) => {
                    action::run(command, session.as_deref_mut(), library);
                    dirty = true;
                }
                Outcome::Ignored => {}
            },
            Ok(AppEvent::Paste(text)) => dirty |= ui.paste(&text) == Outcome::Redraw,
            Ok(AppEvent::Player(event)) => {
                if let Some(session) = session.as_deref_mut() {
                    for notice in session.handle(event) {
                        tracing::info!(?notice, "playback");
                        ui.notify(ui::strings::notice(&notice), now);
                        dirty = true;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Ok(AppEvent::Quit(reason)) => return Ok(reason),
            Err(RecvTimeoutError::Disconnected) => bail!("all event sources stopped"),
        }
    }
}

/// Debug aid for "no thread outlives shutdown": expect 1 (main).
#[cfg(all(debug_assertions, target_os = "linux"))]
fn log_thread_count() {
    match std::fs::read_dir("/proc/self/task") {
        Ok(tasks) => {
            let names: Vec<String> = tasks
                .flatten()
                .filter_map(|task| std::fs::read_to_string(task.path().join("comm")).ok())
                .map(|name| name.trim().to_owned())
                .collect();
            tracing::debug!(?names, "threads left at shutdown");
        }
        Err(err) => tracing::debug!("cannot count threads: {err}"),
    }
}
