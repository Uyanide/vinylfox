//! State shared by the engine handle, the decode thread and the output.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

use crate::consts::OUTPUT_CHANNELS;
use crate::tap::Tap;
use crate::timeline::{Activity, Timeline};
use crate::{Event, Position};

/// Length of the linear volume ramp; avoids clicks on change.
pub const VOLUME_RAMP: Duration = Duration::from_millis(10);

pub type EventSink = Arc<dyn Fn(Event) + Send + Sync>;

pub struct Shared {
    /// The output only try-locks this; the decode thread locks it to flush.
    pub consumer: Mutex<rtrb::Consumer<f32>>,
    /// Output sample rate.
    pub rate: u32,
    pub paused: AtomicBool,
    /// `f32` bits of the linear volume.
    pub volume: AtomicU32,
    /// Frames the output took from the ring.
    pub consumed: AtomicU64,
    /// The decode thread will deliver more audio for the current track.
    pub playing: AtomicBool,
    /// Commands sent and not yet handled that interrupt a read. A count, not a wakeup, which a
    /// read about to start would miss.
    pub interrupts: Arc<AtomicU64>,
    /// Commands sent to the decode thread and not yet handled.
    pub backlog: AtomicU64,
    pub underrun_frames: AtomicU64,
    pub timeline: Mutex<Timeline>,
    /// Written by the decode thread as it fills the ring; never touched by the output.
    pub tap: Mutex<Tap>,
    /// Events taken from the timeline, in order, not yet sent.
    outbox: Mutex<VecDeque<Event>>,
    /// Held while the sink runs, so events go out one at a time.
    delivery: Mutex<()>,
    events: EventSink,
}

impl Shared {
    pub fn new(consumer: rtrb::Consumer<f32>, rate: u32, events: EventSink) -> Self {
        let ring_frames = consumer.buffer().capacity() / OUTPUT_CHANNELS;
        Self {
            consumer: Mutex::new(consumer),
            rate,
            paused: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            consumed: AtomicU64::new(0),
            playing: AtomicBool::new(false),
            interrupts: Arc::default(),
            backlog: AtomicU64::new(0),
            underrun_frames: AtomicU64::new(0),
            timeline: Mutex::new(Timeline::new(rate)),
            tap: Mutex::new(Tap::new(rate, ring_frames)),
            outbox: Mutex::new(VecDeque::new()),
            delivery: Mutex::new(()),
            events,
        }
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    pub fn timeline(&self) -> MutexGuard<'_, Timeline> {
        self.timeline.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn tap(&self) -> MutexGuard<'_, Tap> {
        self.tap.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Applies reached timeline marks and sends their events.
    pub fn report(&self) -> Activity {
        let activity = self.activity();
        self.deliver();
        activity
    }

    pub fn activity(&self) -> Activity {
        self.settle().0.activity(self.paused.load(Ordering::Relaxed))
    }

    /// The current track and position, after applying the marks reached so far.
    pub fn position(&self) -> Option<Position> {
        let (timeline, consumed) = self.settle();
        let position = timeline.position(consumed);
        drop(timeline);
        self.deliver();
        position
    }

    /// The track and position heard at output `frame`, which the output has consumed.
    ///
    /// Events reached stay queued for the next report; this never runs the sink.
    pub fn position_at(&self, frame: u64) -> Option<Position> {
        self.settle_at(frame).position(frame)
    }

    /// Sends an event that no timeline mark carries.
    pub fn emit(&self, event: Event) {
        self.queue(event);
        self.deliver();
    }

    /// Queues an event for the next report, so the calling thread never runs the sink.
    pub fn queue(&self, event: Event) {
        self.outbox.lock().unwrap_or_else(PoisonError::into_inner).push_back(event);
    }

    /// Queues the events of the marks reached by `consumed`, which is returned with the lock.
    fn settle(&self) -> (MutexGuard<'_, Timeline>, u64) {
        let consumed = self.consumed.load(Ordering::Acquire);
        (self.settle_at(consumed), consumed)
    }

    fn settle_at(&self, frame: u64) -> MutexGuard<'_, Timeline> {
        let mut timeline = self.timeline();
        let mut events = Vec::new();
        timeline.advance(frame, &mut events);
        self.outbox.lock().unwrap_or_else(PoisonError::into_inner).extend(events);
        timeline
    }

    /// Sends queued events outside the timeline lock, so the sink may call back into the engine.
    ///
    /// When another call is already sending (or this is a callback from the sink), that
    /// call sends the new events too.
    fn deliver(&self) {
        loop {
            {
                let _turn = match self.delivery.try_lock() {
                    Ok(turn) => turn,
                    Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                    Err(TryLockError::WouldBlock) => return,
                };
                loop {
                    let next =
                        self.outbox.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
                    let Some(event) = next else { break };
                    (self.events)(event);
                }
            }
            // An event queued while the last one was being sent saw the turn taken.
            if self.outbox.lock().unwrap_or_else(PoisonError::into_inner).is_empty() {
                return;
            }
        }
    }
}

/// Output-side state: the volume as currently ramped.
pub struct Renderer {
    volume: f32,
    /// Volume change per frame while ramping.
    step: f32,
}

impl Renderer {
    pub fn new(shared: &Shared) -> Self {
        let ramp_frames = (VOLUME_RAMP.as_secs_f64() * f64::from(shared.rate)).max(1.0);
        Self { volume: shared.volume(), step: (1.0 / ramp_frames) as f32 }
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
        let step = self.step;
        for frame in data.as_chunks_mut::<OUTPUT_CHANNELS>().0 {
            self.volume += (target - self.volume).clamp(-step, step);
            for sample in frame {
                *sample *= self.volume;
            }
        }
    }
}
