//! Main loop and ordered shutdown.

use crate::action::Commands;
use crate::consts::{RUNTIME_SHUTDOWN, THREAD_JOIN_TIMEOUT};
use crate::cover::Cover;
use crate::event::{self, AppEvent, QuitReason};
use crate::reader::Lookup;
use crate::terminal;
use anyhow::Result;
use config::{Config, PlaybackConfig};
use engine::{Engine, OutputConfig};
use library::Library;
use library::local::LocalProvider;
use lyrics::{
    lookup::{Chain, Source},
    lrclib,
};
use playback::player::{Player, PlayerEvent};
use playback::session::{Restore, Session};
use provider::Provider;
use provider::Providers;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use store::{self, Store, StoreHandle};
use tokio::runtime::{Handle, Runtime};
use ui::notice::Tone;
use ui::{self, Outcome, Ui, View};

/// Upper bound on main loop sleep; macOS media controls need regular run loop ticks.
const LOOP_TICK: Duration = Duration::from_millis(50);
const RUNTIME_WORKERS: usize = 2;

fn start_library(
    conn: rusqlite::Connection,
    db: &Path,
    config: &config::LibraryConfig,
    tx: Sender<AppEvent>,
) -> Result<(Store, Library, crate::worker::Worker)> {
    let store = Store::spawn(conn)?;
    let (library, task) = Library::prepare(
        &store.handle(),
        db,
        &crate::settings::library_settings(config),
        move |event| {
            tx.send(match event {
                library::LibraryEvent::Changed { index, catalog } => {
                    AppEvent::LibraryChanged { index, catalog }
                }
                library::LibraryEvent::Synced(report) => AppEvent::Synced(report),
            })
            .is_ok()
        },
    )?;
    Ok((store, library, crate::worker::Worker::spawn("library", task)?))
}

struct OptionalProvider<'a> {
    id: &'static str,
    name: &'static str,
    open: Box<dyn FnOnce() -> std::io::Result<Arc<dyn Provider>> + 'a>,
}

#[derive(Debug)]
struct Unavailable {
    name: &'static str,
}

fn registry<'a>(
    db: &Path,
    local: Arc<dyn Provider>,
    optional: impl IntoIterator<Item = OptionalProvider<'a>>,
) -> Result<(Providers, Vec<Unavailable>)> {
    let mut ids = std::collections::HashSet::from([local.id()]);
    let mut providers = Providers::from([(local.id(), local)]);
    let mut warnings = Vec::new();
    for OptionalProvider { id, name, open } in optional {
        anyhow::ensure!(ids.insert(id), "duplicate provider {id}");
        let instance = open().map_err(|e| ("initialize", e)).and_then(|p| {
            // Left out when this fails: signed out, it could overwrite a session that is still
            // there to read next time.
            crate::credentials::restore(db, p.as_ref()).map_err(|e| ("restore credentials", e))?;
            Ok(p)
        });
        match instance {
            Ok(p) => {
                anyhow::ensure!(p.id() == id, "provider identity mismatch for {id}");
                providers.insert(id, p);
            }
            Err((stage, error)) => {
                tracing::warn!(id, stage, %error, "provider unavailable");
                warnings.push(Unavailable { name });
            }
        }
    }
    Ok((providers, warnings))
}

fn audio_providers(db: &Path, _settings: &Config) -> Result<(Providers, Vec<Unavailable>)> {
    let local: Arc<dyn Provider> = Arc::new(LocalProvider::new(store::open_reader(db)?));
    registry(
        db,
        local,
        [
            #[cfg(feature = "ncm")]
            OptionalProvider {
                id: ncm::ID,
                name: ncm::SCHEMA.title,
                open: Box::new(|| {
                    Ok(Arc::new(ncm::Ncm::configured((&_settings.providers).into())?))
                }),
            },
        ],
    )
}

pub fn run(
    conn: rusqlite::Connection,
    db: &Path,
    config: Config,
    config_file: &Path,
) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(RUNTIME_WORKERS)
        .thread_name("tokio")
        .enable_all()
        .build()?;
    let saved = Restore::load(&conn);
    let (store, library, thread) = start_library(conn, db, &config.library, tx.clone())?;
    let stop = Arc::new(AtomicBool::new(false));
    let mut commands = Commands::default();
    let mut session = None;
    let mut input = None;
    let mut reader = None;
    let mut artwork = None;
    let mut media = None;
    let mut screen = None;
    let result = (|| {
        let (providers, warnings) = audio_providers(db, &config)?;
        let names = provider::provider_names(&providers);
        let cache = crate::http::streaming()
            .inspect_err(|err| tracing::warn!(%err, "HTTP unavailable"))
            .ok()
            .map(|client| {
                let cache = playback::cache::Cache::new(
                    db.with_file_name(crate::consts::CACHE_DIR_NAME),
                    u64::from(config.cache.max_mib) << 20,
                    client,
                );
                let cleanup = cache.clone();
                runtime.spawn_blocking(move || cleanup.clean());
                cache
            });
        let active = session.insert(start_playback(
            cache.clone(),
            &store,
            saved,
            providers.clone(),
            &config.playback,
            &runtime,
            &tx,
        ));

        event::spawn_signals(&runtime, tx.clone())?;
        terminal::enter()?;
        let capabilities = terminal::probe::run(&config.terminal);
        let screen = screen.insert(terminal::Screen::start(tx.clone())?);
        input = Some(event::spawn_input(
            tx.clone(),
            Arc::clone(&stop),
            terminal::probe::LateReplies::new(&capabilities.picker),
        )?);
        let mut ui = Ui::new(
            &config,
            std::env::var_os(crate::consts::LOG_ENV_VAR)
                .filter(|s| !s.is_empty())
                .map(|_| crate::consts::LOG_ENV_VAR),
            &providers,
        );
        if active.protects_unread_queue() {
            ui.notify(ui::strings::QUEUE_UNREAD.into(), Tone::Attention, Instant::now());
        }
        for warning in warnings {
            ui.notify(
                ui::strings::provider_unavailable(warning.name),
                Tone::Attention,
                Instant::now(),
            );
        }
        let canvas = capabilities.canvas;
        let cell = capabilities.picker.font_size();
        ui.set_terminal(canvas, crate::cover::dark(canvas.rgb()));
        ui.set_cell(ui::CellSize::new(cell.width, cell.height));

        let (lookup, worker) =
            Lookup::spawn(store::open_reader(db)?, names, runtime.handle().clone(), tx.clone())?;
        let lyrics = (lyric_chain(store.handle(), &providers)?, runtime.handle().clone());
        reader = Some(worker);
        let handle = store.handle();
        let media = media.insert(crate::media::Publisher::start(
            config.playback.media_controls.then(std::process::id),
            providers.clone(),
            runtime.handle(),
            tx.clone(),
        ));
        let (cover, worker) = Cover::spawn(
            db.parent().filter(|_| media.reads_cover_file()),
            cache,
            capabilities,
            providers,
            runtime.handle().clone(),
            tx.clone(),
        )?;
        artwork = Some(worker);
        event_loop(
            |ui, view, cover, repaint| {
                screen.draw(repaint, |frame| {
                    // Only once the frame that clears the screen is drawn: images marked unsent
                    // before it could be dropped without being freed.
                    if repaint {
                        cover.repaint();
                    }
                    ui.draw(frame, view, |buf, place, windows| cover.draw(buf, place, windows))
                })
            },
            &mut ui,
            (config, config_file),
            (&tx, &rx),
            active,
            (&library, &handle, &mut commands),
            (&lookup, Some(lyrics), cover, Some(media)),
        )
    })();
    let quitting = Instant::now();
    stop.store(true, Ordering::SeqCst);
    library.stop();
    if let Some(media) = &mut media {
        media.stop();
    }
    let output = screen.map(terminal::Screen::close);
    terminal::restore();
    let stopping = Instant::now();
    if let Some(active) = &mut session {
        drain(&mut commands, active, &store.handle(), &tx, &rx);
    }
    let drained = Instant::now();
    let deadline = drained + THREAD_JOIN_TIMEOUT;
    if let Some(input) = input {
        input.finish(deadline);
    }
    thread.finish(deadline);
    if let Some(reader) = reader {
        reader.finish(deadline);
    }
    if let Some(worker) = artwork {
        worker.finish(deadline);
    }
    if let Some(media) = media {
        media.finish(deadline);
    }
    let joined = Instant::now();
    // Dropping the player stops the engine.
    let save = session.as_ref().map(Session::save_status);
    drop(session.map(Session::shutdown));
    let stopped = Instant::now();
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN);
    let settled = Instant::now();
    store.close();
    let closed = Instant::now();
    // Last, so a terminal that reads slowly or not at all delays no save.
    let deadline = quitting + terminal::RESTORE_TIMEOUT;
    if !terminal::await_restored(deadline) {
        tracing::warn!("the terminal did not take its restoration in time");
    }
    if let Some(output) = output {
        output.finish(deadline);
    }
    let restored = Instant::now();
    let elapsed = restored - quitting;
    let phases = [
        ("stop", stopping - quitting),
        ("drain", drained - stopping),
        ("join", joined - drained),
        ("session", stopped - joined),
        ("runtime", settled - stopped),
        ("store_close", closed - settled),
        ("restore", restored - closed),
    ];
    if elapsed > crate::consts::QUIT_BUDGET {
        tracing::warn!(?elapsed, ?phases, "shutdown exceeded its budget");
    } else {
        tracing::info!(?elapsed, ?phases, "shutdown complete");
    }
    match &result {
        Ok(reason) => tracing::info!("quit: {reason}"),
        Err(err) => tracing::error!("{err:#}"),
    }
    #[cfg(all(debug_assertions, target_os = "linux"))]
    log_thread_count();
    result?;
    anyhow::ensure!(!save.is_some_and(|s| s.failed()), ui::strings::QUEUE_SAVE_FAILED);
    Ok(())
}

fn start_playback(
    cache: Option<playback::cache::Cache>,
    store: &Store,
    saved: Restore,
    providers: Providers,
    config: &PlaybackConfig,
    runtime: &Runtime,
    tx: &mpsc::Sender<AppEvent>,
) -> Session {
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
        Player::new(engine, providers, runtime.handle().clone(), feed, fastrand::Rng::new())
            .with_cache(cache);
    Session::from_saved(player, store.handle(), saved)
}

/// Lyric sources in default priority: the track's own provider, then metadata services.
fn lyric_chain(store: StoreHandle, providers: &Providers) -> Result<Chain> {
    let mut sources: Vec<_> = providers
        .values()
        .filter(|p| p.lyrics().is_some() || p.lyrics_search().is_some())
        .cloned()
        .map(Source::Audio)
        .collect();
    sources.sort_by_key(|s| (s.id() != store::LOCAL_PROVIDER, s.id()));
    match crate::http::client() {
        Ok(client) => sources.push(Source::Service {
            id: lrclib::ID,
            name: lrclib::NAME,
            search: Arc::new(lrclib::Lrclib::new(client)),
        }),
        Err(err) => tracing::warn!(%err, "cannot initialize lyric service"),
    }
    for (i, source) in sources.iter().enumerate() {
        anyhow::ensure!(
            !sources[..i].iter().any(|s| s.id() == source.id()),
            "duplicate lyric source {}",
            source.id()
        );
    }
    Ok(Chain::new(store, sources))
}

fn event_loop(
    // Returns false when it could not draw yet; `AppEvent::Output` follows once it can.
    mut draw: impl FnMut(&mut Ui, &View, &mut Cover, bool) -> Result<bool>,
    ui: &mut Ui,
    (mut config, config_file): (Config, &Path),
    (tx, rx): (&Sender<AppEvent>, &Receiver<AppEvent>),
    session: &mut Session,
    (library, store, commands): (&Library, &StoreHandle, &mut Commands),
    (lookup, lyrics, mut cover, mut media): (
        &Lookup,
        Option<(Chain, Handle)>,
        Cover,
        Option<&mut crate::media::Publisher>,
    ),
) -> Result<QuitReason> {
    let mut dirty = true;
    let mut next_frame = Instant::now();
    let mut model = crate::model::Model::default();
    let mut repaint = false;
    if let Some((chain, runtime)) = lyrics {
        ui.enable_lyrics(chain.clone(), runtime.clone());
        model.lyrics.attach(chain, runtime);
    }
    let mut shown = (None, false);
    let mut device_seq = 0;
    let mut listing = false;
    let result = loop {
        let now = Instant::now();
        commands.dispatch(session, store, tx, now);
        if model.snapshots_changed(store.snapshot_revision()) {
            ui.playlists_changed();
            dirty = true;
        }
        dirty |= model.rows.retry_due(now);
        model.lyrics.configure(&config.lyrics);
        model.refresh(session, lookup, &mut cover, tx, now);
        model.position = session.player().position();
        if let Some(media) = media.as_deref_mut() {
            media.set_presence(config.playback.discord_status);
            media.update(session, model.details(session), model.position, cover.location());
        }
        dirty |= model.lyrics.tick(model.position, commands);
        match ui.poll_lyrics(&model.view(&config, config_file, session, &cover)) {
            Outcome::Run(command) => {
                commands.run(command, session, library, ui);
                dirty = true;
            }
            Outcome::Redraw => dirty = true,
            _ => {}
        }
        let playback = (model.position.map(|at| at.as_secs()), session.player().buffering());
        dirty |= playback != shown;
        let animating = {
            let view = model.view(&config, config_file, session, &cover);
            ui.animating(&view)
        };
        let now = Instant::now();
        dirty |= animating && now >= next_frame;
        let mut drawn = false;
        if dirty {
            for request in ui.search_requests(now) {
                lookup.search(request);
            }
            let view = model.view(&config, config_file, session, &cover);
            drawn = match draw(ui, &view, &mut cover, repaint) {
                Ok(drawn) => drawn,
                Err(err) => break Err(err),
            };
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
        }
        if drawn {
            model.request_rows(session, lookup, ui.take_wanted(), now);
            repaint = false;
            dirty = false;
            shown = playback;
            next_frame = now + Duration::from_secs(1) / u32::from(config.ui.frame_rate);
        }
        if let Some(media) = media.as_deref() {
            media.pump();
        }
        // A frame that is due but held up waits for the terminal, not for its time.
        let wait = if animating && !dirty {
            next_frame.saturating_duration_since(Instant::now())
        } else {
            LOOP_TICK
        };
        let event = rx.recv_timeout(wait.min(LOOP_TICK));
        let now = Instant::now();
        session.tick(now);
        if let Some(track) = session.take_played() {
            commands.record(track);
        }
        dirty |= ui.tick(now);
        if !matches!(event, Ok(AppEvent::Key(_) | AppEvent::Mouse(_)))
            && let Some(command) = ui.take_command(Some(now))
        {
            commands.run(command, session, library, ui);
            dirty = true;
        }
        match event {
            Ok(AppEvent::Media(request)) => {
                if let Some(action) = request.action(session, model.details(session)) {
                    commands.run(ui::action::Command::Playback(action), session, library, ui);
                    dirty = true;
                }
            }
            // What it waits for is still to be drawn.
            Ok(AppEvent::Output(Ok(()))) => {}
            Ok(AppEvent::Output(Err(err))) => break Err(err.into()),
            Ok(AppEvent::Resize) => {
                if let Some(cell) = cover.resized() {
                    ui.set_cell(ui::CellSize::new(cell.width, cell.height));
                }
                repaint = true;
                dirty = true;
            }
            Ok(AppEvent::Cover(reply)) => dirty |= cover.receive(reply),
            Ok(AppEvent::NextCover(ready)) => cover.receive_next(ready),
            Ok(AppEvent::Stored(reply)) => {
                match commands.complete(*reply, session, Some(ui), now) {
                    Ok(effects) => {
                        if let Some((track, settings)) = effects.lyrics {
                            model.lyrics.saved(track, settings);
                        }
                        if let Some(feedback) = effects.feedback {
                            ui.feedback(feedback, now);
                        }
                        if effects.playlists_changed {
                            ui.playlists_changed();
                        }
                        if let Some(track) = effects.relinked {
                            model.lyrics.relinked(&track);
                        }
                        if effects.details_changed {
                            model.invalidate_details();
                        }
                    }
                    Err(err) => {
                        tracing::warn!("store command failed: {err:#}");
                        ui.notify(ui::strings::COMMAND_FAILED.to_owned(), Tone::Attention, now);
                    }
                }
                dirty = true;
            }
            Ok(AppEvent::Devices(seq, devices)) => {
                if seq == device_seq {
                    listing = false;
                    ui.devices(&config, devices);
                    dirty = true;
                } else if ui.waiting_for_devices() {
                    lookup.devices(device_seq);
                } else {
                    listing = false;
                }
            }
            Ok(AppEvent::Lyrics(reply)) => {
                dirty |= model.lyrics.receive(*reply);
            }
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
            Ok(AppEvent::NextDetails { seq, track, details }) => {
                model.next_details_read(seq, track, details);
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
            Ok(AppEvent::Candidates { request, found }) => {
                ui.candidates(request, found);
                dirty = true;
            }
            Ok(AppEvent::Rows { generation, found, failed }) => {
                model.rows.insert(generation, found, failed, now);
                dirty = true;
            }
            Ok(AppEvent::Key(_) | AppEvent::Mouse(_)) => {
                let view = model.view(&config, config_file, session, &cover);
                let outcome = match event {
                    Ok(AppEvent::Key(key)) => ui.key(key, &view, now),
                    Ok(AppEvent::Mouse(mouse)) => ui.mouse(mouse, &view, now),
                    _ => unreachable!("matched above"),
                };
                // What the UI holds back goes first: the key may act on its result.
                if let Some(command) = ui.take_command(Some(now)) {
                    commands.run(command, session, library, ui);
                    dirty = true;
                }
                match outcome {
                    Outcome::ReloadLyrics => {
                        model.lyrics.reload();
                        dirty = true;
                    }
                    Outcome::ListDevices => {
                        device_seq += 1;
                        if !listing {
                            listing = true;
                            lookup.devices(device_seq);
                        }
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
                    Outcome::Repaint => {
                        repaint = true;
                        dirty = true;
                    }
                    Outcome::Quit => break Ok(QuitReason::Key),
                    Outcome::Redraw => dirty = true,
                    Outcome::Run(command) => {
                        commands.run(command, session, library, ui);
                        dirty = true;
                    }
                    Outcome::Ignored => {}
                }
            }
            Ok(AppEvent::Paste(text)) => dirty |= ui.paste(&text) == Outcome::Redraw,
            Ok(AppEvent::Player(event)) => {
                for notice in session.handle(event) {
                    tracing::info!(?notice, "playback");
                    ui.playback_notice(&notice, now);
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
        commands.run(command, session, library, ui);
    }
    result
}

fn drain(
    commands: &mut Commands,
    session: &mut Session,
    store: &StoreHandle,
    tx: &Sender<AppEvent>,
    rx: &Receiver<AppEvent>,
) {
    commands.cancel_start();
    loop {
        commands.dispatch(session, store, tx, Instant::now());
        if !commands.busy() {
            break;
        }
        while let Ok(event) = rx.recv() {
            if let AppEvent::Stored(reply) = event {
                if let Err(err) = commands.complete(*reply, session, None, Instant::now()) {
                    tracing::warn!("store command failed during shutdown: {err:#}");
                }
                break;
            }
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
    use crate::consts::TEST_WAIT;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use provider::TrackRef;
    use store::playlists;
    use store::refs::Total;

    #[test]
    fn idle_page_redraws_when_a_read_stalls_and_recovers() -> Result<()> {
        use std::io::Write;
        let (server, remote) = crate::http::fixture::Server::start()?;
        let mut providers = Providers::from([(remote.id(), remote)]);
        let dir = tempfile::tempdir()?;
        let db = dir.path().join(crate::consts::DB_FILE_NAME);
        let mut config = Config::default();
        config.ui.spectrum = false;
        let (tx, rx) = mpsc::channel();
        let (store, library, thread) =
            start_library(store::open(&db)?, &db, &config.library, tx.clone())?;
        providers
            .insert(store::LOCAL_PROVIDER, Arc::new(LocalProvider::new(store::open_reader(&db)?)));
        let runtime =
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
        let (lookup, reader) = Lookup::spawn(
            store::open_reader(&db)?,
            Default::default(),
            runtime.handle().clone(),
            tx.clone(),
        )?;
        let mut ui = Ui::new(&config, None, &providers);
        let (engine, _output) = Engine::with_test_output(44100, |_| {})?;
        let cache =
            playback::cache::Cache::new(dir.path().into(), 0, crate::http::fixture::client()?);
        // Keep the result off the app channel so only the buffering transition wakes the view.
        let player = Player::new(
            engine,
            providers,
            runtime.handle().clone(),
            Arc::new(|_| {}),
            fastrand::Rng::new(),
        )
        .with_cache(Some(cache));
        let mut session = Session::restore(player, store.handle())?;
        session.play_search(
            vec![provider::SearchTrack {
                playable: true,
                track: TrackRef { provider: "remote".into(), id: "1".into() },
                info: None,
            }],
            0,
            playback::Source::Search { name: String::new() },
        );
        let timeout = tx.clone();
        runtime.spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let _ = timeout.send(AppEvent::Quit(QuitReason::Signal("timeout")));
        });
        let mut stalled = false;
        let mut recovered = false;
        event_loop(
            |ui, view, _, _| {
                assert!(!ui.animating(view));
                let buffering = view.session.unwrap().player().buffering();
                if buffering && !stalled {
                    stalled = true;
                    let mut socket = server.accept()?;
                    let data = include_bytes!("../../engine/tests/fixtures/sine.flac");
                    write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", data.len())?;
                    socket.write_all(data)?;
                } else if stalled && !buffering {
                    recovered = true;
                    tx.send(AppEvent::Quit(QuitReason::Signal("done"))).unwrap();
                }
                Ok(true)
            },
            &mut ui,
            (config, dir.path()),
            (&tx, &rx),
            &mut session,
            (&library, &store.handle(), &mut Commands::default()),
            (&lookup, None, Cover::default(), None),
        )?;
        library.stop();
        drop(lookup);
        let deadline = Instant::now() + THREAD_JOIN_TIMEOUT;
        reader.finish(deadline);
        thread.finish(deadline);
        drop(session.shutdown());
        store.close();
        assert!(stalled && recovered);
        Ok(())
    }

    #[test]
    fn a_held_up_terminal_delays_the_repaint_but_not_the_keys() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join(crate::consts::DB_FILE_NAME);
        let conn = store::open(&db)?;
        let local: Arc<dyn Provider> = Arc::new(LocalProvider::new(store::open_reader(&db)?));
        let providers = Providers::from([(local.id(), local)]);
        let config = Config::default();
        let (tx, rx) = mpsc::channel();
        let (store, library, worker) = start_library(conn, &db, &config.library, tx.clone())?;
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let (lookup, reader) = Lookup::spawn(
            store::open_reader(&db)?,
            provider::provider_names(&providers),
            runtime.handle().clone(),
            tx.clone(),
        )?;
        let mut ui = Ui::new(&config, None, &providers);
        let player = Player::new(
            None,
            providers,
            runtime.handle().clone(),
            Arc::new(|_| panic!()),
            fastrand::Rng::new(),
        );
        let mut session = Session::restore(player, store.handle())?;
        let volume = session.volume();
        tx.send(AppEvent::Resize).unwrap();
        tx.send(AppEvent::Key(KeyCode::Char('-').into())).unwrap();
        let started = Instant::now();
        let (mut held, mut repainted) = (false, false);
        let result = event_loop(
            |_, view, _, repaint| {
                assert!(started.elapsed() < TEST_WAIT);
                if repainted || !repaint {
                    assert!(!held || repainted, "a held up repaint stays due");
                    return Ok(true);
                }
                if !held || view.session.unwrap().volume() == volume {
                    held = true;
                    return Ok(false);
                }
                repainted = true;
                let failed = std::io::Error::other("closed");
                tx.send(AppEvent::Output(Err(failed))).unwrap();
                Ok(true)
            },
            &mut ui,
            (config, dir.path()),
            (&tx, &rx),
            &mut session,
            (&library, &store.handle(), &mut Commands::default()),
            (&lookup, None, Cover::default(), None),
        );
        assert!(repainted);
        assert_eq!(result.unwrap_err().to_string(), "closed");
        library.stop();
        drop(lookup);
        worker.join_for_test();
        reader.join_for_test();
        drop(session.shutdown());
        store.close();
        Ok(())
    }

    #[test]
    fn quitting_mid_scan_stops_indexing() -> Result<()> {
        const FILES: usize = 5000;
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("root");
        std::fs::create_dir(&root)?;
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/audio/opus.opus");
        for index in 0..FILES {
            std::fs::copy(&fixture, root.join(format!("{index}.opus")))?;
        }
        let db = dir.path().join(crate::consts::DB_FILE_NAME);
        let conn = store::open(&db)?;
        let config = config::LibraryConfig { roots: vec![root], ..Default::default() };
        let (tx, _rx) = mpsc::channel();
        let (store, library, worker) = start_library(conn, &db, &config, tx)?;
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
            assert!(startup.elapsed() < TEST_WAIT);
            std::thread::sleep(Duration::from_millis(1));
        }
        library.stop();
        // Only a batch already sent may still land.
        let indexed = count()?;
        worker.join_for_test();
        let after = count()?;
        assert!(after <= indexed + library::SYNC_BATCH && after < FILES, "{indexed} -> {after}");
        store.close();
        Ok(())
    }

    #[test]
    fn quitting_drains_the_latest_adjustment() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join(crate::consts::DB_FILE_NAME);
        let conn = store::open(&db)?;
        let local: Arc<dyn Provider> = Arc::new(LocalProvider::new(store::open_reader(&db)?));
        let providers = Providers::from([(local.id(), local)]);
        let config = Config::default();
        let mut ui = Ui::new(&config, None, &providers);
        let (tx, rx) = mpsc::channel();
        let (store, library, worker) = start_library(conn, &db, &config.library, tx.clone())?;
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let player = Player::new(
            None,
            providers,
            runtime.handle().clone(),
            Arc::new(|_| panic!()),
            fastrand::Rng::new(),
        );
        let mut session = Session::restore(player, store.handle())?;
        let mut commands = Commands::default();
        let track = TrackRef { provider: "remote".into(), id: "song".into() };
        for ms in [100, 200, 300, 400] {
            let cmd = ui::action::Command::Lyrics(track.clone(), store::lyrics::Edit::Offset(ms));
            commands.run(cmd, &mut session, &library, &mut ui);
            commands.dispatch(&mut session, &store.handle(), &tx, Instant::now());
            assert_eq!(commands.offset(&track), Some(ms));
        }
        library.stop();
        drain(&mut commands, &mut session, &store.handle(), &tx, &rx);
        worker.join_for_test();
        drop(session.shutdown());
        store.close();
        assert_eq!(store::lyrics::load(&store::open_reader(&db)?, &track)?.offset, 400);
        Ok(())
    }

    #[test]
    fn blocked_writer_allows_redraw_and_signal_drains_both_moves() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join(crate::consts::DB_FILE_NAME);
        let mut conn = store::open(&db)?;
        let id = playlists::favorites(&conn)?;
        let track = |id: &str| TrackRef { provider: "remote".into(), id: id.into() };
        playlists::add(
            &mut conn,
            id,
            &[(track("a"), None), (track("b"), None), (track("c"), None)],
        )?;
        let local: Arc<dyn Provider> = Arc::new(LocalProvider::new(store::open_reader(&db)?));
        let providers = Providers::from([(local.id(), local.clone())]);
        let config = Config::default();
        let summaries = playlists::summaries(&conn)?;
        let entries = playlists::entries(&conn, id)?;

        let (tx, rx) = mpsc::channel();
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let (lookup, reader) = Lookup::spawn(
            store::open_reader(&db)?,
            provider::provider_names(&providers),
            runtime.handle().clone(),
            tx.clone(),
        )?;
        for key in [
            KeyCode::Char('4').into(),
            KeyCode::Tab.into(),
            KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT),
            KeyCode::Down.into(),
            KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT),
        ] {
            tx.send(AppEvent::Key(key)).unwrap();
        }
        tx.send(AppEvent::Quit(QuitReason::Signal("test"))).unwrap();
        let (store, library, thread) = start_library(conn, &db, &config.library, tx.clone())?;
        let mut ui = Ui::new(&config, None, &providers);
        let now = Instant::now();
        ui.playlists_listed(0, Some(summaries), now);
        ui.entries_read(0, id, crate::reader::EntriesRead::Found(entries, Total::default()), now);
        let mut commands = Commands::default();
        let mut session = Session::restore(
            Player::new(
                None,
                providers,
                runtime.handle().clone(),
                Arc::new(|_| panic!()),
                fastrand::Rng::new(),
            ),
            store.handle(),
        )?;
        session.play_playlist(id, None)?;
        let (release, gate) = mpsc::channel();
        let (ready, blocked) = mpsc::channel();
        store.handle().submit(move |_| {
            ready.send(()).unwrap();
            let _ = gate.recv_timeout(TEST_WAIT);
        })?;
        blocked.recv_timeout(TEST_WAIT)?;
        let mut draws = 0;
        let result = event_loop(
            |ui, _, _, _| {
                draws += 1;
                // The next loop tick must expire this notice even with a write in flight.
                let expired = Instant::now() - Duration::from_secs(60);
                ui.notify("expired".into(), Tone::Plain, expired);
                Ok(true)
            },
            &mut ui,
            (config, dir.path()),
            (&tx, &rx),
            &mut session,
            (&library, &store.handle(), &mut commands),
            (&lookup, None, Cover::default(), None),
        );
        assert!(commands.busy());
        assert!(draws >= 6);
        assert!(!ui.tick(Instant::now()));
        release.send(())?;
        library.stop();
        drop(lookup);
        drain(&mut commands, &mut session, &store.handle(), &tx, &rx);
        thread.join_for_test();
        reader.join_for_test();
        result?;
        drop(session.shutdown());
        store.close();
        let db = store::open_reader(&db)?;
        let entries = playlists::entries(&db, id)?;
        assert_eq!(
            entries.iter().map(|e| &e.track).collect::<Vec<_>>(),
            [&track("b"), &track("c"), &track("a")]
        );
        let saved = playback::state::load(&db)?;
        assert!(saved.queue.entries.iter().map(|e| e.id).eq(entries.iter().map(|e| e.id)));
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod mpris_test;

#[cfg(feature = "ncm")]
#[test]
fn optional_failures_are_isolated() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join(crate::consts::DB_FILE_NAME);
    store::open(&db)?;
    let local: Arc<dyn Provider> = Arc::new(LocalProvider::new(store::open_reader(&db)?));
    let (_server, healthy) = crate::http::fixture::Server::start()?;
    let blocked = db.with_file_name(crate::consts::CREDENTIALS_DIR_NAME);
    std::fs::write(&blocked, b"keep")?;
    let service = || OptionalProvider {
        id: ncm::ID,
        name: ncm::SCHEMA.title,
        open: Box::new(|| Ok(Arc::new(ncm::Ncm::new()?))),
    };
    let (providers, warnings) = registry(
        &db,
        local.clone(),
        [
            OptionalProvider {
                id: "broken",
                name: "Broken",
                open: Box::new(|| Err(std::io::Error::other("offline"))),
            },
            service(),
            OptionalProvider {
                id: healthy.id(),
                name: healthy.name(),
                open: Box::new(|| Ok(healthy)),
            },
        ],
    )?;
    assert_eq!(warnings.iter().map(|w| w.name).collect::<Vec<_>>(), ["Broken", ncm::SCHEMA.title]);
    assert!(
        providers.contains_key(local.id())
            && providers.contains_key("remote")
            && !providers.contains_key(ncm::ID)
    );
    assert_eq!(std::fs::read(&blocked)?, b"keep");
    std::fs::remove_file(blocked)?;
    let (providers, warnings) = registry(&db, local, [service()])?;
    assert!(warnings.is_empty() && providers.contains_key(ncm::ID));
    Ok(())
}

#[test]
fn provider_settings_preserve_saved_queue_references() -> Result<()> {
    use playback::state;
    let dir = tempfile::tempdir()?;
    let db = dir.path().join(crate::consts::DB_FILE_NAME);
    let mut conn = store::open(&db)?;
    let track = provider::TrackRef { provider: "ncm".into(), id: "347230".into() };
    let entry = queue::SourceEntry { id: queue::EntryId(1), track: track.clone() };
    state::save(
        &mut conn,
        &state::Write { entries: Some(vec![(entry, None)]), ..Default::default() },
    )?;
    drop(conn);
    let conn = store::open(&db)?;
    let file = dir.path().join("config.toml");
    std::fs::write(&file, "[ncm]\nquality='standard'\n")?;
    let config = config::load(&file, true, crate::SECTIONS)?.config;
    let (providers, warnings) = audio_providers(&db, &config)?;
    assert!(warnings.is_empty());
    let saved = state::load(&conn)?;
    assert_eq!(saved.queue.entries[0].track, track);
    let name = ui::strings::provider(provider::provider_name(&providers, &track.provider));
    assert_eq!(name, if cfg!(feature = "ncm") { "网易云音乐" } else { "未知来源" });
    Ok(())
}
