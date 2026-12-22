use super::{browser::GROUP_ORDER, model::Group, *};
use crate::action::Command;
use crate::search::Job;
use crate::views::fixture::{Fixture, Mock, track};
use crate::views::{
    Page,
    catalog::{Status, track_action},
    fixture::empty,
};
use crossterm::event::KeyCode::*;
use crossterm::event::{KeyEvent, KeyModifiers};
use playback::Source;
use playback::{player::Player, session::Session};
use provider::{
    BoxFuture, Collection, Error, SearchItems, SearchKind as Kind, SearchPage, SearchTrack,
};
use ratatui::{Terminal, backend::TestBackend};
use std::path::Path;
use std::sync::{atomic::Ordering, mpsc};
use store::{filter::Value, refs};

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

impl Fixture {
    fn search(remote: bool) -> Self {
        let mut f = Self::new(remote);
        f.key(Char('3'));
        f
    }

    fn finish_search(&mut self) {
        self.now += LOCAL_DEBOUNCE;
        self.finish();
    }

    fn switch_source(&mut self) -> Outcome {
        self.ui.key(KeyEvent::new(Char('t'), KeyModifiers::CONTROL), &empty(&self.config), self.now)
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
                .unwrap()
                .info;
            assert_eq!(info.title, Some(format!("Song{}", ids[selected])));
        }
        drop(restored.shutdown());
    }

    fn remote() -> Self {
        let mut f = Self::search(true);
        f.key(Char('/'));
        f.ui.paste("ab");
        f.finish_search();
        assert!(f.draw(120, 30).contains("时长"));
        f.switch_source();
        f.key(Enter);
        assert!(f.draw(120, 30).contains("加载中"));
        f.finish_search();
        let failure = f.draw(120, 30);
        assert!(failure.contains("服务暂时不可用") && !failure.contains("secret"), "{failure}");
        f.key(Enter);
        f.finish_search();
        f
    }
}

#[test]
fn typing_filters_every_group_and_plays_ranked_snapshot() {
    let mut f = Fixture::search(false);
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
        f.finish_search();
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
    let mut f = Fixture::search(false);
    f.key(Char('/'));
    f.key(Char('a'));
    f.finish_search();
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
    f.key(Char('3'));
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
    let mut f = Fixture::search(true);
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
    assert_eq!(b.groups[b.selected].kind, Kind::Artists);
    assert_eq!(b.groups[0].kind, Kind::Albums);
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
    f.finish_search();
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
    f.finish_search();
    f.key(Down);
    assert!(f.draw(120, 30).contains("31 / 32"));
    f.switch_source();
    assert!(!f.draw(120, 30).contains("Song"));
    f.key(Char('/'));
    f.key(Char('3'));
    f.finish_search();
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
        f.finish_search();
        if ids[0] == "40" {
            let failure = f.draw(60, 16);
            assert!(failure.contains("内容不可用") && !failure.contains("secret"));
            f.key(Enter);
            f.finish_search();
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
    let mut f = Fixture::search(false);
    f.key(Char('/'));
    f.key(Char('a'));
    f.now += LOCAL_DEBOUNCE;
    let Request::Local { seq, index, .. } = f.ui.search_requests(f.now).pop().unwrap() else {
        panic!()
    };
    f.key(Char('b'));
    f.finish_search();
    f.ui.searched(Reply::Local { seq, hits: index.search("a") }, f.now);
    f.key(Esc);
    f.draw(120, 30);
    f.key(Down);
    f.key(Char('/'));
    f.key(Backspace);
    f.finish_search();
    f.key(Esc);
    f.draw(60, 16);
    assert_eq!(f.key(Char('a')), Outcome::Run(Command::PushTrack(refs::local(1), None)));
    f.key(Char('/'));
    f.key(Backspace);
    f.ui.paste("我的收藏");
    f.finish_search();
    f.key(Esc);
    assert!(f.draw(60, 16).contains("我的收藏"));
    f.store.close();
}

#[test]
fn remote_empty_and_rebound_keys() {
    let mut f = Fixture::search(true);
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
    f.finish_search();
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

    let mut f = Fixture::search(false);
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
    let mut f = Fixture::search(false);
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
    let mut f = Fixture::search(true);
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
    let mut f = Fixture::search(true);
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
    f.finish_search();
    // Retry the mock's initial transient failure.
    f.key(Enter);
    f.finish_search();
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
    let mut f = Fixture::search(false);
    f.key(Char('/'));
    f.key(Char('a'));
    f.finish_search();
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
    f.finish_search();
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
    f.finish_search();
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
