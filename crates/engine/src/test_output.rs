//! An output without a sound card: the caller pulls frames by hand.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::consts::OUTPUT_CHANNELS;
use crate::output::PERIOD_FRAMES;
use crate::shared::{Renderer, Shared};

const TEST_POLL: Duration = Duration::from_millis(1);

pub struct TestOutput {
    shared: Arc<Shared>,
    renderer: Renderer,
}

impl TestOutput {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        let renderer = Renderer::new(&shared);
        Self { shared, renderer }
    }

    /// Renders `frames` interleaved stereo frames, then sends the events they reached.
    ///
    /// First waits until every command sent took effect and the engine decoded that much,
    /// or will decode no more (silence fills the rest).
    pub fn render(&mut self, frames: usize) -> Vec<f32> {
        self.render_counted(frames).0
    }

    /// `render`, also returning how many frames came from the engine rather than silence.
    fn render_counted(&mut self, frames: usize) -> (Vec<f32>, usize) {
        let mut data = vec![0.0; frames * OUTPUT_CHANNELS];
        loop {
            let settled = self.shared.backlog.load(Ordering::SeqCst) == 0;
            let decoding = self.shared.playing.load(Ordering::SeqCst);
            let paused = self.shared.paused.load(Ordering::Relaxed);
            if settled && (paused || !decoding || self.queued() >= data.len()) {
                break;
            }
            std::thread::sleep(TEST_POLL);
        }
        let before = self.shared.consumed.load(Ordering::Acquire);
        self.renderer.render(&self.shared, &mut data, true);
        let taken = self.shared.consumed.load(Ordering::Acquire) - before;
        self.shared.report();
        (data, taken as usize)
    }

    /// Renders everything the engine will deliver; must not be paused.
    pub fn render_to_end(&mut self) -> Vec<f32> {
        assert!(!self.shared.paused.load(Ordering::Relaxed), "paused output never ends");
        let mut all = Vec::new();
        loop {
            let (data, taken) = self.render_counted(PERIOD_FRAMES as usize);
            all.extend_from_slice(&data[..taken * OUTPUT_CHANNELS]);
            if self.drained() && self.queued() == 0 {
                return all;
            }
        }
    }

    fn queued(&self) -> usize {
        self.shared.consumer.lock().unwrap_or_else(std::sync::PoisonError::into_inner).slots()
    }

    /// No command is pending and the current track, if any, is fully decoded.
    fn drained(&self) -> bool {
        self.shared.backlog.load(Ordering::SeqCst) == 0
            && !self.shared.playing.load(Ordering::SeqCst)
    }
}
