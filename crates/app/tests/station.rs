mod common;
use common::*;
use playback::{
    player::{Notice, Phase},
    session::Session,
};
use provider::{BoxFuture, Error, Playback, Provider, SearchTrack, Stations, TrackRef};
use queue::{EntryId, Repeat};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Radio {
    epoch: std::sync::atomic::AtomicU64,
    locked: bool,
    seeds: Mutex<Vec<usize>>,
    gate: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

impl Provider for Radio {
    fn id(&self) -> &'static str {
        "script"
    }
    fn account_epoch(&self) -> u64 {
        self.epoch.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn name(&self) -> &'static str {
        "Radio"
    }
    fn stations(&self) -> Option<&dyn Stations> {
        Some(self)
    }
    fn resolve<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Playback, Error>> {
        if self.locked && matches!(id, "2" | "3") {
            return Box::pin(async { Err(Error::SignInRequired) });
        }
        Box::pin(async {
            Ok(Playback::Engine(provider::Source {
                input: provider::Input::File(engine_fixture("sine.flac")),
                segment: None,
                gain: Default::default(),
            }))
        })
    }
}
impl Stations for Radio {
    fn batch<'a>(
        &'a self,
        id: &'a str,
        seed: Option<&'a TrackRef>,
    ) -> BoxFuture<'a, Result<Vec<SearchTrack>, Error>> {
        Box::pin(async move {
            if id == "expires" {
                self.epoch.store(1, std::sync::atomic::Ordering::SeqCst);
                return Err(Error::Expired(1));
            }
            let last = seed.map_or(0, |t| t.id.parse().unwrap());
            self.seeds.lock().unwrap().push(last);
            if last != 0 {
                let gate = self.gate.lock().unwrap().take();
                if let Some(rx) = gate {
                    let _ = rx.await;
                }
            }
            if id == "overlap" {
                let ids = if last == 0 { vec![1, 2, 3, 1] } else { vec![3, 2] };
                return Ok(ids
                    .into_iter()
                    .map(|i| SearchTrack {
                        track: script_track(&i.to_string()),
                        info: None,
                        playable: true,
                    })
                    .collect());
            }
            let end = match id {
                "empty" => 0,
                "five" if last == 0 => 5,
                "long" if last == 0 => 105,
                "slow" if last == 0 => 1,
                _ if last > 105 => last,
                _ => last + 3,
            };
            Ok((last.max(1)..=end)
                .map(|i| SearchTrack {
                    track: script_track(&i.to_string()),
                    info: None,
                    playable: true,
                })
                .collect())
        })
    }
}
fn rig(lib: &Library, radio: &Arc<Radio>) -> Rig<Session> {
    Rig::with(radio.clone()).map(|player| Session::restore(player, lib.store()).unwrap())
}
fn wait(r: &mut Rig<Session>, until: impl Fn(&Rig<Session>) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !until(r) {
        assert!(Instant::now() < deadline, "{:?}", r.log);
        std::thread::sleep(Duration::from_millis(1));
        r.pump();
        if r.player.player().phase() == Phase::Loading {
            r.render(CHUNK);
        }
    }
}

#[test]
fn gapless_refill_and_resume_from_last_delivered() {
    let lib = Library::new(&[], &[]);
    let radio = Arc::new(Radio::default());
    let mut r = rig(&lib, &radio);
    r.player.set_shuffle(true);
    r.player.set_repeat(Repeat::All);
    r.player.play_station("script".into(), "mix".into(), "Mix".into());
    wait(&mut r, |r| r.player.player().queue().len() == 6);
    r.render(SINE * 4 + CHUNK);
    assert_matches(&r.audio, &reference().repeat(4), "across batches");
    wait(&mut r, |r| r.player.player().queue().len() == 9);
    r.player.pick(EntryId(7));
    r.player.shutdown();
    let mut r = rig(&lib, &radio);
    wait(&mut r, |r| r.player.player().queue().len() == 12);
    assert_eq!(*radio.seeds.lock().unwrap(), [0, 3, 6, 9]);
    assert!(!r.player.player().is_running());
    assert_eq!(r.player.player().heard_track(), Some(&script_track("7")));
    r.player.leave_station();
    assert!(r.player.player().queue().shuffle());
}

#[test]
fn waits_without_wrapping_and_trims_history() {
    let lib = Library::new(&[], &[]);
    let radio = Arc::new(Radio::default());
    let (tx, rx) = tokio::sync::oneshot::channel();
    *radio.gate.lock().unwrap() = Some(rx);
    let mut r = rig(&lib, &radio);
    r.player.set_repeat(Repeat::All);
    r.player.play_station("script".into(), "slow".into(), "Slow".into());
    wait(&mut r, |r| r.started() == 1);
    r.render(SINE + CHUNK);
    assert_eq!(r.player.player().phase(), Phase::Loading);
    tx.send(()).unwrap();
    wait(&mut r, |r| r.started() == 2);
    assert_eq!(r.player.player().heard_track(), Some(&script_track("2")));
    r.player.play_station("script".into(), "long".into(), "Long".into());
    wait(&mut r, |r| r.player.player().queue().len() == 105);
    r.player.pick(EntryId(105));
    wait(&mut r, |r| r.player.player().queue().entries().last().unwrap().id == EntryId(108));
    assert_eq!(r.player.player().queue().entries()[0].id, EntryId(5));
    let refs = lib
        .store()
        .call(|db| {
            db.query_row("SELECT count(*) FROM track_refs WHERE provider='script'", [], |row| {
                row.get::<_, i64>(0)
            })
        })
        .unwrap()
        .unwrap();
    assert_eq!(usize::try_from(refs).unwrap(), r.player.player().queue().len());
    r.player.pick(EntryId(108));
    wait(&mut r, |r| !r.notices().is_empty());
    r.render(SINE + CHUNK);
    assert_eq!(r.player.player().phase(), Phase::Idle);
    assert_eq!(r.notices().len(), 1);
}

#[test]
fn skips_and_failed_resolves_refill_before_the_current_track_ends() {
    for locked in [false, true] {
        let lib = Library::new(&[], &[]);
        let radio = Arc::new(Radio { locked, ..Radio::default() });
        let mut r = rig(&lib, &radio);
        r.player.play_station("script".into(), "five".into(), "Mix".into());
        wait(&mut r, |r| r.started() == 1);
        if !locked {
            r.player.skip(EntryId(2));
            r.player.skip(EntryId(3));
        }
        wait(&mut r, |r| r.player.player().queue().len() == 8);
        assert_eq!(r.started(), 1);
        r.render(SINE + CHUNK);
        assert_eq!(r.player.player().heard_track(), Some(&script_track("4")));
        if locked {
            assert_eq!(
                r.notices(),
                [&Notice::SignInRequired { provider: "script".into(), epoch: 0 }]
            );
        }
    }
}

#[test]
fn failed_start_preserves_the_feed_and_leaving_cancels_the_wait() {
    let lib = Library::new(&[], &[]);
    let radio = Arc::new(Radio::default());
    let (_tx, rx) = tokio::sync::oneshot::channel();
    *radio.gate.lock().unwrap() = Some(rx);
    let mut r = rig(&lib, &radio);
    r.player.play_station("script".into(), "slow".into(), "Slow".into());
    wait(&mut r, |r| r.started() == 1);
    let original = r.player.source().cloned();
    r.player.play_station("script".into(), "empty".into(), "Empty".into());
    wait(&mut r, |r| !r.notices().is_empty());
    assert_eq!(r.player.source(), original.as_ref());
    assert_eq!(r.player.player().heard_track(), Some(&script_track("1")));
    assert!(r.player.player().can_next());
    r.player.next();
    assert_eq!(r.player.player().phase(), Phase::Loading);
    r.player.next();
    assert_eq!(r.player.player().phase(), Phase::Loading);
    r.player.leave_station();
    assert_eq!(r.player.player().phase(), Phase::Idle);
    assert!(!r.player.player().can_next());
}

#[test]
fn station_start_checks_the_epoch_at_delivery() {
    for (id, epoch, prompt) in [("expires", 1, true), ("expires", 2, false), ("mix", 1, false)] {
        let lib = Library::new(&[], &[]);
        let radio = Arc::new(Radio::default());
        let mut r = rig(&lib, &radio);
        r.player.play_station("script".into(), id.into(), "Mix".into());
        let reply = r.events.recv_timeout(Duration::from_secs(3)).unwrap();
        radio.epoch.store(epoch, std::sync::atomic::Ordering::SeqCst);
        let notices = r.player.handle(reply);
        if prompt {
            assert_eq!(notices, [Notice::SignInRequired { provider: "script".into(), epoch }]);
        } else {
            assert!(notices.is_empty());
        }
        assert_eq!(r.player.player().queue().len(), 0);
    }
}

#[test]
fn station_resumes_before_deduplication_and_advances_on_duplicates() {
    for stacked in [false, true] {
        let lib = Library::new(&[], &[]);
        let radio = Arc::new(Radio::default());
        let (tx, rx) = tokio::sync::oneshot::channel();
        *radio.gate.lock().unwrap() = Some(rx);
        let mut r = rig(&lib, &radio);
        if stacked {
            r.player.push_next(script_track("1"), None);
        }
        r.player.play_station("script".into(), "overlap".into(), "Mix".into());
        wait(&mut r, |_| radio.seeds.lock().unwrap().len() == 2);
        assert_eq!(*radio.seeds.lock().unwrap(), [0, 1]);
        assert_eq!(r.player.player().queue().entries().len(), if stacked { 2 } else { 3 });
        r.player.shutdown();
        drop(tx);
        let mut r = rig(&lib, &radio);
        wait(&mut r, |r| !r.notices().is_empty());
        assert_eq!(*radio.seeds.lock().unwrap(), [0, 1, 1]);
        r.player.play_station("script".into(), "empty".into(), "Empty".into());
        wait(&mut r, |r| r.notices().len() == 2);
        r.player.tick(Instant::now() + Duration::from_secs(60));
        wait(&mut r, |_| radio.seeds.lock().unwrap().len() == 5);
        assert_eq!(*radio.seeds.lock().unwrap(), [0, 1, 1, 0, 2]);
    }
}

#[test]
fn stale_refill_retries_from_the_same_delivery() {
    let lib = Library::new(&[], &[]);
    let radio = Arc::new(Radio::default());
    let (tx, rx) = tokio::sync::oneshot::channel();
    *radio.gate.lock().unwrap() = Some(rx);
    let mut r = rig(&lib, &radio);
    r.player.play_station("script".into(), "overlap".into(), "Mix".into());
    wait(&mut r, |_| radio.seeds.lock().unwrap().len() == 2);
    radio.epoch.store(1, std::sync::atomic::Ordering::SeqCst);
    tx.send(()).unwrap();
    wait(&mut r, |r| !r.notices().is_empty());
    assert_eq!(*radio.seeds.lock().unwrap(), [0, 1, 1]);
}
