//! sRGB, Oklab and WCAG contrast, and the terminal's 256-color palette.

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

// Bjorn Ottosson, https://bottosson.github.io/posts/oklab/
type Matrix = [[f64; 3]; 3];
const RGB_TO_LMS: Matrix = [
    [0.4122214708, 0.5363325363, 0.0514459929],
    [0.2119034982, 0.6806995451, 0.1073969566],
    [0.0883024619, 0.2817188376, 0.6299787005],
];
const LMS_ROOT_TO_LAB: Matrix = [
    [0.2104542553, 0.7936177850, -0.0040720468],
    [1.9779984951, -2.4285922050, 0.4505937099],
    [0.0259040371, 0.7827717662, -0.8086757660],
];
const LAB_TO_LMS_ROOT: Matrix = [
    [1.0, 0.3963377774, 0.2158037573],
    [1.0, -0.1055613458, -0.0638541728],
    [1.0, -0.0894841775, -1.2914855480],
];
const LMS_TO_RGB: Matrix = [
    [4.0767416621, -3.3077115913, 0.2309699292],
    [-1.2684380046, 2.6097574011, -0.3413193965],
    [-0.0041960863, -0.7034186147, 1.7076147010],
];

fn dot([a, b, c]: [f64; 3], [x, y, z]: [f64; 3]) -> f64 {
    a * x + b * y + c * z
}

fn linear(rgb: [u8; 3]) -> [f64; 3] {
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

pub fn oklab(rgb: [u8; 3]) -> [f64; 3] {
    let rgb = linear(rgb);
    let root = RGB_TO_LMS.map(|row| dot(row, rgb).cbrt());
    LMS_ROOT_TO_LAB.map(|row| dot(row, root))
}

/// Linear sRGB of an Oklab color; channels outside 0-1 mean it is outside the gamut.
pub fn linear_from_oklab(lab: [f64; 3]) -> [f64; 3] {
    let lms = LAB_TO_LMS_ROOT.map(|row| dot(row, lab).powi(3));
    LMS_TO_RGB.map(|row| dot(row, lms))
}

pub fn luminance(rgb: [u8; 3]) -> f64 {
    dot(LUMA, linear(rgb))
}

/// White text reads better on it than black.
pub fn dark(background: [u8; 3]) -> bool {
    let bg = luminance(background);
    contrast(1.0, bg) > contrast(0.0, bg)
}

/// WCAG contrast ratio of two relative luminances.
pub fn contrast(a: f64, b: f64) -> f64 {
    (a.max(b) + FLARE) / (a.min(b) + FLARE)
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

/// The palette entry nearest `rgb` in Oklab among those `accept` lets through.
pub fn nearest_oklab(rgb: [u8; 3], accept: impl Fn([u8; 3]) -> bool) -> Option<u8> {
    let [l, a, b] = oklab(rgb);
    (PALETTE_START..=u8::MAX)
        .filter(|&index| accept(palette(index)))
        .map(|index| {
            let [x, y, z] = oklab(palette(index));
            (index, (x - l).powi(2) + (y - a).powi(2) + (z - b).powi(2))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(index, _)| index)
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
