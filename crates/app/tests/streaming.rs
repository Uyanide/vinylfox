//! Remote playback through a loopback server and the engine's test output.
mod common;

use common::*;
use playback::{cache::Cache, player::Notice};
use provider::{BoxFuture, HttpInput, Input, Playback, Provider, Source};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, Instant};

struct Remote {
    url: String,
    calls: AtomicUsize,
}

impl Provider for Remote {
    fn id(&self) -> &'static str {
        "script"
    }
    fn name(&self) -> &'static str {
        "测试"
    }
    fn audio_reuse(&self, id: &str) -> provider::AudioReuse {
        match id {
            "local" => provider::AudioReuse::None,
            "temporary" => provider::AudioReuse::Temporary,
            _ => provider::AudioReuse::Disk(vec!["high".into(), "low".into()]),
        }
    }
    fn can_reload(&self, id: &str) -> bool {
        id != "local"
    }
    fn resolve<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Playback, provider::Error>> {
        Box::pin(async move {
            if id == "local" {
                return Ok(Playback::Engine(Source {
                    input: Input::File(engine_fixture("sine.flac")),
                    segment: None,
                    gain: Default::default(),
                }));
            }
            let call = self.calls.fetch_add(1, Ordering::Relaxed);
            if call > 0 {
                match id {
                    "login" => return Err(provider::Error::SignInRequired),
                    "rights" => return Err(provider::Error::Unplayable("refused".into())),
                    "outage" => return Err(provider::Error::Transient("offline".into())),
                    _ => {}
                }
            }
            if id == "pending" {
                std::future::pending::<()>().await;
            }
            if id == "offline" || call >= 2 {
                return Err(provider::Error::Transient("offline".into()));
            }
            let cut = id.starts_with("cut");
            let low = cut && call == 0;
            let input = Input::Http(HttpInput {
                url: format!("{}/{call}", self.url),
                headers: vec![("X-Test".into(), "yes".into())],
                format: Some("flac".into()),
                size: None,
                quality_key: if low { "low" } else { "high" }.into(),
            });
            let segment = cut.then_some(provider::Segment {
                start: Duration::ZERO,
                end: Some(Duration::from_millis(if low { 100 } else { 200 })),
            });
            let gain = provider::ReplayGain {
                track: cut.then_some(provider::Gain { db: 6.0, peak: Some(2.0) }),
                album: None,
            };
            Ok(Playback::Engine(Source { input, segment, gain }))
        })
    }
}

fn wait_until(ready: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !ready() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn published(dir: &tempfile::TempDir, count: usize) {
    wait_until(|| {
        dir.path()
            .read_dir()
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
            .count()
            == count
    });
}

fn accept(listener: &TcpListener, path: usize, offset: usize) -> TcpStream {
    let (mut socket, _) = listener.accept().unwrap();
    let lines: Vec<_> = BufReader::new(&mut socket)
        .lines()
        .map(|line| line.unwrap().to_lowercase())
        .take_while(|line| !line.is_empty())
        .collect();
    assert!(lines[0].starts_with(&format!("get /{path} ")));
    assert!(lines.contains(&format!("range: bytes={offset}-")));
    assert!(lines.contains(&"x-test: yes".to_owned()));
    socket
}

/// Starts a response that does not state its length. A probe that knows it reads the file's end
/// first and waits there, so a stated one makes a part served depend on which was faster.
fn send_part(socket: &mut TcpStream, part: &[u8]) {
    write!(socket, "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
    send_chunk(socket, part);
}

fn send_chunk(socket: &mut TcpStream, data: &[u8]) {
    write!(socket, "{:x}\r\n", data.len()).unwrap();
    socket.write_all(data).unwrap();
    socket.write_all(b"\r\n").unwrap();
}

fn disk(dir: &tempfile::TempDir, cap: u64) -> Cache {
    #[expect(deprecated, reason = "ring keeps release binaries independent of system AWS-LC")]
    let _ = rustls::crypto::ring::default_provider().install_default();
    Cache::new(dir.path().into(), cap, reqwest::Client::builder().no_proxy().build().unwrap())
}

#[test]
fn refreshes_at_the_writer_cursor_and_replays_offline() {
    let dir = tempfile::tempdir().unwrap();
    let cache = disk(&dir, 1024 * 1024);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote = Arc::new(Remote {
        url: format!("http://{}", listener.local_addr().unwrap()),
        calls: AtomicUsize::new(0),
    });
    let server = std::thread::spawn(move || {
        let data = std::fs::read(engine_fixture("sine.flac")).unwrap();
        let size = data.len();
        let mut first = accept(&listener, 0, 0);
        let last = size - 1;
        write!(
            first,
            "HTTP/1.1 206 Partial Content\r\n\
            Content-Range: bytes 0-{last}/{size}\r\nContent-Length: {size}\r\n\r\n"
        )
        .unwrap();
        first.write_all(&data[..512]).unwrap();
        drop(first);
        write!(accept(&listener, 0, 512), "HTTP/1.1 410 Gone\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        let mut last = accept(&listener, 1, 512);
        write!(last, "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n").unwrap();
        last.write_all(&data).unwrap();
    });
    let mut rig = Rig::with(remote.clone()).map(|player| player.with_cache(Some(cache)));
    rig.player.play_source(scripted(&["song"]), None);
    rig.render(SINE + CHUNK);
    server.join().unwrap();
    assert_matches(&rig.audio, &reference(), "resumed");
    published(&dir, 1);
    rig.audio.clear();
    rig.player.play_source(scripted(&["song", "offline", "offline"]), None);
    rig.render(SINE + CHUNK);
    assert_matches(&rig.audio, &reference(), "cached");
    assert_eq!(remote.calls.load(Ordering::Relaxed), 4);
    assert_eq!(rig.notices(), [&Notice::Unreachable]);

    let sidecar = dir
        .path()
        .read_dir()
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    std::fs::remove_file(sidecar).unwrap();
    rig.player.play_source(scripted(&["song"]), None);
    rig.pump();
    assert_eq!(remote.calls.load(Ordering::Relaxed), 5);
}

#[test]
fn a_stalled_next_probe_leaves_the_current_decoder_running() {
    let dir = tempfile::tempdir().unwrap();
    let cache = disk(&dir, 1024 * 1024);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote = Arc::new(Remote {
        url: format!("http://{}", listener.local_addr().unwrap()),
        calls: AtomicUsize::new(0),
    });
    let mut rig = Rig::with(remote).map(|p| p.with_cache(Some(cache)));
    rig.player.play_source(scripted(&["local", "song"]), None);
    rig.pump();
    rig.render_raw(CHUNK);
    let mut socket = accept(&listener, 0, 0);
    // More than the 500 ms ring, with the server still holding the next track.
    rig.render_raw(RATE as usize / 2);
    assert!(!rig.player.buffering());
    let data = std::fs::read(engine_fixture("sine.flac")).unwrap();
    write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", data.len()).unwrap();
    socket.write_all(&data).unwrap();
    rig.render(SINE + SINE / 2);
    assert_matches(&rig.audio, &[reference(), reference()].concat(), "remote join");
}

#[test]
fn choosing_the_lined_up_track_keeps_its_download() {
    let data = std::fs::read(engine_fixture("sine.flac")).unwrap();
    // Skipped to while its probe waits for the server, and once the engine holds it.
    for opened in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote = Arc::new(Remote {
            url: format!("http://{}", listener.local_addr().unwrap()),
            calls: AtomicUsize::new(0),
        });
        let dir = tempfile::tempdir().unwrap();
        let cache = disk(&dir, 1024 * 1024);
        let mut rig = Rig::with(remote.clone()).map(|p| p.with_cache(Some(cache)));
        rig.player.play_source(scripted(&["local", "song"]), None);
        rig.pump();
        rig.render_raw(CHUNK);
        assert_eq!(rig.player.lined_up(), Some(&script_track("song")));
        let mut socket = accept(&listener, 0, 0);
        drop(listener);
        let sent = if opened { data.len() / 2 } else { 1 };
        send_part(&mut socket, &data[..sent]);
        if opened {
            rig.pump();
        }
        rig.player.next();
        rig.audio.clear();
        send_chunk(&mut socket, &data[sent..]);
        send_chunk(&mut socket, &[]);
        rig.pump();
        rig.render(SINE);
        assert_eq!(remote.calls.load(Ordering::Relaxed), 1);
        // Silence until the track starts.
        let start = rig.audio.iter().position(|s| *s != 0.0).unwrap();
        let whole = reference();
        let skipped = whole.iter().position(|s| *s != 0.0).unwrap();
        let heard = &rig.audio[start..];
        let len = heard.len().min(whole.len() - skipped);
        assert!(len > whole.len() / 2);
        assert_matches(&heard[..len], &whole[skipped..][..len], "skipped to");
    }
}

#[test]
fn artwork_is_reused_and_shares_the_disk_budget() {
    let dir = tempfile::tempdir().unwrap();
    let cache = disk(&dir, 8);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        for line in BufReader::new(&mut socket).lines() {
            if line.unwrap().is_empty() {
                break;
            }
        }
        write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\ncover").unwrap();
    });
    let old = dir.path().join("old.audio");
    std::fs::write(&old, b"data").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1))
        .unwrap();
    let track = script_track("../track");
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let bytes = runtime.block_on(cache.fetch_artwork(&url)).unwrap();
    runtime.block_on(cache.cache_artwork(&track, bytes)).unwrap();
    server.join().unwrap();
    assert!(!old.exists());
    assert_eq!(cache.artwork(&track).unwrap(), b"cover");
    dir.close().unwrap();
    assert!(cache.artwork(&track).is_none());
}

#[test]
fn file_provider_plays_without_transport_or_reload() {
    let remote = Arc::new(Remote { url: String::new(), calls: AtomicUsize::new(0) });
    let mut rig = Rig::with(remote);
    rig.player.play_source(scripted(&["local"]), None);
    rig.render(CHUNK);
    assert!(!rig.player.can_reload_audio());
    rig.player.reload_audio();
    rig.render(SINE - CHUNK);
    assert_matches(&rig.audio, &reference(), "file playback");
}

#[test]
fn adjacent_plays_share_an_unfinished_download() {
    for (cap, id) in [(0, "song"), (1024 * 1024, "song"), (1024 * 1024, "temporary")] {
        let dir = tempfile::tempdir().unwrap();
        let cache = disk(&dir, cap);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote = Arc::new(Remote {
            url: format!("http://{}", listener.local_addr().unwrap()),
            calls: AtomicUsize::new(0),
        });
        let mut rig = Rig::with(remote.clone()).map(|p| p.with_cache(Some(cache)));
        rig.player.play_source(scripted(&[id, id]), None);
        let mut socket = accept(&listener, 0, 0);
        drop(listener);
        let data = std::fs::read(engine_fixture("sine.flac")).unwrap();
        // Hold the last chunk until the first track is heard and its successor requested.
        send_part(&mut socket, &data);
        rig.pump();
        rig.render_raw(CHUNK);
        assert!(rig.player.resolving());
        socket.write_all(b"0\r\n\r\n").unwrap();
        rig.render(2 * SINE);
        assert_eq!(remote.calls.load(Ordering::Relaxed), 1);
        assert_matches(&rig.audio, &[reference(), reference()].concat(), "repeat");
    }
}

#[test]
fn highest_acceptable_copy_restores_segment_and_gain_only_touching_on_start() {
    for cap in [0, 1024 * 1024] {
        let dir = tempfile::tempdir().unwrap();
        let cache = disk(&dir, cap);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote = Arc::new(Remote {
            url: format!("http://{}", listener.local_addr().unwrap()),
            calls: AtomicUsize::new(0),
        });
        let server = std::thread::spawn(move || {
            let data = std::fs::read(engine_fixture("sine.flac")).unwrap();
            for call in 0..2 {
                let mut socket = accept(&listener, call, 0);
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", data.len())
                    .unwrap();
                socket.write_all(&data).unwrap();
            }
        });
        let mut rig = Rig::with(remote.clone()).map(|p| p.with_cache(Some(cache)));
        let id = "cut/长".repeat(120);
        rig.player.play_source(scripted(&[&id]), None);
        rig.render(CHUNK);
        if cap > 0 {
            published(&dir, 1);
        }
        rig.player.reload_audio();
        rig.render(SINE);
        assert_eq!(remote.calls.load(Ordering::Relaxed), 2);
        server.join().unwrap();
        if cap == 0 {
            continue;
        }
        published(&dir, 2);
        let files: Vec<_> = dir
            .path()
            .read_dir()
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "audio"))
            .collect();
        assert_eq!(files.len(), 2);
        let old = std::time::UNIX_EPOCH + Duration::from_secs(10);
        for path in &files {
            std::fs::File::options().write(true).open(path).unwrap().set_modified(old).unwrap();
        }
        let touched =
            || files.iter().filter(|p| p.metadata().unwrap().modified().unwrap() > old).count();
        rig.player.play_source(scripted(&["local", &id]), None);
        rig.render(CHUNK);
        rig.player.stop();
        assert_eq!(touched(), 0);
        rig.audio.clear();
        rig.player.play_source(scripted(&[&id]), None);
        rig.render(SINE);
        let cut = RATE as usize / 5 * 2;
        let expected: Vec<_> = reference()[..cut].iter().map(|sample| sample * 0.5).collect();
        assert_matches(&rig.audio, &expected, "cached segment with peak limit");
        assert!(rig.audio[cut..].iter().all(|&sample| sample == 0.0));
        assert_eq!(remote.calls.load(Ordering::Relaxed), 2);
        wait_until(|| touched() > 0);
        assert_eq!(touched(), 1);
    }
}

#[test]
fn stopping_cancels_an_outstanding_provider_request() {
    let dir = tempfile::tempdir().unwrap();
    let cache = disk(&dir, 1024 * 1024);
    let remote = Arc::new(Remote { url: String::new(), calls: AtomicUsize::new(0) });
    let mut rig = Rig::with(remote.clone()).map(|p| p.with_cache(Some(cache)));
    rig.player.play_source(scripted(&["pending"]), None);
    wait_until(|| remote.calls.load(Ordering::Relaxed) == 1);
    rig.player.stop();
    rig.pump();
    assert!(rig.notices().is_empty());
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
}

#[derive(Default)]
struct Expiring(AtomicUsize);
impl Provider for Expiring {
    fn id(&self) -> &'static str {
        "script"
    }
    fn name(&self) -> &'static str {
        "Test"
    }
    fn account_epoch(&self) -> u64 {
        self.0.load(Ordering::SeqCst) as u64
    }
    fn resolve<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Playback, provider::Error>> {
        Box::pin(async move {
            if self.account_epoch() == 0 {
                self.0.store(1, Ordering::SeqCst);
                return Err(provider::Error::Expired(1));
            }
            Ok(Playback::Engine(Source {
                input: Input::File(engine_fixture("sine.flac")),
                segment: None,
                gain: Default::default(),
            }))
        })
    }
}

#[test]
fn queued_expiry_prompts_only_while_current() {
    for login in [false, true] {
        let remote = Arc::new(Expiring::default());
        let mut rig = Rig::with(remote.clone());
        rig.player.play_source(scripted(&["song"]), Some(queue::EntryId(1)));
        let event = rig.events.recv_timeout(Duration::from_secs(3)).unwrap();
        if login {
            remote.0.store(2, Ordering::SeqCst);
            rig.player.engine().unwrap().pause();
            let at = Duration::from_millis(100);
            rig.player.seek(at);
            assert!(rig.player.handle(event).is_empty());
            rig.pump();
            assert!(rig.player.engine().unwrap().is_paused());
            assert_eq!(rig.player.position(), Some(at));
            rig.player.engine().unwrap().play();
            rig.render(CHUNK);
            assert_eq!(rig.started(), 1);
            assert!(rig.notices().is_empty());
        } else {
            assert_eq!(
                rig.player.handle(event),
                [Notice::SignInRequired { provider: "script".into(), epoch: 1 }]
            );
            assert!(!rig.player.resolving());
        }
    }
}

#[test]
fn refresh_failures_reach_the_matching_probe_or_decoder() {
    let data = std::fs::read(engine_fixture("sine.flac")).unwrap();
    for status in [403, 410] {
        for late in [false, true] {
            for id in ["login", "rights", "outage"] {
                let dir = tempfile::tempdir().unwrap();
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                let remote = Arc::new(Remote {
                    url: format!("http://{}", listener.local_addr().unwrap()),
                    calls: AtomicUsize::new(0),
                });
                let mut rig = Rig::with(remote.clone()).map(|p| p.with_cache(Some(disk(&dir, 0))));
                rig.player.play_source(scripted(&[id]), Some(queue::EntryId(1)));
                let mut socket = accept(&listener, 0, 0);
                if late {
                    let sent = data.len() * 3 / 4;
                    send_part(&mut socket, &data[..sent]);
                    rig.render(CHUNK);
                    assert_eq!(rig.started(), 1);
                    drop(socket);
                    socket = accept(&listener, 0, sent);
                }
                write!(socket, "HTTP/1.1 {status} Expired\r\nContent-Length: 0\r\n\r\n").unwrap();
                rig.render(SINE + CHUNK);
                assert_eq!(remote.calls.load(Ordering::Relaxed), 2);
                let notices = rig.notices();
                assert!(
                    matches!(
                        (id, notices.as_slice()),
                        ("login", [Notice::SignInRequired { epoch: 0, .. }])
                            | ("rights", [Notice::Unplayable { .. }])
                            | ("outage", [Notice::Unreachable])
                    ),
                    "{status} late={late} {id}: {notices:?}"
                );
            }
        }
    }
}

#[test]
fn replacing_a_pending_track_discards_its_refresh_failure() {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let remote = Arc::new(Remote {
        url: format!("http://{}", listener.local_addr().unwrap()),
        calls: AtomicUsize::new(0),
    });
    let mut rig = Rig::with(remote).map(|p| p.with_cache(Some(disk(&dir, 0))));
    rig.player.play_source(scripted(&["login"]), None);
    write!(accept(&listener, 0, 0), "HTTP/1.1 403 Expired\r\nContent-Length: 0\r\n\r\n").unwrap();
    let failure = rig.events.recv_timeout(Duration::from_secs(3)).unwrap();
    rig.player.play_source(scripted(&["local"]), None);
    assert!(rig.player.handle(failure).is_empty());
    rig.render(CHUNK);
    assert_eq!(rig.player.heard_track(), Some(&script_track("local")));
    assert!(rig.notices().is_empty());
}
