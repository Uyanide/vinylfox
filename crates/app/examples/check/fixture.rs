//! Audio made on the spot, so the program needs no files beside it.

use std::fs::File;
use std::io::{BufWriter, Result, Write};
use std::path::Path;

/// Plenty for a tone that is only to be told from others, and a small file.
const TONE_RATE: u32 = 16_000;
/// Against full scale: audible, and not unpleasant for minutes.
const LEVEL: f64 = 0.1;

/// Writes a steady tone.
pub fn tone(path: &Path, hz: f64, secs: u32) -> Result<()> {
    stereo(path, TONE_RATE, 0..TONE_RATE * secs, |t| [(hz * t).fract(); 2])
}

/// Writes the `frames` of a sound as 16-bit WAV. `phases` gives the phase of the left and the
/// right sine at a time in seconds, in turns.
pub fn stereo(
    path: &Path,
    rate: u32,
    frames: std::ops::Range<u32>,
    phases: impl Fn(f64) -> [f64; 2],
) -> Result<()> {
    const FRAME: u32 = 4;
    let bytes = (frames.end - frames.start) * FRAME;
    let mut file = BufWriter::new(File::create(path)?);
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + bytes).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    // PCM, two channels.
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&2u16.to_le_bytes())?;
    file.write_all(&rate.to_le_bytes())?;
    file.write_all(&(rate * FRAME).to_le_bytes())?;
    file.write_all(&(FRAME as u16).to_le_bytes())?;
    file.write_all(&16u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&bytes.to_le_bytes())?;
    for frame in frames {
        for phase in phases(f64::from(frame) / f64::from(rate)) {
            let sample = (std::f64::consts::TAU * phase).sin() * LEVEL * f64::from(i16::MAX);
            file.write_all(&(sample.round() as i16).to_le_bytes())?;
        }
    }
    file.flush()
}
