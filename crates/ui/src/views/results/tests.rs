use crate::action::Command;
use crate::search::{Reply, Request};
use crate::views::fixture::{Fixture, Mock, track};
use crate::views::{Effect, Input, Outcome, Query, Step, Ui, strings};
use crossterm::event::KeyCode::*;
use playback::Source;
use playback::{player::Player, session::Session};
use provider::Error;
use std::sync::Arc;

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
fn signed_out_library_can_offer_public_collections() {
    let mut f = Fixture::with_mock(Some(Mock { public: true, ..Default::default() }));
    f.key(Char('4'));
    f.finish();
    assert!(f.draw(120, 30).contains("Drive"));
}

fn account(f: &mut Fixture, input: Input) -> Reply {
    let effects = f.ui.update(Step::Input(input), &crate::views::fixture::empty(&f.config), f.now);
    let request = effects
        .into_iter()
        .find_map(|effect| match effect {
            Effect::Query(Query::Search(request @ Request::Auth { .. })) => Some(request),
            _ => None,
        })
        .unwrap();
    f.answer(request)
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
    account(&mut f, Input::Key(Enter.into()));
    let screen = f.draw(120, 30);
    assert!(screen.contains(strings::settings::SCAN_OR_PASTE), "{screen}");
    let signed_in = account(&mut f, Input::Paste("secret".into()));
    f.ui.searched(signed_in, f.now);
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
    let mut requests = f.ui.search_requests(f.now);
    assert_eq!(requests.len(), 1);
    let late = f.answer(requests.pop().unwrap());
    f.key(Char(','));
    f.key(End);
    f.key(Enter);
    account(&mut f, Input::Key(Enter.into()));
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
    assert!(crate::views::Now::of(Some(&session.view()), None, None).shuffle);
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
fn superseded_auth_failures_are_silent_within_one_account_epoch() {
    for cancel in [true, false] {
        let mut f = Fixture::new(true);
        for key in [Char(','), End, Enter] {
            f.key(key);
        }
        let failure = |f: &mut Fixture, input| {
            let Reply::Auth { provider, epoch, seq, .. } = account(f, input) else { panic!() };
            assert_eq!(epoch, 0);
            Reply::Auth { provider, epoch, seq, result: Err(Error::Other("expired".into())) }
        };
        let old = failure(&mut f, Input::Key(Enter.into()));
        let input = if cancel { Input::Key(Esc.into()) } else { Input::Paste("pending".into()) };
        let current = failure(&mut f, input);
        f.ui.searched(old, f.now);
        assert!(!f.draw(120, 30).contains(strings::AUTH_FAILED));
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
        f.ui = Ui::new(crate::startup(&f.config), None, provider::profiles(&f.providers));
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
