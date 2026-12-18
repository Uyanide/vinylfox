use std::{
    f32::consts::TAU,
    io::{self, Write},
};
use tempfile::NamedTempFile;

pub const RATE: u32 = 48000;
const BEAT: f32 = 0.5;
const ROOTS: [f32; 4] = [55., 41.20, 65.41, 49.];
const NOTES: [f32; 8] = [2., 3., 4., 6., 8., 6., 4., 3.];

// A deterministic loop with a quiet break for comparing how trails settle.
pub fn track() -> io::Result<NamedTempFile> {
    let mut file = tempfile::Builder::new().suffix(".wav").tempfile()?;
    let frames = RATE * 16;
    let mut data = Vec::new();
    data.extend(b"RIFF");
    data.extend((36 + frames * 2).to_le_bytes());
    data.extend(b"WAVEfmt ");
    data.extend(16u32.to_le_bytes());
    data.extend([1, 0, 1, 0]);
    data.extend(RATE.to_le_bytes());
    data.extend((RATE * 2).to_le_bytes());
    data.extend([2, 0, 16, 0]);
    data.extend(b"data");
    data.extend((frames * 2).to_le_bytes());
    let mut rng = fastrand::Rng::with_seed(19);
    let mut prev = 0.;
    for i in 0..frames {
        let t = i as f32 / RATE as f32;
        let beat = (t / BEAT) as usize;
        let root = ROOTS[(beat / 4) % 4];
        let b = t % BEAT;
        let e = t % (BEAT / 2.);
        let note = root * NOTES[((t * 4.) as usize) % 8];
        let noise = rng.f32() - 0.5;
        let kick = (TAU * 49. * b - 2.8 * (-37. * b).exp()).sin() * (-14. * b).exp();
        let hat = (noise - prev) * (-78. * e).exp();
        prev = noise;
        let snare = noise * (-21. * b).exp() * (beat % 2) as f32;
        let bass = (TAU * root * b).sin() * (-6. * b).exp();
        let pluck =
            ((TAU * note * e).sin() + 0.35 * (TAU * note * 3. * e).sin()) * (-11. * e).exp();
        let fade = |v: f32| (v * 280.).clamp(0., 1.);
        let mut mix = 0.22 * pluck * fade(e) * fade(BEAT / 2. - e);
        if beat < 28 {
            mix +=
                (0.45 * kick + 0.32 * bass + 0.38 * snare + 0.23 * hat) * fade(b) * fade(BEAT - b);
        }
        if beat >= 30 {
            mix = 0.;
        }
        data.extend(((mix * 24000.) as i16).to_le_bytes());
    }
    file.write_all(&data)?;
    Ok(file)
}
