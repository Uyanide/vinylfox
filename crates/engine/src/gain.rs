//! ReplayGain: the factor a track plays at, and the ramp between factors.

use std::time::Duration;

use provider::{Gain, ReplayGain};

use crate::consts::OUTPUT_CHANNELS;

/// Length of the linear ramp when a playing track's gain changes; avoids clicks.
pub const GAIN_RAMP: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReplayGainMode {
    #[default]
    Track,
    /// Album gain, else track gain.
    Album,
    Off,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ReplayGainSettings {
    pub mode: ReplayGainMode,
    /// Added to every tagged gain before peak limiting.
    pub preamp_db: f32,
    /// Applied to tracks without a gain for the mode; no peak limits it.
    pub untagged_db: f32,
}

impl ReplayGainSettings {
    /// Linear factor for a track tagged with `gain`; always finite and non-negative.
    ///
    /// Playback can still clip where the resampler overshoots or a boosted track states no peak;
    /// accepted over a limiter.
    pub fn factor(&self, gain: &ReplayGain) -> f32 {
        // Providers are not trusted: a NaN would spread through the resampler into later
        // tracks, a negative peak would invert the phase.
        let usable = |gain: Option<Gain>| gain.filter(|gain| gain.db.is_finite());
        let tagged = match self.mode {
            ReplayGainMode::Off => return 1.0,
            ReplayGainMode::Track => usable(gain.track),
            ReplayGainMode::Album => usable(gain.album).or(usable(gain.track)),
        };
        let factor = match tagged {
            None => linear(self.untagged_db),
            Some(tagged) => {
                let peak = tagged.peak.filter(|peak| peak.is_finite() && *peak > 0.0);
                let factor = linear(tagged.db + self.preamp_db);
                peak.map_or(factor, |peak| factor.min(1.0 / peak))
            }
        };
        // Overflows only for gains beyond any real use (~+770 dB).
        if factor.is_finite() { factor } else { 1.0 }
    }

    /// Non-finite values become 0 dB.
    pub fn sanitized(self) -> Self {
        let finite = |db: f32| if db.is_finite() { db } else { 0.0 };
        Self { preamp_db: finite(self.preamp_db), untagged_db: finite(self.untagged_db), ..self }
    }
}

pub fn linear(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// The factor applied to one track's stereo frames, ramping linearly when it changes.
#[derive(Debug)]
pub struct Level {
    current: f32,
    target: f32,
    /// Change per frame while ramping.
    step: f32,
    /// Frames left until `target`.
    remaining: u32,
    ramp_frames: u32,
}

impl Level {
    pub fn new(factor: f32, rate: u32) -> Self {
        let ramp_frames = (GAIN_RAMP.as_secs_f64() * f64::from(rate)).round().max(1.0) as u32;
        Self { current: factor, target: factor, step: 0.0, remaining: 0, ramp_frames }
    }

    /// Ramps to `factor` from the next frame on.
    pub fn ramp_to(&mut self, factor: f32) {
        self.target = factor;
        self.step = (factor - self.current) / self.ramp_frames as f32;
        self.remaining = self.ramp_frames;
    }

    /// Takes `factor` at once; for audio that starts afresh, e.g. after a flush.
    pub fn jump_to(&mut self, factor: f32) {
        (self.current, self.target, self.remaining) = (factor, factor, 0);
    }

    /// Settles any ramp at its target.
    pub fn settle(&mut self) {
        self.jump_to(self.target);
    }

    pub fn apply(&mut self, frames: &mut [f32]) {
        if self.remaining == 0 {
            if self.current != 1.0 {
                frames.iter_mut().for_each(|sample| *sample *= self.current);
            }
            return;
        }
        for frame in frames.as_chunks_mut::<OUTPUT_CHANNELS>().0 {
            if self.remaining > 0 {
                self.remaining -= 1;
                self.current =
                    if self.remaining == 0 { self.target } else { self.current + self.step };
            }
            frame.iter_mut().for_each(|sample| *sample *= self.current);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factor_per_mode() {
        let gain = |db, peak| Some(Gain { db, peak });
        let both = ReplayGain { track: gain(-6.0, None), album: gain(9.0, Some(0.5)) };
        let track_only = ReplayGain { track: gain(-6.0, Some(0.9)), album: None };
        let untagged = ReplayGain::default();
        let nan_album = ReplayGain { album: gain(f32::NAN, None), ..track_only };
        let negative_peak = ReplayGain { track: gain(-6.0, Some(-0.5)), album: None };
        let overflowing = ReplayGain { track: gain(f32::MAX, None), album: None };
        let settings = |mode, preamp_db| ReplayGainSettings { mode, preamp_db, untagged_db: -3.0 };
        let cases = [
            (settings(ReplayGainMode::Track, 0.0), both, linear(-6.0)),
            (settings(ReplayGainMode::Track, 2.0), both, linear(-4.0)),
            // +9 dB would raise the 0.5 peak past full scale.
            (settings(ReplayGainMode::Album, 0.0), both, 2.0),
            (settings(ReplayGainMode::Album, 0.0), track_only, linear(-6.0)),
            (settings(ReplayGainMode::Track, 2.0), untagged, linear(-3.0)),
            (settings(ReplayGainMode::Off, 2.0), both, 1.0),
            (settings(ReplayGainMode::Off, 2.0), untagged, 1.0),
            // Unusable values from a provider.
            (settings(ReplayGainMode::Album, 0.0), nan_album, linear(-6.0)),
            (settings(ReplayGainMode::Track, 0.0), negative_peak, linear(-6.0)),
            (settings(ReplayGainMode::Track, 0.0), overflowing, 1.0),
        ];
        for (settings, gain, expected) in cases {
            let factor = settings.factor(&gain);
            assert!((factor - expected).abs() < 1e-6, "{settings:?} {gain:?}: {factor}");
        }
    }

    #[test]
    fn ramp_reaches_the_target_and_holds() {
        let mut level = Level::new(1.0, 48_000);
        let n = level.ramp_frames as usize;
        level.ramp_to(0.5);
        let mut frames = vec![1.0; (n + 10) * OUTPUT_CHANNELS];
        level.apply(&mut frames);
        let left: Vec<f32> = frames.iter().step_by(OUTPUT_CHANNELS).copied().collect();
        assert!(left.windows(2).all(|w| w[1] <= w[0]), "not monotonic");
        assert!(left[0] < 1.0 && left[0] > 0.99, "first frame {}", left[0]);
        assert!(left[n - 1..].iter().all(|&s| s == 0.5), "{:?}", &left[n - 2..]);
    }
}
