//! Discord's local RPC transport: a little-endian opcode and length before each JSON payload.

use serde_json::{Value, json};
use std::{
    io::{Error, ErrorKind, Result},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

const VERSION: u8 = 1;
/// Endpoints a client tries to claim, lowest free one first; several clients can run at once.
const ENDPOINTS: u8 = 10;
/// Bounds each connect, handshake and write, as a hung client can accept and never answer.
const TIMEOUT: Duration = Duration::from_secs(1);
/// Wait for the last command's answer before hanging up; within the app's thread join window.
const CLOSE_WAIT: Duration = Duration::from_millis(100);
const HEADER: usize = 8;
/// Far above any answer to the commands sent here.
const MAX_PAYLOAD: usize = 1024 * 1024;

const HANDSHAKE: u32 = 0;
const FRAME: u32 = 1;
const CLOSE: u32 = 2;
const PING: u32 = 3;
const PONG: u32 = 4;

#[cfg(unix)]
type Stream = tokio::net::UnixStream;
#[cfg(windows)]
type Stream = tokio::net::windows::named_pipe::NamedPipeClient;

#[cfg(unix)]
async fn open(path: &Path) -> Result<Stream> {
    let stream = Stream::connect(path).await?;
    // Other users can listen in a shared temporary directory and would learn what plays.
    if stream.peer_cred()?.uid() != rustix::process::geteuid().as_raw() {
        return Err(Error::new(ErrorKind::PermissionDenied, "the listener is another user's"));
    }
    Ok(stream)
}

#[cfg(windows)]
async fn open(path: &Path) -> Result<Stream> {
    tokio::net::windows::named_pipe::ClientOptions::new().open(path)
}

/// Where a client may listen, in the order to try.
#[cfg(unix)]
pub fn endpoints() -> Vec<PathBuf> {
    /// Sandboxed clients see a directory of their own as the runtime directory.
    const SANDBOXES: [&str; 8] = [
        "app/com.discordapp.Discord",
        "app/com.discordapp.DiscordCanary",
        "app/dev.vencord.Vesktop",
        ".flatpak/com.discordapp.Discord/xdg-run",
        ".flatpak/com.discordapp.DiscordCanary/xdg-run",
        ".flatpak/dev.vencord.Vesktop/xdg-run",
        "snap.discord",
        "snap.discord-canary",
    ];
    let var = |name| std::env::var_os(name).filter(|dir| !dir.is_empty()).map(PathBuf::from);
    let runtime = var("XDG_RUNTIME_DIR");
    let mut dirs: Vec<_> = runtime.iter().cloned().collect();
    dirs.extend(runtime.iter().flat_map(|dir| SANDBOXES.map(|sub| dir.join(sub))));
    for dir in ["TMPDIR", "TMP", "TEMP"].into_iter().filter_map(var) {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    // Clients fall back to the shared directory only without any of the variables. Any user
    // can listen there, so it is not tried otherwise.
    if dirs.is_empty() {
        dirs.push("/tmp".into());
    }
    dirs.iter()
        .flat_map(|dir| (0..ENDPOINTS).map(move |n| dir.join(format!("discord-ipc-{n}"))))
        .collect()
}

#[cfg(windows)]
pub fn endpoints() -> Vec<PathBuf> {
    (0..ENDPOINTS).map(|n| format!(r"\\.\pipe\discord-ipc-{n}").into()).collect()
}

fn invalid(what: String) -> Error {
    Error::new(ErrorKind::InvalidData, what)
}

pub struct Client {
    stream: Stream,
    /// Bytes read past the last whole frame.
    pending: Vec<u8>,
    /// Bytes of accepted frames still to write. Kept here so that a dropped future leaves the
    /// rest of its frame to the next write.
    unsent: Vec<u8>,
    commands: u64,
}

impl Client {
    /// The first endpoint that completes the handshake. A dead client leaves its socket file
    /// behind, so one refusing does not end the search.
    pub async fn connect(endpoints: &[PathBuf], app: &str) -> Result<Self> {
        let mut last = ErrorKind::NotFound.into();
        for path in endpoints {
            match timeout(TIMEOUT, Self::handshake(path, app))
                .await
                .unwrap_or_else(|e| Err(e.into()))
            {
                Ok(client) => return Ok(client),
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => last = err,
            }
        }
        Err(last)
    }

    fn new(stream: Stream) -> Self {
        Self { stream, pending: Vec::new(), unsent: Vec::new(), commands: 0 }
    }

    async fn handshake(path: &Path, app: &str) -> Result<Self> {
        let stream = open(path).await?;
        let mut client = Self::new(stream);
        client.write(HANDSHAKE, &json!({ "v": VERSION, "client_id": app })).await?;
        let answer = client.read().await?;
        if answer["evt"] != "READY" {
            return Err(invalid(format!("handshake answered with {answer}")));
        }
        Ok(client)
    }

    async fn write(&mut self, opcode: u32, payload: &Value) -> Result<()> {
        let body = payload.to_string();
        let len = u32::try_from(body.len()).map_err(|_| invalid("payload too long".into()))?;
        self.unsent.extend(opcode.to_le_bytes());
        self.unsent.extend(len.to_le_bytes());
        self.unsent.extend(body.as_bytes());
        self.flush().await
    }

    /// Writes out `unsent`. Dropping the future loses nothing, unlike `write_all`.
    async fn flush(&mut self) -> Result<()> {
        let write = async {
            while !self.unsent.is_empty() {
                let written = self.stream.write(&self.unsent).await?;
                if written == 0 {
                    return Err(ErrorKind::WriteZero.into());
                }
                self.unsent.drain(..written);
            }
            Ok(())
        };
        timeout(TIMEOUT, write).await?
    }

    /// Takes a whole frame out of `pending`, if there is one.
    fn frame(&mut self) -> Result<Option<(u32, Value)>> {
        let Some((header, rest)) = self.pending.split_at_checked(HEADER) else { return Ok(None) };
        let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().expect("4 bytes"));
        let (opcode, len) = (word(0), word(4) as usize);
        if len > MAX_PAYLOAD {
            return Err(invalid(format!("frame of {len} bytes")));
        }
        let Some(body) = rest.get(..len) else { return Ok(None) };
        let payload = serde_json::from_slice(body)?;
        self.pending.drain(..HEADER + len);
        Ok(Some((opcode, payload)))
    }

    /// The next message, answering pings on the way. Dropping the future loses nothing.
    pub async fn read(&mut self) -> Result<Value> {
        self.flush().await?;
        loop {
            match self.frame()? {
                Some((FRAME, payload)) => return Ok(payload),
                Some((PING, payload)) => self.write(PONG, &payload).await?,
                Some((CLOSE, payload)) => return Err(invalid(format!("closed with {payload}"))),
                Some(_) => {}
                None => {
                    if self.stream.read_buf(&mut self.pending).await? == 0 {
                        return Err(ErrorKind::UnexpectedEof.into());
                    }
                }
            }
        }
    }

    /// Shows `activity`, or nothing for `null`; the answer arrives through `read`.
    pub async fn set_activity(&mut self, activity: &Value) -> Result<()> {
        self.commands += 1;
        let command = json!({
            "cmd": "SET_ACTIVITY",
            "args": { "pid": std::process::id(), "activity": activity },
            "nonce": self.commands.to_string(),
        });
        self.write(FRAME, &command).await
    }

    /// Whether `answer` is to the last command.
    pub fn answers_last(&self, answer: &Value) -> bool {
        answer["nonce"].as_str().and_then(|nonce| nonce.parse().ok()) == Some(self.commands)
    }

    /// Clears the activity and hangs up once the client took it: closing a pipe right after a
    /// write can drop what the other end has not read.
    pub async fn close(mut self) {
        let clear = async {
            self.set_activity(&Value::Null).await?;
            loop {
                let answer = self.read().await?;
                if self.answers_last(&answer) {
                    return Result::Ok(());
                }
            }
        };
        if let Err(err) = timeout(CLOSE_WAIT, clear).await.unwrap_or_else(|e| Err(e.into())) {
            tracing::debug!(%err, "Discord did not confirm the cleared activity");
        }
    }
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn cancelled_read_keeps_frames_whole() {
    let (stream, mut peer) = Stream::pair().unwrap();
    let mut client = Client::new(stream);
    // Its answer is more than the socket buffers, so sending it stalls midway.
    let ping = json!("x".repeat(MAX_PAYLOAD - 2)).to_string();
    let sent = tokio::spawn(async move {
        peer.write_all(&[PING.to_le_bytes(), (ping.len() as u32).to_le_bytes()].concat()).await?;
        peer.write_all(ping.as_bytes()).await?;
        Result::Ok(peer)
    });
    let stalled = async {
        let peer = sent.await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        peer
    };
    let peer = tokio::select! {
        answer = client.read() => panic!("{answer:?}"),
        peer = stalled => peer,
    };
    let mut peer = Client::new(peer);
    let received = async {
        let mut opcodes = Vec::new();
        while opcodes.len() < 2 {
            match peer.frame().unwrap() {
                Some((opcode, _)) => opcodes.push(opcode),
                None => assert_ne!(peer.stream.read_buf(&mut peer.pending).await.unwrap(), 0),
            }
        }
        opcodes
    };
    let (set, opcodes) =
        tokio::join!(client.set_activity(&Value::Null), timeout(TIMEOUT, received));
    set.unwrap();
    assert_eq!(opcodes.expect("two whole frames"), [PONG, FRAME]);
}
