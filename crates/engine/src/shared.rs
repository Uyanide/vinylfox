//! State shared by the engine handle, the decode thread and the output.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::Event;
use crate::consts::{OUTPUT_CHANNELS, VOLUME_RAMP_FRAMES};
use crate::timeline::Timeline;

pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;

pub struct Shared {
    /// The output only try-locks this; the decode thread locks it to flush.
    pub consumer: Mutex<rtrb::Consumer<f32>>,
    /// Output sample rate.
    pub rate: u32,
    pub paused: AtomicBool,
    /// `f32` bits of the linear volume.
    pub volume: AtomicU32,
    /// Frames removed from the ring by the output or by a flush.
    pub consumed: AtomicU64,
    /// The decode thread will deliver more audio for the current track.
    pub playing: AtomicBool,
    /// Commands sent to the decode thread and not yet handled.
    pub backlog: AtomicU64,
    pub underrun_frames: AtomicU64,
    pub timeline: Mutex<Timeline>,
    pub events: EventSink,
}

impl Shared {
    pub fn new(consumer: rtrb::Consumer<f32>, rate: u32, events: EventSink) -> Self {
        Self {
            consumer: Mutex::new(consumer),
            rate,
            paused: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            consumed: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            backlog: AtomicU64::new(0),
            underrun_frames: AtomicU64::new(0),
            timeline: Mutex::new(Timeline::new(rate)),
            events,
        }
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    pub fn timeline(&self) -> MutexGuard<'_, Timeline> {
        self.timeline.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Applies reached timeline marks and sends their events.
    ///
    /// Sends under the timeline lock, so events from concurrent callers keep their order.
    pub fn report(&self) {
        let mut events = Vec::new();
        let mut timeline = self.timeline();
        timeline.advance(self.consumed.load(Ordering::Acquire), &mut events);
        for event in events {
            (self.events)(event);
        }
    }
}

/// Output-side state: the volume as currently ramped.
pub struct Renderer {
    volume: f32,
}

impl Renderer {
    pub fn new(shared: &Shared) -> Self {
        Self { volume: shared.volume() }
    }

    /// Fills `data` (interleaved stereo) from the ring; never blocks unless `wait` is set.
    pub fn render(&mut self, shared: &Shared, data: &mut [f32], wait: bool) {
        if shared.paused.load(Ordering::Relaxed) {
            data.fill(0.0);
            return;
        }
        let consumer = if wait {
            Some(shared.consumer.lock().unwrap_or_else(PoisonError::into_inner))
        } else {
            // Contended only while the decode thread flushes.
            shared.consumer.try_lock().ok()
        };
        let Some(mut consumer) = consumer else {
            data.fill(0.0);
            return;
        };
        let n = consumer.slots().min(data.len());
        let n = n - n % OUTPUT_CHANNELS;
        if let Ok(chunk) = consumer.read_chunk(n) {
            let (a, b) = chunk.as_slices();
            data[..a.len()].copy_from_slice(a);
            data[a.len()..n].copy_from_slice(b);
            chunk.commit_all();
        }
        // Counted before unlocking, so a flush never sees frames dequeued but not counted.
        shared.consumed.fetch_add((n / OUTPUT_CHANNELS) as u64, Ordering::Release);
        drop(consumer);
        self.apply_volume(&mut data[..n], shared.volume());
        if n < data.len() {
            data[n..].fill(0.0);
            if shared.playing.load(Ordering::Relaxed) {
                let missing = (data.len() - n) / OUTPUT_CHANNELS;
                shared.underrun_frames.fetch_add(missing as u64, Ordering::Relaxed);
            }
        }
    }

    /// Linear ramp towards `target`, so volume changes do not click.
    fn apply_volume(&mut self, data: &mut [f32], target: f32) {
        if self.volume == target && target == 1.0 {
            return;
        }
        let step = 1.0 / VOLUME_RAMP_FRAMES as f32;
        for frame in data.as_chunks_mut::<OUTPUT_CHANNELS>().0 {
            self.volume += (target - self.volume).clamp(-step, step);
            for sample in frame {
                *sample *= self.volume;
            }
        }
    }
}
