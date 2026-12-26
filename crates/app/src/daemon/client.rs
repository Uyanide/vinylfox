//! The process of one terminal: it reads and writes the terminal for a player elsewhere.

use std::fs::File;
use std::io::{self, IsTerminal};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::process;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use rustix::event::{PollFd, PollFlags, Timespec, poll};

use super::{ExeId, Request, start, wire};
use crate::consts::LOG_DIR_NAME;
use crate::event::{self, AppEvent};
use crate::link::{TerminalInfo, ToCore, ToTerminal};
use crate::paths::Paths;
use crate::terminal::host::{self, Host};

/// macOS can miss waking a wait for a hangup while another thread reads the terminal, but tells
/// of the hangup to each new wait.
const HANGUP_CHECK: Timespec = Timespec { tv_sec: 1, tv_nsec: 0 };

/// The way to the player, and what the next one has to know after a restart.
struct Link {
    stream: UnixStream,
    info: Option<TerminalInfo>,
}

/// Shows the player behind `stream` in this process's terminal until either ends.
pub fn show(mut stream: UnixStream, paths: &Paths, exe: &ExeId) -> Result<()> {
    crate::panic::install();
    watch_signals()?;
    watch_hangup()?;
    let link = Arc::new(Mutex::new(Link { stream: stream.try_clone()?, info: None }));
    let mut frames = None;
    let mut sent = Ok(());
    let to_player = Arc::clone(&link);
    let host = Host::start(
        |info, to_terminal| {
            let mut link = lock(&link);
            sent = wire::send(&mut link.stream, &info);
            link.info = Some(info);
            frames = Some(to_terminal);
        },
        move |message| {
            if matches!(message, ToCore::Closed) {
                leave(1);
            }
            let mut link = lock(&to_player);
            if let (ToCore::Resize { size, cell }, Some(info)) = (&message, &mut link.info) {
                info.size = *size;
                info.cell = cell.unwrap_or(info.cell);
            }
            // The main thread notices a player that is gone.
            let _ = wire::send(&mut link.stream, &message);
            true
        },
    );
    let result = host.and_then(|host| {
        sent?;
        let frames = frames.context("the terminal did not open")?;
        loop {
            match follow(&mut stream, &host, &frames)? {
                End::Done => break Ok(()),
                End::Restarting => {
                    // The player goes on as it was, which may be paused by now.
                    stream = start::resume(paths, exe, Request::Attach, false)?;
                    let mut link = lock(&link);
                    link.stream = stream.try_clone()?;
                    let Link { stream, info } = &mut *link;
                    wire::send(stream, info.as_ref().context("the terminal is not known")?)?;
                }
                End::Vanished => {
                    let log = paths.data_dir.join(LOG_DIR_NAME);
                    bail!("the player ended unexpectedly, see the log in {}", log.display())
                }
            }
        }
    });
    host::restore();
    host::await_restored(Instant::now() + host::RESTORE_TIMEOUT);
    result
}

enum End {
    Done,
    Restarting,
    Vanished,
}

/// Does what one player says until it lets go of the terminal.
fn follow(stream: &mut UnixStream, host: &Host, frames: &Sender<ToTerminal>) -> Result<End> {
    let mut end = End::Vanished;
    loop {
        match wire::receive_at_terminal(stream) {
            Ok(Some(ToTerminal::Restore)) => {
                host.stop();
                host::restore();
            }
            Ok(Some(ToTerminal::Restarting)) => end = End::Restarting,
            Ok(Some(ToTerminal::Done(None))) => return Ok(End::Done),
            Ok(Some(ToTerminal::Done(Some(failure)))) => bail!(failure),
            Ok(Some(frame)) => {
                let _ = frames.send(frame);
            }
            Ok(None) | Err(_) => return Ok(end),
        }
    }
}

fn lock(link: &Mutex<Link>) -> MutexGuard<'_, Link> {
    link.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Ends the process; the player sees the connection close. No thread is waited for, as the
/// input thread can spin forever once its terminal is gone.
fn leave(code: i32) -> ! {
    host::restore();
    host::await_restored(Instant::now() + host::RESTORE_TIMEOUT);
    process::exit(code)
}

fn watch_signals() -> Result<()> {
    let runtime =
        tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
    let (tx, rx) = mpsc::channel();
    event::spawn_signals(&runtime, tx)?;
    thread::Builder::new().name("signals".into()).spawn(move || {
        let _runtime = runtime;
        if let Ok(AppEvent::Quit(_)) = rx.recv() {
            leave(0);
        }
    })?;
    Ok(())
}

/// Ends the process once its terminal is gone. No signal tells of that where it is not the
/// controlling terminal, and crossterm's reader then never returns
/// [code: crossterm-0.29.0/src/event/source/unix/mio.rs, `try_read` inner loop].
fn watch_hangup() -> Result<()> {
    let stdin = io::stdin();
    // Where crossterm reads from.
    let terminal = if stdin.is_terminal() {
        stdin.as_fd().try_clone_to_owned()?
    } else {
        File::open("/dev/tty").context("cannot open the terminal")?.into()
    };
    thread::Builder::new().name("hangup".into()).spawn(move || {
        loop {
            // Asked for by name: macOS reports no hangup otherwise.
            let mut fds = [PollFd::new(&terminal, PollFlags::HUP)];
            match poll(&mut fds, Some(&HANGUP_CHECK)) {
                Ok(0) => {}
                Ok(_) if fds[0].revents().intersects(PollFlags::HUP | PollFlags::ERR) => {
                    process::exit(1)
                }
                Err(rustix::io::Errno::INTR) => {}
                // This device cannot be watched.
                Ok(_) | Err(_) => return,
            }
        }
    })?;
    Ok(())
}
