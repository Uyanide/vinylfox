//! Visual tokens shared by every view: colors, spacing and text styles, named by role.

#![allow(clippy::disallowed_types, reason = "the module that defines the visual tokens")]

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier, Style};

use config::Background;

use crate::colors::{self, ColorDepth, PALETTE_START, contrast, linear, luminance, srgb};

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

/// Detail ink stands off the background by the text's contrast to this power, so a pair with
/// more contrast keeps detail further from text.
const DETAIL_POWER: f64 = 2.0 / 3.0;
/// The least contrast detail ink keeps. Below the text's, as detail keeps its distance from text
/// before it keeps the contrast body text needs.
const DETAIL_FLOOR: f64 = 3.0;
/// The header band's contrast against the page, enough to read as a band.
const BAND_STEP: f64 = 1.25;
/// The least contrast column names keep on the band, as for body text (WCAG AA).
const HEADER_FLOOR: f64 = 4.5;
/// Halvings when searching the mix that reaches a contrast; finer than a byte step.
const MIX_STEPS: u32 = 24;
/// Points tried on the way toward the foreground when fitting a color into 256 colors; finer
/// than the cube's and gray ramp's steps.
const PATH_STEPS: u8 = 32;

/// Light levels the visualizer's glow tells apart.
const GLOW_LEVELS: usize = 256;
/// The glow's hue while the accent has no known RGB (one of the 16 entries the user's theme
/// defines): near the usual blue of entries 4 and 12, which the default accent takes.
const GLOW_FALLBACK_HUE: [u8; 3] = [93, 163, 233];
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
    detail: Style,
    header: Style,
    header_divider: Style,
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
        Self {
            accent,
            text: canvas.text,
            detail: canvas.detail,
            header: canvas.header,
            header_divider: canvas.header_divider,
        }
    }

    #[cfg(test)]
    pub fn new(accent: u8) -> Self {
        let ui = config::UiConfig { accent: Some(accent), ..Default::default() };
        Self::for_frame(&ui, None, true, Canvas::default())
    }

    pub fn qr(self) -> Style {
        Style::default().fg(Color::Black).bg(Color::White)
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
        self.detail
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
        self.header_divider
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

    pub fn lyric_hover(self) -> Style {
        Style::new().add_modifier(Modifier::UNDERLINED)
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

/// The default colors the terminal reported.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct TerminalColors {
    pub foreground: Option<[u8; 3]>,
    pub background: Option<[u8; 3]>,
}

/// The terminal's base colors, shared by text, artwork and the visualizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Canvas {
    reported: Option<[u8; 3]>,
    depth: ColorDepth,
    rgb: [u8; 3],
    fill: Color,
    text: Color,
    detail: Style,
    header: Style,
    header_divider: Style,
}

impl Default for Canvas {
    fn default() -> Self {
        Self::resolve(Background::Auto, TerminalColors::default(), ColorDepth::Truecolor)
    }
}

impl Canvas {
    pub fn resolve(background: Background, reported: TerminalColors, depth: ColorDepth) -> Self {
        let TerminalColors { foreground, background: reported } = reported;
        let inherit =
            background == Background::Auto && (reported.is_some() || depth == ColorDepth::Ansi);
        let light = background == Background::Light;
        let (base, ink) =
            if light { (LIGHT_CANVAS, DARK_CANVAS) } else { (DARK_CANVAS, LIGHT_CANVAS) };
        let mut rgb = if inherit { reported.unwrap_or(base) } else { base };
        if depth == ColorDepth::Truecolor {
            rgb = apart(reported, rgb);
        }
        // A color derived on the way from the background to `fg`, painted where it passes
        // `accept` as shown.
        //
        // In 256 colors the nearest entry of a point further on toward `fg` may pass instead.
        //
        // Candidates stay near that path: the nearest passing entry overall can lie off the
        // hue, or on the far side of the background.
        let paint = |value: [u8; 3], fg: [u8; 3], accept: &dyn Fn([u8; 3]) -> bool| match depth {
            ColorDepth::Truecolor => accept(value).then_some(color(value)),
            ColorDepth::Indexed => (0..=PATH_STEPS)
                .map(|step| {
                    colors::nearest_srgb(mix(value, fg, f64::from(step) / f64::from(PATH_STEPS)))
                })
                .find(|&index| accept(colors::palette(index)))
                .map(Color::Indexed),
            ColorDepth::Ansi => None,
        };
        let (fill, text) = if inherit {
            // Only truecolor needs an opaque surface for the glow. Quantizing the terminal's
            // background can lose contrast against both its foreground and the fitted accent.
            let fill = if depth == ColorDepth::Truecolor { color(rgb) } else { Color::Reset };
            (fill, Color::Reset)
        } else if depth == ColorDepth::Ansi {
            if light { (Color::White, Color::Black) } else { (Color::Black, Color::White) }
        } else {
            let exact = |value| match depth {
                ColorDepth::Truecolor => color(value),
                _ => Color::Indexed(colors::nearest_srgb(value)),
            };
            (exact(rgb), exact(ink))
        };
        // The pair text is read in, where both are known.
        let pair = if inherit { foreground.map(|fg| (fg, rgb)) } else { Some((ink, rgb)) };
        let detail = pair.and_then(|(fg, bg)| {
            let text = ratio(fg, bg);
            let target = text.powf(DETAIL_POWER).max(DETAIL_FLOOR);
            // Halfway to the text, so palette rounding cannot land detail on it.
            let ceiling = (target * text).sqrt();
            (text > target).then(|| between(bg, fg, target)).and_then(|value| {
                paint(value, fg, &|c| (DETAIL_FLOOR..=ceiling).contains(&ratio(c, bg)))
            })
        });
        let band = pair.and_then(|(fg, bg)| {
            let value = between(bg, fg, BAND_STEP);
            let value = if depth == ColorDepth::Truecolor { apart(reported, value) } else { value };
            paint(value, fg, &|c| ratio(c, bg) >= BAND_STEP && ratio(fg, c) >= HEADER_FLOOR)
        });
        // Without known colors faint stands in, though some terminals fade it past reading.
        let detail = match detail {
            Some(ink) => Style::new().fg(ink),
            None => Style::new().fg(text).add_modifier(Modifier::DIM),
        };
        let (header, header_divider) = match band {
            Some(band) => {
                let header = Style::new().fg(text).bg(band);
                (header, detail.bg(band))
            }
            // The theme owns both ANSI colors of a forced canvas, so their reversal is a band.
            None if !inherit && depth == ColorDepth::Ansi => {
                let header = Style::new().fg(text).add_modifier(Modifier::REVERSED);
                (header, header.add_modifier(Modifier::DIM))
            }
            None => {
                let header = Style::new().fg(text).add_modifier(Modifier::UNDERLINED);
                (header.add_modifier(Modifier::BOLD), header)
            }
        };
        Self { reported, depth, rgb, fill, text, detail, header, header_divider }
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

fn ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
    contrast(luminance(a), luminance(b))
}

/// The color on the way from `bg` to `fg` in linear light nearest `bg` that stands `target` off
/// it, or `fg` where the pair has less contrast.
fn between(bg: [u8; 3], fg: [u8; 3], target: f64) -> [u8; 3] {
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..MIX_STEPS {
        let share = (low + high) / 2.0;
        if ratio(mix(bg, fg, share), bg) >= target { high = share } else { low = share }
    }
    mix(bg, fg, high)
}

/// The color `share` of the way from `from` to `to` in linear light.
fn mix(from: [u8; 3], to: [u8; 3], share: f64) -> [u8; 3] {
    let (from, to) = (linear(from), linear(to));
    srgb(std::array::from_fn(|i| from[i] + (to[i] - from[i]) * share))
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

#[cfg(test)]
fn reported(background: Option<[u8; 3]>, foreground: Option<[u8; 3]>) -> TerminalColors {
    TerminalColors { foreground, background }
}

#[cfg(test)]
fn shown(color: Color) -> [u8; 3] {
    match color {
        Color::Rgb(r, g, b) => [r, g, b],
        Color::Indexed(i) => colors::palette(i),
        _ => panic!("no known RGB in {color:?}"),
    }
}

#[test]
fn the_filled_background_is_the_glow_without_light_apart_from_the_reported() {
    use ratatui::layout::Rect;
    let rgb = [29, 31, 33];
    let canvas =
        Canvas::resolve(Background::Auto, reported(Some(rgb), None), ColorDepth::Truecolor);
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
    let rgb = [18, 52, 86];
    for depth in [ColorDepth::Indexed, ColorDepth::Ansi] {
        let canvas = Canvas::resolve(Background::Auto, reported(Some(rgb), None), depth);
        assert_eq!(canvas.rgb(), rgb);
        assert_eq!((canvas.fill, canvas.text), (Color::Reset, Color::Reset));
    }
    let ansi = Canvas::resolve(Background::Auto, reported(None, None), ColorDepth::Ansi);
    assert_eq!((ansi.fill, ansi.text), (Color::Reset, Color::Reset));
}

#[test]
fn detail_and_header_keep_their_contrast_across_terminal_themes() {
    // Default colors of light and dark themes. The last has 4.52:1: no room for a band, and in
    // 256 colors no entry near the way to its foreground fits detail.
    let tight = [0x37, 0x60, 0xbf];
    let themes = [
        ([0x4c, 0x4f, 0x69], [0xef, 0xf1, 0xf5]),
        ([0x50, 0x4e, 0x55], [0xfc, 0xfc, 0xfc]),
        ([0xff, 0xff, 0xff], [0x1c, 0x1c, 0x1f]),
        ([0xc0, 0xca, 0xf5], [0x1a, 0x1b, 0x26]),
        (tight, [0xe1, 0xe2, 0xe7]),
    ];
    for (fg, bg) in themes {
        for depth in [ColorDepth::Truecolor, ColorDepth::Indexed] {
            let canvas = Canvas::resolve(Background::Auto, reported(Some(bg), Some(fg)), depth);
            let theme = Theme::for_frame(&Default::default(), None, true, canvas);
            let bg = canvas.rgb();
            if fg == tight && depth == ColorDepth::Indexed {
                assert!(theme.detail().add_modifier.contains(Modifier::DIM));
            } else {
                let detail = ratio(shown(theme.detail().fg.unwrap()), bg);
                assert!((DETAIL_FLOOR..ratio(fg, bg)).contains(&detail), "{fg:?} {depth:?}");
            }
            match theme.table_header().bg {
                Some(band) => {
                    assert!(ratio(fg, shown(band)) >= HEADER_FLOOR, "{fg:?} {depth:?}");
                    assert!(ratio(shown(band), bg) >= BAND_STEP, "{fg:?} {depth:?}");
                }
                None => assert!(theme.table_header().add_modifier.contains(Modifier::UNDERLINED)),
            }
        }
    }
    // Without the foreground nothing can be fitted.
    let canvas =
        Canvas::resolve(Background::Auto, reported(Some([0; 3]), None), ColorDepth::Truecolor);
    assert!(canvas.detail.add_modifier.contains(Modifier::DIM));
}

#[test]
fn fixed_canvases_pair_text_and_headers_even_on_the_opposite_terminal_theme() {
    for (mode, terminal, base, ink) in [
        (Background::Auto, None, DARK_CANVAS, LIGHT_CANVAS),
        (Background::Dark, Some(LIGHT_CANVAS), DARK_CANVAS, LIGHT_CANVAS),
        (Background::Light, Some(DARK_CANVAS), LIGHT_CANVAS, DARK_CANVAS),
    ] {
        for depth in [ColorDepth::Truecolor, ColorDepth::Indexed] {
            let canvas = Canvas::resolve(mode, reported(terminal, terminal), depth);
            let theme = Theme::for_frame(&Default::default(), None, base == DARK_CANVAS, canvas);
            assert_eq!(shown(canvas.fill), base);
            assert_eq!(canvas.rgb(), base);
            for style in [theme.text(), theme.hover(), theme.cursor(), theme.table_header()] {
                assert_eq!(shown(style.fg.unwrap()), ink);
            }
            assert!(ratio(shown(theme.detail().fg.unwrap()), base) < ratio(ink, base));
            assert!(theme.table_header().bg.is_some());
        }
    }
    for (mode, fill, text) in [
        (Background::Light, Color::White, Color::Black),
        (Background::Dark, Color::Black, Color::White),
    ] {
        let canvas = Canvas::resolve(mode, reported(None, None), ColorDepth::Ansi);
        assert_eq!((canvas.fill, canvas.text), (fill, text));
        assert!(canvas.header.add_modifier.contains(Modifier::REVERSED));
    }
}
