use super::*;
use crate::action::Command;
use crate::views::fixture::{Fixture, Mock, track};
use crossterm::event::KeyCode::*;
use playback::Source;
use provider::{BoxFuture, Error, SearchTrack};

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

impl Fixture {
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
}
#[test]
fn discovery_pages_return_to_their_own_cursor() {
    let mut empty = Fixture::new(false);
    empty.key(Char('6'));
    let screen = empty.draw(100, 30);
    assert!(screen.contains(strings::NO_BROWSE));
    let footer = screen.lines().last().unwrap();
    for hint in crate::views::chrome::global_hints(&empty.config.keymap, false) {
        assert!(footer.contains(hint.label), "{screen}");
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
