//! Events merged into the main loop: terminal input and OS signals.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};

use anyhow::Result;
use crossterm::event::{self, Event, KeyEvent};
use tokio::runtime::Runtime;

use crate::consts::{INPUT_JOIN_TIMEOUT, INPUT_POLL};

#[derive(Debug)]
pub enum AppEvent {
    Key(KeyEvent),
    /// Size is read at draw time.
    Resize,
    Quit(QuitReason),
}

#[derive(Debug, Clone, Copy)]
pub enum QuitReason {
    Key,
    Signal(&'static str),
    /// Terminal input failed, e.g. the terminal was closed.
    InputClosed,
}

impl fmt::Display for QuitReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key => f.write_str("quit key"),
            Self::Signal(name) => f.write_str(name),
            Self::InputClosed => f.write_str("terminal input closed"),
        }
    }
}

pub struct InputThread {
    handle: JoinHandle<()>,
    /// Never sent on; disconnects when the thread ends.
    done: Receiver<()>,
}

impl InputThread {
    /// Joins if the thread ends within `INPUT_JOIN_TIMEOUT`, else leaves it to process exit.
    ///
    /// After a hangup crossterm can spin inside `poll` forever, ignoring its timeout
    /// [code: crossterm-0.29.0/src/event/source/unix/mio.rs, `try_read` inner loop].
    pub fn finish(self) {
        if let Err(RecvTimeoutError::Timeout) = self.done.recv_timeout(INPUT_JOIN_TIMEOUT) {
            tracing::warn!("input thread did not stop; leaving it to process exit");
        } else if self.handle.join().is_err() {
            tracing::error!("input thread panicked");
        }
    }
}

/// Reads terminal input until `stop` is set; polls so it can be joined.
pub fn spawn_input(tx: Sender<AppEvent>, stop: Arc<AtomicBool>) -> Result<InputThread> {
    let (done_tx, done) = mpsc::channel();
    let reader = move || {
        // Dropped on every exit path, telling `finish` the thread is ending.
        let _done = done_tx;
        while !stop.load(Ordering::SeqCst) {
            let event = match event::poll(INPUT_POLL) {
                Ok(false) => continue,
                Ok(true) => event::read(),
                Err(err) => Err(err),
            };
            let app_event = match event {
                Ok(Event::Key(key)) => AppEvent::Key(key),
                Ok(Event::Resize(..)) => AppEvent::Resize,
                Ok(_) => continue,
                Err(err) => {
                    tracing::warn!("terminal input failed: {err}");
                    let _ = tx.send(AppEvent::Quit(QuitReason::InputClosed));
                    return;
                }
            };
            if tx.send(app_event).is_err() {
                return;
            }
        }
    };
    let handle = thread::Builder::new().name("input".into()).spawn(reader)?;
    Ok(InputThread { handle, done })
}

/// Turns termination signals into `Quit`; Windows equivalents are not handled yet.
#[cfg(unix)]
pub fn spawn_signals(runtime: &Runtime, tx: Sender<AppEvent>) -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let _guard = runtime.enter();
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    runtime.spawn(async move {
        let name = tokio::select! {
            _ = interrupt.recv() => "SIGINT",
            _ = terminate.recv() => "SIGTERM",
            _ = hangup.recv() => "SIGHUP",
        };
        let _ = tx.send(AppEvent::Quit(QuitReason::Signal(name)));
    });
    Ok(())
}

#[cfg(not(unix))]
pub fn spawn_signals(runtime: &Runtime, tx: Sender<AppEvent>) -> Result<()> {
    runtime.spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = tx.send(AppEvent::Quit(QuitReason::Signal("Ctrl-C")));
        }
    });
    Ok(())
}
