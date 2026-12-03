//! State shared by the decode thread, the audio callback and the status reporter.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();

pub fn elapsed_secs() -> f64 {
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

pub fn now_ns() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

#[macro_export]
macro_rules! log {
    ($($arg:tt)*) => {
        eprintln!("[{:9.3}] {}", $crate::shared::elapsed_secs(), format!($($arg)*))
    };
}

/// An event that becomes audible once the callback consumes up to `frame`.
pub struct Marker {
    pub frame: u64,
    pub label: String,
    pub since: Option<Instant>,
}

pub struct Shared {
    /// The callback only try-locks this; the decode thread locks it to flush.
    pub consumer: Mutex<rtrb::Consumer<f32>>,
    pub sample_rate: u32,
    pub channels: usize,
    pub paused: AtomicBool,
    /// True while the decode thread still expects to deliver audio.
    pub active: AtomicBool,
    /// f32 bits of the user volume.
    pub volume: AtomicU32,
    /// Frames removed from the ring by the callback or by a flush.
    pub consumed: AtomicU64,
    pub underrun_frames: AtomicU64,
    pub callbacks: AtomicU64,
    pub last_callback_ns: AtomicU64,
    pub max_callback_gap_ns: AtomicU64,
    pub markers: Mutex<VecDeque<Marker>>,
}

impl Shared {
    pub fn new(consumer: rtrb::Consumer<f32>, sample_rate: u32, channels: usize, volume: f32) -> Self {
        Self {
            consumer: Mutex::new(consumer),
            sample_rate,
            channels,
            paused: AtomicBool::new(false),
            active: AtomicBool::new(false),
            volume: AtomicU32::new(volume.to_bits()),
            consumed: AtomicU64::new(0),
            underrun_frames: AtomicU64::new(0),
            callbacks: AtomicU64::new(0),
            last_callback_ns: AtomicU64::new(0),
            max_callback_gap_ns: AtomicU64::new(0),
            markers: Mutex::new(VecDeque::new()),
        }
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    pub fn push_marker(&self, frame: u64, label: String, since: Option<Instant>) {
        self.markers.lock().unwrap().push_back(Marker { frame, label, since });
    }

    /// Logs markers the callback has reached.
    pub fn report_markers(&self) {
        let consumed = self.consumed.load(Ordering::Acquire);
        let mut markers = self.markers.lock().unwrap();
        while markers.front().is_some_and(|m| m.frame <= consumed) {
            let m = markers.pop_front().unwrap();
            match m.since {
                Some(t) => crate::log!("audible: {} (+{:.1} ms)", m.label, t.elapsed().as_secs_f64() * 1e3),
                None => crate::log!("audible: {}", m.label),
            }
        }
    }
}
