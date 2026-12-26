//! The terminal's colors: how many it shows, its 256-color palette, sRGB and WCAG contrast.

use serde::{Deserialize, Serialize};

/// The xterm 6x6x6 cube's channel levels, from index 16 on.
const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
/// The first palette entry with known colors: 0-15 are the user's theme.
pub const PALETTE_START: u8 = 16;
/// The 24-step gray ramp after the cube: `GRAY_BASE + GRAY_STEP * n`.
const GRAY_START: u8 = 232;
const GRAY_BASE: u8 = 8;
const GRAY_STEP: u8 = 10;

// WCAG 2.2 relative luminance and contrast ratio.
const LUMA: [f64; 3] = [0.2126, 0.7152, 0.0722];
const FLARE: f64 = 0.05;
const SRGB_KNEE: f64 = 0.04045;
const SRGB_SLOPE: f64 = 12.92;
const SRGB_OFFSET: f64 = 0.055;
const GAMMA: f64 = 2.4;

/// How many colors the terminal shows, as resolved from the environment and the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum ColorDepth {
    Truecolor,
    /// The 256-color palette.
    Indexed,
    /// The 16 entries the user's theme defines.
    Ansi,
}

/// The color of a palette entry from `PALETTE_START` on.
pub fn palette(index: u8) -> [u8; 3] {
    if index < GRAY_START {
        let n = usize::from(index - PALETTE_START);
        let side = CUBE.len();
        [CUBE[n / side / side], CUBE[n / side % side], CUBE[n % side]]
    } else {
        [GRAY_BASE + GRAY_STEP * (index - GRAY_START); 3]
    }
}

pub fn nearest_srgb(rgb: [u8; 3]) -> u8 {
    (PALETTE_START..=u8::MAX)
        .min_by_key(|&index| {
            rgb.into_iter()
                .zip(palette(index))
                .map(|(a, b)| u32::from(a.abs_diff(b)).pow(2))
                .sum::<u32>()
        })
        .expect("the palette contains the color cube and gray ramp")
}

pub fn linear(rgb: [u8; 3]) -> [f64; 3] {
    rgb.map(|byte| {
        let c = f64::from(byte) / 255.0;
        if c <= SRGB_KNEE {
            c / SRGB_SLOPE
        } else {
            ((c + SRGB_OFFSET) / (1.0 + SRGB_OFFSET)).powf(GAMMA)
        }
    })
}

/// Encodes linear light; channels outside 0-1 saturate.
pub fn srgb(rgb: [f64; 3]) -> [u8; 3] {
    rgb.map(|c| {
        let c = if c <= SRGB_KNEE / SRGB_SLOPE {
            c * SRGB_SLOPE
        } else {
            (1.0 + SRGB_OFFSET) * c.powf(1.0 / GAMMA) - SRGB_OFFSET
        };
        (c * 255.0).round() as u8
    })
}

pub fn luminance(rgb: [u8; 3]) -> f64 {
    let [r, g, b] = linear(rgb);
    LUMA[0] * r + LUMA[1] * g + LUMA[2] * b
}

/// WCAG contrast ratio of two relative luminances.
pub fn contrast(a: f64, b: f64) -> f64 {
    (a.max(b) + FLARE) / (a.min(b) + FLARE)
}
