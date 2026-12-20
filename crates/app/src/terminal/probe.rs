use std::env;
use std::io;
use std::time::{Duration, Instant};

use config::{Colors, Graphics, TerminalConfig};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use crossterm::terminal::{Clear, ClearType};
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
