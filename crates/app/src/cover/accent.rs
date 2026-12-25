//! Vote in Oklch and fit the winning hue to the terminal background.

use std::f64::consts::TAU;

use image::DynamicImage;
use ui::Accent;

use super::color::{contrast, linear_from_oklab, luminance, nearest_oklab, oklab, srgb};
use crate::terminal::probe::ColorDepth;

const EDGE: u32 = 64;
const HUE_BINS: usize = 24;
const MIN_ALPHA: u8 = 128;
// Lower finds few more accents and changes most of the others.
const MIN_CHROMA: f64 = 0.04;
const LIGHTNESS: std::ops::RangeInclusive<f64> = 0.2..=0.92;
// A patch at chroma 0.1 needs 0.5% of the thumbnail to carry a gray cover. At ten times this, a
// third of 1,252 real covers got no accent, most of them visibly colored.
const MIN_MEAN_WEIGHT: f64 = 0.00005;
const ACCENT_CHROMA: (f64, f64) = (0.10, 0.18);
const ACCENT_CONTRAST: f64 = 4.5;
const SEARCH_STEPS: usize = 12;

#[derive(Default, Copy, Clone)]
struct Bin {
    weight: f64,
    sum: [f64; 3],
    count: u32,
}

fn dominant(image: &DynamicImage) -> Option<[f64; 3]> {
    let thumb = image.thumbnail(EDGE, EDGE).to_rgba8();
    let mut bins = [Bin::default(); HUE_BINS];
    for pixel in thumb.pixels() {
        let [r, g, b, alpha] = pixel.0;
        if alpha < MIN_ALPHA {
            continue;
        }
        let lab @ [l, a, b] = oklab([r, g, b]);
        let weight = a * a + b * b;
        if weight < MIN_CHROMA.powi(2) || !LIGHTNESS.contains(&l) {
            continue;
        }
        let hue = b.atan2(a).rem_euclid(TAU);
        let bin = &mut bins[(hue / TAU * HUE_BINS as f64).round() as usize % HUE_BINS];
        bin.weight += weight;
        bin.count += 1;
        for (sum, component) in bin.sum.iter_mut().zip(lab) {
            *sum += component;
        }
    }
    let best = bins.into_iter().max_by(|a, b| a.weight.total_cmp(&b.weight))?;
    (best.weight >= MIN_MEAN_WEIGHT * f64::from(thumb.width() * thumb.height()))
        .then(|| best.sum.map(|s| s / f64::from(best.count)))
}

// Keep the passing endpoint so rounding at the boundary cannot invalidate the result.
fn boundary(mut pass: f64, mut target: f64, accepts: impl Fn(f64) -> bool) -> f64 {
    if accepts(target) {
        return target;
    }
    for _ in 0..SEARCH_STEPS {
        let mid = (pass + target) * 0.5;
        if accepts(mid) {
            pass = mid;
        } else {
            target = mid;
        }
    }
    pass
}

// Scale both opponent axes together to stay on the same hue ray.
fn in_gamut(l: f64, a: f64, b: f64) -> [u8; 3] {
    let rgb = |scale: f64| linear_from_oklab([l, a * scale, b * scale]);
    let scale = boundary(0.0, 1.0, |s| rgb(s).iter().all(|c| (0.0..=1.0).contains(c)));
    srgb(rgb(scale))
}

fn fit([l, a, b]: [f64; 3], bg: f64) -> [u8; 3] {
    let chroma = a.hypot(b);
    let scale = chroma.clamp(ACCENT_CHROMA.0, ACCENT_CHROMA.1) / chroma;
    let at = |lightness| in_gamut(lightness, a * scale, b * scale);
    // Test the actual bytes. Gamut reduction and rounding both move the contrast.
    let pole = if contrast(1.0, bg) > contrast(0.0, bg) { 1.0 } else { 0.0 };
    at(boundary(pole, l, |lightness| contrast(luminance(at(lightness)), bg) >= ACCENT_CONTRAST))
}

pub(super) fn extract(
    image: &DynamicImage,
    background: [u8; 3],
    colors: ColorDepth,
) -> Option<Accent> {
    if colors == ColorDepth::Ansi {
        return None;
    }
    let bg = luminance(background);
    let rgb @ [r, g, b] = fit(dominant(image)?, bg);
    match colors {
        ColorDepth::Truecolor => Some(Accent::Rgb(r, g, b)),
        // Quantization can undo the fit, so the entry has to meet the contrast too.
        ColorDepth::Indexed => {
            nearest_oklab(rgb, |entry| contrast(luminance(entry), bg) >= ACCENT_CONTRAST)
                .map(Accent::Indexed)
        }
        ColorDepth::Ansi => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cover::color::{PALETTE_START, palette};
    use image::{Rgba, RgbaImage};

    #[test]
    fn gray_art_and_isolated_color_do_not_set_an_accent() {
        let mut pixels = RgbaImage::from_pixel(EDGE, EDGE, Rgba([128, 128, 128, 255]));
        assert!(dominant(&DynamicImage::ImageRgba8(pixels.clone())).is_none());
        pixels.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
        assert!(dominant(&DynamicImage::ImageRgba8(pixels)).is_none());
    }

    #[test]
    fn small_muted_patch_carries_a_gray_cover() {
        let pixels = RgbaImage::from_fn(EDGE, EDGE, |x, y| {
            if x < EDGE / 8 && y < EDGE / 8 {
                Rgba([110, 140, 175, 255])
            } else {
                Rgba([128, 128, 128, 255])
            }
        });
        assert!(dominant(&DynamicImage::ImageRgba8(pixels)).is_some());
    }

    #[test]
    fn saturated_patch_outvotes_a_larger_muted_background() {
        let pixels = RgbaImage::from_fn(EDGE, EDGE, |x, _| {
            if x < EDGE / 4 { Rgba([255, 0, 0, 255]) } else { Rgba([110, 140, 175, 255]) }
        });
        let winner = dominant(&DynamicImage::ImageRgba8(pixels)).unwrap();
        for (actual, red) in winner.into_iter().zip(oklab([255, 0, 0])) {
            assert!((actual - red).abs() < 1e-6);
        }
    }

    #[test]
    fn fitted_hues_and_palette_entries_are_readable() {
        for [r, g, b] in [[255, 0, 0], [0, 255, 0], [0, 0, 255], [240, 205, 20]] {
            let image =
                DynamicImage::ImageRgba8(RgbaImage::from_pixel(EDGE, EDGE, Rgba([r, g, b, 255])));
            assert_eq!(extract(&image, [0; 3], ColorDepth::Ansi), None);
            for bg in [[0; 3], [255; 3], [18, 52, 86], [118; 3]] {
                let Some(Accent::Rgb(x, y, z)) = extract(&image, bg, ColorDepth::Truecolor) else {
                    panic!()
                };
                assert!(contrast(luminance([x, y, z]), luminance(bg)) >= 4.5);
                let [_, a, b] = oklab([r, g, b]);
                let [_, u, v] = oklab([x, y, z]);
                if bg != [118; 3] {
                    assert!(u.hypot(v) > MIN_CHROMA);
                    let delta = (a * v - b * u).atan2(a * u + b * v);
                    assert!(delta.to_degrees().abs() < 2.0);
                }
                let Some(Accent::Indexed(index)) = extract(&image, bg, ColorDepth::Indexed) else {
                    panic!()
                };
                assert!(index >= PALETTE_START);
                assert!(contrast(luminance(palette(index)), luminance(bg)) >= 4.5);
            }
        }
    }
}
