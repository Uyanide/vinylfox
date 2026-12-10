//! A copy of the output as it enters the ring, mixed to mono, so readers can look at what is
//! heard without touching the output callback.
//!
//! Frames are numbered like `Shared::consumed`; a flush rewinds the numbering, and the frames
//! written again replace the dropped ones.

use std::time::Duration;

use crate::consts::OUTPUT_CHANNELS;

/// Longest stretch of heard audio a read returns.
pub const HEARD_MAX: Duration = Duration::from_millis(200);

pub struct Tap {
    /// Frame `n` sits at `n % len`.
    samples: Vec<f32>,
    /// Frames of `HEARD_MAX`.
    heard: usize,
}

impl Tap {
    /// Holds `ahead` frames (the ring) plus `HEARD_MAX` at `rate`: whatever the decode thread
    /// wrote ahead, the heard window is still there.
    pub fn new(rate: u32, ahead: usize) -> Self {
        let heard = (HEARD_MAX.as_secs_f64() * f64::from(rate)).ceil() as usize;
        Self { samples: vec![0.0; ahead + heard], heard }
    }

    /// Records interleaved output `out` as the frames from `first` on.
    pub fn write(&mut self, first: u64, out: &[f32]) {
        let len = self.samples.len() as u64;
        for (frame, samples) in (first..).zip(out.as_chunks::<OUTPUT_CHANNELS>().0) {
            let mono = samples.iter().sum::<f32>() / OUTPUT_CHANNELS as f32;
            self.samples[(frame % len) as usize] = mono;
        }
    }

    /// Fills `into` with the frames just before `end`; frames before the first one, or more
    /// than `HEARD_MAX` back, read as silence.
    pub fn read(&self, end: u64, into: &mut [f32]) {
        let len = self.samples.len() as u64;
        let take = into.len().min(self.heard).min(usize::try_from(end).unwrap_or(usize::MAX));
        let (silent, heard) = into.split_at_mut(into.len() - take);
        silent.fill(0.0);
        for (slot, frame) in heard.iter_mut().zip(end - take as u64..end) {
            *slot = self.samples[(frame % len) as usize];
        }
    }
}
