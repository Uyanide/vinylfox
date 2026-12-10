//! Levels of what is heard, banded evenly in pitch, for the spectrum bars.
//!
//! Each update transforms the engine's last heard window; nothing runs while no bars are
//! shown.
//!
//! Reference for the bands and the level scale: mygo-music `internal/player/stream.go:660-760`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};

/// Audio one update looks at; the transform takes the nearest power of two of frames.
const WINDOW: Duration = Duration::from_millis(40);
/// Lowest and highest band edge.
const LOW_HZ: f32 = 40.0;
const HIGH_HZ: f32 = 14_000.0;
/// Band levels from `FLOOR_DB` to `CEILING_DB` span the bar height.
const FLOOR_DB: f32 = -60.0;
const CEILING_DB: f32 = -8.0;
/// A band's level is lifted 1 + `TILT` times where its low edge sits in the pitch range (0 to
/// 1): higher bands carry less energy than the ear credits them with.
const TILT: f32 = 4.0;
/// Time constants a level eases towards a louder and a quieter band with: in this long it
/// covers 1 - 1/e of the way. Rising faster than falling keeps beats visible.
const ATTACK: Duration = Duration::from_millis(60);
const RELEASE: Duration = Duration::from_millis(300);
/// How long a band's peak marker stays after the band last reached it.
const PEAK_HOLD: Duration = Duration::from_millis(600);
/// Bar heights per second squared a peak marker falls with once released.
const PEAK_GRAVITY: f32 = 2.0;
/// Levels below this are silent: easing alone never reaches 0, and the bars must come to rest.
const SILENT: f32 = 1e-3;

pub struct Spectrum {
    fft: Arc<dyn RealToComplex<f32>>,
    /// Hann window, as long as the transform.
    hann: Vec<f32>,
    input: Vec<f32>,
    output: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    /// Bin where each band starts, then where the last one ends.
    edges: Vec<usize>,
    /// Shown level of each band, `0.0..=1.0`.
    levels: Vec<f32>,
    peaks: Vec<Peak>,
    rate: u32,
    updated: Option<Instant>,
}

impl Spectrum {
    /// For audio at `rate`; `WINDOW` stays within what the engine keeps heard.
    pub fn new(rate: u32) -> Self {
        debug_assert!(WINDOW * 2 <= engine::HEARD_MAX, "a window must fit what is kept");
        let frames = (WINDOW.as_secs_f64() * f64::from(rate)) as usize;
        let len = frames.next_power_of_two().max(2);
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(len);
        let hann = (0..len)
            .map(|i| {
                let phase = std::f32::consts::TAU * i as f32 / len as f32;
                0.5 * (1.0 - phase.cos())
            })
            .collect();
        Self {
            input: fft.make_input_vec(),
            output: fft.make_output_vec(),
            scratch: fft.make_scratch_vec(),
            fft,
            hann,
            edges: Vec::new(),
            levels: Vec::new(),
            peaks: Vec::new(),
            rate,
            updated: None,
        }
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Frames of heard audio an update takes.
    pub fn window_len(&self) -> usize {
        self.hann.len()
    }

    /// Eases `bands` levels towards `heard` (`window_len` frames), or towards silence when
    /// nothing plays; peaks follow.
    pub fn update(&mut self, heard: Option<&[f32]>, bands: usize, now: Instant) {
        if self.levels.len() != bands {
            self.edges = edges(bands, self.rate, self.window_len());
            self.levels = vec![0.0; bands];
            self.peaks = vec![Peak::default(); bands];
        }
        let elapsed = self.updated.map_or(Duration::ZERO, |then| now.duration_since(then));
        self.updated = Some(now);
        let ease = |tau: Duration| 1.0 - (-elapsed.as_secs_f32() / tau.as_secs_f32()).exp();
        let (rise, fall) = (ease(ATTACK), ease(RELEASE));
        let target = heard.map(|heard| self.measure(heard));
        for (band, (level, peak)) in self.levels.iter_mut().zip(&mut self.peaks).enumerate() {
            let target = target.as_ref().map_or(0.0, |target| target[band]);
            *level += (target - *level) * if target > *level { rise } else { fall };
            if *level < SILENT {
                *level = 0.0;
            }
            peak.follow(*level, elapsed);
        }
    }

    pub fn levels(&self) -> &[f32] {
        &self.levels
    }

    /// Where each band's peak marker stands, `0.0..=1.0`; 0 for none.
    pub fn peaks(&self) -> impl Iterator<Item = f32> + '_ {
        self.peaks.iter().map(|peak| peak.level)
    }

    /// Every bar and marker is down; further silent updates change nothing.
    pub fn is_still(&self) -> bool {
        self.levels.iter().all(|&level| level <= 0.0)
            && self.peaks.iter().all(|peak| peak.level <= 0.0)
    }

    fn measure(&mut self, heard: &[f32]) -> Vec<f32> {
        for ((slot, sample), weight) in self.input.iter_mut().zip(heard).zip(&self.hann) {
            *slot = sample * weight;
        }
        if self
            .fft
            .process_with_scratch(&mut self.input, &mut self.output, &mut self.scratch)
            .is_err()
        {
            return vec![0.0; self.levels.len()];
        }
        // A full-scale sine peaks at a quarter of the length once Hann-windowed.
        let scale = 4.0 / self.window_len() as f32;
        let bands = self.levels.len();
        self.edges
            .windows(2)
            .enumerate()
            .map(|(band, edge)| {
                let bins = &self.output[edge[0]..edge[1]];
                let mean =
                    bins.iter().map(|bin| bin.norm()).sum::<f32>() / bins.len().max(1) as f32;
                let tilt = 1.0 + TILT * band as f32 / bands.max(1) as f32;
                let db = 20.0 * (mean * scale * tilt + 1e-9).log10();
                ((db - FLOOR_DB) / (CEILING_DB - FLOOR_DB)).clamp(0.0, 1.0)
            })
            .collect()
    }
}

/// The highest level a band reached lately, held, then falling under gravity.
#[derive(Debug, Clone, Copy, Default)]
struct Peak {
    level: f32,
    /// Since the band last reached it.
    held: Duration,
    /// Bar heights per second it falls at.
    speed: f32,
}

impl Peak {
    fn follow(&mut self, level: f32, elapsed: Duration) {
        if level >= self.level {
            *self = Self { level, ..Self::default() };
            return;
        }
        self.held += elapsed;
        if self.held > PEAK_HOLD {
            let dt = elapsed.as_secs_f32();
            self.speed += PEAK_GRAVITY * dt;
            self.level -= self.speed * dt;
        }
        self.level = self.level.max(level);
        if self.level < SILENT {
            self.level = 0.0;
        }
    }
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
    fn a_tone_lifts_its_own_band() {
        let mut spectrum = Spectrum::new(RATE);
        let heard = sine(1000.0, spectrum.window_len());
        let start = Instant::now();
        spectrum.update(Some(&heard), 16, start);
        spectrum.update(Some(&heard), 16, start + Duration::from_secs(1));
        let levels = spectrum.levels();
        let loudest = (0..levels.len()).max_by(|&a, &b| levels[a].total_cmp(&levels[b])).unwrap();
        let edges = edges(16, RATE, spectrum.window_len());
        let bin = 1000.0 / (RATE as f32 / spectrum.window_len() as f32);
        assert!((edges[loudest] as f32..edges[loudest + 1] as f32).contains(&bin.round()));
        assert!(levels[loudest] > 0.9, "{levels:?}");
        assert!(levels[0] < 0.1, "{levels:?}");
    }

    #[test]
    fn more_bands_than_bins_stay_within_the_transform() {
        let mut spectrum = Spectrum::new(1_000);
        let heard = sine(100.0, spectrum.window_len());
        spectrum.update(Some(&heard), 64, Instant::now());
        assert_eq!(spectrum.levels().len(), 64);
    }

    #[test]
    fn levels_ease_both_ways_and_peaks_linger() {
        let mut spectrum = Spectrum::new(RATE);
        let tone = sine(1000.0, spectrum.window_len());
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        spectrum.update(Some(&tone), 8, start);
        spectrum.update(Some(&tone), 8, at(30));
        let levels = spectrum.levels();
        let band = (0..levels.len()).max_by(|&a, &b| levels[a].total_cmp(&levels[b])).unwrap();
        let risen = levels[band];
        spectrum.update(Some(&tone), 8, at(1000));
        let full = spectrum.levels()[band];
        assert!(risen > 0.0 && risen < full * 0.8, "a tone lifts its band over time: {risen}");
        spectrum.update(None, 8, at(1100));
        assert!(spectrum.levels()[band] < full, "the band sinks");
        assert_eq!(spectrum.peaks().nth(band), Some(full), "its marker holds");
        assert!(!spectrum.is_still());
        spectrum.update(None, 8, at(6000));
        assert!(spectrum.is_still());
    }
}
