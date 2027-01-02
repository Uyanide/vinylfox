//! The player and its terminals as processes of their own, on pseudo-terminals.
#![cfg(unix)]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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

/// Held to start a process, and to open a terminal until no process inherits it: one that did
/// would keep it from ever hanging up. macOS cannot open it that way at once.
fn starting() -> MutexGuard<'static, ()> {
    static STARTING: Mutex<()> = Mutex::new(());
    STARTING.lock().unwrap_or_else(PoisonError::into_inner)
}

fn spawn(command: &mut Command) -> Child {
    let _starting = starting();
    command.spawn().unwrap()
}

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
    data: PathBuf,
    program: PathBuf,
}

/// A player in the background is no child of the test.
impl Drop for Place {
    fn drop(&mut self) {
        self.run(&["kill"]);
    }
}

impl Place {
    fn new() -> Self {
        // Short, as a socket's path has to be.
        let dir = tempfile::Builder::new().prefix("p").tempdir_in("/tmp").unwrap();
        let config = "[playback]\nmedia_controls = false\n[lyrics]\nonline = false\n";
        fs::write(dir.path().join("config.toml"), config).unwrap();
        let data = dir.path().join("data");
        let program = env!(concat!("CARGO_BIN_EXE_", env!("CARGO_PKG_NAME"))).into();
        Self { dir, data, program }
    }

    fn configure(&self, more: &str) {
        let mut file = File::options().append(true).open(self.dir.path().join("config.toml"));
        file.as_mut().unwrap().write_all(more.as_bytes()).unwrap();
    }

    fn socket(&self) -> PathBuf {
        self.data.join("socket")
    }

    fn has_player(&self) -> bool {
        UnixStream::connect(self.socket()).is_ok()
    }

    /// Whether a new player could start.
    fn free(&self) -> bool {
        let lock = File::options().write(true).open(self.data.join("lock")).unwrap();
        lock.try_lock().is_ok() && !self.socket().exists()
    }

    /// Has a terminal bring the restart that the edited `setting` takes.
    #[track_caller]
    fn restart_for(&self, setting: &str) {
        let log = |name| fs::read_to_string(self.data.join("log").join(name)).unwrap();
        // Without an audio output any terminal brings a restart. One before the player took over
        // the edit would have it start with the setting, and leave nothing to restart for.
        until("the player to take over the edit", || {
            let latest = log("latest.log");
            let mut taken = latest.lines().filter(|line| line.contains("took over the config"));
            taken.any(|line| line.contains(setting)).then_some(())
        });
        drop(self.terminal().shows(SHOWN));
        assert!(log("previous.log").contains("settings=true"), "no restart for {setting}");
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut command = self.command(args);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        spawn(&mut command).wait_with_output().unwrap()
    }

    /// Has what starts from here run another build, as after an update.
    fn update(&mut self) {
        let program = self.dir.path().join("updated");
        fs::copy(&self.program, &program).unwrap();
        self.program = program;
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .arg("--config")
            .arg(self.dir.path().join("config.toml"))
            .arg("--data-dir")
            .arg(&self.data)
            .stdin(Stdio::null());
        command
    }

    fn headless(&self) -> Process {
        self.headless_from(&mut self.command(&["headless"]))
    }

    fn headless_from(&self, command: &mut Command) -> Process {
        let child = spawn(command);
        until("the player's socket", || UnixStream::connect(self.socket()).ok());
        // Answered once it runs.
        assert!(self.run(&["background"]).status.success());
        Process(child)
    }

    /// Runs the app on a new terminal, which is not its controlling one: no signal tells it
    /// when that closes.
    fn terminal(&self) -> Terminal {
        self.terminal_that(true)
    }

    /// One that never `answers` takes the app a second to open.
    fn terminal_that(&self, answers: bool) -> Terminal {
        let master = {
            let _starting = starting();
            let master = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
            fcntl_setfd(&master, FdFlags::CLOEXEC).unwrap();
            master
        };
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
        let process = Process(spawn(&mut command));
        let shown = Arc::<Mutex<Vec<u8>>>::default();
        let (keys, typed) = mpsc::channel();
        let (master, output) = (File::from(master), Arc::clone(&shown));
        thread::spawn(move || emulate(master, answers, &typed, &output));
        Terminal { process, keys, shown }
    }
}

/// Serves a terminal until the sender of `typed` is gone, which closes it.
fn emulate(mut master: File, answers: bool, typed: &Receiver<String>, shown: &Mutex<Vec<u8>>) {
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
        let asked = buffer[..read].windows(STATUS_QUERY.len()).any(|bytes| bytes == STATUS_QUERY);
        if answers && asked {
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
fn a_terminal_that_hangs_up_ends_its_player() {
    let place = Place::new();
    let terminal = place.terminal().shows(SHOWN);
    terminal.process.signal(Signal::HUP);
    assert!(terminal.process.ended().success());
    until("the player to end", || place.free().then_some(()));
    let log = fs::read_to_string(place.data.join("log/latest.log")).unwrap();
    assert!(log.contains("quit: terminal closed"), "{log}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_player_without_a_session_bus_runs_all_the_same() {
    let place = Place::new();
    let config = place.dir.path().join("config.toml");
    fs::write(config, "[lyrics]\nonline = false\n").unwrap();
    let mut command = place.command(&["headless"]);
    command.env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");
    let player = place.headless_from(&mut command);
    until("a word on the bus", || {
        let log = fs::read_to_string(place.data.join("log/latest.log")).unwrap();
        log.contains("MPRIS unavailable").then_some(())
    });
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

#[test]
fn a_player_starts_with_its_first_terminal_and_ends_with_its_last() {
    let place = Place::new();
    let (first, second) = (place.terminal(), place.terminal());
    let (first, second) = (first.shows(SHOWN), second.shows(SHOWN));
    drop(first);
    second.press("?");
    let second = second.shows("keybindings.global.quit");
    drop(second);
    until("the player to end", || place.free().then_some(()));

    for _ in 0..3 {
        let terminal = place.terminal().shows(SHOWN);
        terminal.press("q");
        assert!(terminal.process.ended().success());
        assert!(place.free());
    }
}

#[test]
fn a_terminal_that_is_still_opening_keeps_the_player() {
    let place = Place::new();
    let slow = place.terminal_that(false).shows(str::from_utf8(STATUS_QUERY).unwrap());
    drop(place.terminal().shows(SHOWN));
    let slow = slow.shows(SHOWN);
    slow.press("q");
    assert!(slow.process.ended().success());
}

#[test]
fn a_player_stays_when_asked_to_until_it_is_killed() {
    let place = Place::new();
    assert!(place.run(&["kill"]).status.success());
    let terminal = place.terminal().shows(SHOWN);
    terminal.press("Q");
    assert!(terminal.process.ended().success());
    assert!(place.has_player());
    drop(place.terminal().shows(SHOWN));
    assert!(place.run(&["background", "--play"]).status.success());
    assert!(place.has_player());
    assert!(place.run(&["kill"]).status.success());
    assert!(place.free());

    // Asked while it runs for a terminal, and by a setting.
    let terminal = place.terminal().shows(SHOWN);
    assert!(place.run(&["background"]).status.success());
    let Terminal { process, keys, .. } = terminal;
    drop(keys);
    process.ended();
    assert!(place.has_player());
    assert!(place.run(&["kill"]).status.success());
    place.configure("[background]\nkeep_on_close = true\n");
    let Terminal { process, keys, .. } = place.terminal().shows(SHOWN);
    drop(keys);
    process.ended();
    let left = || {
        let log = fs::read_to_string(place.data.join("log/latest.log")).unwrap();
        log.contains("a terminal left").then_some(())
    };
    until("the player to notice", left);
    // Still the same run.
    drop(place.terminal().shows(SHOWN));
    assert!(left().is_some());
}

#[test]
fn a_player_that_cannot_start_says_why() {
    let mut place = Place::new();
    place.configure("[playback]\n");
    for args in [&["background"][..], &[]] {
        let output = place.run(args);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("config.toml"));
    }
    place = Place::new();
    place.data = place.data.join("long".repeat(30));
    let output = place.run(&["background"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("socket"));
    let terminal = place.terminal().shows(SHOWN);
    assert!(!place.run(&["kill"]).status.success());
    terminal.press("Q");
    let terminal = terminal.shows("\u{8fd9}");
    terminal.press("q");
    assert!(terminal.process.ended().success());
}

#[test]
fn a_player_goes_on_as_the_build_that_attaches() {
    let mut place = Place::new();
    let mut player = place.headless();
    let old = place.terminal().shows(SHOWN);
    place.update();
    let new = place.terminal().shows(SHOWN);
    assert!(!old.shows("updated").process.ended().success());
    // The same process, as its parent sees it.
    assert!(player.running());
    drop(new);
    assert!(place.run(&["background"]).status.success());
    assert!(place.run(&["kill"]).status.success());
    assert!(player.ended().success());

    // One that runs for its terminals still ends with them.
    let old = place.terminal().shows(SHOWN);
    place.program = env!(concat!("CARGO_BIN_EXE_", env!("CARGO_PKG_NAME"))).into();
    let new = place.terminal().shows(SHOWN);
    old.process.ended();
    drop(new);
    until("the player to end", || place.free().then_some(()));
}

#[test]
fn a_restart_leaves_no_gap_and_no_remains() {
    let place = Place::new();
    let _player = place.headless();
    let first = place.terminal().shows(SHOWN);
    first.shown.lock().unwrap().clear();
    let (stop, stopped) = mpsc::channel::<()>();
    let lock = File::options().write(true).open(place.data.join("lock")).unwrap();
    // As another start or `kill` would.
    let intruder = thread::spawn(move || {
        while stopped.try_recv() == Err(TryRecvError::Empty) {
            if lock.try_lock().is_ok() {
                return true;
            }
        }
        false
    });
    place.configure("[cache]\nmax_mib = 1\n");
    place.restart_for("cache.max_mib");
    let first = first.shows(SHOWN);
    drop(stop);
    assert!(!intruder.join().unwrap(), "the data dir was free during the restart");
    // What the last run drew goes.
    drop(first.shows("\u{1b}[2J"));
}

#[test]
fn a_player_does_not_restart_into_a_broken_config() {
    let mut place = Place::new();
    let player = place.headless();
    let old = place.terminal().shows(SHOWN);
    place.configure("[playback]\n");
    place.update();
    let output = place.run(&["background"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("config.toml"));
    old.press("q");
    assert!(old.process.ended().success());
    assert!(player.ended().success());
}

#[test]
fn edits_of_the_config_file_reach_a_running_player() {
    let place = Place::new();
    let file = place.dir.path().join("config.toml");
    let valid = fs::read_to_string(&file).unwrap();
    // Kept elsewhere and linked to, and replaced as a whole there.
    let kept = place.dir.path().join("kept");
    fs::create_dir(&kept).unwrap();
    let save = |text: &str| {
        fs::write(kept.join("new"), text).unwrap();
        fs::rename(kept.join("new"), kept.join("linked.toml")).unwrap();
    };
    save(&valid);
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(kept.join("linked.toml"), &file).unwrap();

    let mut player = place.headless();
    let first = place.terminal().shows(SHOWN);
    save("[playback");
    let first = first.shows("误");
    // Told to later ones too, without a restart for a file that would not start.
    drop(place.terminal().shows("误"));
    let keys = "[keybindings.global]\nquit = [\"Z\"]\n";
    save(&format!("{valid}{keys}"));
    let first = first.shows("已");

    // Takes a restart, which the next terminal brings.
    save(&format!("{valid}{keys}[cache]\nmax_mib = 1\n"));
    first.shown.lock().unwrap().clear();
    place.restart_for("cache.max_mib");
    assert!(player.running());
    // Came along, and knows the new key.
    let first = first.shows(SHOWN);
    first.press("Z");
    assert!(first.process.ended().success());
    assert!(player.ended().success());
}
