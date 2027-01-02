//! Audio made on the spot, so the program needs no files beside it.

use std::fs::File;
use std::io::{BufWriter, Result, Write};
use std::path::Path;

/// Plenty for the tones here, and small files.
const RATE: u32 = 16_000;
/// Against full scale: audible, and not unpleasant for minutes.
const LEVEL: f64 = 0.1;

/// Writes a steady tone as mono 16-bit WAV.
pub fn tone(path: &Path, hz: f64, secs: u32) -> Result<()> {
    let frames = RATE * secs;
    let bytes = frames * 2;
    let mut file = BufWriter::new(File::create(path)?);
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + bytes).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    // PCM, one channel.
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?;
    file.write_all(&RATE.to_le_bytes())?;
    file.write_all(&(RATE * 2).to_le_bytes())?;
    file.write_all(&2u16.to_le_bytes())?;
    file.write_all(&16u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&bytes.to_le_bytes())?;
    for frame in 0..frames {
        let phase = std::f64::consts::TAU * hz * f64::from(frame) / f64::from(RATE);
        let sample = (phase.sin() * LEVEL * f64::from(i16::MAX)) as i16;
        file.write_all(&sample.to_le_bytes())?;
    }
    file.flush()
}
