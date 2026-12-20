//! An output without a sound card: the caller pulls frames by hand.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::consts::OUTPUT_CHANNELS;
use crate::output::PERIOD_FRAMES;
use crate::shared::{Renderer, Shared};

const TEST_POLL: Duration = Duration::from_millis(1);
const PULL_TIMEOUT: Duration = Duration::from_secs(5);

pub struct TestOutput {
    chunk_samples: usize,
    shared: Arc<Shared>,
    renderer: Renderer,
}

impl TestOutput {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        let renderer = Renderer::new(&shared);
        let consumer = shared.consumer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let chunk_samples =
            consumer.buffer().capacity().min(PERIOD_FRAMES as usize * OUTPUT_CHANNELS);
        drop(consumer);
        assert!(chunk_samples > 0, "test output requires room for a frame");
        Self { shared, renderer, chunk_samples }
    }

    /// Renders `frames` interleaved stereo frames, then sends the events they reached.
    ///
    /// Waits for pending commands even for zero frames. Pauses and the end of playback
    /// leave the remaining frames silent.
    pub fn render(&mut self, frames: usize) -> Vec<f32> {
        let mut data = vec![0.0; frames * OUTPUT_CHANNELS];
        let mut rest = data.as_mut_slice();
        while rest.len() > self.chunk_samples {
            let (chunk, tail) = rest.split_at_mut(self.chunk_samples);
            self.pull(chunk);
            rest = tail;
        }
        self.pull(rest);
        self.shared.report();
        data
    }

    /// Returns the number of frames consumed, excluding silence added by the renderer.
    fn pull(&mut self, data: &mut [f32]) -> usize {
        let start = Instant::now();
        loop {
            let backlog = self.shared.backlog.load(Ordering::SeqCst);
            let decoding = self.shared.playing.load(Ordering::SeqCst);
            let paused = self.shared.paused.load(Ordering::Relaxed);
            if backlog == 0 && (paused || !decoding || self.queued() >= data.len()) {
                break;
            }
            assert!(
                start.elapsed() < PULL_TIMEOUT,
                "test output stalled: requested {} frames, queued {}, backlog {backlog}, decoding {decoding}, paused {paused}",
                data.len() / OUTPUT_CHANNELS,
                self.queued() / OUTPUT_CHANNELS,
            );
            std::thread::sleep(TEST_POLL);
        }
        let before = self.shared.consumed.load(Ordering::Acquire);
        self.renderer.render(&self.shared, data, true);
        let taken = self.shared.consumed.load(Ordering::Acquire) - before;
        taken as usize
    }

    /// Renders everything the engine will deliver; must not be paused.
    pub fn render_to_end(&mut self) -> Vec<f32> {
        assert!(!self.shared.paused.load(Ordering::Relaxed), "paused output never ends");
        let mut data = vec![0.0; self.chunk_samples];
        let mut all = Vec::new();
        loop {
            let taken = self.pull(&mut data);
            self.shared.report();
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
