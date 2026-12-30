mod common;

use common::{CHUNK, Library, Rig, app_fixture};
use crossterm::event::KeyCode;
use lyrics::lookup::{Cancellation, Chain, Prepared, Source, State, Status};
use playback::session::Session;
use provider::{
    BoxFuture, Error, LyricAnswer, LyricCandidate, LyricDocument, LyricsSearch, TrackInfo,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};
use ui::{Effect, Input, Outcome, Step, Ui, View, action::Command};

#[derive(Default)]
struct Service {
    calls: AtomicUsize,
    stalled: AtomicUsize,
    files: bool,
}

struct Pending<'a>(&'a AtomicUsize);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0.store(2, Ordering::Release);
    }
}

fn candidate(info: TrackInfo, inline: bool) -> LyricCandidate {
    LyricCandidate {
        id: "id".into(),
        info,
        matched: inline,
        inline: inline.then(|| answer("wrong")),
    }
}

fn answer(word: &str) -> LyricAnswer {
    LyricAnswer::Documents(vec![LyricDocument {
        original: format!("[0:00]{word}"),
        ..Default::default()
    }])
}

impl LyricsSearch for Service {
    fn access(&self) -> provider::LyricAccess {
        provider::LyricAccess { network: !self.files, cache: !self.files }
    }

    fn lookup<'a>(
        &'a self,
        info: &'a TrackInfo,
    ) -> BoxFuture<'a, Result<Vec<LyricCandidate>, Error>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move { Ok(vec![candidate(info.clone(), true)]) })
    }
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<LyricCandidate>, Error>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            assert!(query.contains("Title"));
            if query.ends_with("stall") {
                let _guard = Pending(&self.stalled);
                self.stalled.store(1, Ordering::Release);
                std::future::pending::<()>().await;
            }
            Ok(vec![candidate(
                TrackInfo { title: Some("cor\x1brect".into()), ..Default::default() },
                false,
            )])
        })
    }
    fn fetch<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<LyricAnswer, Error>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Ok(answer("cor<0:01>rect")) })
    }
}

#[test]
fn choose_adjust_restore_offline_and_reload() {
    let library = Library::new(&[("song.flac", app_fixture("flac16.flac"))], &[]);
    let track = library.entries(&[("song.flac", 0)]).remove(0).track;
    let mut rig = Rig::new(&library).map(|p| Session::restore(p, library.store()).unwrap());
    rig.player.play_filter(&[track.id.parse().unwrap()], None, String::new());
    rig.render(CHUNK);
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().unwrap();
    let service = Arc::new(Service::default());
    let source = Source::service("test", "test", service.clone());
    let chain = Chain::new(library.store(), vec![source]);
    let run_on = |chain: &Chain, online, reload| {
        let mut prepared = Prepared::default();
        let cancel = Cancellation::default();
        let result =
            runtime.block_on(chain.run(&track, online, reload, cancel, |p| prepared = p.clone()));
        (prepared, result)
    };
    let run = |online, reload| run_on(&chain, online, reload);
    let (prepared, result) = run(true, false);
    let timeline = result.timeline.as_ref().unwrap();
    assert_eq!(&*timeline.groups()[0].lines[0], "wrong");
    let mut config = config::Config::default();
    config.lyrics.online = false;
    let files = Arc::new(Service { files: true, ..Default::default() });
    let mut picker = chain.clone();
    picker.sources.list.push(Source::service("files", "files", files.clone()));
    let local: Arc<dyn provider::Provider> =
        Arc::new(library::local::LocalProvider::new(store::open_reader(&library.db()).unwrap()));
    let mut ui =
        Ui::new(ui::startup(&config), None, provider::profiles(&[(local.id(), local)].into()));
    ui.enable_lyrics(picker.sources.clone());
    let view = View {
        config: &config,
        config_file: "".as_ref(),
        playback: Some(rig.player.view()),
        details: None,
        rows: None,
        total: None,
        lyrics: Some(ui::LyricView {
            timeline,
            cursor: timeline.cursor(Some(Duration::ZERO), 0),
            revision: 1,
        }),
        lyric_state: Some(State { result: &result, prepared: Some(&prepared), offset: 0 }),
        position: rig.player.player().position(),
        cover: Default::default(),
    };
    let update = |ui: &mut Ui, step: Step, view: &View| {
        let mut outcome = Outcome::Ignored;
        for effect in ui.update(step, view, Instant::now()) {
            match effect {
                Effect::Input(input) => outcome = input,
                Effect::Query(ui::Query::Lyrics(request)) => {
                    runtime.spawn(request.run());
                }
                _ => {}
            }
        }
        outcome
    };
    let press = |ui: &mut Ui, code: KeyCode, view: &View| {
        update(ui, Step::Input(Input::Key(code.into())), view)
    };
    let key = |ui: &mut Ui, code: KeyCode| press(ui, code, &view);
    let wait = |ui: &mut Ui| {
        let start = Instant::now();
        loop {
            let outcome = update(ui, Step::Poll, &view);
            if outcome != Outcome::Ignored {
                return outcome;
            }
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::yield_now();
        }
    };
    let save = |outcome| {
        let Outcome::Run(Command::Lyrics(t, edit)) = outcome else {
            panic!("unexpected outcome {outcome:?}")
        };
        assert_eq!(t, track);
        library.store().call(move |db| store::lyrics::apply(db, &t, edit).unwrap()).unwrap()
    };
    let wait_for = |state| {
        let start = Instant::now();
        while files.stalled.load(Ordering::Acquire) != state {
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::yield_now();
        }
    };
    key(&mut ui, KeyCode::Char('y'));
    wait(&mut ui);
    key(&mut ui, KeyCode::Char('/'));
    update(&mut ui, Step::Input(Input::Paste(" stall".into())), &view);
    key(&mut ui, KeyCode::Enter);
    wait_for(1);
    key(&mut ui, KeyCode::Esc);
    wait_for(2);
    key(&mut ui, KeyCode::Char('y'));
    wait(&mut ui);
    key(&mut ui, KeyCode::Char('/'));
    key(&mut ui, KeyCode::Enter);
    wait(&mut ui);
    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(84, 24)).unwrap();
    let frame = term
        .draw(|f| {
            ui.draw(f, &view, |_, _, _| ());
        })
        .unwrap();
    let screen: String = frame.buffer.content.iter().map(|c| c.symbol()).collect();
    assert!(screen.contains("correct"));
    let compact = screen.replace(' ', "");
    assert!(compact.contains("esc关闭"));
    assert!(compact.contains("1播放"));
    key(&mut ui, KeyCode::Down);
    key(&mut ui, KeyCode::Enter);
    let saved = save(wait(&mut ui));
    assert!(
        matches!(saved.pin,Some(store::lyrics::Choice::Pinned(pin)) if pin.label.contains("correct"))
    );
    save(key(&mut ui, KeyCode::Char('(')));
    let before = service.calls.load(Ordering::Relaxed);
    assert_eq!(before, 1, "offline picker contacted the network service");
    let offline = Chain::new(library.store(), vec![]);
    let (stored, restored) = run_on(&offline, false, false);
    assert_eq!(stored.settings.offset, 100);
    let saved_timeline = restored.timeline.as_ref().unwrap();
    let cursor = saved_timeline.cursor(Some(Duration::ZERO), 0).unwrap();
    assert_eq!(&*saved_timeline.groups()[0].lines[0], "correct");
    assert_eq!(saved_timeline.groups()[0].highlighted(0, cursor), 3);
    let restore = |ui: &mut Ui, (prepared, result): &(Prepared, lyrics::lookup::ResultSet)| {
        let offset = prepared.settings.offset;
        let state = State { result, prepared: Some(prepared), offset };
        let current = View { lyric_state: Some(state), ..view };
        press(ui, KeyCode::Char('y'), &current);
        save(press(ui, KeyCode::Enter, &current))
    };
    let cleared = restore(&mut ui, &(stored, restored));
    assert_eq!(cleared, Default::default());
    assert_eq!(run(false, false).1.status, Status::Found);
    assert_eq!(service.calls.load(Ordering::Relaxed), before);
    let only_files = picker.configured(Some(&["files".into()]));
    let reads = files.calls.load(Ordering::Relaxed);
    for _ in 0..2 {
        assert_eq!(run_on(&only_files, false, false).1.status, Status::Found);
    }
    assert_eq!(files.calls.load(Ordering::Relaxed), reads + 2);
    assert_eq!(run(true, true).1.status, Status::Found);
    assert_eq!(service.calls.load(Ordering::Relaxed), before + 1);
    key(&mut ui, KeyCode::Char('y'));
    save(key(&mut ui, KeyCode::Enter));
    let hidden = run(true, false);
    assert_eq!(hidden.1.status, Status::Hidden);
    assert_eq!(restore(&mut ui, &hidden), Default::default());
    assert_eq!(service.calls.load(Ordering::Relaxed), before + 1);
}
