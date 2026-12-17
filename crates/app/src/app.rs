//! Main loop and ordered shutdown.

use crate::action::{self, Command};
use crate::consts::{RUNTIME_SHUTDOWN, THREAD_JOIN_TIMEOUT};
use crate::event::{self, AppEvent, QuitReason};
use crate::reader::Lookup;
use crate::terminal;
use anyhow::Result;
use config::{Config, PlaybackConfig};
use engine::{Engine, OutputConfig};
use library::Library;
use library::local::LocalProvider;
use playback::player::{self, Player, PlayerEvent, Providers};
use playback::session::Session;
use provider::Provider;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use store::{self, Store, StoreHandle};
use tokio::runtime::Runtime;
use ui::notice::Tone;
use ui::{self, Outcome, Ui, View};

/// Upper bound on main loop sleep; macOS media controls need regular run loop ticks.
const LOOP_TICK: Duration = Duration::from_millis(50);
/// Time between frames while the page animates (about 30 per second).
const FRAME_INTERVAL: Duration = Duration::from_millis(33);
const RUNTIME_WORKERS: usize = 2;

fn start_library(
    store: StoreHandle,
    db: &Path,
    config: &config::LibraryConfig,
    tx: Sender<AppEvent>,
) -> Result<(Library, crate::worker::Worker)> {
    let (library, task) =
        Library::prepare(store, db, &crate::settings::library_settings(config), move |event| {
            tx.send(match event {
                library::LibraryEvent::Changed { index, catalog } => {
                    AppEvent::LibraryChanged { index, catalog }
                }
                library::LibraryEvent::Synced(report) => AppEvent::Synced(report),
            })
            .is_ok()
        })?;
    Ok((library, crate::worker::Worker::spawn("library", task)?))
}

pub fn run(store: Store, db: &Path, config: Config, config_file: &Path) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(RUNTIME_WORKERS)
        .thread_name("tokio")
        .enable_all()
        .build()?;
    let (library, thread) = start_library(store.handle(), db, &config.library, tx.clone())?;
    let stop = Arc::new(AtomicBool::new(false));
    let mut session = None;
    let mut input = None;
    let mut reader = None;
    let mut terminal = None;
    let result = (|| {
        let local: Arc<dyn Provider> = Arc::new(LocalProvider::new(store::open_reader(db)?));
        let providers = Providers::from([(local.id(), local)]);
        let names = player::provider_names(&providers);
        let active = session.insert(start_playback(
            &store,
            providers.clone(),
            &config.playback,
            &runtime,
            &tx,
        )?);

        event::spawn_signals(&runtime, tx.clone())?;
        let tui = terminal.insert(terminal::enter()?);
        input = Some(event::spawn_input(tx.clone(), Arc::clone(&stop))?);
        let mut ui = Ui::new(
            &config,
            std::env::var_os(crate::consts::LOG_ENV_VAR)
                .filter(|s| !s.is_empty())
                .map(|_| crate::consts::LOG_ENV_VAR),
            &providers,
        );

        let (lookup, worker) =
            Lookup::spawn(store::open_reader(db)?, names, runtime.handle().clone(), tx.clone())?;
        reader = Some(worker);
        let handle = store.handle();
        let mut last_frame = None;
        event_loop(
            |ui, view, now| terminal::draw(tui, &mut last_frame, |frame| ui.draw(frame, view, now)),
            &mut ui,
            (config, config_file),
            (&tx, &rx),
            active,
            (&library, &handle),
            &lookup,
        )
    })();
    let deadline = Instant::now() + THREAD_JOIN_TIMEOUT;
    stop.store(true, Ordering::SeqCst);
    library.stop();
    if let Some(input) = input {
        input.finish(deadline);
    }
    if let Some(tui) = terminal {
        terminal::release(tui);
    }
    thread.finish(deadline);
    if let Some(reader) = reader {
        reader.finish(deadline);
    }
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

fn start_playback(
    store: &Store,
    providers: Providers,
    config: &PlaybackConfig,
    runtime: &Runtime,
    tx: &mpsc::Sender<AppEvent>,
) -> Result<Session> {
    let engine_tx = tx.clone();
    let engine = Engine::start(
        &OutputConfig { device: config.device().map(str::to_owned), ..Default::default() },
        move |event| {
            let _ = engine_tx.send(AppEvent::Player(PlayerEvent::Engine(event)));
        },
    )
    .inspect_err(|err| tracing::error!("playback unavailable: {err:#}"))
    .ok();
    if let Some(engine) = &engine {
        engine.set_replaygain(crate::settings::replaygain(&config.replaygain));
    }
    let feed_tx = tx.clone();
    let feed = Arc::new(move |event| {
        let _ = feed_tx.send(AppEvent::Player(event));
    });
    let player =
        Player::new(engine, providers, runtime.handle().clone(), feed, fastrand::Rng::new());
    Session::restore(player, store.handle())
}

fn event_loop(
    mut draw: impl FnMut(&mut Ui, &View, Instant) -> Result<()>,
    ui: &mut Ui,
    (mut config, config_file): (Config, &Path),
    (tx, rx): (&Sender<AppEvent>, &Receiver<AppEvent>),
    session: &mut Session,
    (library, store): (&Library, &StoreHandle),
    lookup: &Lookup,
) -> Result<QuitReason> {
    let mut dirty = true;
    let mut next_frame = Instant::now();
    let mut model = crate::model::Model::default();
    let mut shown_second = None;
    let result = loop {
        let now = Instant::now();
        dirty |= model.rows.retry_due(now);
        model.refresh(session, lookup, tx, now);
        let second = session.player().position().map(|at| at.as_secs());
        dirty |= second != shown_second;
        let animating = {
            let view = model.view(&config, config_file, session);
            ui.animating(&view)
        };
        let now = Instant::now();
        dirty |= animating && now >= next_frame;
        if dirty {
            for request in ui.search_requests(now) {
                lookup.search(request);
            }
            let view = model.view(&config, config_file, session);
            if let Err(err) = draw(ui, &view, now) {
                break Err(err);
            }
            let wanted = model.rows.ask(ui.take_wanted());
            if !wanted.is_empty() {
                lookup.rows(model.rows.generation(), wanted);
            }
            if let Some(request) = ui.take_filter_request() {
                lookup.filter(request.catalog, request.filter, request.seq);
            }
            if let Some(lost) = ui.take_candidates_request() {
                lookup.candidates(lost);
            }
            for request in ui.take_playlists_requests() {
                match request {
                    ui::PlaylistsRequest::List { seq } => lookup.playlists(seq),
                    ui::PlaylistsRequest::Entries { seq, id } => lookup.entries(seq, id),
                }
            }
            dirty = false;
            shown_second = second;
            next_frame = now + FRAME_INTERVAL;
        }
        let wait = if animating { next_frame.saturating_duration_since(now) } else { LOOP_TICK };
        let event = rx.recv_timeout(wait.min(LOOP_TICK));
        let now = Instant::now();
        session.tick(now);
        dirty |= ui.tick(now);
        if !matches!(event, Ok(AppEvent::Key(_) | AppEvent::Mouse(_)))
            && let Some(command) = ui.take_command(Some(now))
        {
            if execute(command, session, library, store, ui, now) {
                model.invalidate_details();
            }
            dirty = true;
        }
        match event {
            Ok(AppEvent::Resize) => dirty = true,
            Ok(AppEvent::Searched(reply)) => {
                ui.searched(reply, now);
                dirty = true;
            }
            Ok(AppEvent::LibraryChanged { catalog, index }) => {
                ui.set_index(index);
                ui.set_catalog(catalog);
                // Smart playlists follow the library; lost tracks change their marks.
                ui.playlists_changed();
                model.library_changed();
                dirty = true;
            }
            Ok(AppEvent::Details { seq, track, details }) => {
                dirty |= model.details_read(seq, track, details, now)
            }
            Ok(AppEvent::SourceTotal { writes, total }) => {
                dirty |= model.total_read(writes, total, now)
            }
            Ok(AppEvent::Synced(report)) => {
                // The roots it found decide what an empty Local page says.
                ui.synced(&report, now);
                dirty = true;
            }
            Ok(AppEvent::Filtered { seq, filtered }) => {
                ui.filtered(seq, filtered);
                dirty = true;
            }
            Ok(AppEvent::Playlists { seq, summaries }) => {
                ui.playlists_listed(seq, summaries, now);
                dirty = true;
            }
            Ok(AppEvent::Entries { seq, id, read }) => {
                ui.entries_read(seq, id, read, now);
                dirty = true;
            }
            Ok(AppEvent::Candidates { lost, found }) => {
                ui.candidates(lost, found);
                dirty = true;
            }
            Ok(AppEvent::Rows { generation, found, failed }) => {
                model.rows.insert(generation, found, failed, now);
                dirty = true;
            }
            Ok(AppEvent::Key(_) | AppEvent::Mouse(_)) => {
                let view = model.view(&config, config_file, session);
                let outcome = match event {
                    Ok(AppEvent::Key(key)) => ui.key(key, &view, now),
                    Ok(AppEvent::Mouse(mouse)) => ui.mouse(mouse, &view, now),
                    _ => unreachable!("matched above"),
                };
                // What the UI holds back goes first: the key may act on its result.
                if let Some(command) = ui.take_command(Some(now)) {
                    if execute(command, session, library, store, ui, now) {
                        model.invalidate_details();
                    }
                    dirty = true;
                }
                match outcome {
                    Outcome::ListDevices => {
                        crate::settings::devices(ui, &config);
                        dirty = true;
                    }
                    Outcome::Save(setting, value) => {
                        crate::settings::save(
                            (&mut config, config_file),
                            setting,
                            value,
                            library,
                            session,
                            ui,
                            now,
                        );
                        dirty = true;
                    }
                    Outcome::Quit => break Ok(QuitReason::Key),
                    Outcome::Redraw => dirty = true,
                    Outcome::Run(command) => {
                        if execute(command, session, library, store, ui, now) {
                            model.invalidate_details();
                        }
                        dirty = true;
                    }
                    Outcome::Ignored => {}
                }
            }
            Ok(AppEvent::Paste(text)) => dirty |= ui.paste(&text) == Outcome::Redraw,
            Ok(AppEvent::Player(event)) => {
                for notice in session.handle(event) {
                    tracing::info!(?notice, "playback");
                    ui.notify(ui::strings::notice(&notice), Tone::of(&notice), now);
                }
                dirty = true;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Ok(AppEvent::Quit(reason)) => break Ok(reason),
            Err(RecvTimeoutError::Disconnected) => {
                break Err(anyhow::anyhow!("all event sources stopped"));
            }
        }
    };
    while let Some(command) = ui.take_command(None) {
        execute(command, session, library, store, ui, Instant::now());
    }
    result
}

/// Returns whether the current track details need refreshing.
fn execute(
    mut command: Command,
    session: &mut Session,
    library: &Library,
    store: &StoreHandle,
    ui: &mut Ui,
    now: Instant,
) -> bool {
    match action::run(&mut command, session, library, store) {
        Ok(effects) => {
            if let Some(feedback) = effects.feedback {
                ui.feedback(feedback, now);
            }
            if effects.playlists_changed {
                ui.playlists_changed();
            }
            effects.details_changed
        }
        Err(err) => {
            tracing::warn!("{command:?} failed: {err:#}");
            ui.notify(ui::strings::COMMAND_FAILED.to_owned(), Tone::Attention, now);
            false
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

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use provider::TrackRef;
    use store::playlists;
    use store::refs::Total;

    #[test]
    fn quitting_mid_scan_joins_in_time() -> Result<()> {
        const FILES: usize = 5000;
        const STARTUP: Duration = Duration::from_secs(5);
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("root");
        std::fs::create_dir(&root)?;
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/opus.opus");
        for index in 0..FILES {
            std::fs::copy(&fixture, root.join(format!("{index}.opus")))?;
        }
        let db = dir.path().join(crate::consts::DB_FILE_NAME);
        let store = Store::spawn(store::open(&db)?)?;
        let config = config::LibraryConfig { roots: vec![root], ..Default::default() };
        let (tx, _rx) = mpsc::channel();
        let (library, worker) = start_library(store.handle(), &db, &config, tx)?;
        let count = || {
            store
                .handle()
                .call(|db| {
                    db.query_row("SELECT count(*) FROM tracks", [], |row| {
                        row.get::<_, u32>(0).map(|n| n as usize)
                    })
                })?
                .map_err(anyhow::Error::from)
        };
        let startup = Instant::now();
        while count()? == 0 {
            assert!(startup.elapsed() < STARTUP);
            std::thread::sleep(Duration::from_millis(1));
        }
        let deadline = Instant::now() + THREAD_JOIN_TIMEOUT;
        library.stop();
        // Only a batch already sent may still land.
        let indexed = count()?;
        worker.finish(deadline);
        assert!(Instant::now() < deadline);
        let after = count()?;
        assert!(after <= indexed + library::SYNC_BATCH && after < FILES, "{indexed} -> {after}");
        store.close();
        Ok(())
    }

    #[test]
    fn signal_writes_held_move() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join(crate::consts::DB_FILE_NAME);
        let mut conn = store::open(&db)?;
        let id = playlists::favorites(&conn)?;
        let track = |id: &str| TrackRef { provider: "remote".into(), id: id.into() };
        playlists::add(&mut conn, id, &[(track("a"), None), (track("b"), None)])?;
        let local: Arc<dyn Provider> = Arc::new(LocalProvider::new(store::open_reader(&db)?));
        let providers = Providers::from([(local.id(), local)]);
        let config = Config::default();
        let summaries = playlists::summaries(&conn)?;
        let entries = playlists::entries(&conn, id)?;
        let store = Store::spawn(conn)?;
        let (tx, rx) = mpsc::channel();
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let (lookup, reader) = Lookup::spawn(
            store::open_reader(&db)?,
            player::provider_names(&providers),
            runtime.handle().clone(),
            tx.clone(),
        )?;
        for key in [
            KeyCode::Char('4').into(),
            KeyCode::Tab.into(),
            KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT),
        ] {
            tx.send(AppEvent::Key(key)).unwrap();
        }
        tx.send(AppEvent::Quit(QuitReason::Signal("test"))).unwrap();
        let (library, thread) = start_library(store.handle(), &db, &config.library, tx.clone())?;
        let mut ui = Ui::new(&config, None, &providers);
        let now = Instant::now();
        ui.playlists_listed(0, Some(summaries), now);
        ui.entries_read(0, id, crate::reader::EntriesRead::Found(entries, Total::default()), now);
        let result = event_loop(
            |_, _, _| Ok(()),
            &mut ui,
            (config, dir.path()),
            (&tx, &rx),
            &mut Session::restore(
                Player::new(
                    None,
                    providers,
                    runtime.handle().clone(),
                    Arc::new(|_| panic!()),
                    fastrand::Rng::new(),
                ),
                store.handle(),
            )?,
            (&library, &store.handle()),
            &lookup,
        );
        library.stop();
        drop(lookup);
        let deadline = Instant::now() + THREAD_JOIN_TIMEOUT;
        thread.finish(deadline);
        reader.finish(deadline);
        result?;
        let entries = store.handle().call(move |conn| playlists::entries(conn, id))??;
        store.close();
        assert_eq!(entries[0].track, track("b"));
        Ok(())
    }
}
