//! Named threads that can be joined with a deadline.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::Instant;

pub struct Worker {
    handle: JoinHandle<()>,
    /// Never sent on; disconnects when the thread ends.
    done: Receiver<()>,
}

impl Worker {
    pub fn spawn(name: &str, body: impl FnOnce() + Send + 'static) -> std::io::Result<Self> {
        let (done_tx, done) = mpsc::channel();
        let handle = thread::Builder::new().name(name.into()).spawn(move || {
            // Dropped on every exit path, telling `finish` the thread is ending.
            let _done = done_tx;
            body();
        })?;
        Ok(Self { handle, done })
    }

    /// Joins if the thread ends by `deadline`, else leaves it to process exit.
    ///
    /// Callers ask the thread to stop first; this only bounds the wait.
    pub fn finish(self, deadline: Instant) {
        let name = self.handle.thread().name().unwrap_or_default().to_owned();
        let timeout = deadline.saturating_duration_since(Instant::now());
        if let Err(RecvTimeoutError::Timeout) = self.done.recv_timeout(timeout) {
            tracing::warn!("{name} thread did not stop; leaving it to process exit");
        } else if self.handle.join().is_err() {
            tracing::error!("{name} thread panicked");
        }
    }
}
