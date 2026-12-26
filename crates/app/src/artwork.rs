//! The original artwork of the current and the next track, for the terminals to show and for the
//! OS's media controls, which need it with no terminal around.

use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::Sender,
    },
};

use provider::{ArtworkSource, Providers, TrackRef};
use tokio::{
    runtime::Handle,
    sync::watch,
    task::{JoinSet, spawn_blocking},
};

use crate::{
    consts::COVER_DIR_NAME,
    event::AppEvent,
    model::{Target, Targets},
};

/// The side in pixels to ask for while no terminal says what it can show.
const DEFAULT_SIDE: u32 = 640;

/// What was found for one target.
#[derive(Clone, Debug)]
pub struct Art {
    pub target: Target,
    pub loaded: Loaded,
}

/// Artwork as its source serves it; clones share the bytes.
#[derive(Clone, Debug, Default)]
pub struct Loaded {
    /// Unique to the bytes; tells a new artwork from the same one read again.
    pub generation: u64,
    /// `None` when the track has none.
    pub bytes: Option<Arc<[u8]>>,
}

impl Loaded {
    pub fn new(bytes: Option<Vec<u8>>) -> Self {
        static GENERATIONS: AtomicU64 = AtomicU64::new(1);
        let generation = GENERATIONS.fetch_add(1, Ordering::Relaxed);
        Self { generation, bytes: bytes.map(Into::into) }
    }

    /// The artwork `bytes` hold: this one when they are the same.
    fn of(&self, bytes: Option<Vec<u8>>) -> Self {
        if self.bytes.as_deref() == bytes.as_deref() { self.clone() } else { Self::new(bytes) }
    }
}

/// The artwork playback is at.
#[derive(Clone, Default)]
pub struct Arts {
    pub targets: Targets,
    /// The current track's, which an earlier read of the same track stands in for.
    pub current: Option<Art>,
    pub next: Option<Art>,
}

#[derive(Debug)]
pub struct Reply {
    art: Art,
    location: Option<Location>,
}

#[derive(Clone)]
struct Request {
    seq: u64,
    targets: Targets,
    side: u32,
}

#[derive(Default)]
pub struct Artwork {
    arts: Arts,
    location: Option<Location>,
    /// Holds the latest request only.
    jobs: Option<watch::Sender<Request>>,
    side: Option<u32>,
    /// Aborted on drop.
    _task: JoinSet<()>,
}

impl Artwork {
    /// With `export`, the data dir, the current artwork is also kept where media controls
    /// can point the OS to it.
    pub fn spawn(
        export: Option<&Path>,
        disk: Option<playback::cache::Cache>,
        providers: Providers,
        runtime: &Handle,
        tx: Sender<AppEvent>,
    ) -> Self {
        let first = Request { seq: 0, targets: Targets::default(), side: DEFAULT_SIDE };
        let (jobs, requests) = watch::channel(first);
        let fetcher = Fetcher { providers, disk, side: DEFAULT_SIDE, runtime: runtime.clone() };
        let export = export.map(Path::to_owned);
        let read = async move {
            let export = match export {
                Some(dir) => spawn_blocking(move || Export::new(&dir)).await.ok(),
                None => None,
            };
            Reader { requests, fetcher, export, tx, current: Loaded::default(), ahead: None }
                .run()
                .await;
        };
        let mut task = JoinSet::new();
        task.spawn_on(read, runtime);
        Self { jobs: Some(jobs), _task: task, ..Self::default() }
    }

    /// Reads what `targets` name, for terminals showing up to `side` pixels.
    pub fn follow(&mut self, targets: &Targets, side: Option<u32>) {
        let wanted = &self.arts.targets;
        if wanted.current == targets.current && wanted.next == targets.next && side == self.side {
            return;
        }
        let next = self.arts.next.take();
        if targets.current != wanted.current
            && let Some(ready) =
                next.as_ref().filter(|a| Some(&a.target) == targets.current.as_ref())
        {
            self.arts.current = Some(ready.clone());
            self.location = None;
        } else if wanted.track() != targets.track() {
            // A new read of the same track replaces the artwork once it is there.
            self.arts.current = None;
            self.location = None;
        }
        self.arts.next = next.filter(|art| Some(&art.target) == targets.next.as_ref());
        self.arts.targets = targets.clone();
        self.side = side;
        if let Some(jobs) = &self.jobs {
            jobs.send_modify(|request| {
                request.seq += 1;
                request.targets = targets.clone();
                request.side = side.unwrap_or(DEFAULT_SIDE);
            });
        }
    }

    pub fn receive(&mut self, reply: Reply) {
        if self.arts.targets.current.as_ref() == Some(&reply.art.target) {
            self.arts.current = Some(reply.art);
            self.location = reply.location;
        }
    }

    pub fn receive_next(&mut self, art: Art) {
        if self.arts.targets.next.as_ref() == Some(&art.target) {
            self.arts.next = Some(art);
        }
    }

    pub fn arts(&self) -> &Arts {
        &self.arts
    }

    /// Where the current artwork can be read from outside, once it is exported.
    pub fn location(&self) -> Option<&Location> {
        self.location.as_ref()
    }
}

/// Reads artwork bytes in tasks of their own, so what is waited for can change meanwhile.
struct Fetcher {
    providers: Providers,
    disk: Option<playback::cache::Cache>,
    side: u32,
    runtime: Handle,
}

/// One running fetch, aborted on drop.
type Fetch = JoinSet<Option<Vec<u8>>>;

impl Fetcher {
    fn fetch(&self, track: &TrackRef) -> Fetch {
        let (providers, disk) = (self.providers.clone(), self.disk.clone());
        let (side, track) = (self.side, track.clone());
        let mut fetch = JoinSet::new();
        let load = async move { artwork(&providers, disk.as_ref(), &track, side).await };
        fetch.spawn_on(load, &self.runtime);
        fetch
    }
}

async fn fetched(fetch: &mut Fetch) -> Option<Vec<u8>> {
    fetch.join_next().await.and_then(Result::ok).flatten()
}

async fn artwork(
    providers: &Providers,
    disk: Option<&playback::cache::Cache>,
    track: &TrackRef,
    side: u32,
) -> Option<Vec<u8>> {
    let p = providers.get(track.provider.as_str())?;
    let art = p.artwork()?;
    let reuse = disk.filter(|_| art.disk_reuse(&track.id));
    if let Some(cache) = reuse {
        let cache = cache.clone();
        let id = track.clone();
        if let Ok(Some(bytes)) = tokio::task::spawn_blocking(move || cache.artwork(&id)).await {
            return Some(bytes);
        }
    }
    let bytes = match provider::for_account(p.as_ref(), art.get(&track.id, side)).await {
        Ok(Some(ArtworkSource::Bytes(bytes))) => Some(bytes),
        Ok(Some(ArtworkSource::Url(url))) => disk?.fetch_artwork(&url).await,
        Ok(None) => None,
        Err(err) => {
            tracing::warn!(?track, %err, "cannot read artwork");
            None
        }
    }?;
    match reuse {
        Some(cache) => cache.cache_artwork(track, bytes).await,
        None => Some(bytes),
    }
}

/// The next track's artwork on its way.
struct Ahead {
    target: Target,
    stage: Stage,
}

enum Stage {
    Fetching(Fetch),
    Loaded(Loaded),
    /// Nothing came; asked again once the track is current.
    Missing,
}

impl Ahead {
    /// Never ends while there is nothing to wait for.
    async fn fetched(ahead: &mut Option<Self>) -> Option<Vec<u8>> {
        match ahead {
            Some(Self { stage: Stage::Fetching(fetch), .. }) => fetched(fetch).await,
            _ => std::future::pending().await,
        }
    }
}

/// Follows the newest request. The next track's artwork is asked for once the current one's is
/// there, so it never competes with it.
struct Reader {
    requests: watch::Receiver<Request>,
    fetcher: Fetcher,
    export: Option<Export>,
    tx: Sender<AppEvent>,
    current: Loaded,
    ahead: Option<Ahead>,
}

/// Ends the reader: the main thread or the runtime is going.
struct Closed;

impl Reader {
    async fn run(mut self) {
        let mut seq = 0;
        let mut current = None;
        while self.turn(&mut seq, &mut current).await.is_ok() {}
    }

    async fn turn(&mut self, seq: &mut u64, current: &mut Option<Target>) -> Result<(), Closed> {
        let next = tokio::select! {
            biased;
            request = self.requests.wait_for(|r| r.seq != *seq) => {
                Ok(request.map_err(|_| Closed)?.clone())
            }
            bytes = Ahead::fetched(&mut self.ahead) => Err(bytes),
        };
        let request = match next {
            Ok(request) => request,
            Err(bytes) => return self.next_fetched(bytes),
        };
        *seq = request.seq;
        self.fetcher.side = request.side;
        if *current != request.targets.current {
            let Some(loaded) = self.load_current(&request.targets).await? else { return Ok(()) };
            self.current = loaded;
            current.clone_from(&request.targets.current);
            let location = self.exported(request.targets.track()).await?;
            if let Some(target) = current.clone() {
                let art = Art { target, loaded: self.current.clone() };
                self.send(AppEvent::Artwork(Reply { art, location }))?;
            }
        }
        if self.ahead.as_ref().map(|ahead| &ahead.target) != request.targets.next.as_ref() {
            self.ahead = request.targets.next.map(|target| {
                let stage = Stage::Fetching(self.fetcher.fetch(&target.track));
                Ahead { target, stage }
            });
        }
        Ok(())
    }

    /// `None` once another track is current.
    async fn load_current(&mut self, targets: &Targets) -> Result<Option<Loaded>, Closed> {
        let ahead = self.ahead.take_if(|a| Some(&a.target) == targets.current.as_ref());
        let mut fetch = match ahead.map(|ahead| ahead.stage) {
            Some(Stage::Loaded(loaded)) => return Ok(Some(loaded)),
            Some(Stage::Fetching(fetch)) => fetch,
            Some(Stage::Missing) | None => match &targets.current {
                Some(target) => self.fetcher.fetch(&target.track),
                None => return Ok(Some(self.current.of(None))),
            },
        };
        tokio::select! {
            biased;
            newer = self.requests.wait_for(|r| r.targets.current != targets.current) => {
                newer.map(|_| None).map_err(|_| Closed)
            }
            bytes = fetched(&mut fetch) => Ok(Some(self.current.of(bytes))),
        }
    }

    fn next_fetched(&mut self, bytes: Option<Vec<u8>>) -> Result<(), Closed> {
        let Some(ahead) = &mut self.ahead else { return Ok(()) };
        if bytes.is_none() {
            ahead.stage = Stage::Missing;
            return Ok(());
        }
        let loaded = self.current.of(bytes);
        ahead.stage = Stage::Loaded(loaded.clone());
        let target = ahead.target.clone();
        self.send(AppEvent::NextArtwork(Art { target, loaded }))
    }

    async fn exported(&mut self, track: Option<&TrackRef>) -> Result<Option<Location>, Closed> {
        let Some(mut export) = self.export.take() else { return Ok(None) };
        let (track, art) = (track.cloned(), self.current.clone());
        let (export, location) = spawn_blocking(move || {
            let location = export.location(track.as_ref(), &art);
            (export, location)
        })
        .await
        .map_err(|_| Closed)?;
        self.export = Some(export);
        Ok(location)
    }

    fn send(&self, event: AppEvent) -> Result<(), Closed> {
        self.tx.send(event).map_err(|_| Closed)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Location {
    File(PathBuf),
}

/// The current artwork as a file of its own directory, a new name per track: OS media
/// panels cache images by URL.
struct Export {
    dir: PathBuf,
    file: Option<(TrackRef, u64, tempfile::NamedTempFile)>,
}

impl Export {
    fn new(data: &Path) -> Self {
        let data = std::path::absolute(data).unwrap_or_else(|_| data.to_owned());
        let dir = data.join(COVER_DIR_NAME);
        // The data lock keeps other instances out, so whatever is here a crash left behind.
        if let Err(err) = std::fs::remove_dir_all(&dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%err, "cannot clear exported covers");
        }
        Self { dir, file: None }
    }

    fn location(&mut self, track: Option<&TrackRef>, art: &Loaded) -> Option<Location> {
        if let Some((old, generation, file)) = &self.file
            && Some(old) == track
            && *generation == art.generation
        {
            return Some(Location::File(file.path().to_owned()));
        }
        self.file = track
            .zip(art.bytes.as_deref())
            .and_then(|(track, bytes)| Some((track.clone(), art.generation, self.write(bytes)?)));
        self.file.as_ref().map(|(_, _, file)| Location::File(file.path().to_owned()))
    }

    /// The suffix names the format: readers such as SMTC go by it rather than the content.
    /// An image of no known format is not exported, as nothing could show it.
    fn write(&self, bytes: &[u8]) -> Option<tempfile::NamedTempFile> {
        let format = image::guess_format(bytes).ok()?;
        let suffix = format!(".{}", format.extensions_str().first()?);
        let written = std::fs::create_dir_all(&self.dir).and_then(|()| {
            let mut file = tempfile::Builder::new().suffix(&suffix).tempfile_in(&self.dir)?;
            file.write_all(bytes)?;
            Ok(file)
        });
        written.inspect_err(|err| tracing::warn!(%err, "cannot export cover")).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{consts::TEST_WAIT, http::fixture};
    use anyhow::Result;
    use std::{
        fs,
        sync::mpsc::{self, Receiver, RecvTimeoutError},
    };
    use tokio::runtime::Runtime;

    const RED: &[u8] = include_bytes!("../tests/fixtures/artwork/red.png");
    const BLUE: &[u8] = include_bytes!("../tests/fixtures/artwork/blue.png");

    fn runtime() -> std::io::Result<Runtime> {
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()
    }

    fn remote(id: &str) -> TrackRef {
        TrackRef { provider: "remote".into(), id: id.into() }
    }

    /// Moves on to `current` and `next`.
    fn follow(artwork: &mut Artwork, current: Option<&TrackRef>, next: Option<&TrackRef>) {
        let mut targets = artwork.arts.targets.clone();
        targets.follow(current, next);
        artwork.follow(&targets, None);
    }

    /// Takes one reply; whether it was the next track's artwork.
    fn receive(artwork: &mut Artwork, rx: &Receiver<AppEvent>) -> Result<bool> {
        match rx.recv_timeout(TEST_WAIT)? {
            AppEvent::Artwork(reply) => {
                artwork.receive(reply);
                Ok(false)
            }
            AppEvent::NextArtwork(art) => {
                artwork.receive_next(art);
                Ok(true)
            }
            _ => unreachable!(),
        }
    }

    fn bytes(art: &Option<Art>) -> Option<&[u8]> {
        art.as_ref()?.loaded.bytes.as_deref()
    }

    #[test]
    fn dropping_it_cancels_a_redirected_download() -> Result<()> {
        let (server, provider) = fixture::Server::start()?;
        let runtime = runtime()?;
        let (tx, rx) = mpsc::channel();
        let dir = tempfile::tempdir()?;
        let disk = playback::cache::Cache::new(dir.path().into(), 0, fixture::client()?);
        let providers = Providers::from([(provider.id(), provider)]);
        let mut artwork = Artwork::spawn(None, Some(disk), providers, runtime.handle(), tx);
        follow(&mut artwork, Some(&remote("1")), None);
        write!(
            server.accept()?,
            "HTTP/1.1 302 Found\r\nLocation: /image\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )?;
        let _stalled = server.accept()?;
        drop(artwork);
        assert!(matches!(rx.recv_timeout(TEST_WAIT), Err(RecvTimeoutError::Disconnected)));
        Ok(())
    }

    #[test]
    fn the_next_artwork_is_fetched_once_and_taken_over() -> Result<()> {
        let (server, provider) = fixture::Server::start()?;
        let runtime = runtime()?;
        let (tx, rx) = mpsc::channel();
        let dir = tempfile::tempdir()?;
        let disk = playback::cache::Cache::new(dir.path().into(), 1024 * 1024, fixture::client()?);
        let providers = Providers::from([(provider.id(), provider)]);
        let mut artwork = Artwork::spawn(None, Some(disk.clone()), providers, runtime.handle(), tx);
        let answer = |mut socket: std::net::TcpStream, bytes: &[u8]| {
            let head = "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length:";
            write!(socket, "{head} {}\r\n\r\n", bytes.len())?;
            socket.write_all(bytes)
        };
        let (a, b, c) = (remote("a"), remote("b"), remote("c"));
        runtime.block_on(disk.cache_artwork(&a, BLUE.to_vec()));
        follow(&mut artwork, Some(&a), Some(&b));
        answer(server.accept()?, RED)?;
        assert!(!receive(&mut artwork, &rx)?);
        let stalled = server.accept()?;

        // Current before it arrived: the same request answers.
        follow(&mut artwork, Some(&b), Some(&c));
        assert!(artwork.arts().current.is_none());
        answer(stalled, BLUE)?;
        assert!(!receive(&mut artwork, &rx)?);
        assert_eq!(bytes(&artwork.arts().current), Some(BLUE));

        answer(server.accept()?, RED)?;
        assert!(receive(&mut artwork, &rx)?);
        follow(&mut artwork, Some(&c), None);
        assert_eq!(bytes(&artwork.arts().current), Some(RED), "without waiting for a reply");
        assert!(artwork.arts().next.is_none());

        assert_eq!(disk.artwork(&a).as_deref(), Some(BLUE));
        assert!(disk.artwork(&b).is_none());
        Ok(())
    }

    #[test]
    fn a_refresh_keeps_what_is_published_until_it_is_replaced() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("music");
        fs::create_dir(&root)?;
        fs::write(root.join("track.flac"), include_bytes!("../tests/fixtures/audio/flac16.flac"))?;
        let image = root.join("cover.png");
        fs::write(&image, RED)?;
        let db = dir.path().join("store.db");
        let store = store::Store::spawn(store::open(&db)?)?;
        library::sync(&store.handle(), &[root], &[], &Default::default())?;
        let reader = store::open_reader(&db)?;
        let track =
            store::refs::local(reader.query_row("SELECT id FROM tracks", [], |r| r.get(0))?);
        let local: Arc<dyn provider::Provider> =
            Arc::new(library::local::LocalProvider::new(reader));
        let runtime = runtime()?;
        let (tx, rx) = mpsc::channel();
        let providers = Providers::from([(local.id(), local)]);
        let mut artwork = Artwork::spawn(Some(dir.path()), None, providers, runtime.handle(), tx);
        follow(&mut artwork, Some(&track), None);
        assert!(!receive(&mut artwork, &rx)?);
        let refresh = |artwork: &mut Artwork| -> Result<u64> {
            let before =
                (bytes(&artwork.arts.current).map(<[u8]>::to_vec), artwork.location.clone());
            let mut targets = artwork.arts.targets.clone();
            targets.invalidate(true);
            targets.follow(Some(&track), None);
            artwork.follow(&targets, None);
            let kept = (bytes(&artwork.arts.current).map(<[u8]>::to_vec), artwork.location.clone());
            assert_eq!(before, kept);
            receive(artwork, &rx)?;
            Ok(artwork.arts.current.as_ref().unwrap().loaded.generation)
        };
        let original = artwork.location().unwrap().clone();
        let generation = artwork.arts.current.as_ref().unwrap().loaded.generation;
        assert_eq!(refresh(&mut artwork)?, generation);
        assert_eq!(artwork.location(), Some(&original));
        fs::write(&image, BLUE)?;
        assert_ne!(refresh(&mut artwork)?, generation);
        let Location::File(path) = artwork.location().unwrap();
        assert_eq!(fs::read(path)?, BLUE);
        fs::remove_file(&image)?;
        refresh(&mut artwork)?;
        assert!(bytes(&artwork.arts.current).is_none() && artwork.location().is_none());
        store.close();
        Ok(())
    }
}
