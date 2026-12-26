//! The terminal half: takes the terminal over, reads its input, writes finished frames to it and
//! hands it back.

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event,
};
use crossterm::execute;
use crossterm::terminal::{
    EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode,
};

use crate::consts::{INPUT_POLL, THREAD_JOIN_TIMEOUT};
use crate::link::{TerminalInfo, ToCore, ToTerminal};
use crate::terminal::probe::{self, CellTracker, LateReplies};
use crate::worker::Worker;

/// How long the process waits for the terminal to take its normal state back. A slow one first
/// reads the frame being written; one that reads nothing is left as it is.
pub const RESTORE_TIMEOUT: Duration = Duration::from_secs(2);

/// Who the terminal belongs to.
#[derive(Clone, Copy, PartialEq)]
enum Owner {
    Shell,
    /// Raw mode and the alternate screen are on.
    App,
    /// On its way back to the shell.
    Restoring,
}

static OWNER: Mutex<Owner> = Mutex::new(Owner::Shell);
static RESTORED: Condvar = Condvar::new();

/// Never held while writing, so asking who owns the terminal does not wait for it.
fn owner() -> MutexGuard<'static, Owner> {
    OWNER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts returning the terminal to its normal state; safe to call any number of times.
///
/// A thread of its own does it, as the terminal may not be reading; `await_restored` waits.
pub fn restore() {
    {
        let mut owner = owner();
        if *owner != Owner::App {
            return;
        }
        *owner = Owner::Restoring;
    }
    if let Err(err) = std::thread::Builder::new().name("restore".into()).spawn(write_restore) {
        tracing::warn!("cannot restore the terminal in the background: {err}");
        write_restore();
    }
}

/// Errors are ignored: after a hangup the terminal may already be gone.
///
/// Raw mode ends last: before, the terminal would echo mouse reports and translate newlines
/// in the frame still being written.
fn write_restore() {
    // Waits for the frame being written to end.
    let mut stdout = io::stdout().lock();
    let _ = execute!(
        stdout,
        EndSynchronizedUpdate,
        DisableMouseCapture,
        DisableBracketedPaste,
        LeaveAlternateScreen,
        Show
    );
    let _ = disable_raw_mode();
    drop(stdout);
    *owner() = Owner::Shell;
    RESTORED.notify_all();
}

/// Waits until a started `restore` is done, at most until `deadline`; returns whether it is.
///
/// Past the deadline it ends raw mode itself, which needs no reading terminal.
pub fn await_restored(deadline: Instant) -> bool {
    let timeout = deadline.saturating_duration_since(Instant::now());
    let (owner, _) = RESTORED
        .wait_timeout_while(owner(), timeout, |owner| *owner == Owner::Restoring)
        .unwrap_or_else(PoisonError::into_inner);
    let restored = *owner != Owner::Restoring;
    drop(owner);
    if !restored {
        let _ = disable_raw_mode();
    }
    restored
}

/// Takes over the terminal; marked so once raw mode is on, so a later failure is undone and a
/// failed start (no tty) writes nothing to stdout.
fn enter() -> Result<()> {
    enable_raw_mode().context("cannot set up the terminal")?;
    *owner() = Owner::App;
    // Without bracketed paste, pasted text arrives as keys and fires their actions.
    // Mouse capture reports motion too, which hover needs.
    execute!(io::stdout(), EnterAlternateScreen, Hide, EnableBracketedPaste, EnableMouseCapture)?;
    Ok(())
}

/// Writes a frame unless the terminal was handed back (a panic on another thread restores it
/// before the process ends).
fn write_frame(frame: &[u8]) -> io::Result<()> {
    // Held from the ownership check through the last write, so the restore cannot land
    // mid-frame.
    let mut stdout = io::stdout().lock();
    if *owner() != Owner::App {
        return Ok(());
    }
    stdout.write_all(frame)?;
    stdout.flush()
}

/// The threads that serve the terminal once the app has it.
///
/// Writing has a thread of its own, so a terminal that reads slowly or not at all holds up
/// drawing and nothing else.
pub struct Host {
    stop: Arc<AtomicBool>,
    input: Worker,
    output: Worker,
    failure: Receiver<io::Error>,
}

impl Host {
    /// Takes the terminal over and asks what it can do; `open` gets the answer and where frames
    /// go. All that happens there from then on goes to `send`, which returns false once the
    /// core is gone.
    pub fn start(
        open: impl FnOnce(TerminalInfo, Sender<ToTerminal>),
        send: impl Fn(ToCore) -> bool + Clone + Send + 'static,
    ) -> Result<Self> {
        enter()?;
        let (info, replies) = probe::run()?;
        let (failed, failure) = mpsc::channel();
        let (frames, output) = spawn_output(write_frame, send.clone(), failed)?;
        let stop = Arc::default();
        let cell = CellTracker::new(info.cell);
        open(info, frames);
        let input = spawn_input(replies, cell, send, Arc::clone(&stop))?;
        Ok(Self { stop, input, output, failure })
    }

    /// Asks the input thread to end; the output thread ends with the frame sender.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// Why frames could not be written, if that is what closed the terminal.
    pub fn failure(&self) -> Option<io::Error> {
        self.failure.try_recv().ok()
    }

    /// Waits for the threads after `stop` and `restore`, both called at `since`.
    pub fn finish(self, since: Instant) {
        self.input.finish(since + THREAD_JOIN_TIMEOUT);
        self.output.finish(since + RESTORE_TIMEOUT);
    }
}

/// `write` puts a whole frame out. A failed one ends the thread.
fn spawn_output(
    mut write: impl FnMut(&[u8]) -> io::Result<()> + Send + 'static,
    send: impl Fn(ToCore) -> bool + Send + 'static,
    failed: Sender<io::Error>,
) -> io::Result<(Sender<ToTerminal>, Worker)> {
    let (frames, queued) = mpsc::channel();
    let worker = Worker::spawn("output", move || {
        for message in queued {
            // The process that runs this half acts on the others.
            let ToTerminal::Frame(frame) = message else { continue };
            if let Err(err) = write(&frame) {
                tracing::warn!("cannot write to the terminal: {err}");
                let _ = failed.send(err);
                send(ToCore::Closed);
                return;
            }
            if !send(ToCore::Drawn) {
                return;
            }
        }
    })?;
    Ok((frames, worker))
}

/// Reads terminal input until `stop` is set; polls so it can be joined.
///
/// A hangup can make crossterm spin inside `poll` forever, past any join deadline
/// [code: crossterm-0.29.0/src/event/source/unix/mio.rs, `try_read` inner loop].
fn spawn_input(
    mut replies: LateReplies,
    cell: Option<CellTracker>,
    send: impl Fn(ToCore) -> bool + Send + 'static,
    stop: Arc<AtomicBool>,
) -> io::Result<Worker> {
    Worker::spawn("input", move || {
        while !stop.load(Ordering::SeqCst) {
            let event = match event::poll(INPUT_POLL) {
                Ok(false) => continue,
                Ok(true) => event::read(),
                Err(err) => Err(err),
            };
            let message = match event {
                Ok(Event::Key(key)) if replies.consumes(key) => continue,
                Ok(Event::Key(key)) => ToCore::Input(ui::Input::Key(key)),
                Ok(Event::Paste(text)) => ToCore::Input(ui::Input::Paste(text)),
                Ok(Event::Mouse(mouse)) => ToCore::Input(ui::Input::Mouse(mouse)),
                // Several can wait here; the size now is the one the next frame needs.
                Ok(Event::Resize(width, height)) => ToCore::Resize {
                    size: crossterm::terminal::size().unwrap_or((width, height)).into(),
                    cell: cell.as_ref().and_then(CellTracker::read),
                },
                Ok(_) => continue,
                Err(err) => {
                    tracing::warn!("terminal input failed: {err}");
                    send(ToCore::Closed);
                    return;
                }
            };
            if !send(message) {
                return;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::TEST_WAIT;

    #[test]
    fn each_frame_is_acknowledged_once_the_terminal_took_it() {
        let (written, frames) = mpsc::channel();
        let (read, gate) = mpsc::channel::<()>();
        let (tx, messages) = mpsc::channel();
        let (failed, failure) = mpsc::channel();
        let write = move |frame: &[u8]| {
            gate.recv().map_err(io::Error::other)?;
            written.send(frame.to_vec()).map_err(io::Error::other)
        };
        let (output, worker) =
            spawn_output(write, move |message| tx.send(message).is_ok(), failed).unwrap();
        output.send(ToTerminal::Frame(b"one".to_vec())).unwrap();
        assert!(messages.try_recv().is_err());
        read.send(()).unwrap();
        assert!(matches!(messages.recv_timeout(TEST_WAIT), Ok(ToCore::Drawn)));
        assert_eq!(frames.recv_timeout(TEST_WAIT).unwrap(), b"one");

        output.send(ToTerminal::Frame(b"two".to_vec())).unwrap();
        drop(read);
        assert!(matches!(messages.recv_timeout(TEST_WAIT), Ok(ToCore::Closed)));
        assert!(failure.try_recv().is_ok());
        worker.join_for_test();
    }
}
