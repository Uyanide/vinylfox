use super::*;
use crate::media::State;
use provider::TrackInfo;
use queue::ItemId;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};

const WAIT: Duration = Duration::from_secs(5);

fn snapshot(title: &str, status: Status, position: Duration) -> Shown {
    let info = TrackInfo {
        title: Some(title.into()),
        artists: vec!["A".into(), "B".into()],
        album: Some("Album".into()),
        duration: Some(Duration::from_secs(200)),
    };
    let source = TrackRef { provider: "none".into(), id: title.into() };
    let track = Track { item: ItemId::Stack(1), source, info, cover: None };
    let state = State { status, track: Some(track), ..State::default() };
    let clock =
        Clock { position, read: std::time::Instant::now(), runs: status == Status::Playing };
    Some(Arc::new(Snapshot { state, clock, token: None, jumps: 0 }))
}

/// Discord's end of a connection.
struct Peer(UnixStream);

impl Peer {
    fn accept(listener: &UnixListener) -> Self {
        let mut peer = Self(listener.accept().unwrap().0);
        peer.0.set_read_timeout(Some(WAIT)).unwrap();
        let (opcode, hello) = peer.read();
        assert_eq!((opcode, &hello["client_id"]), (0, &json!(DISCORD_APP_ID)));
        // A ping, and a frame arriving in pieces.
        peer.write(3, &json!({ "n": 7 }));
        peer.write(1, &json!({ "cmd": "DISPATCH", "evt": "READY" }));
        assert_eq!(peer.read(), (4, json!({ "n": 7 })));
        peer
    }

    fn read(&mut self) -> (u32, Value) {
        let mut header = [0; 8];
        self.0.read_exact(&mut header).unwrap();
        let (opcode, len) = header.split_at(4);
        let mut body = vec![0; u32::from_le_bytes(len.try_into().unwrap()) as usize];
        self.0.read_exact(&mut body).unwrap();
        (u32::from_le_bytes(opcode.try_into().unwrap()), serde_json::from_slice(&body).unwrap())
    }

    fn write(&mut self, opcode: u32, payload: &Value) {
        let body = payload.to_string();
        let len = u32::try_from(body.len()).unwrap();
        let frame = [&opcode.to_le_bytes()[..], &len.to_le_bytes(), body.as_bytes()].concat();
        let (start, end) = frame.split_at(5);
        self.0.write_all(start).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        self.0.write_all(end).unwrap();
    }

    /// The activity of the next command, answered with `evt`.
    fn activity(&mut self, evt: Option<&str>) -> Value {
        let (_, command) = self.read();
        assert_eq!(command["cmd"], "SET_ACTIVITY");
        self.write(1, &json!({ "nonce": command["nonce"], "evt": evt, "data": {} }));
        command["args"]["activity"].clone()
    }
}

#[test]
fn presence_follows_playback() {
    let dir = tempfile::tempdir().unwrap();
    let [stale, live] = ["stale", "live"].map(|name| dir.path().join(name));
    drop(UnixListener::bind(&stale).unwrap());
    let listener = UnixListener::bind(&live).unwrap();
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let discord = Discord::spawn(
        vec![dir.path().join("missing"), stale, live],
        Duration::from_millis(50),
        Providers::new(),
        runtime.handle(),
    );
    let playing = |title, at| discord.publish(snapshot(title, Status::Playing, at));

    playing("One", Duration::from_secs(30));
    let mut peer = Peer::accept(&listener);
    let shown = peer.activity(None);
    assert_eq!((&shown["details"], &shown["state"]), (&json!("One"), &json!("A, B")));
    assert_eq!(shown["assets"], json!({ "large_image": APP_NAME, "large_text": "Album" }));
    let [start, end] = ["start", "end"].map(|key| shown["timestamps"][key].as_u64().unwrap());
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    assert_eq!(end - start, 200);
    assert!((29..=32).contains(&(now - start)), "started {} s ago", now - start);

    // The same place in the track says nothing new; a jump does.
    playing("One", Duration::from_secs(30));
    std::thread::sleep(Duration::from_millis(100));
    playing("One", Duration::from_secs(90));
    let jumped = peer.activity(None)["timestamps"]["start"].as_u64().unwrap();
    assert!((58..=62).contains(&(start - jumped)));

    discord.publish(snapshot("One", Status::Paused, Duration::from_secs(90)));
    assert_eq!(peer.activity(None), Value::Null);

    // A refused activity does not leave the previous one up.
    playing("Two", Duration::ZERO);
    assert_eq!(peer.activity(Some("ERROR"))["details"], "Two");
    assert_eq!(peer.activity(Some("ERROR")), Value::Null);

    // Switching off hangs up, switching on connects again at once.
    discord.publish(None);
    assert_eq!(peer.activity(None), Value::Null);
    assert_eq!(peer.0.read(&mut [0]).unwrap(), 0);
    playing("Three", Duration::ZERO);
    let mut peer = Peer::accept(&listener);
    assert_eq!(peer.activity(None)["details"], "Three");

    let closing = std::thread::spawn(move || peer.activity(None));
    discord.finish(std::time::Instant::now() + WAIT);
    assert_eq!(closing.join().unwrap(), Value::Null);
}

#[test]
fn text_stays_within_limits() {
    assert_eq!(text("  "), None);
    assert_eq!(text("雪").unwrap().encode_utf16().count(), TEXT_MIN);
    assert_eq!(text(&"𝄞".repeat(100)).unwrap(), "𝄞".repeat(TEXT_MAX / 2));
}
