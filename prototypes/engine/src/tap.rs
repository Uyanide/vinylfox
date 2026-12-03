//! PCM tap written as a 32-bit float WAV, plus the gapless analyzer that reads it.

use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use anyhow::{Result, bail};

use crate::consts::analyze as k;

pub struct WavTap {
    out: BufWriter<File>,
    samples: u64,
}

impl WavTap {
    pub fn create(path: &Path, rate: u32, channels: u16) -> Result<Self> {
        let mut out = BufWriter::new(File::create(path)?);
        let block = channels as u32 * 4;
        out.write_all(b"RIFF\0\0\0\0WAVEfmt ")?;
        out.write_all(&16u32.to_le_bytes())?;
        out.write_all(&3u16.to_le_bytes())?; // IEEE float
        out.write_all(&channels.to_le_bytes())?;
        out.write_all(&rate.to_le_bytes())?;
        out.write_all(&(rate * block).to_le_bytes())?;
        out.write_all(&(block as u16).to_le_bytes())?;
        out.write_all(&32u16.to_le_bytes())?;
        out.write_all(b"data\0\0\0\0")?;
        Ok(Self { out, samples: 0 })
    }

    pub fn write(&mut self, samples: &[f32]) {
        for s in samples {
            let _ = self.out.write_all(&s.to_le_bytes());
        }
        self.samples += samples.len() as u64;
    }
}

impl Drop for WavTap {
    fn drop(&mut self) {
        let data = (self.samples * 4) as u32;
        let _ = (|| -> std::io::Result<()> {
            self.out.flush()?;
            let f = self.out.get_mut();
            f.seek(SeekFrom::Start(4))?;
            f.write_all(&(36 + data).to_le_bytes())?;
            f.seek(SeekFrom::Start(40))?;
            f.write_all(&data.to_le_bytes())
        })();
    }
}

/// Reads a WAV written by [`WavTap`]: returns (rate, channels, interleaved samples).
fn read_tap(path: &Path) -> Result<(u32, usize, Vec<f32>)> {
    let mut bytes = Vec::new();
    File::open(path)?.read_to_end(&mut bytes)?;
    if bytes.len() < 44 || &bytes[..4] != b"RIFF" || u16::from_le_bytes([bytes[20], bytes[21]]) != 3 {
        bail!("not a float WAV tap");
    }
    let channels = u16::from_le_bytes([bytes[22], bytes[23]]) as usize;
    let rate = u32::from_le_bytes(bytes[24..28].try_into()?);
    let mut pos = 12;
    let data = loop {
        let Some(head) = bytes.get(pos..pos + 8) else { bail!("no data chunk") };
        let len = u32::from_le_bytes(head[4..8].try_into()?) as usize;
        if &head[..4] == b"data" {
            let len = if len == 0 { bytes.len() - pos - 8 } else { len };
            break &bytes[pos + 8..(pos + 8 + len).min(bytes.len())];
        }
        pos += 8 + len + len % 2;
    };
    let samples = data.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap()));
    Ok((rate, channels, samples.collect()))
}

/// Reports silent runs and the largest second-difference spikes on channel 0.
///
/// A smooth test tone has a tiny second difference; a gap or a jump at a
/// track join shows up as a spike far above the tone's baseline.
pub fn analyze(path: &Path) -> Result<()> {
    let (rate, channels, samples) = read_tap(path)?;
    let x: Vec<f32> = samples.iter().step_by(channels).copied().collect();
    let secs = |i: usize| i as f64 / rate as f64;
    println!("{} frames, {:.3} s @ {rate} Hz", x.len(), secs(x.len()));

    let min_gap = (k::MIN_GAP_MS / 1e3 * rate as f64) as usize;
    let first = x.iter().position(|v| v.abs() > k::SILENCE_LEVEL).unwrap_or(0);
    let last = x.iter().rposition(|v| v.abs() > k::SILENCE_LEVEL).unwrap_or(0);
    let mut run = 0;
    let mut gaps = 0;
    for (i, v) in x.iter().enumerate().take(last + 1).skip(first) {
        if v.abs() <= k::SILENCE_LEVEL {
            run += 1;
        } else {
            if run >= min_gap {
                gaps += 1;
                println!("gap: {:.3} ms at {:.4} s", run as f64 / rate as f64 * 1e3, secs(i - run));
            }
            run = 0;
        }
    }
    println!("silent gaps >= {} ms inside the signal: {gaps}", k::MIN_GAP_MS);

    let mut d2: Vec<(f32, usize)> = (first + 2..=last)
        .map(|i| ((x[i] - 2.0 * x[i - 1] + x[i - 2]).abs(), i))
        .collect();
    if d2.is_empty() {
        return Ok(());
    }
    let mut sorted: Vec<f32> = d2.iter().map(|d| d.0).collect();
    sorted.sort_by(f32::total_cmp);
    let p999 = sorted[sorted.len() * 999 / 1000];
    println!("second difference: p99.9 {p999:.5}, max {:.5}", sorted[sorted.len() - 1]);
    d2.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut shown: Vec<usize> = Vec::new();
    for (v, i) in d2 {
        if shown.len() >= k::TOP_SPIKES {
            break;
        }
        if shown.iter().any(|s| s.abs_diff(i) < rate as usize / 100) {
            continue;
        }
        shown.push(i);
        println!("spike {:.5} ({:.1}x p99.9) at {:.4} s", v, v / p999, secs(i));
    }
    Ok(())
}
