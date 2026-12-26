//! The thread that writes frames to the terminal, so a terminal that reads slowly or not at all
//! holds up drawing and nothing else.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, Sender};

use crate::event::{AppEvent, FrontEvent, FrontId};
use crate::worker::Worker;

/// Nothing is being written.
const IDLE: u8 = 0;
/// A frame is being written.
const WRITING: u8 = 1;
/// A frame is being written and the main loop waits to draw the next one.
const AWAITED: u8 = 2;

/// Holds at most one frame: a queue of them would show the past on a slow terminal.
pub struct Output {
    frames: Sender<Vec<u8>>,
    state: Arc<AtomicU8>,
    worker: Worker,
}

impl Output {
    /// `write` puts a whole frame out. A failed one ends the thread and the main loop.
    pub fn spawn(
        front: FrontId,
        mut write: impl FnMut(&[u8]) -> io::Result<()> + Send + 'static,
        events: Sender<AppEvent>,
    ) -> io::Result<Self> {
        let (frames, queued) = mpsc::channel::<Vec<u8>>();
        let state = Arc::new(AtomicU8::new(IDLE));
        let shared = Arc::clone(&state);
        let worker = Worker::spawn("output", move || {
            for frame in queued {
                if let Err(err) = write(&frame) {
                    let _ = events.send(AppEvent::Front(front, FrontEvent::Output(Err(err))));
                    return;
                }
                if shared.swap(IDLE, Ordering::AcqRel) == AWAITED {
                    let _ = events.send(AppEvent::Front(front, FrontEvent::Output(Ok(()))));
                }
            }
        })?;
        Ok(Self { frames, state, worker })
    }

    /// Whether the last frame is out. If not, `FrontEvent::Output` follows once it is.
    ///
    /// Asked before drawing: a frame drawn and then dropped would stay in the baseline the next
    /// one is compared against, and its cells would never reach the terminal.
    pub fn ready(&self) -> bool {
        self.state
            .compare_exchange(WRITING, AWAITED, Ordering::AcqRel, Ordering::Acquire)
            .is_err_and(|state| state == IDLE)
    }

    /// Hands over a frame; only after `ready`.
    pub fn send(&self, frame: Vec<u8>) {
        self.state.store(WRITING, Ordering::Release);
        // The thread ends early only on a failed write, after which `ready` stays false.
        let _ = self.frames.send(frame);
    }

    /// Lets the thread end after the frame it is writing.
    pub fn close(self) -> Worker {
        self.worker
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::TEST_WAIT;

    #[test]
    fn a_stalled_terminal_holds_one_frame_and_wakes_the_loop_once_it_reads() {
        let (written, frames) = mpsc::channel();
        let (read, gate) = mpsc::channel::<()>();
        let (tx, events) = mpsc::channel();
        let output = Output::spawn(
            FrontId::next(),
            move |frame| {
                gate.recv().map_err(io::Error::other)?;
                written.send(frame.to_vec()).map_err(io::Error::other)
            },
            tx,
        )
        .unwrap();
        assert!(output.ready());
        output.send(b"one".to_vec());
        assert!(!output.ready());
        assert!(!output.ready());
        assert!(events.try_recv().is_err());
        read.send(()).unwrap();
        assert!(matches!(
            events.recv_timeout(TEST_WAIT),
            Ok(AppEvent::Front(_, FrontEvent::Output(Ok(()))))
        ));
        assert_eq!(frames.recv_timeout(TEST_WAIT).unwrap(), b"one");
        assert!(output.ready());

        output.send(b"two".to_vec());
        drop(read);
        assert!(matches!(
            events.recv_timeout(TEST_WAIT),
            Ok(AppEvent::Front(_, FrontEvent::Output(Err(_))))
        ));
        assert!(!output.ready());
        output.close().join_for_test();
    }
}
