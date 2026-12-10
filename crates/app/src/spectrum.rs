//! Levels of what is heard, banded evenly in pitch, for the spectrum bars.
//!
//! Each update transforms the engine's last heard window; nothing runs while no bars are
//! shown.
//!
//! Bands follow mygo-music `internal/player/stream.go:660-760`. Level scale and motion follow
//! cava `cavacore.c`: linear amplitude, automatic sensitivity, gravity, then an integral.

use std::sync::Arc;
use std::time::{Duration, Instant};

use realfft::num_complex::Complex;
use realfft::{RealFftPlanner, RealToComplex};

/// Audio one update looks at; the transform takes the nearest power of two of frames. As
/// cava's 4096 frames at 48 kHz: shorter windows jitter from frame to frame.
const WINDOW: Duration = Duration::from_millis(85);
/// Lowest and highest band edge.
const LOW_HZ: f32 = 40.0;
const HIGH_HZ: f32 = 14_000.0;
/// A band's amplitude is weighted by its top frequency to this power (cava `cavacore.c:300`):
/// higher bands carry less energy than the ear credits them with.
const EQ_EXPONENT: f32 = 0.85;
/// A falling band drops from where it last rose along a parabola, reaching 0 after this
/// long: cava's gravity at its default noise reduction, `cavacore.c:447-466`.
const FALL: Duration = Duration::from_millis(336);
/// Time constant the shown level follows the fallen one with: cava's integral, 0.77 a frame
/// at 66 frames a second (`cavacore.c:469`).
const SMOOTHING: Duration = Duration::from_millis(58);
/// Sensitivity drift per second, as natural logarithms (cava `cavacore.c:482-493`): down
/// while any band overshoots the top, slowly up while sound plays.
const SENS_DOWN: f32 = -1.33;
const SENS_UP: f32 = 0.066;
/// Extra rise until the first overshoot, so a fresh analysis finds its scale within a second.
const SENS_START: f32 = 6.29;
/// How long a band's peak marker stays after the band last reached it.
const PEAK_HOLD: Duration = Duration::from_millis(500);
/// Bar heights per second squared a peak marker falls with once released.
const PEAK_GRAVITY: f32 = 1.0;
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
    bands: Vec<Band>,
    /// What a band's weighted amplitude is multiplied by to reach the bar scale.
    sens: f32,
    /// No band has overshot yet: the sensitivity is still looking for its scale.
    starting: bool,
    rate: u32,
    updated: Option<Instant>,
}

#[derive(Debug, Clone, Copy, Default)]
struct Band {
    /// Shown, `0.0..=1.0`.
    level: f32,
    /// Where the band last rose to, and how long it has fallen since.
    top: f32,
    falling: Duration,
    /// The level after gravity, before smoothing.
    fallen: f32,
    peak: Peak,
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
            bands: Vec::new(),
            sens: 1.0,
            starting: true,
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

    /// Moves `bands` levels towards `heard` (`window_len` frames), or towards silence when
    /// nothing plays; peaks follow.
    pub fn update(&mut self, heard: Option<&[f32]>, bands: usize, now: Instant) {
        if self.bands.len() != bands {
            self.edges = edges(bands, self.rate, self.window_len());
            self.bands = vec![Band::default(); bands];
        }
        let elapsed = self.updated.map_or(Duration::ZERO, |then| now.duration_since(then));
        self.updated = Some(now);
        let sounding = heard.filter(|heard| heard.iter().any(|&sample| sample != 0.0));
        let measured = sounding.map(|heard| self.measure(heard));
        let ease = 1.0 - (-elapsed.as_secs_f32() / SMOOTHING.as_secs_f32()).exp();
        let mut overshoot = false;
        for (i, band) in self.bands.iter_mut().enumerate() {
            let raw = measured.as_ref().map_or(0.0, |measured| measured[i] * self.sens);
            band.fall(raw, elapsed);
            band.level += (band.fallen - band.level) * ease;
            if band.level > 1.0 {
                overshoot = true;
                band.level = 1.0;
            } else if band.level < SILENT {
                band.level = 0.0;
            }
            band.peak.follow(band.level, elapsed);
        }
        if measured.is_some() {
            let rate = match (overshoot, self.starting) {
                (true, _) => SENS_DOWN,
                (false, true) => SENS_UP + SENS_START,
                (false, false) => SENS_UP,
            };
            self.sens *= (rate * elapsed.as_secs_f32()).exp();
            self.starting &= !overshoot;
        }
    }

    pub fn levels(&self) -> impl Iterator<Item = f32> + '_ {
        self.bands.iter().map(|band| band.level)
    }

    /// Where each band's peak marker stands, `0.0..=1.0`; 0 for none.
    pub fn peaks(&self) -> impl Iterator<Item = f32> + '_ {
        self.bands.iter().map(|band| band.peak.level)
    }

    /// Every bar and marker is down; further silent updates change nothing.
    pub fn is_still(&self) -> bool {
        self.bands.iter().all(|band| band.level <= 0.0 && band.peak.level <= 0.0)
    }

    /// Each band's mean amplitude, weighted; a full-scale sine reads 1 before weighting.
    fn measure(&mut self, heard: &[f32]) -> Vec<f32> {
        for ((slot, sample), weight) in self.input.iter_mut().zip(heard).zip(&self.hann) {
            *slot = sample * weight;
        }
        if self
            .fft
            .process_with_scratch(&mut self.input, &mut self.output, &mut self.scratch)
            .is_err()
        {
            return vec![0.0; self.bands.len()];
        }
        // A full-scale sine peaks at a quarter of the length once Hann-windowed.
        let scale = 4.0 / self.window_len() as f32;
        let bin_hz = self.rate as f32 / self.window_len() as f32;
        self.edges
            .windows(2)
            .map(|edge| {
                let bins = &self.output[edge[0]..edge[1]];
                let mean =
                    bins.iter().map(|bin| bin.norm()).sum::<f32>() / bins.len().max(1) as f32;
                let top = edge[1] as f32 * bin_hz;
                mean * scale * (top / LOW_HZ).powf(EQ_EXPONENT)
            })
            .collect()
    }
}

impl Band {
    /// Takes `raw` when it rises above the falling level, else lets gravity pull the band down
    /// from where it last rose, never below `raw`.
    fn fall(&mut self, raw: f32, elapsed: Duration) {
        self.falling += elapsed;
        let t = self.falling.as_secs_f32() / FALL.as_secs_f32();
        let fallen = self.top * (1.0 - t * t).max(0.0);
        if raw >= fallen {
            (self.top, self.falling, self.fallen) = (raw, Duration::ZERO, raw);
        } else {
            self.fallen = fallen;
        }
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
    const FRAME: Duration = Duration::from_millis(33);

    fn sine(hz: f32, len: usize) -> Vec<f32> {
        (0..len).map(|i| (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin()).collect()
    }

    /// Updates once a frame for `frames` frames from `start`, hearing `heard`; returns the end.
    fn run(spectrum: &mut Spectrum, heard: Option<&[f32]>, start: Instant, frames: u32) -> Instant {
        let mut at = start;
        for _ in 0..frames {
            at += FRAME;
            spectrum.update(heard, 16, at);
        }
        at
    }

    fn loudest(spectrum: &Spectrum) -> usize {
        let levels: Vec<f32> = spectrum.levels().collect();
        (0..levels.len()).max_by(|&a, &b| levels[a].total_cmp(&levels[b])).unwrap()
    }

    #[test]
    fn a_tone_fills_its_own_band_and_little_else() {
        let mut spectrum = Spectrum::new(RATE);
        let tone = sine(1000.0, spectrum.window_len());
        run(&mut spectrum, Some(&tone), Instant::now(), 60);
        let levels: Vec<f32> = spectrum.levels().collect();
        let band = loudest(&spectrum);
        let edges = edges(16, RATE, spectrum.window_len());
        let bin = 1000.0 / (RATE as f32 / spectrum.window_len() as f32);
        assert!((edges[band] as f32..edges[band + 1] as f32).contains(&bin.round()));
        assert!(levels[band] > 0.9, "the scale finds the loudest band: {levels:?}");
        assert!(levels[0] < 0.1, "{levels:?}");
    }

    #[test]
    fn a_silenced_band_falls_and_its_marker_lingers() {
        let mut spectrum = Spectrum::new(RATE);
        let tone = sine(1000.0, spectrum.window_len());
        let at = run(&mut spectrum, Some(&tone), Instant::now(), 60);
        let band = loudest(&spectrum);
        let full = spectrum.levels().nth(band).unwrap();
        let at = run(&mut spectrum, None, at, 3);
        let level = spectrum.levels().nth(band).unwrap();
        assert!(level < full && level > 0.0, "it falls, not at once: {level}");
        assert!(spectrum.peaks().nth(band).unwrap() >= full, "its marker holds");
        // Gravity, then the smoothing's tail.
        let at = run(&mut spectrum, None, at, 25);
        assert_eq!(spectrum.levels().nth(band), Some(0.0), "down within a second");
        assert!(!spectrum.is_still(), "the marker is still up");
        run(&mut spectrum, None, at, 120);
        assert!(spectrum.is_still());
    }

    #[test]
    fn more_bands_than_bins_stay_within_the_transform() {
        let mut spectrum = Spectrum::new(1_000);
        let heard = sine(100.0, spectrum.window_len());
        spectrum.update(Some(&heard), 64, Instant::now());
        assert_eq!(spectrum.levels().count(), 64);
    }
}
