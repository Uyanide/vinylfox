use super::*;
use anyhow::{Context, ensure};
use futures_util::StreamExt;
use queue::EntryId;
use std::collections::HashMap;
use store::playlists::Entry;
use tokio::time::{sleep, timeout};
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Proxy};

const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(5);

async fn connect(bus: &Connection, pid: u32) -> Result<Proxy<'_>> {
    let name = format!("org.mpris.MediaPlayer2.{}.instance{pid}", crate::consts::APP_NAME);
    let proxy = Proxy::new(bus, name, PATH, PLAYER).await?;
    while bus
        .call_method(
            Some(proxy.destination().clone()),
            PATH,
            Some("org.freedesktop.DBus.Peer"),
            "Ping",
            &(),
        )
        .await
        .is_err()
    {
        sleep(POLL).await;
    }
    Ok(proxy)
}

async fn client(pid: u32) -> Result<()> {
    let bus = Connection::session().await?;
    let player = connect(&bus, pid).await?;
    // A second instance's service coexists under its own name.
    connect(&bus, pid + 1).await?;
    let metadata = async || player.get_property::<HashMap<String, OwnedVariant>>("Metadata").await;
    let status = async || player.get_property::<String>("PlaybackStatus").await;
    let first = loop {
        let fields = metadata().await?;
        if let Some(url) = fields.get("mpris:artUrl")
            && fields.contains_key("mpris:length")
            && fields.contains_key("xesam:title")
        {
            let url = <&str>::try_from(url)?;
            ensure!(url.contains("%20%23") && url.contains("%E9%9B%AA"));
            ensure!(url::Url::parse(url)?.to_file_path().unwrap().is_file());
            break OwnedObjectPath::try_from(fields["mpris:trackid"].clone())?;
        }
        sleep(POLL).await;
    };
    ensure!(status().await? == "Playing");
    player.call::<_, _, ()>("PlayPause", &()).await?;
    while status().await? != "Paused" {
        sleep(POLL).await;
    }
    player.call::<_, _, ()>("Next", &()).await?;
    let next = loop {
        let id = OwnedObjectPath::try_from(metadata().await?["mpris:trackid"].clone())?;
        if id != first && status().await? == "Playing" {
            break id;
        }
        sleep(POLL).await;
    };
    ensure!(!player.get_property::<bool>("CanGoNext").await?);
    player.call::<_, _, ()>("Pause", &()).await?;
    while status().await? != "Paused" {
        sleep(POLL).await;
    }
    let mut jumps = player.receive_signal("Seeked").await?;
    // A relative seek past the last entry follows Next, which is unavailable here.
    player.call::<_, _, ()>("Seek", &(1_000_000i64,)).await?;
    for (id, us) in [(&first, 300_000i64), (&next, 1_000_000), (&next, 400_000)] {
        player.call::<_, _, ()>("SetPosition", &(id, us)).await?;
    }
    let signal = jumps.next().await.context("missing Seeked")?;
    let at: i64 = signal.body().deserialize()?;
    ensure!(at.abs_diff(400_000) < 1000, "seek landed at {at}");
    player.set_property("Volume", 1.5f64).await?;
    player.set_property("Shuffle", true).await?;
    player.set_property("LoopStatus", "Track").await?;
    while player.get_property::<String>("LoopStatus").await? != "Track" {
        sleep(POLL).await;
    }
    ensure!(player.get_property::<bool>("Shuffle").await?);
    ensure!(player.get_property::<f64>("Volume").await? == 1.0);
    player.call::<_, _, ()>("Play", &()).await?;
    let signal = jumps.next().await.context("missing repeat jump")?;
    let restart: i64 = signal.body().deserialize()?;
    ensure!((0..80_000).contains(&restart), "repeat landed at {restart}");
    ensure!(OwnedObjectPath::try_from(metadata().await?["mpris:trackid"].clone())? == next);
    let root =
        Proxy::new(&bus, player.destination().clone(), PATH, "org.mpris.MediaPlayer2").await?;
    root.call::<_, _, ()>("Quit", &()).await?;
    Ok(())
}

#[test]
#[ignore = "requires an isolated session bus"]
fn mpris_round_trip() -> Result<()> {
    let dir = tempfile::Builder::new().prefix("media #雪").tempdir()?;
    let db = dir.path().join(crate::consts::DB_FILE_NAME);
    let root = dir.path().join("music");
    std::fs::create_dir(&root)?;
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/fixtures/cover.mp3"),
        root.join("song.mp3"),
    )?;
    let mut conn = store::open(&db)?;
    let config = Config::default();
    let (library, _task) = Library::prepare(
        &mut conn,
        &db,
        &crate::settings::library_settings(&config.library),
        |_| true,
    )?;
    let store = Store::spawn(conn)?;
    library::sync(&store.handle(), &[root], &[], &AtomicBool::new(false))?;
    let id = store
        .handle()
        .call(|db| db.query_row("SELECT id FROM tracks", [], |row| row.get::<_, i64>(0)))??;
    let local: Arc<dyn Provider> = Arc::new(LocalProvider::new(store::open_reader(&db)?));
    let providers = Providers::from([(local.id(), local)]);
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let handle = runtime.handle();
    let (tx, rx) = mpsc::channel();
    let sink = tx.clone();
    let (engine, mut output) = Engine::with_test_output(44_100, move |event| {
        let _ = sink.send(AppEvent::Player(PlayerEvent::Engine(event)));
    })?;
    let sink = tx.clone();
    let feed = Arc::new(move |event| {
        let _ = sink.send(AppEvent::Player(event));
    });
    let player = Player::new(engine, providers.clone(), handle.clone(), feed, fastrand::Rng::new());
    let mut session = Session::restore(player, store.handle())?;
    let entries = (1..=2)
        .map(|i| Entry { id: EntryId(i), track: store::refs::local(id), info: None })
        .collect();
    session.play_snapshot(entries, None);
    let mut ui = Ui::new(&config, None, &providers);
    let (lookup, reader) = Lookup::spawn(
        store::open_reader(&db)?,
        player::provider_names(&providers),
        handle.clone(),
        tx.clone(),
    )?;
    let caps = terminal::probe::Capabilities {
        picker: ratatui_image::picker::Picker::halfblocks(),
        canvas: ui::Canvas::default(),
        colors: terminal::probe::ColorDepth::Truecolor,
    };
    let (cover, worker) =
        Cover::spawn(Some(dir.path()), caps, providers, handle.clone(), tx.clone())?;
    let pid = std::process::id();
    let mut media =
        crate::media::Publisher::start(pid, handle, tx.clone()).context("no backend")?;
    let _second = crate::media::Publisher::start(pid + 1, handle, tx.clone());
    let done = tx.clone();
    let test = runtime.spawn(async move {
        let result = timeout(WAIT, tokio::spawn(client(pid))).await;
        let _ = done.send(AppEvent::Quit(QuitReason::Signal("test")));
        result
    });
    let mut crossed = false;
    let reason = event_loop(
        |_, view, _, _| {
            let player = view.session.unwrap().player();
            // The fixture lasts 600 ms. Cross the boundary from 400 ms once its repeat is ready.
            if !crossed
                && player.queue().repeat() == queue::Repeat::One
                && player.is_running()
                && !player.resolving()
            {
                output.render(10_000);
                crossed = true;
            } else {
                output.render(64);
            }
            Ok(())
        },
        &mut ui,
        (config, dir.path()),
        (&tx, &rx),
        &mut session,
        (&library, &store.handle(), &mut Commands::default()),
        (&lookup, None, cover, Some(&mut media)),
    )?;
    let response = runtime.block_on(test)?.context("D-Bus client timed out")?;
    response??;
    ensure!(matches!(reason, QuitReason::MediaControls));
    drop(lookup);
    let deadline = Instant::now() + THREAD_JOIN_TIMEOUT;
    reader.finish(deadline);
    worker.finish(deadline);
    drop(session.shutdown());
    store.close();
    Ok(())
}
