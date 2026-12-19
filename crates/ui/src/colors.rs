//! The terminal's colors: how many it shows, and its 256-color palette.

/// The xterm 6x6x6 cube's channel levels, from index 16 on.
const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
/// The first palette entry with known colors: 0-15 are the user's theme.
pub const PALETTE_START: u8 = 16;
/// The 24-step gray ramp after the cube: `GRAY_BASE + GRAY_STEP * n`.
const GRAY_START: u8 = 232;
const GRAY_BASE: u8 = 8;
const GRAY_STEP: u8 = 10;

/// How many colors the terminal shows, as resolved from the environment and the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
