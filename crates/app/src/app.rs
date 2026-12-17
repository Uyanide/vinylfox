//! Main loop and ordered shutdown.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use engine::{Engine, OutputConfig};
use provider::{Provider, TrackRef};
use tokio::runtime::Runtime;

use anyhow::Result;

use crate::action::{self, Command};
use crate::consts::{RUNTIME_SHUTDOWN, THREAD_JOIN_TIMEOUT};
use crate::event::{self, AppEvent, QuitReason};
use crate::nowplaying::{Details, Lookup};
use crate::player::{self, Player, PlayerEvent, Providers};
use crate::refs::Total;
use crate::rows::{ROW_RETRY_DELAY, Rows};
use crate::session::Session;
use crate::store::{self, Store, StoreHandle};
use crate::terminal;
use config::{Config, PlaybackConfig};
use library::Library;
use library::local::LocalProvider;
use ui::notice::Tone;
use ui::{self, Outcome, Ui, View};

/// Upper bound on main loop sleep; macOS media controls need regular run loop ticks.
const LOOP_TICK: Duration = Duration::from_millis(50);
/// Time between frames while the page animates (about 30 per second).
const FRAME_INTERVAL: Duration = Duration::from_millis(33);
const RUNTIME_WORKERS: usize = 2;

fn settings(c: &config::LibraryConfig) -> library::Settings {
    library::Settings { roots: c.roots.clone(), separators: c.artist_separators.clone() }
}
fn start_library(
    store: StoreHandle,
    db: &Path,
    c: &config::LibraryConfig,
    tx: Sender<AppEvent>,
) -> Result<(Library, crate::worker::Worker)> {
    let (library, task) = Library::prepare(store, db, &settings(c), move |event| {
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
    let local: Arc<dyn Provider> = Arc::new(LocalProvider::new(store::open_reader(db)?));
    let providers = Providers::from([(local.id(), local)]);
    let names = player::provider_names(&providers);
    let mut session = start_playback(&store, providers.clone(), &config.playback, &runtime, &tx);
    let stop = Arc::new(AtomicBool::new(false));
    let lookup_tx = tx.clone();
    let loop_tx = tx.clone();
    let mut join_by = None;
    let result = event::spawn_signals(&runtime, tx.clone())
        .and_then(|()| terminal::enter())
        .and_then(|mut tui| {
            // Input starts only once raw mode is on.
            let result = event::spawn_input(tx, Arc::clone(&stop)).and_then(|input| {
                let mut ui = Ui::new(
                    &config,
                    std::env::var_os(crate::consts::LOG_ENV_VAR)
                        .filter(|s| !s.is_empty())
                        .map(|_| crate::consts::LOG_ENV_VAR),
                    &providers,
                );
                let lookup = store::open_reader(db)
                    .map(|conn| Lookup::new(conn, names, runtime.handle().clone(), lookup_tx));
                let handle = store.handle();
                let result = lookup.and_then(|lookup| {
                    let mut last_frame = None;
                    event_loop(
                        |ui, view, now| {
                            terminal::draw(&mut tui, &mut last_frame, |frame| {
                                ui.draw(frame, view, now)
                            })
                        },
                        &mut ui,
                        (config, config_file),
                        (&loop_tx, &rx),
                        session.as_mut(),
                        (&library, &handle),
                        &lookup,
                    )
                });
                // Both threads stop concurrently and share one join deadline.
                let deadline = Instant::now() + THREAD_JOIN_TIMEOUT;
                stop.store(true, Ordering::SeqCst);
                join_by = Some(deadline);
                library.stop();
                input.finish(deadline);
                result
            });
            terminal::release(tui);
            result
        });
    thread.finish(join_by.unwrap_or_else(|| {
        library.stop();
        Instant::now() + THREAD_JOIN_TIMEOUT
    }));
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

/// Starts the engine on the configured device and restores the saved playback state; without
/// an engine the app runs without playback and leaves that state alone.
fn replaygain(config: &config::ReplayGainConfig) -> engine::ReplayGainSettings {
    use config::ReplayGainMode;
    let mode = match config.mode {
        ReplayGainMode::Track => engine::ReplayGainMode::Track,
        ReplayGainMode::Album => engine::ReplayGainMode::Album,
        ReplayGainMode::Off => engine::ReplayGainMode::Off,
    };
    engine::ReplayGainSettings {
        mode,
        preamp_db: config.preamp_db,
        untagged_db: config.untagged_db,
    }
}

fn start_playback(
    store: &Store,
    providers: Providers,
    config: &PlaybackConfig,
    runtime: &Runtime,
    tx: &mpsc::Sender<AppEvent>,
) -> Option<Session> {
    let start = || -> Result<Session> {
        let engine_tx = tx.clone();
        let engine = Engine::start(
            &OutputConfig { device: config.device().map(str::to_owned), ..Default::default() },
            move |event| {
                let _ = engine_tx.send(AppEvent::Player(PlayerEvent::Engine(event)));
            },
        )?;
        engine.set_replaygain(replaygain(&config.replaygain));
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
    mut draw: impl FnMut(&mut Ui, &View, Instant) -> Result<()>,
    ui: &mut Ui,
    (mut config, config_file): (Config, &Path),
    (tx, rx): (&Sender<AppEvent>, &Receiver<AppEvent>),
    mut session: Option<&mut Session>,
    (library, store): (&Library, &StoreHandle),
    lookup: &Lookup,
) -> Result<QuitReason> {
    let mut dirty = true;
    let mut next_frame = Instant::now();
    // The track whose details were asked for, and those of the current one once known.
    let mut asked: Option<TrackRef> = None;
    let mut details_seq = 0;
    let mut details_retry = None;
    let mut total_retry = None;
    let mut details: Option<(TrackRef, Details)> = None;
    let mut rows = Rows::default();
    // The source's total, with the source write it counts, and the last write asked about.
    let mut total: Option<(u64, Total)> = None;
    let mut asked_total: Option<u64> = None;
    let mut shown_second = None;
    let result = loop {
        let now = Instant::now();
        dirty |= rows.retry_due(now);
        if details_retry.take_if(|at| *at <= now).is_some() {
            asked = None;
        }
        if total_retry.take_if(|at| *at <= now).is_some() {
            asked_total = None;
        }
        let current = session.as_deref().and_then(|s| s.player().queue().current());
        let current = current.map(|pick| pick.track.clone());
        if current != asked {
            details_retry = None;
            details_seq += 1;
            if let Some(track) = &current {
                lookup.request(details_seq, track.clone());
            }
        }
        asked.clone_from(&current);
        if let Some(session) = session.as_deref()
            && Some(session.source_writes()) != asked_total
        {
            let (writes, tx) = (session.source_writes(), tx.clone());
            total_retry = None;
            if let Err(err) = session.total(move |total| {
                let _ = tx.send(AppEvent::SourceTotal { writes, total });
            }) {
                tracing::warn!("cannot request the queue's durations: {err:#}");
                total_retry = Some(now + ROW_RETRY_DELAY);
            }
            asked_total = Some(writes);
        }
        let source_writes = session.as_deref().map(Session::source_writes);
        let shown_total =
            total.filter(|(writes, _)| Some(*writes) == source_writes).map(|(_, total)| total);
        // Kept for a track no longer current, they would show again, stale, when it returns.
        if details.as_ref().is_some_and(|(track, _)| Some(track) != current.as_ref()) {
            details = None;
        }
        let second = session.as_deref().and_then(|s| s.player().position()).map(|at| at.as_secs());
        dirty |= second != shown_second;
        let animating = {
            let view = view(
                (&config, config_file),
                session.as_deref(),
                current.as_ref(),
                details.as_ref(),
                &rows,
                shown_total,
            );
            ui.animating(&view)
        };
        let now = Instant::now();
        dirty |= animating && now >= next_frame;
        if dirty {
            for request in ui.search_requests(now) {
                lookup.search(request);
            }
            let view = view(
                (&config, config_file),
                session.as_deref(),
                current.as_ref(),
                details.as_ref(),
                &rows,
                shown_total,
            );
            if let Err(err) = draw(ui, &view, now) {
                break Err(err);
            }
            let wanted = rows.ask(ui.take_wanted());
            if !wanted.is_empty() {
                lookup.rows(rows.generation(), wanted);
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
        if let Some(session) = session.as_deref_mut() {
            session.tick(now);
        }
        dirty |= ui.tick(now);
        if !matches!(event, Ok(AppEvent::Key(_) | AppEvent::Mouse(_)))
            && let Some(command) = ui.take_command(Some(now))
        {
            if execute(command, &mut session, library, store, ui, now) {
                asked = None;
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
                // Tags of the current track and of listed ones, and the queue's length, may
                // have changed with it.
                asked = None;
                asked_total = None;
                rows.clear();
                dirty = true;
            }
            Ok(AppEvent::Details { seq, track, details: found }) => {
                if seq == details_seq && current.as_ref() == Some(&track) {
                    if let Some(found) = found {
                        details = Some((track, found));
                        dirty = true;
                    } else {
                        details_retry = Some(now + ROW_RETRY_DELAY);
                    }
                }
            }
            Ok(AppEvent::SourceTotal { writes, total: found }) => {
                if Some(writes) == asked_total {
                    if let Some(found) = found {
                        total = Some((writes, found));
                        dirty = true;
                    } else {
                        total_retry = Some(now + ROW_RETRY_DELAY);
                    }
                }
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
                rows.insert(generation, found, failed, now);
                dirty = true;
            }
            Ok(AppEvent::Key(_) | AppEvent::Mouse(_)) => {
                let view = view(
                    (&config, config_file),
                    session.as_deref(),
                    current.as_ref(),
                    details.as_ref(),
                    &rows,
                    shown_total,
                );
                let outcome = match event {
                    Ok(AppEvent::Key(key)) => ui.key(key, &view, now),
                    Ok(AppEvent::Mouse(mouse)) => ui.mouse(mouse, &view, now),
                    _ => unreachable!("matched above"),
                };
                // What the UI holds back goes first: the key may act on its result.
                if let Some(command) = ui.take_command(Some(now)) {
                    if execute(command, &mut session, library, store, ui, now) {
                        asked = None;
                    }
                    dirty = true;
                }
                match outcome {
                    Outcome::ListDevices => {
                        let devices = engine::devices(None)
                            .inspect_err(|err| tracing::warn!("cannot list devices: {err}"))
                            .ok();
                        ui.devices(&config, devices);
                        dirty = true;
                    }
                    Outcome::Save(setting, value) => {
                        use config::Setting::*;
                        dirty = true;
                        let (config, path) = (&mut config, config_file);
                        let before = setting.read(config);
                        if let Err(err) = setting.save(config, path, value) {
                            tracing::error!("cannot save {}: {err:#}", setting.name());
                            ui.notify(ui::strings::SAVE_FAILED.into(), Tone::Attention, now);
                            continue;
                        }
                        let changed = setting.read(config) != before;
                        match setting {
                            Roots | Separators if changed => {
                                library.configure(&settings(&config.library))
                            }
                            Mode | Preamp | Untagged => {
                                if let Some(session) = session.as_deref() {
                                    session
                                        .player()
                                        .engine()
                                        .set_replaygain(replaygain(&config.playback.replaygain));
                                }
                            }
                            Roots | Separators | Accent | Spectrum | Device | Level => {}
                        }
                        ui.setting_saved(config, setting, changed, now);
                    }
                    Outcome::Quit => break Ok(QuitReason::Key),
                    Outcome::Redraw => dirty = true,
                    Outcome::Run(command) => {
                        if execute(command, &mut session, library, store, ui, now) {
                            asked = None;
                        }
                        dirty = true;
                    }
                    Outcome::Ignored => {}
                }
            }
            Ok(AppEvent::Paste(text)) => dirty |= ui.paste(&text) == Outcome::Redraw,
            Ok(AppEvent::Player(event)) => {
                if let Some(session) = session.as_deref_mut() {
                    for notice in session.handle(event) {
                        tracing::info!(?notice, "playback");
                        ui.notify(ui::strings::notice(&notice), Tone::of(&notice), now);
                    }
                    dirty = true;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Ok(AppEvent::Quit(reason)) => break Ok(reason),
            Err(RecvTimeoutError::Disconnected) => {
                break Err(anyhow::anyhow!("all event sources stopped"));
            }
        }
    };
    while let Some(command) = ui.take_command(None) {
        execute(command, &mut session, library, store, ui, Instant::now());
    }
    result
}

/// Runs `command` and tells the UI how it went; returns whether it may have changed the
/// current track's Favorites state, as any playlist edit may.
fn execute(
    mut command: Command,
    session: &mut Option<&mut Session>,
    library: &Library,
    store: &StoreHandle,
    ui: &mut Ui,
    now: Instant,
) -> bool {
    let edits = command.edits_playlists();
    match action::run(&mut command, session.as_deref_mut(), library, store) {
        Ok(Some(feedback)) => ui.feedback(feedback, now),
        Ok(None) => {}
        Err(err) => {
            tracing::warn!("{command:?} failed: {err:#}");
            ui.notify(ui::strings::COMMAND_FAILED.to_owned(), Tone::Attention, now);
        }
    }
    if edits {
        ui.playlists_changed();
    }
    edits
}

/// What the pages show; details only while they are the current track's.
fn view<'a>(
    (config, config_file): (&'a Config, &'a Path),
    session: Option<&'a Session>,
    current: Option<&TrackRef>,
    details: Option<&'a (TrackRef, Details)>,
    rows: &'a Rows,
    total: Option<Total>,
) -> View<'a> {
    let details = details.filter(|(track, _)| Some(track) == current).map(|(_, details)| details);
    View { config, config_file, session, details, rows: Some(rows), total }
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
    use crate::playlists;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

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
        let lookup = Lookup::new(
            store::open_reader(&db)?,
            player::provider_names(&providers),
            runtime.handle().clone(),
            tx.clone(),
        );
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
        ui.entries_read(
            0,
            id,
            crate::nowplaying::EntriesRead::Found(entries, Total::default()),
            now,
        );
        let result = event_loop(
            |_, _, _| Ok(()),
            &mut ui,
            (config, dir.path()),
            (&tx, &rx),
            None,
            (&library, &store.handle()),
            &lookup,
        );
        library.stop();
        thread.finish(Instant::now() + THREAD_JOIN_TIMEOUT);
        result?;
        let entries = store.handle().call(move |conn| playlists::entries(conn, id))??;
        store.close();
        assert_eq!(entries[0].track, track("b"));
        Ok(())
    }
}
