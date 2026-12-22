use std::env;
use std::io;
use std::time::{Duration, Instant};

use config::{Colors, Graphics, TerminalConfig};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use crossterm::terminal::{Clear, ClearType};
use ratatui_image::FontSize;
use ratatui_image::picker::cap_parser::QueryStdioOptions;
use ratatui_image::picker::{Capability, Picker, ProtocolType};
use ui::{Canvas, TerminalColors};

const PROBE_TIMEOUT_MS: i32 = 1000;
const LATE_REPLY_WINDOW: Duration = Duration::from_secs(1);

pub use ui::colors::ColorDepth;

pub struct Capabilities {
    pub picker: Picker,
    pub canvas: Canvas,
}

/// The cell's size as the font changes, read without a query: a reply would land in the
/// input thread's stdin.
///
/// The window's size in pixels tells whether and how far the cell moved from the probed one.
///
/// It is no substitute for the probe: it may count points instead of device pixels, or
/// include the padding and the pixels left beside the last whole cell.
pub struct CellTracker {
    probed: FontSize,
    width: Axis,
    height: Axis,
}

/// One direction of the window at startup, in the window's unit.
struct Axis {
    cell: f64,
    /// Pixels beside the cells.
    margin: f64,
    /// Probed pixels in one of the window's.
    scale: f64,
}

/// Pixels along the window and cells across it.
type Extent = (u16, u16);

impl Axis {
    fn new(probed: u16, (pixels, cells): Extent) -> Self {
        let (probed, pixels, cells) = (f64::from(probed), f64::from(pixels), f64::from(cells));
        let scale = (probed * cells / pixels).round().max(1.0);
        let cell = probed / scale;
        Self { cell, margin: pixels - cells * cell, scale }
    }

    /// Whether the startup cell explains the window: what is left beside the last whole cell
    /// changes with the window, by less than a cell.
    fn holds(&self, (pixels, cells): Extent) -> bool {
        (f64::from(pixels) - f64::from(cells) * self.cell - self.margin).abs() < self.cell
    }

    /// The probed size of the cells across the window; `exact` when they fill it.
    fn probed(&self, (pixels, cells): Extent, exact: bool) -> u16 {
        let (pixels, cells) = (f64::from(pixels), f64::from(cells));
        let cell = if exact {
            pixels / cells
        } else if self.margin < self.cell {
            // What a window has left beside its last whole cell: half a cell on average.
            pixels / (cells + 0.5)
        } else {
            (pixels - self.margin) / cells
        };
        (cell * self.scale).round().max(1.0) as u16
    }
}

impl CellTracker {
    /// `None` where the window's size in pixels is unknown: the probed cell then stays.
    pub fn new(probed: FontSize) -> Option<Self> {
        let (width, height) = window()?;
        Some(Self::at(probed, width, height))
    }

    fn at(probed: FontSize, width: Extent, height: Extent) -> Self {
        let (width, height) = (Axis::new(probed.width, width), Axis::new(probed.height, height));
        Self { probed, width, height }
    }

    pub fn read(&self) -> Option<FontSize> {
        let (width, height) = window()?;
        Some(self.cell(width, height))
    }

    fn cell(&self, width: Extent, height: Extent) -> FontSize {
        // Whole cells both ways leave no room for a margin, even where startup had one: xterm
        // leaves its padding out after a font change.
        let whole = |(pixels, cells): Extent| pixels.is_multiple_of(cells);
        let exact = whole(width) && whole(height);
        if !exact && self.width.holds(width) && self.height.holds(height) {
            return self.probed;
        }
        FontSize::new(self.width.probed(width, exact), self.height.probed(height, exact))
    }
}

/// The window's width and height; `None` when the terminal leaves a part of them zero.
fn window() -> Option<(Extent, Extent)> {
    let size = crossterm::terminal::window_size().ok()?;
    let known =
        size.width >= size.columns && size.height >= size.rows && size.columns > 0 && size.rows > 0;
    known.then_some(((size.width, size.columns), (size.height, size.rows)))
}

/// The picker needs exclusive access to raw stdin until the terminal replies.
pub fn run(config: &TerminalConfig) -> Capabilities {
    let program = env::var("TERM_PROGRAM").ok();
    let term = env::var("TERM").ok();
    // The kitty shared memory probe stays off: the cover splits the in-band transfer from the
    // placeholder cells, and a shared memory transfer has no such prefix to split.
    let iterm2 = is_iterm2(
        program.as_deref(),
        env::var("LC_TERMINAL").ok().as_deref(),
        env::var("ITERM_SESSION_ID").ok().as_deref(),
    );
    // iTerm2 answers the kitty query but can delay image display by seconds.
    let options = QueryStdioOptions {
        timeout_ms: PROBE_TIMEOUT_MS,
        terminal_foreground_color_osc: true,
        terminal_background_color_osc: true,
        blacklist_protocols: if iterm2 { vec![ProtocolType::Kitty] } else { Vec::new() },
        iterm2_cell_scale: iterm2,
        ..Default::default()
    };
    let start = Instant::now();
    let picker = Picker::from_query_stdio_with_options(options).unwrap_or_else(|err| {
        tracing::warn!("terminal query failed: {err}");
        Picker::halfblocks()
    });
    let elapsed = start.elapsed();
    // A terminal that does not parse APC, such as Terminal.app, prints the kitty query's
    // payload. The first frame writes only cells that differ from a blank screen, so clear it.
    if let Err(err) = crossterm::execute!(io::stdout(), Clear(ClearType::All)) {
        tracing::warn!("cannot clear the probe's output: {err}");
    }
    let detected = picker.protocol_type();
    let reported = terminal_colors(picker.capabilities());
    let fallback =
        !picker.capabilities().iter().any(|cap| matches!(cap, Capability::CellSize(Some(_))));
    let colors = color_depth(
        env::var("COLORTERM").ok().as_deref(),
        env::var_os("WT_SESSION").is_some(),
        term.as_deref(),
    );
    let result = resolve(config, picker, reported, colors);
    let cell = result.picker.font_size();
    tracing::info!(
        ?elapsed, tmux = result.picker.tmux_detected(), retried = result.picker.tmux_retried(),
        fallback, ?detected, graphics = ?result.picker.protocol_type(),
        cell = %format_args!("{}x{}", cell.width, cell.height),
        osc10 = ?reported.foreground, osc11 = ?reported.background,
        background = ?result.canvas.rgb(), colors = ?result.canvas.depth(),
        "terminal probe"
    );
    result
}

fn terminal_colors(caps: &[Capability]) -> TerminalColors {
    let mut colors = TerminalColors::default();
    for cap in caps {
        match *cap {
            Capability::Foreground(r, g, b) => colors.foreground = Some([r, g, b]),
            Capability::Background(r, g, b) => colors.background = Some([r, g, b]),
            _ => {}
        }
    }
    colors
}

fn resolve(
    config: &TerminalConfig,
    mut picker: Picker,
    reported: TerminalColors,
    colors: ColorDepth,
) -> Capabilities {
    let detected = picker.protocol_type();
    let protocol = match config.graphics {
        Graphics::Auto => detected,
        Graphics::Kitty => ProtocolType::Kitty,
        Graphics::Sixel => ProtocolType::Sixel,
        Graphics::Iterm2 => ProtocolType::Iterm2,
        Graphics::Halfblocks => ProtocolType::Halfblocks,
    };
    if protocol != detected {
        tracing::warn!(?detected, forced = ?protocol, "overriding terminal graphics protocol");
        picker.set_protocol_type(protocol);
    }
    let colors = match config.colors {
        Colors::Auto => colors,
        Colors::Truecolor => ColorDepth::Truecolor,
        Colors::Indexed => ColorDepth::Indexed,
        Colors::Ansi => ColorDepth::Ansi,
    };
    let canvas = Canvas::resolve(config.background, reported, colors);
    if protocol == ProtocolType::Halfblocks {
        // Halfblocks discard alpha after filtering the padding into edge pixels.
        let [r, g, b] = canvas.rgb();
        picker.set_background_color(Some([r, g, b, u8::MAX]));
    }
    Capabilities { picker, canvas }
}

fn color_depth(colorterm: Option<&str>, windows_terminal: bool, term: Option<&str>) -> ColorDepth {
    if windows_terminal || matches!(colorterm, Some("truecolor" | "24bit")) {
        ColorDepth::Truecolor
    } else if term.is_some_and(|s| s.contains("256color")) {
        ColorDepth::Indexed
    } else {
        ColorDepth::Ansi
    }
}

// tmux replaces TERM_PROGRAM, and LC_TERMINAL alone can survive a remote login.
fn is_iterm2(program: Option<&str>, terminal: Option<&str>, session: Option<&str>) -> bool {
    program == Some("iTerm.app")
        || (terminal == Some("iTerm2") && session.is_some_and(|s| !s.is_empty()))
}

/// Crossterm delivers late kitty and OSC replies as Alt-prefixed keys through ST or BEL.
pub struct LateReplies {
    until: Option<Instant>,
    inside: bool,
    filter_kitty: bool,
}

impl LateReplies {
    pub fn new(picker: &Picker) -> Self {
        Self::from_probe(picker.capabilities(), picker.tmux_retried())
    }

    fn from_probe(caps: &[Capability], retried: bool) -> Self {
        let colors = terminal_colors(caps);
        let missing = colors.foreground.is_none() || colors.background.is_none();
        Self {
            until: (retried || missing).then(|| Instant::now() + LATE_REPLY_WINDOW),
            inside: false,
            filter_kitty: retried || caps.is_empty(),
        }
    }

    pub fn consumes(&mut self, key: KeyEvent) -> bool {
        let Some(until) = self.until else { return false };
        if Instant::now() >= until {
            self.until = None;
            return false;
        }
        use KeyCode::Char;
        match (key.modifiers, key.code) {
            (KeyModifiers::ALT, Char('_')) if self.filter_kitty => self.inside = true,
            (KeyModifiers::ALT, Char(']')) => self.inside = true,
            (KeyModifiers::ALT, Char('\\')) | (KeyModifiers::CONTROL, Char('g')) if self.inside => {
                self.inside = false;
                return true;
            }
            _ => {}
        }
        self.inside
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use config::Background;

    #[test]
    fn iterm_needs_a_session_when_only_the_locale_identifies_it() {
        assert!(is_iterm2(Some("iTerm.app"), None, None));
        assert!(is_iterm2(Some("tmux"), Some("iTerm2"), Some("id")));
        assert!(!is_iterm2(Some("tmux"), Some("iTerm2"), Some("")));
        assert!(!is_iterm2(Some("tmux"), None, Some("id")));
    }

    #[test]
    fn a_font_change_scales_the_probed_cell() {
        let points = CellTracker::at(FontSize::new(14, 34), (700, 100), (680, 40));
        assert_eq!(points.cell((840, 120), (510, 30)), FontSize::new(14, 34));
        assert_eq!(points.cell((800, 100), (800, 40)), FontSize::new(16, 40));
    }

    /// Sizes xterm reported with a 16 px padding.
    #[test]
    fn padding_in_the_window_size_is_no_font_change() {
        let cell = FontSize::new(6, 13);
        let padded = [
            ((632, 100), (344, 24)),
            ((632, 100), (552, 40)),
            ((632, 100), (812, 60)),
            // Sized in pixels, with a part of a cell left over.
            ((700, 111), (409, 29)),
            ((705, 112), (361, 25)),
        ];
        // After a font sequence, without the padding.
        let bare = ((672, 112), (325, 25));
        for (width, height) in padded {
            let tracker = CellTracker::at(cell, width, height);
            for (width, height) in padded.into_iter().chain([bare]) {
                assert_eq!(tracker.cell(width, height), cell, "{width:?} {height:?}");
            }
        }
        let tracker = CellTracker::at(cell, (632, 100), (344, 24));
        assert_eq!(tracker.cell((932, 100), (392, 24)), FontSize::new(9, 15));
        assert_eq!(tracker.cell((900, 100), (360, 24)), FontSize::new(9, 15));
    }

    /// Sizes Ghostty reported at 11, 8, 16 and 13 pt in one window.
    #[test]
    fn pixels_left_beside_the_cells_follow_the_font() {
        let sizes = [
            ((169, 49), (11, 24)),
            ((233, 69), (8, 17)),
            ((116, 32), (16, 36)),
            ((143, 40), (13, 29)),
        ];
        let window = |(columns, rows)| ((1869, columns), (1182, rows));
        let cell = |(width, height)| FontSize::new(width, height);
        for (grid, start) in sizes {
            let (width, height) = window(grid);
            let tracker = CellTracker::at(cell(start), width, height);
            for (grid, now) in sizes {
                let (width, height) = window(grid);
                assert_eq!(tracker.cell(width, height), cell(now), "{start:?} to {now:?}");
            }
        }
    }

    #[test]
    fn truecolor_takes_precedence_over_term() {
        let term = Some("xterm-256color");
        assert_eq!(color_depth(Some("24bit"), false, term), ColorDepth::Truecolor);
        assert_eq!(color_depth(None, true, term), ColorDepth::Truecolor);
        assert_eq!(color_depth(None, false, term), ColorDepth::Indexed);
        assert_eq!(color_depth(None, false, None), ColorDepth::Ansi);
    }

    #[test]
    fn colors_are_identified_by_osc_even_out_of_order() {
        use ratatui_image::picker::cap_parser::{Parser, Response};

        let mut parser = Parser::new();
        let caps: Vec<_> = "\x1b]11;rgb:1212/3434/5656\x1b\\\x1b]4;1;rgb:ff/00/00\x07\
             \x1b]10;rgb:4c/4f/69\x07\x1b[0n"
            .chars()
            .flat_map(|ch| parser.push(ch))
            .collect();
        assert_eq!(
            caps,
            vec![
                Response::Background(0x12, 0x34, 0x56),
                Response::Foreground(0x4c, 0x4f, 0x69),
                Response::Status,
            ]
        );
    }

    #[test]
    fn late_strings_end_before_the_next_real_key() {
        let mut replies = LateReplies::from_probe(&[], false);
        let key = |c, modifiers| KeyEvent::new(KeyCode::Char(c), modifiers);
        let quit = key('q', KeyModifiers::NONE);
        for (start, end) in
            [('_', key('\\', KeyModifiers::ALT)), (']', key('g', KeyModifiers::CONTROL))]
        {
            assert!(replies.consumes(key(start, KeyModifiers::ALT)));
            assert!(replies.consumes(quit));
            assert!(replies.consumes(end));
            assert!(!replies.consumes(quit));
        }
    }

    #[test]
    fn a_late_color_is_filtered_even_when_the_other_arrived() {
        let fg = Capability::Foreground(1, 2, 3);
        let bg = Capability::Background(4, 5, 6);
        let alt = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT);
        for cap in [&fg, &bg] {
            let mut replies = LateReplies::from_probe(std::slice::from_ref(cap), false);
            assert!(!replies.consumes(alt('_')));
            assert!(replies.consumes(alt(']')));
            assert!(replies.consumes(alt('\\')));
            assert!(!replies.consumes(alt('a')));
        }
        let pair = [fg, bg];
        assert!(!LateReplies::from_probe(&pair, false).consumes(alt(']')));
        let mut retried = LateReplies::from_probe(&pair, true);
        assert!(retried.consumes(alt(']')));
        assert!(retried.consumes(alt('\\')));
        assert!(retried.consumes(alt('_')));
    }

    #[test]
    fn halfblocks_blend_partial_rows_into_the_resolved_background() {
        use ratatui::{buffer::Buffer, layout::Rect, style::Color, widgets::Widget};
        use ratatui_image::{Image, Resize};

        let caps = resolve(
            &TerminalConfig::default(),
            Picker::halfblocks(),
            TerminalColors { background: Some([u8::MAX; 3]), ..Default::default() },
            ColorDepth::Truecolor,
        );
        // Three columns of square art leave the lower half of the second row empty.
        let area = Rect::new(0, 0, 3, 2);
        let image = image::DynamicImage::new_rgb8(60, 60);
        let proto = caps.picker.new_protocol(image, area.as_size(), Resize::Scale(None)).unwrap();
        let mut cells = Buffer::empty(area);
        Image::new(&proto).render(area, &mut cells);
        let edge = &cells[(1, 1)];
        let lower = if edge.symbol() == "▄" { edge.fg } else { edge.bg };
        assert!(matches!(lower, Color::Rgb(200.., 200.., 200..)));
    }

    #[test]
    fn overrides_are_independent_and_survive_a_missing_reply() {
        let rgb = [21, 33, 54];
        let config = TerminalConfig { graphics: Graphics::Kitty, ..Default::default() };
        let reported = TerminalColors { background: Some(rgb), ..Default::default() };
        let result = resolve(&config, Picker::halfblocks(), reported, ColorDepth::Indexed);
        assert_eq!(result.picker.protocol_type(), ProtocolType::Kitty);
        assert_eq!(result.canvas.rgb(), rgb);
        assert_eq!(result.canvas.depth(), ColorDepth::Indexed);

        let config = TerminalConfig {
            background: Background::Light,
            colors: Colors::Ansi,
            ..Default::default()
        };
        let result = resolve(&config, result.picker, Default::default(), ColorDepth::Truecolor);
        assert_eq!(result.picker.protocol_type(), ProtocolType::Kitty);
        assert_eq!(
            result.canvas,
            Canvas::resolve(Background::Light, Default::default(), ColorDepth::Ansi)
        );
        assert_eq!(result.canvas.depth(), ColorDepth::Ansi);
    }
}
