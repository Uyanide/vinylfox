use super::{Outcome, Ui, View};
use crate::search::Request;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use library::{catalog::Catalog, local::LocalProvider};
use provider::{
    BoxFuture, Collection, Error, Playback, Provider, Providers, SearchKind as Kind, SearchTrack,
    TrackInfo, TrackRef,
};
use ratatui::{Terminal, backend::TestBackend};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use store::{
    Store,
    playlists::{self, PlaylistId},
};

#[derive(Default)]
pub(super) struct Mock {
    pub(super) public: bool,
    pub(super) account: std::sync::Mutex<Option<provider::Account>>,
    pub(super) epoch: std::sync::atomic::AtomicU64,
    pub(super) kinds: Option<&'static [Kind]>,
    pub(super) failed: AtomicBool,
    pub(super) opened: AtomicBool,
    pub(super) paged: AtomicBool,
}

impl Provider for Mock {
    fn id(&self) -> &'static str {
        "mock"
    }
    fn name(&self) -> &'static str {
        "Cloud"
    }
    fn browse(&self) -> Option<&dyn provider::Browse> {
        Some(self)
    }
    fn auth(&self) -> Option<&dyn provider::Auth> {
        Some(self)
    }
    fn library(&self) -> Option<&dyn provider::Library> {
        Some(self)
    }
    fn search(&self) -> Option<&dyn provider::Search> {
        Some(self)
    }
    fn resolve<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Playback, Error>> {
        Box::pin(async {
            Ok(Playback::Engine(provider::Source {
                input: provider::Input::File(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../app/tests/fixtures/audio/flac16.flac"),
                ),
                segment: None,
                gain: Default::default(),
            }))
        })
    }
}

pub(super) fn track(i: usize) -> SearchTrack {
    SearchTrack {
        playable: true,
        track: TrackRef { provider: "mock".into(), id: i.to_string() },
        info: Some(TrackInfo { title: Some(format!("Song{i}")), ..Default::default() }),
    }
}

pub(super) struct Fixture {
    pub(super) config: config::Config,
    pub(super) ui: Ui,
    pub(super) runtime: tokio::runtime::Runtime,
    pub(super) providers: Providers,
    pub(super) store: Store,
    pub(super) playlist: PlaylistId,
    pub(super) now: Instant,
    _dir: tempfile::TempDir,
}

impl Fixture {
    pub(super) fn new(remote: bool) -> Self {
        Self::with_mock(remote.then(Mock::default))
    }

    pub(super) fn with_mock(remote: Option<Mock>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("store.db");
        let mut conn = store::open(&db).unwrap();
        conn.execute_batch(
            "INSERT INTO roots VALUES(1,x'2f');
            INSERT INTO artists VALUES(1,'Ab Singer','ab singer'),(2,'Ac Credits','ac credits');
            INSERT INTO albums VALUES(1,'Ab Album',x'01'),(2,'Ac Album',x'02');
            INSERT INTO album_artists VALUES(1,0,2);
            INSERT INTO tracks(id,root_id,path,size,mtime_ns,status,title,album_id) VALUES
              (1,1,x'2f31',1,0,0,'Ab Live',1),(2,1,x'2f32',1,0,0,'Ab',1),(3,1,x'2f33',1,0,0,'Ac',2);
            INSERT INTO track_artists VALUES(1,0,1),(2,0,1);",
        )
        .unwrap();
        for (id, file) in [(1, "flac16.flac"), (2, "flac24.flac"), (3, "pcm.wav")] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../app/tests/fixtures/audio")
                .join(file);
            conn.execute(
                "UPDATE tracks SET path=? WHERE id=?",
                (store::path::path_blob(&path).unwrap(), id),
            )
            .unwrap();
        }
        let playlist = playlists::create(&mut conn, "Ab Mix", None).unwrap();
        playlists::create(&mut conn, "Ac Mix", Some(&Default::default())).unwrap();
        let (index, catalog) = Catalog::load(&conn).unwrap();
        let lists = playlists::summaries(&conn).unwrap();
        let local: Arc<dyn Provider> =
            Arc::new(LocalProvider::new(store::open_reader(&db).unwrap()));
        let mut providers = Providers::from([(local.id(), local)]);
        if let Some(mock) = remote {
            providers.insert("mock", Arc::new(mock));
        }
        let mut ui =
            Ui::new(crate::startup(&Default::default()), None, provider::profiles(&providers));
        ui.set_index(Arc::new(index));
        ui.set_catalog(Arc::new(catalog));
        ui.playlists_listed(0, Some(lists), Instant::now());
        let runtime =
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).build().unwrap();
        Self {
            config: Default::default(),
            ui,
            runtime,
            providers,
            store: Store::spawn(conn).unwrap(),
            playlist,
            now: Instant::now(),
            _dir: dir,
        }
    }

    pub(super) fn key(&mut self, code: KeyCode) -> Outcome {
        self.ui.key(KeyEvent::new(code, KeyModifiers::NONE), &empty(&self.config), self.now)
    }

    pub(super) fn finish(&mut self) {
        self.ui.tick(self.now);
        let requests = self.ui.search_requests(self.now);
        self.deliver(requests);
    }

    /// Runs `requests` and hands their replies to the page.
    pub(super) fn deliver(&mut self, requests: Vec<Request>) {
        assert!(!requests.is_empty());
        for request in requests {
            let reply = self.answer(request);
            self.ui.searched(reply, self.now);
        }
        self.now += Duration::from_secs(10);
        self.ui.tick(self.now);
    }

    pub(super) fn answer(&self, request: Request) -> crate::search::Reply {
        use crate::search::{Destination, Reply};
        match request {
            Request::Local { index, query, seq } => {
                Reply::Local { seq, hits: index.search(&query) }
            }
            Request::Auth { provider, action, seq } => {
                let auth = self.providers[provider].auth().unwrap();
                let future = auth.act(action);
                let epoch = auth.epoch();
                Reply::Auth { provider, epoch, seq, result: self.runtime.block_on(future) }
            }
            Request::Remote { provider, epoch, seq, job } => Reply::Remote {
                provider,
                destination: Destination::of(&job),
                epoch,
                seq,
                result: self.runtime.block_on(job.fetch(self.providers[provider].as_ref())),
            },
        }
    }

    pub(super) fn draw(&mut self, width: u16, height: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|frame| {
            self.ui.draw(frame, &empty(&self.config), |_, _, _| ());
        })
        .unwrap();
        let buf = term.backend().buffer();
        (0..height)
            .map(|y| {
                let mut line = String::new();
                let mut x = 0;
                while x < width {
                    let symbol = buf[(x, y)].symbol();
                    line.push_str(symbol);
                    x += crate::views::text::width(symbol).max(1) as u16;
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}
pub(super) fn empty(config: &config::Config) -> View<'_> {
    View {
        config,
        config_file: Path::new(""),
        playback: None,
        details: None,
        clock: Default::default(),
        lyrics: None,
        lyric_state: None,
        rows: None,
        total: None,
        cover: Default::default(),
    }
}

impl provider::Auth for Mock {
    fn account(&self) -> provider::Account {
        self.account.lock().unwrap().clone().unwrap_or(provider::Account::SignedOut)
    }
    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }
    fn restore(&self, _: Box<dyn provider::Credentials>) -> std::io::Result<()> {
        Ok(())
    }
    fn act(&self, action: provider::AuthAction) -> BoxFuture<'static, Result<(), Error>> {
        use provider::{Account::*, AuthAction::*};
        *self.account.lock().unwrap() = Some(match action {
            Start => SigningIn(provider::Prompt::Qr {
                modules: vec![vec![true, false], vec![false, true]],
                scanned: false,
                paste: true,
            }),
            Cancel => SignedOut,
            Paste(token) if token == "pending" => SigningIn(provider::Prompt::Waiting),
            Paste(token) => {
                assert_eq!(token, "secret");
                self.epoch.fetch_add(1, Ordering::SeqCst);
                SignedIn("Listener".into())
            }
            SignOut => {
                self.epoch.fetch_add(1, Ordering::SeqCst);
                SignedOut
            }
        });
        Box::pin(async { Ok(()) })
    }
}
impl provider::Library for Mock {
    fn collections(&self) -> BoxFuture<'_, Result<Vec<provider::SavedCollection>, Error>> {
        Box::pin(async move {
            if !self.public
                && !matches!(provider::Auth::account(self), provider::Account::SignedIn(_))
            {
                return Err(Error::SignInRequired);
            }
            Ok(vec![
                provider::SavedCollection {
                    collection: Collection::Custom("drive".into()),
                    name: "Drive".into(),
                    count: None,
                    liked: false,
                },
                provider::SavedCollection {
                    collection: Collection::Playlist("liked".into()),
                    name: "Liked".into(),
                    count: Some(1),
                    liked: true,
                },
            ])
        })
    }
    fn tracks<'a>(
        &'a self,
        list: &'a Collection,
    ) -> BoxFuture<'a, Result<Vec<SearchTrack>, Error>> {
        Box::pin(async move {
            assert_eq!(list, &Collection::Playlist("liked".into()));
            Ok(vec![track(42)])
        })
    }
}
