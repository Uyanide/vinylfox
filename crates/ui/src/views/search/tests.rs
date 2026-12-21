use super::browser::{GROUP_ORDER, track_action};
use super::model::{Group, Status};
use super::*;
use crate::action::Command;
use crate::search::{Job, Response};
use playback::state::Source;
use provider::{Collection, Provider, SearchItems, SearchKind as Kind, SearchPage, SearchTrack};
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};
use store::{filter::Value, playlists::PlaylistId, refs};

use crossterm::event::{KeyEvent, KeyModifiers};
use provider::{BoxFuture, Error, Playback, TrackInfo, TrackRef};
use ratatui::{Terminal, backend::TestBackend};

use library::local::LocalProvider;

use crate::views::{Page, Ui, View};
use KeyCode::*;
use library::catalog::Catalog;
use playback::player::Player;
use playback::session::Session;
use store::{self, Store};

#[derive(Default)]
struct Mock {
    public: bool,
    account: std::sync::Mutex<Option<provider::Account>>,
    epoch: std::sync::atomic::AtomicU64,
    kinds: Option<&'static [Kind]>,
    failed: AtomicBool,
    opened: AtomicBool,
    paged: AtomicBool,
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

fn track(i: usize) -> SearchTrack {
    SearchTrack {
        playable: true,
        track: TrackRef { provider: "mock".into(), id: i.to_string() },
        info: Some(TrackInfo { title: Some(format!("Song{i}")), ..Default::default() }),
    }
}

impl provider::Search for Mock {
    fn kinds(&self) -> &[Kind] {
        self.kinds.unwrap_or(&GROUP_ORDER)
    }

    fn page<'a>(
        &'a self,
        query: &'a str,
        kind: Kind,
        offset: usize,
        limit: usize,
    ) -> BoxFuture<'a, Result<SearchPage, Error>> {
        Box::pin(async move {
            assert_eq!(limit, 30);
            if matches!(query, "empty" | "only") || (query == "wrong" && kind == Kind::Tracks) {
                let items = match kind {
                    Kind::Tracks if query != "only" => SearchItems::Tracks(vec![]),
                    Kind::Tracks => {
                        return Ok(SearchPage {
                            items: SearchItems::Tracks(
                                (offset..(offset + limit).min(32)).map(track).collect(),
                            ),
                            total: 32,
                            more: offset == 0,
                        });
                    }
                    Kind::Albums => SearchItems::Albums(vec![]),
                    Kind::Artists => SearchItems::Artists(vec![]),
                    Kind::Playlists => SearchItems::Playlists(vec![]),
                };
                return Ok(SearchPage { items, total: 0, more: false });
            }
            if query == "wrong" && kind == Kind::Albums {
                return Ok(SearchPage {
                    items: SearchItems::Tracks(vec![track(99)]),
                    total: 1,
                    more: false,
                });
            }
            assert!(matches!(query, "ab" | "wrong"));
            let items = match kind {
                Kind::Tracks => {
                    if !self.failed.swap(true, Ordering::SeqCst) {
                        return Err(Error::Transient("secret".into()));
                    }
                    assert!(offset == 0 || offset == 30);
                    if offset == 30 && !self.paged.swap(true, Ordering::SeqCst) {
                        return Ok(SearchPage {
                            items: SearchItems::Albums(vec![]),
                            total: 0,
                            more: false,
                        });
                    }
                    return Ok(SearchPage {
                        items: SearchItems::Tracks(
                            (offset..(offset + limit).min(32)).map(track).collect(),
                        ),
                        total: 32,
                        more: offset == 0,
                    });
                }
                Kind::Albums => SearchItems::Albums(vec![provider::Album {
                    id: "album".into(),
                    name: "Record".into(),
                    artists: vec!["Band".into()],
                }]),
                Kind::Artists => SearchItems::Artists(vec![provider::Artist {
                    id: "artist".into(),
                    name: "Band".into(),
                }]),
                Kind::Playlists => SearchItems::Playlists(vec![provider::Playlist {
                    id: "list".into(),
                    name: "Mix".into(),
                    creator: "DJ".into(),
                    track_count: 99999,
                }]),
            };
            Ok(SearchPage { items, total: 1, more: false })
        })
    }

    fn tracks<'a>(
        &'a self,
        list: &'a Collection,
    ) -> BoxFuture<'a, Result<Vec<SearchTrack>, Error>> {
        Box::pin(async move {
            if !self.opened.swap(true, Ordering::SeqCst) {
                return Err(Error::Unplayable("secret".into()));
            }
            let id = match list {
                Collection::Album(id) if id == "album" => 40,
                Collection::ArtistHotTracks(id) if id == "artist" => 50,
                Collection::Playlist(id) if id == "list" => 60,
                _ => panic!("wrong collection"),
            };
            Ok(vec![track(id), track(id + 1)])
        })
    }
}

struct Fixture {
    config: config::Config,
    ui: Ui,
    runtime: tokio::runtime::Runtime,
    providers: Providers,
    store: Store,
    playlist: PlaylistId,
    now: Instant,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn new(remote: bool) -> Self {
        Self::with_mock(remote.then(Mock::default))
    }

    fn with_mock(remote: Option<Mock>) -> Self {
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
        let mut ui = Ui::new(&Default::default(), None, &providers);
        ui.set_index(Arc::new(index));
        ui.set_catalog(Arc::new(catalog));
        ui.playlists_listed(0, Some(lists), Instant::now());
        let runtime =
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).build().unwrap();
        let mut this = Self {
            config: Default::default(),
            ui,
            runtime,
            providers,
            store: Store::spawn(conn).unwrap(),
            playlist,
            now: Instant::now(),
            _dir: dir,
        };
        this.key(Char('3'));
        this
    }

    fn key(&mut self, code: KeyCode) -> Outcome {
        self.ui.key(KeyEvent::new(code, KeyModifiers::NONE), &empty(&self.config), self.now)
    }

    fn switch_source(&mut self) -> Outcome {
        self.ui.key(KeyEvent::new(Char('t'), KeyModifiers::CONTROL), &empty(&self.config), self.now)
    }

    fn browse_request(&mut self) -> (u64, Job) {
        let mut requests = self.ui.search_requests(self.now);
        assert_eq!(requests.len(), 1);
        let Request::Remote { seq, job, .. } = requests.pop().unwrap() else { panic!() };
        (seq, job)
    }

    fn browse_reply(&mut self, seq: u64, result: Result<Response, Error>) {
        self.ui.searched(
            Reply::Remote {
                provider: "mock",
                destination: crate::search::Destination::Browse,
                epoch: 0,
                seq,
                result,
            },
            self.now,
        );
    }

    fn finish(&mut self) {
        self.now += LOCAL_DEBOUNCE;
        self.ui.tick(self.now);
        let requests = self.ui.search_requests(self.now);
        self.deliver(requests);
    }

    /// Runs `requests` and hands their replies to the page.
    fn deliver(&mut self, requests: Vec<Request>) {
        let (tx, rx) = mpsc::channel();
        let n = requests.len();
        assert!(n > 0);
        for request in requests {
            let tx = tx.clone();
            crate::search::run(request, self.runtime.handle(), move |reply| {
                tx.send(reply).unwrap()
            });
        }
        for _ in 0..n {
            let reply = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            self.ui.searched(reply, self.now);
        }
        self.now += Duration::from_secs(10);
        self.ui.tick(self.now);
    }

    fn draw(&mut self, width: u16, height: u16) -> String {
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

    fn restart(&mut self, expected: Source, ids: &[&str], selected: usize) {
        let Outcome::Run(Command::PlaySearch { tracks, start, source }) = self.key(Enter) else {
            panic!("expected playback")
        };
        assert_eq!(start, selected);
        let restore = || {
            let (tx, rx) = mpsc::channel();
            let engine_tx = tx.clone();
            let (engine, output) = engine::Engine::with_test_output(44100, move |event| {
                let _ = engine_tx.send(playback::player::PlayerEvent::Engine(event));
            })
            .unwrap();
            let player = Player::new(
                engine,
                self.providers.clone(),
                self.runtime.handle().clone(),
                Arc::new(move |event| {
                    let _ = tx.send(event);
                }),
                fastrand::Rng::new(),
            );
            (Session::restore(player, self.store.handle()).unwrap(), output, rx)
        };
        let (mut session, mut output, rx) = restore();
        session.play_search(tracks.0, start, source);
        while session.player().resolving() {
            assert!(session.handle(rx.recv_timeout(Duration::from_secs(5)).unwrap()).is_empty());
        }
        output.render(1024);
        for event in rx.try_iter() {
            assert!(session.handle(event).is_empty());
        }
        assert_eq!(session.player().heard_track().unwrap().id, ids[selected]);
        drop(session.shutdown());
        drop(output);
        let (restored, _output, _rx) = restore();
        assert_eq!(restored.source(), Some(&expected));
        assert_eq!(expected.bound(), None);
        let queue = restored.player().queue();
        assert_eq!(queue.entries().iter().map(|e| e.track.id.as_str()).collect::<Vec<_>>(), ids);
        assert_eq!(queue.current().unwrap().track.id, ids[selected]);
        if queue.current().unwrap().track.provider != LOCAL_PROVIDER {
            let current = queue.current().unwrap().track.clone();
            let info = self
                .store
                .handle()
                .call(move |conn| refs::describe(conn, &current))
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(info.title, Some(format!("Song{}", ids[selected])));
        }
        drop(restored.shutdown());
    }

    fn remote() -> Self {
        let mut f = Self::new(true);
        f.key(Char('/'));
        f.ui.paste("ab");
        f.finish();
        assert!(f.draw(120, 30).contains("时长"));
        f.switch_source();
        f.key(Enter);
        assert!(f.draw(120, 30).contains("加载中"));
        f.finish();
        let failure = f.draw(120, 30);
        assert!(failure.contains("服务暂时不可用") && !failure.contains("secret"), "{failure}");
        f.key(Enter);
        f.finish();
        f
    }
}

#[test]
fn typing_filters_every_group_and_plays_ranked_snapshot() {
    let mut f = Fixture::new(false);
    assert_eq!(f.switch_source(), Outcome::Ignored);
    let initial = f.draw(60, 16);
    assert!(
        !initial.contains("ctrl+t")
            && initial.contains("没有搜索结果")
            && initial.contains("按 / 开始搜索"),
        "{initial}"
    );
    // Switching past Search never traps navigation keys in the input.
    f.key(Char('4'));
    assert_eq!(f.ui.page, Page::Playlists);
    f.key(Char('3'));
    assert_eq!(f.ui.page, Page::Search);
    f.key(Char('/'));
    let focused = f.draw(60, 16);
    assert!(focused.contains("没有搜索结果") && !focused.contains("按 / 开始搜索"), "{focused}");
    for (c, counts) in [('a', [3, 2, 2, 2]), ('b', [2, 1, 1, 1])] {
        f.key(Char(c));
        f.finish();
        assert_eq!(
            f.ui.search.sources[0].groups.iter().map(Group::len).collect::<Vec<_>>(),
            counts
        );
    }
    f.key(Enter);
    let small = f.draw(60, 16);
    assert!(small.contains("Ab Mix") && small.contains("v 展开"), "{small}");
    f.key(Char('v'));
    f.key(Down);
    assert!(f.draw(60, 16).contains("2 / 2"));
    f.restart(Source::Search { name: "ab".into() }, &["2", "1"], 1);
    f.store.close();
}

#[test]
fn local_targets_replace_filters_and_select_playlist() {
    let mut f = Fixture::new(false);
    f.key(Char('/'));
    f.key(Char('a'));
    f.finish();
    f.key(Esc);
    f.draw(120, 40);
    for (steps, value) in [
        (3, Value::Album(vec![1])),
        (2, Value::Artist("ab singer".into())),
        (1, Value::AlbumArtist("ac credits".into())),
    ] {
        for _ in 0..steps {
            f.key(Down);
        }
        assert_eq!(f.key(Char('a')), Outcome::Ignored);
        f.key(Enter);
        assert_eq!(f.ui.page, Page::Local);
        let request = f.ui.take_filter_request().unwrap();
        let mut expected = store::filter::FilterSet::default();
        expected.toggle(value);
        assert_eq!(request.filter, expected);
        assert_eq!(request.catalog.filter(&expected).len(), 2);
        f.key(Char('3'));
    }
    f.key(Down);
    f.key(Enter);
    assert_eq!(f.ui.page, Page::Playlists);
    assert!(f.ui.take_playlists_requests().iter().any(
        |r| matches!(r, crate::views::PlaylistsRequest::Entries { id, .. } if *id == f.playlist)
    ));
    f.store.close();
}

#[test]
fn remote_groups_finish_and_retry_independently() {
    let mut f = Fixture::with_mock(Some(Mock {
        kinds: Some(&[Kind::Albums, Kind::Tracks]),
        ..Default::default()
    }));
    f.switch_source();
    f.key(Char('/'));
    f.ui.paste("ab");
    f.key(Enter);
    let mut requests = f.ui.search_requests(f.now);
    assert_eq!(requests.len(), 2);
    f.deliver(vec![requests.pop().unwrap()]);
    let screen = f.draw(60, 16);
    assert!(screen.contains("Record") && screen.contains("加载中"), "{screen}");
    f.key(Down);
    f.key(Enter);
    let open = f.ui.search_requests(f.now);
    f.key(Esc);
    f.deliver(open);
    f.deliver(requests);
    f.key(Up);
    let screen = f.draw(60, 16);
    assert!(screen.contains("Record") && screen.contains("enter 重试"), "{screen}");
    f.key(Enter);
    let retry = f.ui.search_requests(f.now);
    assert!(matches!(
        retry.as_slice(),
        [Request::Remote { job: Job::Page { kind: Kind::Tracks, offset: 0, .. }, .. }]
    ));
    f.deliver(retry);
    let screen = f.draw(60, 16);
    assert!(screen.contains("Song0") && screen.contains("Record"), "{screen}");
    f.store.close();
}

#[test]
fn wrong_kind_fails_its_request_and_late_pages_are_discarded() {
    let mut f = Fixture::new(true);
    f.switch_source();
    f.ui.search.sources[1].submit("empty".into());
    let stale = f.ui.search_requests(f.now);
    f.ui.search.sources[1].submit("wrong".into());
    let mut current = f.ui.search_requests(f.now);
    let tracks = current.remove(0);
    f.deliver(current);
    f.draw(60, 16);
    f.key(Down);
    f.key(Down);
    f.deliver(stale);
    f.deliver(vec![tracks]);
    let screen = f.draw(120, 30);
    assert!(
        screen.contains("搜索失败, 原因见日志")
            && screen.contains("Band")
            && !screen.contains("Song99"),
        "{screen}"
    );
    let b = &f.ui.search.sources[1];
    assert_eq!(b.groups[b.selected].kind.search(), Kind::Artists);
    assert_eq!(b.groups[0].kind.search(), Kind::Albums);
    assert!(matches!(b.groups[0].status, Status::Failed(_)));
    f.store.close();
}

#[test]
fn remote_switch_submit_retry_and_page() {
    let mut f = Fixture::remote();
    let screen = f.draw(120, 30);
    assert!(
        screen.contains("Cloud") && screen.contains("Song0") && screen.contains("99999"),
        "{screen}"
    );
    f.key(Char('v'));
    f.key(End);
    assert!(f.draw(120, 30).contains("加载中"));
    f.finish();
    // The failed page leaves the fetched rows in place and retries past the last one.
    let failure = f.draw(120, 30);
    assert!(
        failure.contains("搜索失败, 原因见日志")
            && failure.contains("down 重试")
            && failure.contains("Song29")
            && !failure.contains("secret"),
        "{failure}"
    );
    f.key(Up);
    f.key(Down);
    f.key(Down);
    f.finish();
    f.key(Down);
    assert!(f.draw(120, 30).contains("31 / 32"));
    f.switch_source();
    assert!(!f.draw(120, 30).contains("Song"));
    f.key(Char('/'));
    f.key(Char('3'));
    f.finish();
    f.switch_source();
    assert!(f.draw(120, 30).contains("31 / 32"));
    f.key(Esc);
    f.key(Esc);
    assert!(
        matches!(f.key(Enter), Outcome::Run(Command::PlaySearch { start: 0, source: Source::Search { name }, tracks }) if name == "ab" && tracks.0.len() == 32)
    );
    f.store.close();
}

#[test]
fn remote_collections_play_unbound_across_restart() {
    let mut f = Fixture::remote();
    f.draw(60, 16);
    for (source, ids) in [
        (Source::Album { name: "Record".into() }, ["40", "41"]),
        (Source::ArtistHotTracks { name: "Band".into() }, ["50", "51"]),
        (Source::RemotePlaylist { name: "Mix".into() }, ["60", "61"]),
    ] {
        f.key(Down);
        f.key(Enter);
        assert!(f.draw(60, 16).contains("加载中"));
        f.finish();
        if ids[0] == "40" {
            let failure = f.draw(60, 16);
            assert!(failure.contains("内容不可用") && !failure.contains("secret"));
            f.key(Enter);
            f.finish();
        }
        let screen = f.draw(120, 30);
        assert!(screen.contains(&strings::source(Some(&source))), "{screen}");
        f.key(Down);
        f.restart(source, &ids, 1);
        f.key(Esc);
        f.draw(60, 16);
    }
    // Leaving a list while it loads drops its reply.
    f.key(Enter);
    let requests = f.ui.search_requests(f.now);
    f.key(Esc);
    f.deliver(requests);
    let screen = f.draw(120, 30);
    assert!(!screen.contains("加载中") && screen.contains("Song0"), "{screen}");
    f.store.close();
}

#[test]
fn latest_query_wins_and_cursor_follows_the_item() {
    let mut f = Fixture::new(false);
    f.key(Char('/'));
    f.key(Char('a'));
    f.now += LOCAL_DEBOUNCE;
    let Request::Local { seq, index, .. } = f.ui.search_requests(f.now).pop().unwrap() else {
        panic!()
    };
    f.key(Char('b'));
    f.finish();
    f.ui.searched(Reply::Local { seq, hits: index.search("a") }, f.now);
    f.key(Esc);
    f.draw(120, 30);
    f.key(Down);
    f.key(Char('/'));
    f.key(Backspace);
    f.finish();
    f.key(Esc);
    f.draw(60, 16);
    assert_eq!(f.key(Char('a')), Outcome::Run(Command::PushTrack(refs::local(1), None)));
    f.key(Char('/'));
    f.key(Backspace);
    f.ui.paste("我的收藏");
    f.finish();
    f.key(Esc);
    assert!(f.draw(60, 16).contains("我的收藏"));
    f.store.close();
}

#[test]
fn remote_empty_and_rebound_keys() {
    let mut f = Fixture::new(true);
    let config =
        toml::from_str("[search]\nswitch_source='z'\nexpand=[]\nsearch='x'\n[list]\nconfirm='t'")
            .unwrap();
    f.config.keymap = crate::views::keys::Keymap::build(&config).unwrap();
    f.key(Char('z'));
    let unfocused = f.draw(120, 30);
    assert!(
        unfocused.contains("没有搜索结果")
            && unfocused.contains("按 x 开始搜索")
            && unfocused.contains("z 切换来源"),
        "{unfocused}"
    );
    f.key(Char('x'));
    let blank = f.draw(120, 30);
    assert!(
        blank.contains("没有搜索结果")
            && blank.contains("输入关键词后按 enter 搜索")
            && blank.contains("ctrl+t 切换来源"),
        "{blank}"
    );
    f.ui.paste("empty");
    let typed = f.draw(120, 30);
    assert!(typed.contains("按 enter 搜索"), "{typed}");
    f.key(Enter);
    f.finish();
    let empty = f.draw(120, 30);
    assert!(
        empty.contains("没有匹配的结果")
            && empty.contains("按 x 修改关键词")
            && empty.contains("x 编辑")
            && empty.contains("z 切换来源"),
        "{empty}"
    );
    f.key(Char('z'));
    assert_eq!(f.ui.search.active, 0);
    f.store.close();
}

#[test]
fn search_actions_keep_the_snapshot() {
    let mut f = Fixture::remote();
    f.draw(120, 30);
    assert_eq!(f.key(Char(' ')), Outcome::Ignored);
    assert_eq!(
        f.key(Char('a')),
        Outcome::Run(Command::PushTrack(
            track(0).track,
            track(0).info.map(crate::action::Snapshot)
        ))
    );
    f.key(Char('A'));
    let Outcome::Run(Command::AddToPlaylist { tracks, .. }) = f.key(Enter) else { panic!() };
    assert_eq!(&*tracks.0, &[(track(0).track, track(0).info)]);
    f.store.close();
}

#[test]
fn only_the_topmost_input_reports_its_cursor_cell() {
    use crate::views::{Overlay, help::Help, theme::Theme};

    let mut f = Fixture::new(false);
    let mut term = Terminal::new(TestBackend::new(60, 16)).unwrap();
    let mut draw = |f: &mut Fixture| {
        let mut caret = None;
        term.draw(|frame| {
            caret = f.ui.draw(frame, &empty(&f.config), |_, _, _| ());
        })
        .unwrap();
        caret.map(|at| term.backend().buffer()[at].clone())
    };

    f.key(Char('/'));
    f.key(Char('界'));
    f.key(Char('a'));
    f.key(Left);
    let cell = draw(&mut f).unwrap();
    assert_eq!(cell.symbol(), "a");
    let theme = Theme::new(f.config.ui.accent(true));
    assert!(cell.modifier.contains(theme.cursor().add_modifier));

    f.ui.overlay = Some(Overlay::Help(Help::new(Path::new(""), Default::default(), false)));
    assert!(draw(&mut f).is_none());
    f.store.close();
}

#[test]
fn input_border_tracks_focus() {
    let mut f = Fixture::new(false);
    let corner_fg = |f: &mut Fixture| {
        let mut term = Terminal::new(TestBackend::new(60, 16)).unwrap();
        term.draw(|frame| {
            f.ui.draw(frame, &empty(&f.config), |_, _, _| ());
        })
        .unwrap();
        let buf = term.backend().buffer();
        (0..60).find(|&x| buf[(x, 1)].symbol() == "┌").map(|x| buf[(x, 1)].style().fg).unwrap()
    };
    let theme = crate::views::theme::Theme::new(config::UiConfig::default().accent(true));
    assert_eq!(corner_fg(&mut f), theme.border().fg);
    f.key(Char('/'));
    assert_eq!(corner_fg(&mut f), theme.focused_border().fg);
    f.key(Esc);
    assert_eq!(corner_fg(&mut f), theme.border().fg);
    f.store.close();
}

#[test]
fn local_debounce_coalesces_typing_and_waits_for_local_source() {
    let mut f = Fixture::new(true);
    f.key(Char('/'));
    f.key(Char('a'));
    assert!(f.ui.search_requests(f.now).is_empty());
    f.now += LOCAL_DEBOUNCE / 2;
    f.key(Char('b'));
    assert!(!f.ui.tick(f.now));
    assert!(f.ui.search_requests(f.now).is_empty());
    f.now += LOCAL_DEBOUNCE;
    assert!(f.ui.tick(f.now));
    let mut reqs = f.ui.search_requests(f.now);
    assert_eq!(reqs.len(), 1);
    assert!(matches!(reqs.pop(), Some(Request::Local { ref query, .. }) if query == "ab"));

    // Leaving input flushes a debounced edit at once.
    f.key(Char('c'));
    assert!(f.ui.search_requests(f.now).is_empty());
    f.key(Enter);
    let mut reqs = f.ui.search_requests(f.now);
    assert!(matches!(reqs.pop(), Some(Request::Local { ref query, .. }) if query == "abc"));

    // Edits on a remote source defer local search until switching back.
    f.key(Char('/'));
    f.switch_source();
    f.key(Backspace);
    f.now += LOCAL_DEBOUNCE;
    assert!(!f.ui.tick(f.now));
    assert!(f.ui.search_requests(f.now).is_empty());
    f.switch_source();
    let mut reqs = f.ui.search_requests(f.now);
    assert!(matches!(reqs.pop(), Some(Request::Local { ref query, .. }) if query == "ab"));
    f.store.close();
}

#[test]
fn remote_submit_hints_and_unchanged_enter() {
    let mut f = Fixture::new(true);
    let footer = |f: &mut Fixture| f.draw(120, 30).lines().last().unwrap().to_owned();
    assert_eq!(f.key(Tab), Outcome::Ignored);
    f.key(Char('/'));
    f.switch_source();
    let blank = footer(&mut f);
    assert!(!blank.contains("enter 搜索") && !blank.contains("enter 浏览结果"), "{blank}");

    f.ui.paste("ab");
    let ready = footer(&mut f);
    assert!(ready.contains("enter 搜索") && !ready.contains("enter 浏览结果"), "{ready}");

    f.key(Enter);
    f.finish();
    // Retry the mock's initial transient failure.
    f.key(Enter);
    f.finish();
    assert!(f.draw(120, 30).contains("Song0"));

    // Focusing input without changing the submitted query browses on enter without refetching.
    f.key(Char('/'));
    let same = footer(&mut f);
    assert!(same.contains("enter 浏览结果") && !same.contains("enter 搜索"), "{same}");
    f.key(Enter);
    assert!(f.ui.search_requests(f.now).is_empty());
    assert!(f.draw(120, 30).contains("Song0"));

    // Changing the query switches the hint back to submit; esc keeps the prior results.
    f.key(Char('/'));
    f.key(Char('c'));
    let changed = footer(&mut f);
    assert!(changed.contains("enter 搜索") && !changed.contains("enter 浏览结果"), "{changed}");
    f.key(Esc);
    assert!(f.ui.search_requests(f.now).is_empty());
    assert!(f.draw(120, 30).contains("Song0"));
    f.store.close();
}

#[test]
fn expand_key_toggles_group_collapse() {
    let mut f = Fixture::new(false);
    f.key(Char('/'));
    f.key(Char('a'));
    f.finish();
    f.key(Enter);
    let overview = f.draw(60, 16);
    assert!(overview.contains("v 展开") && !overview.contains("v 收起"), "{overview}");

    f.key(Char('v'));
    f.key(Down);
    let expanded = f.draw(60, 16);
    assert!(expanded.contains("2 / 3") && expanded.contains("v 收起"), "{expanded}");

    f.key(Char('v'));
    let collapsed = f.draw(60, 16);
    assert!(collapsed.contains("v 展开") && !collapsed.contains("已折叠"), "{collapsed}");
    // Cursor returns to the item selected before expansion.
    assert_eq!(f.ui.search.sources[0].groups[0].list.selected(), 0);
    f.store.close();
}

#[test]
fn truncated_groups_and_single_group_paging() {
    let mut f = Fixture::remote();
    // Tracks are capped at 10 of 32 while the other three groups fit their single hit.
    let overview = f.draw(120, 30);
    assert!(overview.contains("曲目  显示 10 / 32"), "{overview}");
    assert!(overview.contains("专辑  1 ") && !overview.contains("专辑  显示"), "{overview}");

    // A single-group result scrolls and pages directly without offering v to expand.
    f.key(Char('/'));
    f.key(Backspace);
    f.key(Backspace);
    f.ui.paste("only");
    f.key(Enter);
    f.finish();
    let single = f.draw(120, 30);
    assert!(single.contains("曲目  1 / 32") && !single.contains("v 展开"), "{single}");

    // While typing over a single truncated group, the title shows how many rows fit.
    f.key(Char('/'));
    let typing = f.draw(120, 30);
    assert!(typing.contains("曲目  显示 23 / 32"), "{typing}");
    f.key(Esc);

    // Reaching the end pages directly without pressing v.
    f.key(End);
    assert!(f.draw(120, 30).contains("加载中"));
    f.finish();
    f.key(Down);
    assert!(f.draw(120, 30).contains("31 / 32"));
    f.store.close();
}

#[test]
fn next_refuses_a_known_missing_hit() {
    let tracks = [SearchTrack { playable: true, track: refs::local(1), info: None }];
    let mut rows = Rows::default();
    let push = |rows: &Rows| {
        track_action(Action::SearchNext, &tracks, 0, Source::Search { name: String::new() }, rows)
    };
    assert!(matches!(push(&rows), Done::Page(Outcome::Run(Command::PushTrack(..)))));
    let row =
        crate::rows::TrackRow { mark: Some(store::index::Mark::Missing), ..Default::default() };
    rows.insert(rows.generation(), vec![(refs::local(1), row)], vec![], Instant::now());
    assert!(matches!(push(&rows), Done::Refuse(strings::NOT_PUSHABLE)));
}

fn empty(config: &config::Config) -> View<'_> {
    View {
        config,
        config_file: Path::new(""),
        session: None,
        details: None,
        position: None,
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
impl provider::Browse for Mock {
    fn sections<'a>(
        &'a self,
        page: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Vec<provider::Section>, Error>> {
        Box::pin(async move {
            let sections = if page.is_none() {
                vec!["Links", "Stations", "Charts", "Albums"]
            } else {
                vec!["Picks"]
            };
            Ok(sections
                .into_iter()
                .map(|name| provider::Section { title: name.into(), page: name.into() })
                .collect())
        })
    }
    fn section<'a>(&'a self, page: &'a str) -> BoxFuture<'a, Result<provider::SectionPage, Error>> {
        use provider::{Content::*, Link};
        Box::pin(async move {
            let items = match page {
                "Links" => Links(vec![Link { name: "More".into(), id: "page".into() }]),
                "Stations" => Stations(vec![Link { name: "Radio".into(), id: "mix".into() }]),
                "Charts" => Playlists(
                    ["Top", "New"]
                        .into_iter()
                        .map(|name| provider::Playlist {
                            id: name.into(),
                            name: name.into(),
                            creator: String::new(),
                            track_count: 2,
                        })
                        .collect(),
                ),
                "Albums" => Albums(vec![provider::Album {
                    id: "album".into(),
                    name: "Record".into(),
                    artists: vec!["Singer".into()],
                }]),
                "Picks" => Tracks(vec![SearchTrack { playable: false, ..track(7) }]),
                "next" => Tracks(vec![track(8)]),
                _ => unreachable!(),
            };
            Ok(provider::SectionPage {
                items,
                next: (page == "Picks").then(|| "next".into()),
                total: None,
            })
        })
    }
    fn tracks<'a>(
        &'a self,
        list: &'a Collection,
    ) -> BoxFuture<'a, Result<Vec<SearchTrack>, Error>> {
        Box::pin(async move {
            let first = match list {
                Collection::Playlist(id) if id == "Top" => 10,
                Collection::Playlist(id) if id == "New" => 20,
                Collection::Album(id) if id == "album" => 40,
                _ => unreachable!(),
            };
            Ok(vec![track(first), track(first + 1)])
        })
    }
}

#[test]
fn escape_leaves_the_innermost_pane_first() {
    let mut f = Fixture::new(false);
    f.key(Char('4'));
    f.key(Enter);
    assert!(!f.draw(60, 24).contains("Ab Mix"));
    assert_eq!(f.key(Esc), Outcome::Redraw);
    assert!(f.draw(60, 24).contains("Ab Mix"));
    assert_eq!(f.key(Esc), Outcome::Ignored);

    f.key(Char('5'));
    f.key(Char('f'));
    f.key(Char('/'));
    f.key(Esc);
    assert!(f.draw(120, 30).contains("esc 返回"));
    f.key(Esc);
    assert!(f.draw(120, 30).contains("esc 关闭"));
    f.key(Esc);
    assert!(f.ui.overlay.is_none());
}

#[test]
fn discovery_pages_return_to_their_own_cursor() {
    let mut empty = Fixture::new(false);
    empty.key(Char('6'));
    let screen = empty.draw(100, 30);
    assert!(screen.contains(strings::NO_BROWSE));
    for action in crate::views::chrome::GLOBAL_HINTS {
        assert!(screen.lines().last().unwrap().contains(strings::action(action)), "{screen}");
    }
    let mut f = Fixture::new(true);
    f.key(Char('6'));
    f.finish();
    f.finish();
    let screen = f.draw(120, 22);
    assert!(
        screen.contains("Cloud") && screen.contains("More") && !screen.contains("Radio"),
        "{screen}"
    );
    f.key(Enter);
    f.finish();
    f.finish();
    let screen = f.draw(120, 30);
    assert!(screen.contains(strings::FAILED_MARK), "{screen}");
    f.key(Enter);
    f.key(Down);
    f.finish();
    f.key(Down);
    assert!(
        matches!(f.key(Enter), Outcome::Run(Command::PlaySearch { start: 1, source: Source::Collection { name }, .. }) if name == "Picks")
    );
    f.key(Esc);
    f.key(Esc);
    f.key(Down);
    f.finish();
    f.key(Tab);
    assert!(f.draw(120, 24).contains("enter 播放"));
    assert!(matches!(f.key(Enter), Outcome::Run(Command::Station { id, .. }) if id == "mix"));
}

#[test]
fn signed_out_library_can_offer_public_collections() {
    let mut f = Fixture::with_mock(Some(Mock { public: true, ..Default::default() }));
    f.key(Char('4'));
    f.finish();
    assert!(f.draw(120, 30).contains("Drive"));
}

#[test]
fn account_changes_clear_personal_content_and_reject_late_replies() {
    let mut f = Fixture::new(true);
    f.key(Char('4'));
    f.finish();
    assert!(f.draw(120, 30).contains(strings::SIGN_IN_REQUIRED));
    f.key(Char(','));
    f.key(End);
    f.key(Enter);
    f.key(Enter);
    let screen = f.draw(120, 30);
    assert!(screen.contains(strings::settings::SCAN_OR_PASTE), "{screen}");
    f.ui.paste("secret");
    let screen = f.draw(120, 30);
    assert!(screen.contains("Listener") && !screen.contains("secret"), "{screen}");
    f.finish();
    assert!(f.draw(120, 30).contains("esc 返回"));
    f.key(Esc);
    assert!(f.draw(120, 30).contains("esc 关闭"));
    f.key(Esc);
    let screen = f.draw(120, 30);
    assert!(screen.find("Liked").unwrap() < screen.find("Drive").unwrap(), "{screen}");
    f.key(End);
    f.key(Up);
    f.finish();
    let screen = f.draw(150, 30);
    assert!(
        screen.lines().any(|line| line.contains("│  Song42") && line.contains("Cloud")),
        "{screen}"
    );
    let refs = f
        .store
        .handle()
        .call(|db| {
            db.query_row("SELECT count(*) FROM track_refs WHERE provider='mock'", [], |row| {
                row.get::<_, i64>(0)
            })
        })
        .unwrap()
        .unwrap();
    assert_eq!(refs, 0);
    f.key(Enter);
    assert!(
        matches!(f.key(Enter), Outcome::Run(Command::PlaySearch { source: Source::RemotePlaylist { name }, .. }) if name == "Liked")
    );
    f.key(Char('2'));
    f.key(Char('4'));
    assert!(f.ui.search_requests(f.now).is_empty());
    assert!(f.draw(150, 30).contains("Song42"));
    f.key(Char('u'));
    let requests = f.ui.search_requests(f.now);
    let (tx, rx) = mpsc::channel();
    for req in requests {
        let tx = tx.clone();
        crate::search::run(req, f.runtime.handle(), move |reply| tx.send(reply).unwrap());
    }
    let late = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    f.key(Char(','));
    f.key(End);
    f.key(Enter);
    f.key(Enter);
    f.ui.tick(f.now);
    f.ui.searched(late, f.now);
    f.key(Esc);
    f.key(Esc);
    let screen = f.draw(120, 30);
    assert!(!screen.contains("Liked") && !screen.contains("Song42"), "{screen}");
    let narrow = f.draw(60, 24);
    assert!(narrow.contains("Ab Mix"), "{narrow}");
}

#[test]
fn station_card_shows_the_preference_while_the_queue_stays_sequential() {
    let f = Fixture::new(true);
    let player = Player::new(
        None,
        f.providers.clone(),
        f.runtime.handle().clone(),
        Arc::new(|_| {}),
        fastrand::Rng::new(),
    );
    let mut session = Session::restore(player, f.store.handle()).unwrap();
    session.play_search(
        vec![track(1)],
        0,
        Source::Station {
            provider: "mock".into(),
            id: "mix".into(),
            name: "Mix".into(),
            shuffle: false,
            seed: None,
        },
    );
    session.set_shuffle(true);
    assert!(!session.player().queue().shuffle());
    assert!(crate::views::Now::of(Some(&session), None, None).shuffle);
}

#[test]
fn failed_refresh_keeps_uncached_saved_lists_loadable() {
    use crate::search::Destination;
    let mut f = Fixture::with_mock(Some(Mock {
        account: std::sync::Mutex::new(Some(provider::Account::SignedIn("Listener".into()))),
        ..Default::default()
    }));
    f.key(Char('4'));
    f.finish();
    f.key(Char('u'));
    let fail = |f: &mut Fixture| {
        let requests = f.ui.search_requests(f.now);
        let [Request::Remote { seq, .. }] = requests.as_slice() else { panic!() };
        f.ui.searched(
            Reply::Remote {
                provider: "mock",
                destination: Destination::Library,
                epoch: 0,
                seq: *seq,
                result: Err(Error::Other("offline".into())),
            },
            f.now,
        );
    };
    fail(&mut f);
    f.key(End);
    f.key(Up);
    f.key(Enter);
    assert!(f.ui.playlists.counts().is_none());
    fail(&mut f);
    assert!(f.ui.playlists.counts().is_none());
    assert!(f.draw(120, 30).contains(strings::RETRY));
    f.key(Enter);
    f.finish();
    assert!(f.draw(120, 30).contains("Song42"));
}

#[test]
fn discovery_previews_only_the_selected_branch_and_restores_each_cursor() {
    let mut f = Fixture::new(true);
    f.key(Char('6'));
    f.finish();
    f.key(Down);
    f.key(Down);
    let requests = f.ui.search_requests(f.now);
    assert!(
        matches!(requests.as_slice(), [Request::Remote { job: Job::Section(page), .. }] if page == "Charts")
    );
    f.deliver(requests);
    let screen = f.draw(126, 24);
    assert!(screen.contains("│  Top") && !screen.contains("创建者"), "{screen}");
    f.key(Enter);
    assert!(f.ui.search_requests(f.now).is_empty());
    f.now += Duration::from_secs(1);
    assert!(f.ui.tick(f.now));
    let late = f.ui.search_requests(f.now);
    assert!(
        matches!(late.as_slice(), [Request::Remote { job: Job::BrowseTracks(Collection::Playlist(id)), .. }] if id == "Top")
    );
    f.key(Down);
    f.key(Tab);
    f.finish();
    f.key(Down);
    f.deliver(late);
    let screen = f.draw(126, 22);
    assert!(
        screen.contains("│  标题")
            && screen.contains("│  Song21")
            && !screen.contains("Song10")
            && !screen.contains("Stations"),
        "{screen}"
    );
    assert!(
        matches!(f.key(Enter), Outcome::Run(Command::PlaySearch { start: 1, source: Source::RemotePlaylist { name }, .. }) if name == "New")
    );
    f.key(Esc);
    f.key(Up);
    assert!(f.ui.search_requests(f.now).is_empty());
    assert!(f.draw(126, 22).contains("Song10"));
    f.key(Down);
    f.key(Esc);
    assert!(f.draw(60, 16).contains("Stations"));
    f.key(Enter);
    let screen = f.draw(60, 16);
    assert!(screen.contains("New") && !screen.contains("Song21"), "{screen}");
    f.key(Enter);
    assert!(f.draw(60, 16).contains("│  Song21"));
    assert!(matches!(f.key(Enter), Outcome::Run(Command::PlaySearch { start: 1, .. })));
}

#[test]
fn discovery_refresh_skips_the_preview_delay() {
    let mut f = Fixture::new(true);
    f.key(Char('6'));
    f.finish();
    f.key(End);
    f.finish();
    f.key(Enter);
    assert!(f.ui.search_requests(f.now).is_empty());
    f.key(Char('u'));
    assert!(matches!(f.browse_request().1, Job::BrowseTracks(Collection::Album(_))));
}

#[test]
fn discovery_refresh_follows_ids_across_track_and_directory_changes() {
    let mut f = Fixture::new(true);
    f.key(Char('6'));
    f.finish();
    f.key(End);
    f.key(Up);
    f.finish();
    f.key(Enter);
    f.key(Enter);
    f.finish();
    f.key(Down);
    assert!(f.draw(126, 24).contains("u 刷新"));
    f.key(Char('u'));
    let (seq, job) = f.browse_request();
    assert!(matches!(job, Job::BrowseTracks(Collection::Playlist(id)) if id == "Top"));
    f.key(Char('u'));
    assert!(f.ui.search_requests(f.now).is_empty());
    let screen = f.draw(126, 24);
    assert!(
        !screen.contains("Song10") && screen.contains("加载中") && screen.contains("u 刷新"),
        "{screen}"
    );
    assert!(matches!(f.key(Enter), Outcome::Ignored));
    f.browse_reply(seq, Ok(Response::Tracks(vec![track(11), track(12)])));
    assert!(matches!(f.key(Enter), Outcome::Run(Command::PlaySearch { start: 0, .. })));
    f.key(Esc);
    f.key(Esc);
    f.key(Char('u'));
    let (seq, job) = f.browse_request();
    assert!(matches!(job, Job::Section(page) if page == "Charts"));
    let items = provider::Content::Playlists(
        ["New", "Top"]
            .into_iter()
            .map(|id| provider::Playlist {
                id: id.into(),
                name: format!("{id} chart"),
                creator: String::new(),
                track_count: 2,
            })
            .collect(),
    );
    f.browse_reply(
        seq,
        Ok(Response::Section(provider::SectionPage { items, next: None, total: None })),
    );
    f.key(Enter);
    assert!(f.ui.search_requests(f.now).is_empty());
    let screen = f.draw(126, 24);
    assert!(screen.contains("Song12") && !screen.contains("Song10"), "{screen}");
    f.key(Enter);
    assert!(
        matches!(f.key(Enter), Outcome::Run(Command::PlaySearch { source: Source::RemotePlaylist { name }, .. }) if name == "Top chart")
    );
}

#[test]
fn discovery_refresh_drops_removed_branches_and_their_late_replies() {
    let mut f = Fixture::new(true);
    f.key(Char('6'));
    f.finish();
    f.key(End);
    f.finish();
    f.key(Enter);
    f.key(Enter);
    let (album, _) = f.browse_request();
    f.key(Esc);
    f.key(Esc);
    f.key(Char('u'));
    let (parent, _) = f.browse_request();
    f.key(Enter);
    f.browse_reply(
        parent,
        Ok(Response::Section(provider::SectionPage {
            items: provider::Content::Albums(vec![]),
            next: None,
            total: Some(0),
        })),
    );
    f.browse_reply(album, Ok(Response::Tracks(vec![track(40)])));
    assert!(f.ui.search_requests(f.now).is_empty());
    let screen = f.draw(126, 24);
    assert!(screen.contains(strings::NO_CONTENT) && !screen.contains("Song40"), "{screen}");
    f.key(Esc);
    assert!(f.draw(60, 16).contains("Stations"));
}

#[test]
fn discovery_refresh_rebuilds_loaded_pages_before_replacing_the_list() {
    let mut f = Fixture::new(true);
    f.key(Char('6'));
    f.finish();
    f.finish();
    f.key(Enter);
    f.finish();
    f.finish();
    f.key(Enter);
    f.key(Down);
    f.finish();
    f.key(Down);
    f.key(Char('u'));
    let (seq, job) = f.browse_request();
    assert!(matches!(job, Job::Section(page) if page == "Picks"));
    f.browse_reply(
        seq,
        Ok(Response::Section(provider::SectionPage {
            items: provider::Content::Tracks(vec![track(9)]),
            next: Some("fresh".into()),
            total: Some(2),
        })),
    );
    let (seq, job) = f.browse_request();
    assert!(matches!(job, Job::Section(page) if page == "fresh"));
    let screen = f.draw(126, 24);
    assert!(
        screen.contains("加载中") && !screen.contains("Song8") && !screen.contains("Song9"),
        "{screen}"
    );
    f.browse_reply(seq, Err(Error::Transient("offline".into())));
    let screen = f.draw(126, 24);
    assert!(
        screen.contains("Song8") && !screen.contains("Song9") && screen.contains("服务暂时不可用"),
        "{screen}"
    );
    assert!(matches!(f.key(Enter), Outcome::Run(Command::PlaySearch { start: 1, .. })));
}

#[test]
fn leaving_a_loading_directory_cancels_the_pending_navigation() {
    let mut f = Fixture::new(true);
    f.key(Char('6'));
    f.finish();
    f.key(End);
    f.key(Enter);
    let late = f.ui.search_requests(f.now);
    f.key(Esc);
    f.key(Up);
    f.finish();
    f.deliver(late);
    let screen = f.draw(126, 24);
    assert!(screen.contains("Top") && !screen.contains("Record"), "{screen}");
    f.key(Down);
    assert!(f.ui.search_requests(f.now).is_empty());
    assert!(f.draw(126, 24).contains("Record"));
}

#[test]
fn discovery_can_enter_while_the_section_is_loading() {
    let mut f = Fixture::new(true);
    f.key(Char('6'));
    f.finish();
    f.key(End);
    f.key(Enter);
    f.finish();
    f.key(Enter);
    f.finish();
    assert!(
        matches!(f.key(Enter), Outcome::Run(Command::PlaySearch { source: Source::Album { name }, .. }) if name == "Record")
    );
}

#[test]
fn discovery_retries_a_single_section_without_guessing_its_columns() {
    let mut f = Fixture::new(true);
    f.key(Char('6'));
    f.finish();
    f.finish();
    f.key(Enter);
    f.finish();
    let (seq, job) = f.browse_request();
    assert!(matches!(job, Job::Section(_)));
    assert!(!f.draw(100, 20).contains("艺术家"));
    f.browse_reply(seq, Err(Error::SignInRequired));
    let screen = f.draw(100, 20);
    assert!(
        screen.contains(strings::SIGN_IN_REQUIRED)
            && screen.contains(strings::RETRY)
            && !screen.contains("艺术家"),
        "{screen}"
    );
    f.key(Enter);
    f.finish();
    assert!(f.draw(100, 20).contains("Song7"));
    f.key(Down);
    let (seq, _) = f.browse_request();
    f.browse_reply(seq, Err(Error::Transient("offline".into())));
    let screen = f.draw(100, 20);
    assert!(screen.contains("Song7") && screen.contains(strings::RETRY), "{screen}");
    f.key(Down);
    f.finish();
    assert!(f.draw(100, 20).contains("Song8"));
}

#[test]
fn superseded_auth_failures_are_silent_within_one_account_epoch() {
    for cancel in [true, false] {
        let mut f = Fixture::new(true);
        for key in [Char(','), End, Enter, Enter] {
            f.key(key);
        }
        let failure = |f: &mut Fixture| {
            let requests = f.ui.search_requests(f.now);
            let [Request::Auth { provider, epoch, seq, .. }] = requests.as_slice() else {
                panic!()
            };
            assert_eq!(*epoch, 0);
            Reply::Auth {
                provider,
                epoch: *epoch,
                seq: *seq,
                result: Err(Error::Other("expired".into())),
            }
        };
        let old = failure(&mut f);
        if cancel {
            f.key(Esc);
        } else {
            f.ui.paste("pending");
        }
        f.ui.searched(old, f.now);
        assert!(!f.draw(120, 30).contains(strings::AUTH_FAILED));
        let current = failure(&mut f);
        f.ui.searched(current, f.now);
        assert!(f.draw(120, 30).contains(strings::AUTH_FAILED));
    }
}

#[test]
fn short_login_window_preserves_paste_and_confirmation_instructions() {
    for (scanned, expected) in
        [(false, strings::settings::PASTE), (true, strings::settings::SCANNED)]
    {
        let prompt =
            provider::Prompt::Qr { modules: vec![vec![false; 29]; 29], scanned, paste: true };
        let mut f = Fixture::with_mock(Some(Mock {
            account: std::sync::Mutex::new(Some(provider::Account::SigningIn(prompt))),
            ..Default::default()
        }));
        f.key(Char(','));
        f.key(End);
        let screen = f.draw(60, 16);
        assert!(screen.contains(expected), "{screen}");
    }
}

#[test]
fn provider_settings_with_and_without_account() {
    use provider::settings::{DefaultValue, Field, Schema, Section};
    for auth in [false, true] {
        let mut f = Fixture::new(auth);
        f.config.sections = &[Section::Active(&Schema {
            id: "mock",
            section: "mock",
            title: "Music",
            fields: &[Field {
                key: "flag",
                label: "Flag",
                explanation: "Choice",
                default: DefaultValue::Toggle(false),
            }],
        })];
        f.ui = Ui::new(&f.config, None, &f.providers);
        for key in [Char(','), End, Enter] {
            f.key(key);
        }
        let screen = f.draw(120, 30);
        assert!(screen.contains("Flag") && screen.contains("Music"), "{screen}");
        assert_eq!(screen.contains(strings::settings::SIGNED_OUT), auth);
        if auth {
            f.key(Down);
        }
        assert!(matches!(
            f.key(Enter),
            Outcome::Save(config::Setting::Provider("mock", _), config::Value::Toggle(true))
        ));
    }
}

#[test]
fn discovery_crosses_empty_pages_and_rejects_cycles() {
    let mut f = Fixture::new(true);
    f.key(Char('6'));
    f.finish();
    let page = |f: &mut Fixture, expected: &str, tracks: Vec<SearchTrack>, next: Option<&str>| {
        let (seq, job) = f.browse_request();
        assert!(matches!(job, Job::Section(id) if id == expected));
        f.browse_reply(
            seq,
            Ok(Response::Section(provider::SectionPage {
                items: provider::Content::Tracks(tracks),
                next: next.map(str::to_owned),
                total: None,
            })),
        );
    };
    page(&mut f, "Links", vec![], Some("a"));
    page(&mut f, "a", vec![track(7)], Some("b"));
    let preview = f.draw(100, 20);
    assert!(preview.contains("Links  1+"), "{preview}");
    f.key(Enter);
    f.key(Down);
    page(&mut f, "b", vec![], Some("c"));
    page(&mut f, "c", vec![track(8)], Some("a"));
    assert!(f.draw(100, 20).contains(strings::RETRY));
    f.key(Down);
    page(&mut f, "c", vec![track(8)], None);
    f.key(Down);
    f.key(Char('u'));
    page(&mut f, "Links", vec![track(9)], Some("a"));
    page(&mut f, "a", vec![], Some("b"));
    page(&mut f, "b", vec![track(7), track(8)], None);
    assert!(matches!(f.key(Enter), Outcome::Run(Command::PlaySearch { start: 2, .. })));
    f.key(Char('u'));
    page(&mut f, "Links", vec![], None);
    assert!(f.ui.search_requests(f.now).is_empty());
    assert!(!f.draw(100, 20).contains(strings::RETRY));
}

#[test]
fn discovery_discards_late_continuations_and_bounds_empty_hops() {
    let mut f = Fixture::new(true);
    f.key(Char('6'));
    f.finish();
    let empty = |id: usize| {
        Ok(Response::Section(provider::SectionPage {
            items: provider::Content::Tracks(vec![]),
            next: Some(id.to_string()),
            total: None,
        }))
    };
    let (seq, _) = f.browse_request();
    f.browse_reply(seq, empty(0));
    let (late, _) = f.browse_request();
    f.key(Down);
    f.key(Up);
    f.browse_reply(late, empty(1));
    let (late, job) = f.browse_request();
    assert!(matches!(job, Job::Section(id) if id == "0"));
    f.key(Char('2'));
    f.browse_reply(late, empty(1));
    f.key(Char('6'));
    for n in 0..model::MAX_EMPTY_HOPS {
        let (seq, job) = f.browse_request();
        assert!(matches!(job, Job::Section(id) if id == n.to_string()));
        f.browse_reply(seq, empty(n + 1));
    }
    assert!(f.ui.search_requests(f.now).is_empty());
    assert!(f.draw(100, 20).contains(strings::RETRY));
    f.key(Enter);
    let (seq, _) = f.browse_request();
    f.browse_reply(seq, empty(0));
    let (seq, _) = f.browse_request();
    f.browse_reply(
        seq,
        Ok(Response::Section(provider::SectionPage {
            items: provider::Content::Albums(vec![]),
            next: None,
            total: None,
        })),
    );
    assert!(f.draw(100, 20).contains(strings::RETRY));
}
