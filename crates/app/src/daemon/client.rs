//! The process of one terminal: it reads and writes the terminal for a player elsewhere.

use std::fs::File;
use std::io::{self, IsTerminal};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use rustix::event::{PollFd, PollFlags, Timespec, poll};

use super::wire;
use crate::consts::LOG_DIR_NAME;
use crate::event::{self, AppEvent};
use crate::link::{ToCore, ToTerminal};
use crate::terminal::host::{self, Host};

/// macOS can miss waking a wait for a hangup while another thread reads the terminal, but tells
/// of the hangup to each new wait.
const HANGUP_CHECK: Timespec = Timespec { tv_sec: 1, tv_nsec: 0 };

/// Shows the player behind `stream` in this process's terminal until either ends.
pub fn show(mut stream: UnixStream, data_dir: &Path) -> Result<()> {
    crate::panic::install();
    watch_signals()?;
    watch_hangup()?;
    let link = Arc::new(Mutex::new(stream.try_clone()?));
    let mut frames = None;
    let mut sent = Ok(());
    let to_player = Arc::clone(&link);
    let host = Host::start(
        |info, to_terminal| {
            sent = wire::send(&mut *lock(&link), &info);
            frames = Some(to_terminal);
        },
        move |message| {
            if matches!(message, ToCore::Closed) {
                leave(1);
            }
            // The main thread notices a player that is gone.
            let _ = wire::send(&mut *lock(&to_player), &message);
            true
        },
    );
    let restored = || {
        host::restore();
        host::await_restored(Instant::now() + host::RESTORE_TIMEOUT);
    };
    let started = host.and_then(|host| Ok((host, sent?)));
    let (host, ()) = started.inspect_err(|_| restored())?;
    let frames = frames.expect("a started host opened its terminal");
    let done = loop {
        match wire::receive_at_terminal(&mut stream) {
            Ok(Some(ToTerminal::Restore)) => {
                host.stop();
                host::restore();
            }
            Ok(Some(ToTerminal::Done(failure))) => break Some(failure),
            Ok(Some(frame)) => {
                let _ = frames.send(frame);
            }
            Ok(None) | Err(_) => break None,
        }
    };
    host.stop();
    restored();
    match done {
        Some(None) => Ok(()),
        Some(Some(failure)) => bail!(failure),
        None => {
            let log = data_dir.join(LOG_DIR_NAME);
            bail!("the player ended unexpectedly, see the log in {}", log.display())
        }
    }
}

fn lock(link: &Mutex<UnixStream>) -> std::sync::MutexGuard<'_, UnixStream> {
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
