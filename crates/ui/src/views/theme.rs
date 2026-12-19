//! Visual tokens shared by every view: colors, spacing and text styles, named by role.

#![allow(clippy::disallowed_types, reason = "the module that defines the visual tokens")]

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier, Style};

use config::Background;

use crate::colors::{self, ColorDepth, PALETTE_START};

/// Cells between a box's border and its content.
pub const CONTENT_INSET: u16 = 2;
/// Cells between a box corner and the labels in its border (tabs, hints, counts).
pub const LABEL_INSET: u16 = 2;
/// Blanks on each side of a border label, between its text and the border line.
pub const LABEL_PADDING: u16 = 1;
/// Cells between neighboring labels: tabs in a border, controls in a row.
pub const LABEL_GAP: u16 = 1;
/// Cells between groups of labels in one row, such as the transport and mode controls.
pub const GROUP_GAP: u16 = 3;
/// Cells between side-by-side items: key hints, a title and what backs it up.
pub const GAP: u16 = 2;
/// Blank rows between the stacked parts of a view, and around them where it keeps a margin.
pub const SPACING: u16 = 1;
/// Cells between a popup's border and its text, on each side.
pub const POPUP_PADDING: u16 = 1;

/// Non-text structure only: terminal themes may make it too dim to read text in.
const STRUCTURE: Color = Color::DarkGray;
/// What may need the user; a palette color, so it follows the terminal's theme.
///
/// Yellow rather than red: nothing it marks stops the app. Never for text, which yellow
/// makes hard to read on light themes.
const ATTENTION: Color = Color::Yellow;

/// The canvas a forced dark background, or a background the terminal did not report, gets.
///
/// Grays off pure black and white, which look harsh; both sit on the 256-color gray ramp, so
/// 256 colors show them as is.
const DARK_CANVAS: [u8; 3] = [0x1c; 3];
const LIGHT_CANVAS: [u8; 3] = [0xe4; 3];

/// Header bands on the two fixed canvases, also on the 256-color gray ramp.
const DARK_HEADER: [u8; 3] = [0x3a; 3];
const LIGHT_HEADER: [u8; 3] = [0xc6; 3];

/// Light levels the visualizer's glow tells apart.
const GLOW_LEVELS: usize = 256;
/// The glow's hue while the accent has no known RGB (one of the 16 entries the user's theme
/// defines).
const GLOW_FALLBACK_HUE: [u8; 3] = [95, 232, 206];
/// The hue arrives as light to this power, and only partly below `1 / GLOW_TOE`: the detail
/// lies in the dark range.
const GLOW_HUE_POWER: f32 = 0.75;
const GLOW_TOE: f32 = 16.0;
/// At full light the glow goes this share of the way from the hue toward white on a dark
/// background, black on a light one; it gets there as light to `GLOW_LIFT_POWER`.
const GLOW_LIFT: f32 = 0.6;
const GLOW_LIFT_POWER: i32 = 4;

/// One style per identity of what is drawn; every element takes one, so none inherits the
/// cell under it.
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    accent: Color,
    text: Color,
    header: Style,
}

/// An accent taken from outside the palette index the config names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accent {
    Rgb(u8, u8, u8),
    /// An entry of the terminal's 256-color palette.
    Indexed(u8),
}

impl Theme {
    /// The cover's accent while `ui.cover_accent` is on and the cover has one, else `ui.accent`
    /// for a background `dark` or light.
    pub fn for_frame(
        ui: &config::UiConfig,
        cover: Option<Accent>,
        dark: bool,
        canvas: Canvas,
    ) -> Self {
        let accent = match cover.filter(|_| ui.cover_accent) {
            Some(Accent::Rgb(r, g, b)) => Color::Rgb(r, g, b),
            Some(Accent::Indexed(index)) => Color::Indexed(index),
            None => Color::Indexed(ui.accent(dark)),
        };
        Self { accent, text: canvas.text, header: canvas.header }
    }

    #[cfg(test)]
    pub fn new(accent: u8) -> Self {
        let ui = config::UiConfig { accent: Some(accent), ..Default::default() };
        Self::for_frame(&ui, None, true, Canvas::default())
    }

    /// Anything read: content, labels, messages.
    pub fn text(self) -> Style {
        Style::new().fg(self.text)
    }

    /// A list entry playing now.
    pub fn current(self) -> Style {
        Style::new().fg(self.accent).add_modifier(Modifier::BOLD)
    }

    /// The sign of a track row marked for a command on several rows, such as adding to a
    /// playlist; the row keeps its own style, which says whether it plays or is queued.
    pub fn marked(self) -> Style {
        Style::new().fg(self.accent)
    }

    /// The gutter mark of a list entry queued to play next, ahead of the play order.
    pub fn queued(self) -> Style {
        Style::new().fg(self.text)
    }

    /// What backs up the text next to it.
    pub fn detail(self) -> Style {
        Style::new().fg(self.text).add_modifier(Modifier::DIM)
    }

    /// What may need the user: the signs around a track row's mark, the border of a notice
    /// that reports a refusal or a problem.
    pub fn attention(self) -> Style {
        Style::new().fg(ATTENTION)
    }

    /// A key spelling, wherever it is shown.
    pub fn key(self) -> Style {
        Style::new().fg(self.accent)
    }

    pub fn setting_value(self) -> Style {
        Style::new().fg(self.accent)
    }

    /// The title of the current track: the one line in its details the eye lands on first.
    pub fn title(self) -> Style {
        Style::new().fg(self.accent).add_modifier(Modifier::BOLD)
    }

    /// The measured part of a meter: the played part of the progress bar, the volume bar's
    /// level.
    pub fn meter(self) -> Style {
        Style::new().fg(self.accent)
    }

    /// The rest of a meter: what a bar has yet to fill.
    pub fn meter_track(self) -> Style {
        Style::new().fg(STRUCTURE)
    }

    /// Titles of overlays and of sections within them, and a page's list sections.
    pub fn heading(self) -> Style {
        Style::new().fg(self.accent).add_modifier(Modifier::BOLD)
    }

    /// Borders of the page box and the card.
    pub fn border(self) -> Style {
        Style::new().fg(STRUCTURE)
    }

    /// Border of an input box while it holds keyboard focus.
    pub fn focused_border(self) -> Style {
        Style::new().fg(self.accent)
    }

    /// The line between two table columns.
    pub fn divider(self) -> Style {
        Style::new().fg(STRUCTURE)
    }

    /// A table's column names, on a band that sets them apart from the rows below.
    pub fn table_header(self) -> Style {
        self.header
    }

    /// The line between two column names, on the header band.
    pub fn header_divider(self) -> Style {
        self.table_header().add_modifier(Modifier::DIM)
    }

    /// Borders of a window drawn over the page: overlays, notices.
    pub fn popup_border(self) -> Style {
        Style::new().fg(self.accent)
    }

    /// Where the user is, or what is on: the active tab, the current page's help section, a
    /// control that is on (play, shuffle, repeat, favorite).
    ///
    /// Reversed rather than a fixed foreground, so the text takes the canvas background.
    pub fn selected(self) -> Style {
        Style::new().fg(self.accent).add_modifier(Modifier::BOLD | Modifier::REVERSED)
    }

    /// A clickable element under the pointer.
    pub fn hover(self) -> Style {
        Style::new().fg(self.text).add_modifier(Modifier::REVERSED)
    }

    /// A control that is on, under the pointer: hovered, and bold as `selected` is.
    pub fn selected_hover(self) -> Style {
        self.hover().add_modifier(Modifier::BOLD)
    }

    /// The cell under a text input's cursor; the terminal's own cursor stays hidden.
    pub fn cursor(self) -> Style {
        Style::new().fg(self.text).add_modifier(Modifier::REVERSED)
    }

    /// The visualizer's light as truecolor on `canvas`, from none (the canvas) to full.
    pub fn glow(self, canvas: Canvas, dark: bool) -> Glow {
        let background = canvas.rgb();
        let hue = match self.accent {
            Color::Rgb(r, g, b) => [r, g, b],
            Color::Indexed(index) if index >= PALETTE_START => colors::palette(index),
            _ => GLOW_FALLBACK_HUE,
        };
        let end = if dark { 1.0 } else { 0.0 };
        let levels = (0..GLOW_LEVELS)
            .map(|level| {
                let light = level as f32 / (GLOW_LEVELS - 1) as f32;
                let toward = (light * GLOW_TOE).min(1.0) * light.powf(GLOW_HUE_POWER);
                let lift = GLOW_LIFT * light.powi(GLOW_LIFT_POWER);
                let rgb: [u8; 3] = std::array::from_fn(|i| {
                    let (bg, hue) = (f32::from(background[i]) / 255.0, f32::from(hue[i]) / 255.0);
                    let lit = bg + (hue - bg) * toward;
                    ((lit + (end - lit) * lift) * 255.0).round() as u8
                });
                rgb
            })
            .collect();
        Glow { levels, canvas, accent: self.accent }
    }
}

/// The terminal's base colors, shared by text, artwork and the visualizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Canvas {
    reported: Option<[u8; 3]>,
    depth: ColorDepth,
    rgb: [u8; 3],
    fill: Color,
    text: Color,
    header: Style,
}

impl Default for Canvas {
    fn default() -> Self {
        Self::resolve(Background::Auto, None, ColorDepth::Truecolor)
    }
}

impl Canvas {
    pub fn resolve(background: Background, reported: Option<[u8; 3]>, depth: ColorDepth) -> Self {
        let inherit =
            background == Background::Auto && (reported.is_some() || depth == ColorDepth::Ansi);
        let light = background == Background::Light;
        let (base, ink, band) = if light {
            (LIGHT_CANVAS, DARK_CANVAS, LIGHT_HEADER)
        } else {
            (DARK_CANVAS, LIGHT_CANVAS, DARK_HEADER)
        };
        let mut rgb = if inherit { reported.unwrap_or(base) } else { base };
        if depth == ColorDepth::Truecolor {
            rgb = apart(reported, rgb);
        }
        let (fill, text, header) = if inherit {
            // Only truecolor needs an opaque surface for the glow. Quantizing the terminal's
            // background can lose contrast against both its foreground and the fitted accent.
            let fill = if depth == ColorDepth::Truecolor { color(rgb) } else { Color::Reset };
            (fill, Color::Reset, Style::new().fg(Color::Reset).bg(STRUCTURE))
        } else if depth == ColorDepth::Ansi {
            let (fill, text) =
                if light { (Color::White, Color::Black) } else { (Color::Black, Color::White) };
            (fill, text, Style::new().fg(text).add_modifier(Modifier::REVERSED))
        } else {
            let paint = |value| match depth {
                ColorDepth::Truecolor => color(value),
                _ => Color::Indexed(colors::nearest_srgb(value)),
            };
            let text = paint(ink);
            let band = if depth == ColorDepth::Truecolor { apart(reported, band) } else { band };
            (paint(rgb), text, Style::new().fg(text).bg(paint(band)))
        };
        Self { reported, depth, rgb, fill, text, header }
    }

    /// The displayed background for color calculations. In 16 colors the theme owns the
    /// palette, so only the light/dark estimate is useful there.
    pub fn rgb(self) -> [u8; 3] {
        self.rgb
    }

    pub fn depth(self) -> ColorDepth {
        self.depth
    }
}

fn color([r, g, b]: [u8; 3]) -> Color {
    Color::Rgb(r, g, b)
}

/// `rgb`, one step off where it is the reported background.
///
/// kitty 0.51 tells its background by value: a cell of exactly that color takes
/// `background_opacity` (`cell_has_default_bg` in its cell shader).
///
/// Beside the visualizer's opaque light such cells would show as translucent holes.
fn apart(reported: Option<[u8; 3]>, rgb @ [r, g, b]: [u8; 3]) -> [u8; 3] {
    if reported != Some(rgb) {
        return rgb;
    }
    [r, g, if b == u8::MAX { b - 1 } else { b + 1 }]
}

/// Cover cells can supply their own backgrounds, including halfblock pixels.
pub fn fill_background(buf: &mut Buffer, canvas: Canvas) {
    if canvas.fill == Color::Reset {
        return;
    }
    for cell in &mut buf.content {
        if cell.bg == Color::Reset {
            cell.bg = canvas.fill;
        }
    }
}

/// The visualizer's light, from none (the canvas) to full, as colors.
pub struct Glow {
    levels: Vec<[u8; 3]>,
    canvas: Canvas,
    /// The accent the levels were made for.
    accent: Color,
}

impl Glow {
    /// The color of `light` in `0.0..=1.0`, shown with `opacity` in `0.0..=1.0` over the canvas.
    ///
    /// Opacity blends the shown color: scaling the light instead sends the faint haze through the
    /// levels' toe, so it vanishes long before the rim and a fading crest narrows to a point.
    pub fn color(&self, light: f32, opacity: f32) -> Color {
        let top = self.levels.len() - 1;
        let lit = self.levels[((light.clamp(0.0, 1.0) * top as f32).round() as usize).min(top)];
        let opacity = opacity.clamp(0.0, 1.0);
        let shown = std::array::from_fn(|i| {
            let (base, lit) = (f32::from(self.levels[0][i]), f32::from(lit[i]));
            (base + (lit - base) * opacity).round() as u8
        });
        let [r, g, b] = apart(self.canvas.reported, shown);
        Color::Rgb(r, g, b)
    }

    /// The color of no light: the canvas.
    pub fn none(&self) -> Color {
        self.color(0.0, 1.0)
    }

    /// Whether these colors were made for `theme`'s accent.
    pub fn suits(&self, theme: Theme) -> bool {
        self.accent == theme.accent
    }
}

#[test]
fn the_filled_background_is_the_glow_without_light_apart_from_the_reported() {
    use ratatui::layout::Rect;
    let reported = [29, 31, 33];
    let canvas = Canvas::resolve(Background::Auto, Some(reported), ColorDepth::Truecolor);
    let mut buf = Buffer::empty(Rect::new(0, 0, 2, 1));
    buf[(1, 0)].set_bg(Color::Blue);
    fill_background(&mut buf, canvas);
    let theme = Theme::for_frame(&Default::default(), None, true, canvas);
    assert_eq!(theme.text().fg, Some(Color::Reset));
    assert_eq!(buf[(0, 0)].bg, color(canvas.rgb()));
    let glow = theme.glow(canvas, true);
    assert_eq!(buf[(0, 0)].bg, glow.none());
    assert_ne!(glow.none(), Color::Rgb(29, 31, 33));
    assert_eq!(buf[(1, 0)].bg, Color::Blue, "a cell's own background stays");
}

#[test]
fn palette_terminals_keep_the_reported_background_and_foreground_together() {
    // #123456 rounds to #005f5f in the cube, spoiling the contrast of a blue cover accent.
    let reported = [18, 52, 86];
    for depth in [ColorDepth::Indexed, ColorDepth::Ansi] {
        let canvas = Canvas::resolve(Background::Auto, Some(reported), depth);
        assert_eq!(canvas.rgb(), reported);
        assert_eq!((canvas.fill, canvas.text), (Color::Reset, Color::Reset));
    }
    let ansi = Canvas::resolve(Background::Auto, None, ColorDepth::Ansi);
    assert_eq!((ansi.fill, ansi.text), (Color::Reset, Color::Reset));
}

#[test]
fn fixed_canvases_pair_text_and_headers_even_on_the_opposite_terminal_theme() {
    for (mode, reported, base, ink, band) in [
        (Background::Auto, None, DARK_CANVAS, LIGHT_CANVAS, DARK_HEADER),
        (Background::Dark, Some(LIGHT_CANVAS), DARK_CANVAS, LIGHT_CANVAS, DARK_HEADER),
        (Background::Light, Some(DARK_CANVAS), LIGHT_CANVAS, DARK_CANVAS, LIGHT_HEADER),
    ] {
        for depth in [ColorDepth::Truecolor, ColorDepth::Indexed] {
            let canvas = Canvas::resolve(mode, reported, depth);
            let theme = Theme::for_frame(&Default::default(), None, base == DARK_CANVAS, canvas);
            let rgb = |c| match c {
                Color::Rgb(r, g, b) if depth == ColorDepth::Truecolor => [r, g, b],
                Color::Indexed(i) if depth == ColorDepth::Indexed => colors::palette(i),
                _ => panic!("unexpected {c:?} at {depth:?}"),
            };
            assert_eq!(rgb(canvas.fill), base);
            assert_eq!(canvas.rgb(), base);
            for style in
                [theme.text(), theme.detail(), theme.hover(), theme.cursor(), theme.table_header()]
            {
                assert_eq!(rgb(style.fg.unwrap()), ink);
            }
            assert_eq!(rgb(theme.table_header().bg.unwrap()), band);
        }
    }
    for (mode, fill, text) in [
        (Background::Light, Color::White, Color::Black),
        (Background::Dark, Color::Black, Color::White),
    ] {
        let canvas = Canvas::resolve(mode, None, ColorDepth::Ansi);
        assert_eq!((canvas.fill, canvas.text), (fill, text));
        assert!(canvas.header.add_modifier.contains(Modifier::REVERSED));
    }
}
