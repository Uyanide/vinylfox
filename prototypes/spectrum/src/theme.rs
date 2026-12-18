#![allow(clippy::disallowed_types, reason = "The prototype defines its palette here")]
use ratatui::style::{Color, Style};
pub const TEXT: Style = Style::new().fg(Color::White);
pub const ACCENT: Style = Style::new().fg(Color::Rgb(95, 232, 206));
pub const GOLD: Style = Style::new().fg(Color::Rgb(255, 182, 117));
pub const SOFT: Style = Style::new().fg(Color::Rgb(144, 162, 183));
pub const INK: Style = Style::new().fg(Color::Rgb(12, 17, 29));
const PALETTE: [(u8, u8, u8); 5] =
    [(19, 29, 53), (51, 68, 124), (37, 158, 180), (95, 232, 206), (255, 229, 169)];
pub fn tint(value: f32) -> Style {
    let f = value.clamp(0., 1.) * 4.;
    let i = (f as usize).min(3);
    let (a, b, c) = PALETTE[i];
    let (d, e, g) = PALETTE[i + 1];
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * (f - i as f32)) as u8;
    Style::new().fg(Color::Rgb(mix(a, d), mix(b, e), mix(c, g)))
}

pub fn water(upper: f32, lower: f32) -> Option<Style> {
    let light = |v: f32| {
        let v = v.clamp(0., 1.);
        let toe = (v * 16.).min(1.);
        Color::Rgb(
            (12. + 75. * v + 130. * v.powi(4)) as u8,
            (17. + 229. * v.powf(0.75) * toe) as u8,
            (29. + 186. * v.sqrt() * toe) as u8,
        )
    };
    let (a, b) = (light(upper), light(lower));
    (Some(a) != INK.fg || Some(b) != INK.fg).then(|| Style::new().fg(a).bg(b))
}
