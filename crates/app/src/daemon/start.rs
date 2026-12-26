//! Finding the data dir's player, starting and ending it.

use std::fs::File;
use std::io;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rustix::process::{Pid, Signal, kill_process, setsid};

use super::{Answer, ExeId, Hello, Request, wire};
use crate::app::{Lifetime, Restart};
use crate::consts::{APP_NAME, LOG_DIR_NAME, SOCKET_FILE_NAME};
use crate::paths::{self, DataLock, Paths};

/// How a started player ends before it could say anything: another one has the data dir, or
/// that takes no socket. Apart from the codes of clap (2) and a panic (101).
pub const TAKEN: u8 = 3;
pub const NO_SOCKET: u8 = 4;

const POLL: Duration = Duration::from_millis(10);
/// Between attempts at a data dir that another process has.
const RETRY: Duration = Duration::from_millis(100);
/// How long that one may take to end or to open its socket.
const TAKEN_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a player has to end before it is told again: one that restarts misses the first.
const KILL_AGAIN: Duration = Duration::from_millis(500);
/// Above the time a player takes to end in the worst case.
const KILL_TIMEOUT: Duration = Duration::from_secs(15);

/// How long a player may take to open its socket again after the old one closed.
const RESTART_TIMEOUT: Duration = Duration::from_secs(5);

const UNKNOWN_PROGRAM: &str = "cannot locate this program";

pub enum Reached {
    /// A player that agreed to the request.
    Player(UnixStream),
    /// None can run here, as the data dir takes no socket.
    NoSocket,
    /// The started one failed and said why.
    Failed,
}

/// Has the data dir's player agree to `request`, after starting one with `player` if there is
/// none.
pub fn reach(
    paths: &Paths,
    exe: &ExeId,
    request: Request,
    play: bool,
    mut player: Command,
) -> Result<Reached> {
    let hello = Hello {
        request,
        exe: exe.clone(),
        program: std::env::current_exe().context(UNKNOWN_PROGRAM)?,
        config: paths.config_explicit.then(|| paths.config_file.clone()),
        resumed: false,
        play,
    };
    let mut taken_since = None;
    let mut started: Option<Child> = None;
    loop {
        if let Some(mut stream) = connect(&paths.data_dir)? {
            match greet(&mut stream, &hello)? {
                Some(Answer::Welcome) => {
                    // Whether it is that player or lost to another, its end is to be collected.
                    if let Some(mut child) = started {
                        thread::Builder::new().name("player".into()).spawn(move || child.wait())?;
                    }
                    return Ok(Reached::Player(stream));
                }
                Some(Answer::Restarting) => {
                    // Says nothing more; it closes with the old player.
                    let _ = io::copy(&mut stream, &mut io::sink());
                    return resume(paths, exe, request, play).map(Reached::Player);
                }
                Some(Answer::Refused(reason)) => bail!(reason),
                // It ended, or failed to start.
                None => {}
            }
        }
        let Some(child) = &mut started else {
            started = Some(player.spawn().context("cannot start the player")?);
            continue;
        };
        let Some(status) = child.try_wait()? else {
            thread::sleep(POLL);
            continue;
        };
        match status.code().and_then(|code| u8::try_from(code).ok()) {
            Some(NO_SOCKET) => return Ok(Reached::NoSocket),
            Some(TAKEN) => {
                let since = *taken_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= TAKEN_TIMEOUT {
                    bail!(paths::taken(&paths.data_dir));
                }
                thread::sleep(RETRY);
                started = None;
            }
            Some(1..) => return Ok(Reached::Failed),
            // By a signal, or as someone asked it to.
            _ => bail!("the player ended"),
        }
    }
}

/// Has the player agree to `request` once it is back from a restart.
pub fn resume(paths: &Paths, exe: &ExeId, request: Request, play: bool) -> Result<UnixStream> {
    let hello = Hello {
        request,
        exe: exe.clone(),
        program: std::env::current_exe().context(UNKNOWN_PROGRAM)?,
        config: None,
        resumed: true,
        play,
    };
    let since = Instant::now();
    while since.elapsed() < RESTART_TIMEOUT {
        if let Some(mut stream) = connect(&paths.data_dir)? {
            match greet(&mut stream, &hello)? {
                Some(Answer::Welcome) => return Ok(stream),
                Some(Answer::Refused(reason)) => bail!(reason),
                Some(Answer::Restarting) | None => {}
            }
        }
        thread::sleep(POLL);
    }
    let log = paths.data_dir.join(LOG_DIR_NAME);
    bail!("the player did not come back from a restart, see the log in {}", log.display())
}

/// Goes on as the player `restart` describes, in this process: a service manager keeps track of
/// it. Hands the lock over, so nothing else gets the data dir in between. Returns only on
/// failure.
pub fn exec(paths: &Paths, restart: &Restart, lock: DataLock) -> anyhow::Error {
    let mut command = Command::new(&restart.program);
    // One that stays needs no more than one of a service, wherever it came from.
    command.arg(if restart.lifetime == Lifetime::Kept { "headless" } else { "player" });
    if restart.play {
        command.arg("--play");
    }
    name_paths(&mut command, paths);
    command.stdin(lock.into_file());
    let program = restart.program.display();
    anyhow::Error::new(command.exec()).context(format!("cannot restart as {program}"))
}

/// Whether `program` runs here and takes the config: a player that went on as one that does not
/// would be lost.
pub fn check(program: &Path, config: Option<&Path>) -> Result<()> {
    let mut command = Command::new(program);
    command.arg("check");
    if let Some(config) = config {
        command.arg("--config").arg(config);
    }
    let output = command
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("cannot run {}", program.display()))?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said = said.trim();
    let reason = said.strip_prefix(APP_NAME).and_then(|said| said.strip_prefix(": "));
    bail!("{} cannot take over: {}", program.display(), reason.unwrap_or(said))
}

/// What the player that `reach` starts does first.
pub fn detach() -> Result<()> {
    match setsid() {
        // After a restart it is out already.
        Ok(_) | Err(rustix::io::Errno::PERM) => Ok(()),
        Err(err) => Err(err).context("cannot leave the terminal's session"),
    }
}

/// Gives up the starter's standard error, for a player whose failures go to the log from here.
pub fn release_stderr() -> io::Result<()> {
    rustix::stdio::dup2_stderr(File::options().write(true).open("/dev/null")?)?;
    Ok(())
}

/// A command that starts a player apart from this process's terminal.
pub fn player(paths: &Paths) -> Result<Command> {
    let mut command = Command::new(std::env::current_exe().context(UNKNOWN_PROGRAM)?);
    command.arg("player");
    name_paths(&mut command, paths);
    // Holds on to no directory of the starter's, which could then not be unmounted.
    command.current_dir("/").stdin(Stdio::null()).stdout(Stdio::null());
    Ok(command)
}

fn name_paths(command: &mut Command, paths: &Paths) {
    command.arg("--data-dir").arg(&paths.data_dir);
    if paths.config_explicit {
        command.arg("--config").arg(&paths.config_file);
    }
}

/// Ends the data dir's player and returns once another can start.
pub fn kill(data_dir: &Path) -> Result<()> {
    let since = Instant::now();
    let mut told = None;
    while data_dir.exists() {
        // One that starts or restarts has the lock but no socket yet.
        if let Some(stream) = connect(data_dir)? {
            let pid = peer(stream).context("cannot identify the player process")?;
            match kill_process(pid, Signal::TERM) {
                Ok(()) | Err(rustix::io::Errno::SRCH) => told = Some(pid),
                Err(err) => return Err(err).context("cannot stop the player"),
            }
        }
        let turn = Instant::now();
        while turn.elapsed() < KILL_AGAIN {
            if paths::try_lock_data_dir(data_dir)?.is_some() {
                return Ok(());
            }
            thread::sleep(POLL);
        }
        match told {
            Some(pid) if since.elapsed() >= KILL_TIMEOUT => {
                bail!("the player (process {pid}) is not exiting")
            }
            None if since.elapsed() >= TAKEN_TIMEOUT => bail!(paths::taken(data_dir)),
            _ => {}
        }
    }
    Ok(())
}

/// The process that listens at the other end.
fn peer(stream: UnixStream) -> Result<Pid> {
    stream.set_nonblocking(true)?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_io().build()?;
    let _guard = runtime.enter();
    let credentials = tokio::net::UnixStream::from_std(stream)?.peer_cred()?;
    credentials.pid().and_then(Pid::from_raw).context("the system did not report its process id")
}

/// `None` if no player listens.
fn connect(data_dir: &Path) -> Result<Option<UnixStream>> {
    match UnixStream::connect(data_dir.join(SOCKET_FILE_NAME)) {
        Ok(stream) => Ok(Some(stream)),
        Err(err) => match err.kind() {
            // None was there, or it crashed.
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => Ok(None),
            // The path is too long for a socket.
            io::ErrorKind::InvalidInput => Ok(None),
            _ => Err(err).context("cannot connect to the player"),
        },
    }
}

/// `None` if the player ends without an answer.
fn greet(stream: &mut UnixStream, hello: &Hello) -> io::Result<Option<Answer>> {
    match wire::send(stream, hello).and_then(|()| wire::receive(stream)) {
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::BrokenPipe
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::UnexpectedEof
            ) =>
        {
            Ok(None)
        }
        answer => answer,
    }
}
