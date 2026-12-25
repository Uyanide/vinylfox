//! Levels of one channel of what is heard, banded evenly in pitch.
//!
//! Each update transforms the engine's last heard window; nothing runs while the visualizer
//! is hidden.
//!
//! Levels are this window's alone: the visualizer does all smoothing over time.
//!
//! Bands follow mygo-music `internal/player/stream.go:660-760`; levels use a fixed power-law
//! curve with a subtracted floor.

use std::sync::Arc;
use std::time::Duration;

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};

/// Audio one update looks at; the transform takes the nearest power of two of frames. As
/// cava's 4096 frames at 48 kHz: shorter windows jitter from frame to frame.
const WINDOW: Duration = Duration::from_millis(85);
/// The window rises over this share of its length and falls over the rest, its newest audio: a
/// peak this late shows an onset sooner than a symmetric Hann window of the same length.
///
/// The steep side leaks more: -28 dB instead of -54 dB 60 Hz from a tone at 48 kHz.
const WINDOW_RISE: f32 = 7.0 / 8.0;
/// Lowest and highest band edge.
const LOW_HZ: f32 = 40.0;
const HIGH_HZ: f32 = 14_000.0;
/// A band's amplitude is weighted by its top frequency to this power: higher bands carry
/// less energy than the ear credits them with.
const EQ_EXPONENT: f32 = 0.70;
/// Weighted amplitude subtracted before the power curve, so quiet bands drop to the floor
/// despite the steep slope near zero; calibrated to the -18 LUFS ReplayGain target.
const NOISE_FLOOR: f32 = 0.0075;
/// Fixed gain and power exponent mapping weighted amplitude to a level at -18 LUFS. A gain that
/// adapts, as cava's, pins single bands at the ceiling and inflates quiet passages.
const GAIN: f32 = 3.3;
const POWER: f32 = 0.55;

pub struct Spectrum {
    fft: Arc<dyn RealToComplex<f32>>,
    /// Weights of the heard frames, oldest first, as long as the transform.
    window: Vec<f32>,
    input: Vec<f32>,
    output: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    /// Bin where each band starts, then where the last one ends.
    edges: Vec<usize>,
    /// Per band, `0.0..=1.0`.
    levels: Vec<f32>,
    rate: u32,
}

impl Spectrum {
    /// For audio at `rate`; `WINDOW` stays within what the engine keeps heard.
    pub fn new(rate: u32) -> Self {
        debug_assert!(WINDOW * 2 <= engine::HEARD_MAX, "a window must fit what is kept");
        let frames = (WINDOW.as_secs_f64() * f64::from(rate)) as usize;
        let len = frames.next_power_of_two().max(2);
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(len);
        Self {
            input: fft.make_input_vec(),
            output: fft.make_output_vec(),
            scratch: fft.make_scratch_vec(),
            fft,
            window: window(len),
            edges: Vec::new(),
            levels: Vec::new(),
            rate,
        }
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Frames of heard audio an update takes.
    pub fn window_len(&self) -> usize {
        self.window.len()
    }

    /// Takes `bands` levels from `heard` (`window_len` frames), or silence when nothing plays.
    pub fn update(&mut self, heard: Option<&[f32]>, bands: usize) {
        if self.levels.len() != bands {
            self.edges = edges(bands, self.rate, self.window_len());
            self.levels = vec![0.0; bands];
        }
        match heard.filter(|heard| heard.iter().any(|&sample| sample != 0.0)) {
            Some(heard) => self.measure(heard),
            None => self.levels.fill(0.0),
        }
    }

    pub fn levels(&self) -> impl Iterator<Item = f32> + '_ {
        self.levels.iter().copied()
    }

    /// Every level is down.
    pub fn is_still(&self) -> bool {
        self.levels.iter().all(|&level| level <= 0.0)
    }

    /// Each band's fixed power-law level in `0.0..=1.0`.
    fn measure(&mut self, heard: &[f32]) {
        for ((slot, sample), weight) in self.input.iter_mut().zip(heard).zip(&self.window) {
            *slot = sample * weight;
        }
        if self
            .fft
            .process_with_scratch(&mut self.input, &mut self.output, &mut self.scratch)
            .is_err()
        {
            self.levels.fill(0.0);
            return;
        }
        let len = self.window_len() as f32;
        // A full-scale sine peaks at a quarter of the length once windowed: the
        // weights average one half.
        let scale = 4.0 / len;
        let bin_hz = self.rate as f32 / len;
        for (level, edge) in self.levels.iter_mut().zip(self.edges.windows(2)) {
            let bins = &self.output[edge[0]..edge[1]];
            let mean = bins.iter().map(|bin| bin.norm()).sum::<f32>() / bins.len().max(1) as f32;
            let top = edge[1] as f32 * bin_hz;
            let amp = mean * scale * (top / LOW_HZ).powf(EQ_EXPONENT);
            *level = ((amp - NOISE_FLOOR).max(0.0) * GAIN).powf(POWER).min(1.0);
        }
    }
}

/// Halves of two Hann windows, the longer one rising to the peak and the shorter one falling.
fn window(len: usize) -> Vec<f32> {
    let rise = len as f32 * WINDOW_RISE;
    let fall = len as f32 - rise;
    (0..len)
        .map(|i| {
            let i = i as f32;
            let phase = if i < rise { i / rise } else { (len as f32 - i) / fall };
            (std::f32::consts::FRAC_PI_2 * phase).sin().powi(2)
        })
        .collect()
}

/// Bins splitting `LOW_HZ..HIGH_HZ` into `bands` equal pitch steps, each band at least one
/// bin wide while the bins last; bands past them are empty.
fn edges(bands: usize, rate: u32, len: usize) -> Vec<usize> {
    let last = len / 2;
    let bin_hz = rate as f32 / len as f32;
    let (low, high) = (LOW_HZ.ln(), HIGH_HZ.min(rate as f32 / 2.0).ln());
    let mut edges: Vec<usize> = (0..=bands)
        .map(|i| {
            let hz = (low + (high - low) * i as f32 / bands.max(1) as f32).exp();
            ((hz / bin_hz).round() as usize).clamp(1, last)
        })
        .collect();
    for i in 1..edges.len() {
        edges[i] = edges[i].max(edges[i - 1] + 1).min(last + 1);
    }
    edges
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn sine(hz: f32, len: usize) -> Vec<f32> {
        (0..len).map(|i| (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin()).collect()
    }

    #[test]
    fn a_tone_fills_its_own_band_and_little_else() {
        let mut spectrum = Spectrum::new(RATE);
        let tone = sine(1000.0, spectrum.window_len());
        spectrum.update(Some(&tone), 16);
        let levels: Vec<f32> = spectrum.levels().collect();
        let band = (0..levels.len()).max_by(|&a, &b| levels[a].total_cmp(&levels[b])).unwrap();
        let edges = edges(16, RATE, spectrum.window_len());
        let bin = 1000.0 / (RATE as f32 / spectrum.window_len() as f32);
        assert!((edges[band] as f32..edges[band + 1] as f32).contains(&bin.round()));
        assert!(levels[band] > 0.9, "the tone fills its own band: {levels:?}");
        assert_eq!(levels[0], 0.0, "silent bands stay at the floor: {levels:?}");
    }

    #[test]
    fn more_bands_than_bins_stay_within_the_transform() {
        let mut spectrum = Spectrum::new(1_000);
        let heard = sine(100.0, spectrum.window_len());
        spectrum.update(Some(&heard), 64);
        assert_eq!(spectrum.levels().count(), 64);
    }
}
