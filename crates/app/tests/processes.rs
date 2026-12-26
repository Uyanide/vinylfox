//! The player and its terminals as processes of their own, on pseudo-terminals.
#![cfg(unix)]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::process::{Pid, Signal, kill_process};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(10);
/// In the tab bar of every page.
const SHOWN: &str = "播";
/// The last query of the terminal probe, and the reply that ends it.
const STATUS_QUERY: &[u8] = b"\x1b[5n";
const STATUS_REPLY: &[u8] = b"\x1b[0n";

#[track_caller]
fn until<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(start.elapsed() < WAIT, "waited in vain for {what}");
        thread::sleep(POLL);
    }
}

struct Place {
    dir: TempDir,
}

impl Place {
    fn new() -> Self {
        // Short, as a socket's path has to be.
        let dir = tempfile::Builder::new().prefix("p").tempdir_in("/tmp").unwrap();
        let config = "[playback]\nmedia_controls = false\n[lyrics]\nonline = false\n";
        fs::write(dir.path().join("config.toml"), config).unwrap();
        Self { dir }
    }

    fn socket(&self) -> PathBuf {
        self.dir.path().join("data/socket")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!(concat!("CARGO_BIN_EXE_", env!("CARGO_PKG_NAME"))));
        command
            .args(args)
            .arg("--config")
            .arg(self.dir.path().join("config.toml"))
            .arg("--data-dir")
            .arg(self.dir.path().join("data"))
            .stdin(Stdio::null());
        command
    }

    fn headless(&self) -> Process {
        let child = self.command(&["headless"]).spawn().unwrap();
        until("the player's socket", || UnixStream::connect(self.socket()).ok());
        Process(child)
    }

    /// Runs the app on a new terminal, which is not its controlling one: no signal tells it
    /// when that closes.
    fn terminal(&self) -> Terminal {
        let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        // Kept open by a process started later, it would never hang up.
        fcntl_setfd(&master, FdFlags::CLOEXEC).unwrap();
        grantpt(&master).unwrap();
        unlockpt(&master).unwrap();
        let name = ptsname(&master, Vec::new()).unwrap();
        let size = Winsize { ws_row: 40, ws_col: 120, ws_xpixel: 0, ws_ypixel: 0 };
        let slave = File::options().read(true).write(true).open(name.to_str().unwrap()).unwrap();
        tcsetwinsize(&slave, size).unwrap();
        let stdio = || Stdio::from(OwnedFd::from(slave.try_clone().unwrap()));
        let mut command = self.command(&[]);
        command.stdin(stdio()).stdout(stdio()).stderr(stdio()).env("TERM", "xterm-256color");
        for name in ["TMUX", "TERM_PROGRAM", "KITTY_WINDOW_ID"] {
            command.env_remove(name);
        }
        let process = Process(command.spawn().unwrap());
        let shown = Arc::<Mutex<Vec<u8>>>::default();
        let (keys, typed) = mpsc::channel();
        let (master, output) = (File::from(master), Arc::clone(&shown));
        thread::spawn(move || emulate(master, &typed, &output));
        Terminal { process, keys, shown }
    }
}

/// Serves a terminal until the sender of `typed` is gone, which closes it.
fn emulate(mut master: File, typed: &Receiver<String>, shown: &Mutex<Vec<u8>>) {
    let step = Timespec::try_from(POLL).unwrap();
    let mut buffer = [0; 4096];
    loop {
        match typed.try_recv() {
            Ok(keys) => master.write_all(keys.as_bytes()).unwrap(),
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return,
        }
        if poll(&mut [PollFd::new(&master, PollFlags::IN)], Some(&step)).unwrap() == 0 {
            continue;
        }
        // Fails while no process has the terminal open.
        let Ok(read) = master.read(&mut buffer) else {
            thread::sleep(POLL);
            continue;
        };
        if buffer[..read].windows(STATUS_QUERY.len()).any(|bytes| bytes == STATUS_QUERY) {
            master.write_all(STATUS_REPLY).unwrap();
        }
        shown.lock().unwrap().extend_from_slice(&buffer[..read]);
    }
}

/// Killed if a test ends without it.
struct Process(Child);

impl Process {
    fn signal(&self, signal: Signal) {
        kill_process(Pid::from_child(&self.0), signal).unwrap();
    }

    fn running(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }

    #[track_caller]
    fn ended(mut self) -> ExitStatus {
        until("a process to end", || self.0.try_wait().unwrap())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Terminal {
    process: Process,
    /// Closes the terminal when dropped.
    keys: Sender<String>,
    shown: Arc<Mutex<Vec<u8>>>,
}

impl Terminal {
    fn shows(self, text: &str) -> Self {
        let start = Instant::now();
        loop {
            let shown = String::from_utf8_lossy(&self.shown.lock().unwrap()).into_owned();
            if shown.contains(text) {
                return self;
            }
            assert!(start.elapsed() < WAIT, "{text} is not in {shown:?}");
            thread::sleep(POLL);
        }
    }

    fn press(&self, keys: &str) {
        self.keys.send(keys.to_owned()).unwrap();
    }
}

#[test]
fn a_player_outlives_its_terminals_until_one_quits_it() {
    let place = Place::new();
    let mut player = place.headless();
    let first = place.terminal().shows(SHOWN);
    let second = place.terminal().shows(SHOWN);

    let Terminal { process, keys, .. } = first;
    drop(keys);
    process.ended();
    assert!(player.running());

    second.press("?");
    let second = second.shows("keybindings.global.quit");
    second.press("?");
    second.press("q");
    assert!(second.process.ended().success());
    assert!(player.ended().success());
    assert!(!place.socket().exists());
}

#[test]
fn a_killed_terminal_and_a_killed_player_leave_nothing_in_the_way() {
    let place = Place::new();
    let mut player = place.headless();
    let terminal = place.terminal().shows(SHOWN);
    terminal.process.signal(Signal::KILL);
    drop(terminal);
    let terminal = place.terminal().shows(SHOWN);
    assert!(player.running());

    player.signal(Signal::KILL);
    let terminal = terminal.shows("unexpectedly");
    assert!(!terminal.process.ended().success());
    assert!(place.socket().exists());
    drop(player);
    let player = place.headless();
    player.signal(Signal::TERM);
    assert!(player.ended().success());
}

#[test]
fn a_broken_connection_ends_alone() {
    let place = Place::new();
    let mut player = place.headless();
    for bytes in [&b"junk that is no message"[..], b"v\xff\xff\xff\xff", b"v\x02\0\0\0{}"] {
        let mut stream = UnixStream::connect(place.socket()).unwrap();
        stream.write_all(bytes).unwrap();
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        assert!(answer.is_empty());
    }
    let terminal = place.terminal().shows(SHOWN);
    assert!(player.running());
    terminal.press("q");
    assert!(player.ended().success());
}
