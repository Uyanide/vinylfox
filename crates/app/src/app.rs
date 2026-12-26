//! Main loop and ordered shutdown.

use crate::action::Commands;
use crate::artwork::Artwork;
use crate::consts::{RUNTIME_SHUTDOWN, THREAD_JOIN_TIMEOUT};
#[cfg(unix)]
use crate::daemon::server::{Identity, Listener, Server};
use crate::event::{self, AppEvent, FrontEvent, FrontId, Opened, QuitReason};
#[cfg(unix)]
use crate::event::{Asked, Reply};
use crate::front::{Front, Openings};
use crate::link::{ToCore, ToTerminal};
use crate::paths::DataLock;
use crate::reader::Lookup;
use crate::terminal::host::{self, Host};
use crate::worker::Worker;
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
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use store::{self, Store, StoreHandle};
use tokio::runtime::{Handle, Runtime};
use ui::notice::Tone;
use ui::{self, Outcome};

/// Upper bound on main loop sleep; macOS media controls need regular run loop ticks.
const LOOP_TICK: Duration = Duration::from_millis(50);
const RUNTIME_WORKERS: usize = 2;
/// How long terminals of other processes may take to read that the player ended.
#[cfg(unix)]
const FAREWELL_TIMEOUT: Duration = Duration::from_secs(1);

fn start_library(
    conn: rusqlite::Connection,
    db: &Path,
    config: &config::LibraryConfig,
    tx: Sender<AppEvent>,
) -> Result<(Store, Library, Worker)> {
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
    Ok((store, library, Worker::spawn("library", task)?))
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

/// How the app starts.
pub struct Start {
    pub lock: DataLock,
    /// Shows in the terminal this process runs in if that is what it lives for.
    pub lifetime: Lifetime,
    /// Lets terminals of other processes attach.
    #[cfg(unix)]
    pub serve: Option<(Listener, Identity)>,
    #[cfg(unix)]
    pub wait_for_output: bool,
    /// Plays at once; otherwise the last session waits, paused.
    pub play: bool,
}

pub fn run(
    conn: rusqlite::Connection,
    db: &Path,
    config: Config,
    config_file: &Path,
    mut start: Start,
) -> Result<Option<(Restart, DataLock)>> {
    let (tx, rx) = mpsc::channel();
    let watch = crate::config_watch::ConfigWatch::start(config_file, tx.clone())
        .inspect_err(|err| tracing::warn!("changes of the config file are not watched: {err}"))
        .ok();
    let engine = start_engine(&config.playback, &start, &tx);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(RUNTIME_WORKERS)
        .thread_name("tokio")
        .enable_all()
        .build()?;
    let saved = Restore::load(&conn);
    let (store, library, thread) = start_library(conn, db, &config.library, tx.clone())?;
    let mut app = Application {
        runtime,
        tx,
        rx,
        library,
        workers: vec![thread],
        store,
        commands: Commands::default(),
        session: None,
        media: None,
        host: None,
        left: Left::default(),
        #[cfg(unix)]
        server: None,
    };
    let result = app.open(db, config, (config_file, watch), saved, engine, &mut start);
    app.shutdown(result, start.lock)
}

// Record each worker as it starts so a later startup error takes the same shutdown path.
struct Application {
    runtime: Runtime,
    tx: Sender<AppEvent>,
    rx: Receiver<AppEvent>,
    library: Library,
    workers: Vec<Worker>,
    store: Store,
    commands: Commands,
    session: Option<Session>,
    media: Option<crate::media::Publisher>,
    host: Option<Host>,
    left: Left,
    #[cfg(unix)]
    server: Option<Server>,
}

impl Application {
    fn open(
        &mut self,
        db: &Path,
        config: Config,
        (config_file, watch): (&Path, Option<crate::config_watch::ConfigWatch>),
        saved: Restore,
        engine: Option<Engine>,
        start: &mut Start,
    ) -> Result<QuitReason> {
        let (providers, warnings) = audio_providers(db, &config)?;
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
                self.runtime.spawn_blocking(move || cleanup.clean());
                cache
            });
        let active = self.session.insert(start_playback(
            cache.clone(),
            &self.store,
            saved,
            providers.clone(),
            engine,
            &self.runtime,
            &self.tx,
        ));
        if start.play {
            active.play();
        }

        event::spawn_signals(&self.runtime, self.tx.clone())?;
        let (lookup, worker) = Lookup::spawn(
            store::open_reader(db)?,
            providers.clone(),
            self.runtime.handle().clone(),
            self.tx.clone(),
        )?;
        self.workers.push(worker);
        let lyrics = lyric_chain(self.store.handle(), &providers)?;
        let openings = Openings::new(
            &config,
            std::env::var_os(crate::consts::LOG_ENV_VAR)
                .filter(|s| !s.is_empty())
                .map(|_| crate::consts::LOG_ENV_VAR),
            provider::profiles(&providers),
            warnings.into_iter().map(|warning| warning.name).collect(),
            Some(lyrics.sources.clone()),
            self.runtime.handle().clone(),
        );
        let handle = self.store.handle();
        let media = self.media.insert(crate::media::Publisher::start(
            config.playback.media_controls.then(std::process::id),
            providers.clone(),
            self.runtime.handle(),
            self.tx.clone(),
        ));
        let artwork = Artwork::spawn(
            db.parent().filter(|_| media.reads_cover_file()),
            cache,
            providers,
            self.runtime.handle(),
            self.tx.clone(),
        );
        if start.lifetime == Lifetime::OwnTerminal {
            let id = FrontId::next();
            let (opened, tx) = (self.tx.clone(), self.tx.clone());
            self.host = Some(Host::start(
                move |info, terminal| {
                    let opening = Opened { id, info, terminal };
                    let _ = opened.send(AppEvent::Opened(Box::new(opening)));
                },
                move |message| tx.send(AppEvent::Front(id, FrontEvent::Terminal(message))).is_ok(),
            )?);
        }
        // Last: whoever connects finds a player that runs.
        #[cfg(unix)]
        if let Some((listener, identity)) = start.serve.take() {
            if start.lifetime == Lifetime::WhileAttached {
                crate::daemon::start::release_stderr()?;
            }
            self.server = Some(Server::start(listener, identity, self.tx.clone())?);
        }
        event_loop(
            Vec::new(),
            (config, config_file),
            (&self.tx, &self.rx),
            active,
            (&self.library, &handle, &mut self.commands),
            Services {
                lookup: &lookup,
                openings,
                workers: &mut self.workers,
                left: &mut self.left,
                lifetime: start.lifetime,
                watch,
                lyrics: Some((lyrics, self.runtime.handle().clone())),
                artwork,
                media: Some(media),
            },
        )
    }

    fn shutdown(
        mut self,
        result: Result<QuitReason>,
        lock: DataLock,
    ) -> Result<Option<(Restart, DataLock)>> {
        let quitting = Instant::now();
        self.library.stop();
        if let Some(media) = &mut self.media {
            media.stop();
        }
        if let Some(host) = &self.host {
            host.stop();
        }
        host::restore();
        let stopping = Instant::now();
        if let Some(active) = &mut self.session {
            let late = drain(&mut self.commands, active, &self.store.handle(), &self.tx, &self.rx);
            self.left.terminals.extend(late);
        }
        let drained = Instant::now();
        let deadline = drained + THREAD_JOIN_TIMEOUT;
        for worker in self.workers {
            worker.finish(deadline);
        }
        if let Some(media) = self.media {
            media.finish(deadline);
        }
        let joined = Instant::now();
        // Dropping the player stops the engine.
        let saved = !self.session.as_ref().is_some_and(|s| s.save_status().failed());
        drop(self.session.map(Session::shutdown));
        let stopped = Instant::now();
        self.runtime.shutdown_timeout(RUNTIME_SHUTDOWN);
        let settled = Instant::now();
        self.store.close();
        #[cfg(unix)]
        if let Some(server) = &self.server {
            server.close();
        }
        let failure = match &result {
            Err(err) => Some(format!("{err:#}")),
            Ok(_) => (!saved).then(|| ui::strings::QUEUE_SAVE_FAILED.to_owned()),
        };
        // Without a restart a new player may start from here on, which is what the terminals wait
        // for. With one, another that did would take the place of this one.
        let restart = self.left.restart.filter(|_| failure.is_none()).map(|to| (to, lock));
        let closed = Instant::now();
        // Terminals last, so one that reads slowly or not at all delays no save.
        let late = self.rx.try_iter().filter_map(|event| match event {
            AppEvent::Opened(opened) => Some(opened.terminal),
            _ => None,
        });
        for terminal in self.left.terminals.into_iter().chain(late) {
            let _ = terminal.send(match restart {
                // Again for those that opened too late to hear it.
                Some(_) => ToTerminal::Restarting,
                None => ToTerminal::Done(failure.clone()),
            });
        }
        #[cfg(unix)]
        if let Some(server) = self.server {
            server.finish(closed + FAREWELL_TIMEOUT);
        }
        if !host::await_restored(quitting + host::RESTORE_TIMEOUT) {
            tracing::warn!("the terminal did not take its restoration in time");
        }
        let failure = self.host.and_then(|host| {
            let failure = host.failure();
            host.finish(quitting);
            failure
        });
        let restored = Instant::now();
        let result = match (result, failure) {
            (Ok(QuitReason::TerminalClosed), Some(err)) => Err(err.into()),
            (result, _) => result,
        };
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
        anyhow::ensure!(saved, ui::strings::QUEUE_SAVE_FAILED);
        Ok(restart)
    }
}

fn start_engine(
    config: &PlaybackConfig,
    #[cfg_attr(not(unix), expect(unused_variables))] start: &Start,
    tx: &Sender<AppEvent>,
) -> Option<Engine> {
    let output = OutputConfig { device: config.device().map(str::to_owned), ..Default::default() };
    let open = || {
        let tx = tx.clone();
        Engine::start(&output, move |event| {
            let _ = tx.send(AppEvent::Player(PlayerEvent::Engine(event)));
        })
    };
    #[cfg(unix)]
    let result = match &start.serve {
        Some((listener, _)) if start.wait_for_output => {
            wait_for_output(open, || listener.client_waiting(engine::OUTPUT_RETRY))
        }
        _ => open(),
    };
    #[cfg(not(unix))]
    let result = open();
    let engine = result.inspect_err(|err| tracing::error!("playback unavailable: {err:#}")).ok()?;
    engine.set_replaygain(crate::settings::replaygain(&config.replaygain));
    Some(engine)
}

#[cfg(unix)]
fn wait_for_output<T>(
    mut open: impl FnMut() -> Result<T, engine::Error>,
    mut client_waiting: impl FnMut() -> bool,
) -> Result<T, engine::Error> {
    let mut result = open();
    if let Err(err) = &result {
        tracing::warn!("waiting for audio output: {err}");
    }
    while result.is_err() {
        let client = client_waiting();
        result = open();
        if client {
            break;
        }
    }
    result
}

fn start_playback(
    cache: Option<playback::cache::Cache>,
    store: &Store,
    saved: Restore,
    providers: Providers,
    engine: Option<Engine>,
    runtime: &Runtime,
    tx: &mpsc::Sender<AppEvent>,
) -> Session {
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
        .map(Source::audio)
        .collect();
    sources.sort_by_key(|s| (s.id() != store::LOCAL_PROVIDER, s.id()));
    match crate::http::client() {
        Ok(client) => sources.push(Source::service(
            lrclib::ID,
            lrclib::NAME,
            Arc::new(lrclib::Lrclib::new(client)),
        )),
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

mod dispatch;
use dispatch::{Left, Services, event_loop};
pub use dispatch::{Lifetime, Restart};

/// Returns the terminals that opened too late to be shown anything.
fn drain(
    commands: &mut Commands,
    session: &mut Session,
    store: &StoreHandle,
    tx: &Sender<AppEvent>,
    rx: &Receiver<AppEvent>,
) -> Vec<Sender<ToTerminal>> {
    let mut late = Vec::new();
    commands.cancel_start();
    loop {
        commands.dispatch(session, store, tx, Instant::now());
        if !commands.busy() {
            break;
        }
        while let Ok(event) = rx.recv() {
            match event {
                AppEvent::Stored(reply) => {
                    if let Err(err) = commands.complete(*reply, session, Instant::now()).result {
                        tracing::warn!("store command failed during shutdown: {err:#}");
                    }
                    break;
                }
                AppEvent::Opened(opened) => late.push(opened.terminal),
                _ => {}
            }
        }
    }
    late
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
    use crate::cover::Cover;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use provider::TrackRef;
    use ratatui::layout::Size;
    use store::playlists;
    use store::refs::Total;
    use ui::Ui;

    const SIZE: Size = Size::new(80, 24);

    #[cfg(unix)]
    #[test]
    fn output_wait_retries_until_success_or_one_last_attempt_for_a_client() {
        let failed = || Err::<(), _>(engine::Error::Output(String::new()));
        let mut attempts = [failed(), failed(), Ok(())].into_iter();
        wait_for_output(|| attempts.next().unwrap(), || false).unwrap();

        let mut attempts = [failed(), failed()].into_iter();
        assert!(wait_for_output(|| attempts.next().unwrap(), || true).is_err());
        assert_eq!(attempts.len(), 0);
    }

    /// A terminal that takes every frame at once.
    pub(super) fn front<'a>(
        (id, ui): (FrontId, Ui),
        lookup: &Lookup,
        tx: &'a Sender<AppEvent>,
        mut draw: impl FnMut(&mut Ui, &ui::View) -> Result<()> + 'a,
    ) -> Front<'a> {
        let draw = Box::new(move |ui: &mut Ui, view: &ui::View, _: &mut Cover, _| {
            draw(ui, view)?;
            Ok(tx.send(AppEvent::Front(id, FrontEvent::Terminal(ToCore::Drawn)))?)
        });
        Front::new((id, SIZE), ui, Cover::default(), lookup.queries(id), draw)
    }

    pub(super) fn services<'a>(
        lookup: &'a Lookup,
        (workers, left): &'a mut (Vec<Worker>, Left),
        runtime: &Runtime,
    ) -> Services<'a> {
        let config = Config::default();
        let runtime = runtime.handle().clone();
        let openings = Openings::new(&config, None, Default::default(), Vec::new(), None, runtime);
        let artwork = Artwork::default();
        Services {
            lookup,
            openings,
            workers,
            left,
            lifetime: Lifetime::OwnTerminal,
            watch: None,
            lyrics: None,
            artwork,
            media: None,
        }
    }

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
            providers.clone(),
            runtime.handle().clone(),
            tx.clone(),
        )?;
        let ui = Ui::new(ui::startup(&config), None, provider::profiles(&providers));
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
        let draw = |ui: &mut Ui, view: &ui::View| {
            assert!(!ui.animating(view));
            let buffering = view.playback.as_ref().unwrap().buffering;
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
            Ok(())
        };
        event_loop(
            vec![front((FrontId::next(), ui), &lookup, &tx, draw)],
            (config, dir.path()),
            (&tx, &rx),
            &mut session,
            (&library, &store.handle(), &mut Commands::default()),
            services(&lookup, &mut Default::default(), &runtime),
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
            providers.clone(),
            runtime.handle().clone(),
            tx.clone(),
        )?;
        let ui = Ui::new(ui::startup(&config), None, provider::profiles(&providers));
        let player = Player::new(
            None,
            providers.clone(),
            runtime.handle().clone(),
            Arc::new(|_| panic!()),
            fastrand::Rng::new(),
        );
        let mut session = Session::restore(player, store.handle())?;
        let volume = session.volume();
        let started = Instant::now();
        let other = Ui::new(ui::startup(&config), None, provider::profiles(&providers));
        let (id, other_id) = (FrontId::next(), FrontId::next());
        let to = |id, message| {
            tx.send(AppEvent::Front(id, FrontEvent::Terminal(message))).unwrap();
        };
        let wider = Size::new(100, 30);
        // Of a terminal that left.
        to(FrontId::next(), ToCore::Closed);
        to(id, ToCore::Resize { size: wider, cell: None });
        to(id, ToCore::Input(ui::Input::Key(KeyCode::Char('-').into())));
        let mut drawn = Vec::new();
        let draw = Box::new(|_: &mut Ui, view: &ui::View, _: &mut Cover, repaint: Option<_>| {
            drawn.push((repaint, view.playback.as_ref().unwrap().volume != volume));
            if repaint == Some(wider) {
                to(id, ToCore::Closed);
                to(other_id, ToCore::Closed);
            }
            Ok(())
        });
        let watch = |_: &mut Ui, view: &ui::View| {
            assert!(started.elapsed() < TEST_WAIT);
            if view.playback.as_ref().unwrap().volume != volume {
                to(id, ToCore::Drawn);
            }
            Ok(())
        };
        let result = event_loop(
            vec![
                Front::new((id, SIZE), ui, Cover::default(), lookup.queries(id), draw),
                front((other_id, other), &lookup, &tx, watch),
            ],
            (config, dir.path()),
            (&tx, &rx),
            &mut session,
            (&library, &store.handle(), &mut Commands::default()),
            services(&lookup, &mut Default::default(), &runtime),
        );
        assert!(matches!(result, Ok(QuitReason::TerminalClosed)));
        assert_eq!(drawn, [(Some(SIZE), false), (Some(wider), true)]);
        library.stop();
        drop(lookup);
        worker.join_for_test();
        reader.join_for_test();
        drop(session.shutdown());
        store.close();
        Ok(())
    }

    #[test]
    fn media_controls_work_and_are_saved_without_a_terminal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join(crate::consts::DB_FILE_NAME);
        let conn = store::open(&db)?;
        let config = Config::default();
        let (tx, rx) = mpsc::channel();
        let (store, library, worker) = start_library(conn, &db, &config.library, tx.clone())?;
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let (lookup, reader) = Lookup::spawn(
            store::open_reader(&db)?,
            Providers::default(),
            runtime.handle().clone(),
            tx.clone(),
        )?;
        let player = || {
            let feed = Arc::new(|_| panic!());
            let handle = runtime.handle().clone();
            Player::new(None, Providers::default(), handle, feed, fastrand::Rng::new())
        };
        let mut session = Session::restore(player(), store.handle())?;
        assert!(!session.shuffle());
        let request = crate::media::Request::Control(crate::action::Playback::SetShuffle(true));
        tx.send(AppEvent::Media(request)).unwrap();
        tx.send(AppEvent::Quit(QuitReason::Signal("test"))).unwrap();
        event_loop(
            Vec::new(),
            (config, dir.path()),
            (&tx, &rx),
            &mut session,
            (&library, &store.handle(), &mut Commands::default()),
            services(&lookup, &mut Default::default(), &runtime),
        )?;
        library.stop();
        drop(lookup);
        worker.join_for_test();
        reader.join_for_test();
        drop(session.shutdown());
        assert!(Session::restore(player(), store.handle())?.shuffle());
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
        let config = Config::default();
        let (tx, rx) = mpsc::channel();
        let (store, library, worker) = start_library(conn, &db, &config.library, tx.clone())?;
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let player = Player::new(
            None,
            Providers::default(),
            runtime.handle().clone(),
            Arc::new(|_| panic!()),
            fastrand::Rng::new(),
        );
        let mut session = Session::restore(player, store.handle())?;
        let mut commands = Commands::default();
        let track = TrackRef { provider: "remote".into(), id: "song".into() };
        for ms in [100, 200, 300, 400] {
            let cmd = ui::action::Command::Lyrics(track.clone(), store::lyrics::Edit::Offset(ms));
            commands.run(None, cmd, &mut session, &library);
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
        let list = playlists::favorites(&conn)?;
        let track = |id: &str| TrackRef { provider: "remote".into(), id: id.into() };
        playlists::add(
            &mut conn,
            list,
            &[(track("a"), None), (track("b"), None), (track("c"), None)],
        )?;
        let local: Arc<dyn Provider> = Arc::new(LocalProvider::new(store::open_reader(&db)?));
        let providers = Providers::from([(local.id(), local.clone())]);
        let config = Config::default();
        let summaries = playlists::summaries(&conn)?;
        let entries = playlists::entries(&conn, list)?;

        let (tx, rx) = mpsc::channel();
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let (lookup, reader) = Lookup::spawn(
            store::open_reader(&db)?,
            providers.clone(),
            runtime.handle().clone(),
            tx.clone(),
        )?;
        let id = FrontId::next();
        let mut keys = [
            KeyCode::Char('4').into(),
            KeyCode::Tab.into(),
            KeyEvent::new(KeyCode::Char('J'), KeyModifiers::SHIFT),
            KeyCode::Down.into(),
            KeyEvent::new(KeyCode::Char('K'), KeyModifiers::SHIFT),
        ]
        .into_iter();
        let (store, library, thread) = start_library(conn, &db, &config.library, tx.clone())?;
        let mut ui = Ui::new(ui::startup(&config), None, provider::profiles(&providers));
        let now = Instant::now();
        ui.playlists_listed(0, Some(summaries), now);
        ui.entries_read(0, list, crate::reader::EntriesRead::Found(entries, Total::default()), now);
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
        session.play_playlist(list, None)?;
        let (release, gate) = mpsc::channel();
        let (ready, blocked) = mpsc::channel();
        store.handle().submit(move |_| {
            ready.send(()).unwrap();
            let _ = gate.recv_timeout(TEST_WAIT);
        })?;
        blocked.recv_timeout(TEST_WAIT)?;
        let mut draws = 0;
        let draw = |ui: &mut Ui, _: &ui::View| {
            draws += 1;
            // The next loop tick must expire this notice even with a write in flight.
            let expired = Instant::now() - Duration::from_secs(60);
            ui.notify("expired".into(), Tone::Plain, expired);
            Ok(tx.send(match keys.next() {
                Some(key) => {
                    AppEvent::Front(id, FrontEvent::Terminal(ToCore::Input(ui::Input::Key(key))))
                }
                None => AppEvent::Quit(QuitReason::Signal("test")),
            })?)
        };
        let result = event_loop(
            vec![front((id, ui), &lookup, &tx, draw)],
            (Config::default(), dir.path()),
            (&tx, &rx),
            &mut session,
            (&library, &store.handle(), &mut commands),
            services(&lookup, &mut Default::default(), &runtime),
        );
        assert!(commands.busy());
        assert!(draws >= 6);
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
        let entries = playlists::entries(&db, list)?;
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
