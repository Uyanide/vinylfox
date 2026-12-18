use std::env;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use config::{Background, Colors, Graphics, TerminalConfig};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use crossterm::terminal::{Clear, ClearType};
use ratatui_image::picker::cap_parser::QueryStdioOptions;
use ratatui_image::picker::{Capability, Picker, ProtocolType};

const PROBE_TIMEOUT_MS: i32 = 1000;
const LATE_REPLY_WINDOW: Duration = Duration::from_secs(1);
const QUERY_BACKGROUND: &[u8] = b"\x1b]11;?\x07";
const BLACK: [u8; 3] = [0; 3];
const WHITE: [u8; 3] = [255; 3];

/// How many colors the terminal shows, as resolved from the environment and the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorDepth {
    Truecolor,
    /// The 256-color palette.
    Indexed,
    /// The 16 entries the user's theme defines.
    Ansi,
}

pub struct Capabilities {
    pub picker: Picker,
    pub background: [u8; 3],
    pub colors: ColorDepth,
}

/// The picker needs exclusive access to raw stdin until the terminal replies.
pub fn run(config: &TerminalConfig) -> Capabilities {
    let program = env::var("TERM_PROGRAM").ok();
    let term = env::var("TERM").ok();
    // tmux consumes outer OSC 11 replies. Ask the pane before the wrapped queries
    // so the picker reads its reply in the same round trip, before DSR.
    let tmux = program.as_deref() == Some("tmux")
        || term.as_deref().is_some_and(|s| s.starts_with("tmux"));
    if tmux {
        let mut out = io::stdout().lock();
        if let Err(err) = out.write_all(QUERY_BACKGROUND).and_then(|_| out.flush()) {
            tracing::warn!("terminal background query failed: {err}");
        }
    }
    // The kitty shared memory probe stays off: the cover splits the in-band transfer from the
    // placeholder cells, and a shared memory transfer has no such prefix to split.
    let options = QueryStdioOptions {
        timeout_ms: PROBE_TIMEOUT_MS,
        terminal_background_color_osc: !tmux,
        blacklist_protocols: blacklist(
            program.as_deref(),
            env::var("LC_TERMINAL").ok().as_deref(),
            env::var("ITERM_SESSION_ID").ok().as_deref(),
        ),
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
    let background = picker.capabilities().iter().find_map(|cap| match cap {
        Capability::Background(r, g, b) => Some([*r, *g, *b]),
        _ => None,
    });
    let fallback =
        !picker.capabilities().iter().any(|cap| matches!(cap, Capability::CellSize(Some(_))));
    let colors = color_depth(
        env::var("COLORTERM").ok().as_deref(),
        env::var_os("WT_SESSION").is_some(),
        term.as_deref(),
    );
    let result = resolve(config, picker, background, colors);
    let cell = result.picker.font_size();
    tracing::info!(
        ?elapsed, tmux = result.picker.tmux_detected(), fallback,
        ?detected, graphics = ?result.picker.protocol_type(),
        cell = %format_args!("{}x{}", cell.width, cell.height),
        osc11 = ?background, background = ?result.background, colors = ?result.colors,
        "terminal probe"
    );
    result
}

fn resolve(
    config: &TerminalConfig,
    mut picker: Picker,
    rgb: Option<[u8; 3]>,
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
    let background = match config.background {
        Background::Auto => rgb.unwrap_or(BLACK),
        Background::Dark => BLACK,
        Background::Light => WHITE,
    };
    if protocol == ProtocolType::Halfblocks {
        // Halfblocks discard alpha after filtering the padding into edge pixels.
        let [r, g, b] = background;
        picker.set_background_color(Some([r, g, b, u8::MAX]));
    }
    let colors = match config.colors {
        Colors::Auto => colors,
        Colors::Truecolor => ColorDepth::Truecolor,
        Colors::Indexed => ColorDepth::Indexed,
        Colors::Ansi => ColorDepth::Ansi,
    };
    Capabilities { picker, background, colors }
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

// iTerm2 answers the kitty query but can delay image display by seconds.
// tmux replaces TERM_PROGRAM, and LC_TERMINAL alone can survive a remote login.
fn blacklist(
    program: Option<&str>,
    terminal: Option<&str>,
    session: Option<&str>,
) -> Vec<ProtocolType> {
    if program == Some("iTerm.app")
        || (terminal == Some("iTerm2") && session.is_some_and(|s| !s.is_empty()))
    {
        vec![ProtocolType::Kitty]
    } else {
        Vec::new()
    }
}

/// Crossterm delivers late kitty and OSC replies as Alt-prefixed keys through ST or BEL.
pub struct LateReplies {
    until: Option<Instant>,
    inside: bool,
}

impl LateReplies {
    pub fn new(caps: &Capabilities) -> Self {
        let until =
            caps.picker.capabilities().is_empty().then(|| Instant::now() + LATE_REPLY_WINDOW);
        Self { until, inside: false }
    }

    pub fn consumes(&mut self, key: KeyEvent) -> bool {
        let Some(until) = self.until else { return false };
        if Instant::now() >= until {
            self.until = None;
            return false;
        }
        use KeyCode::Char;
        match (key.modifiers, key.code) {
            (KeyModifiers::ALT, Char('_' | ']')) => self.inside = true,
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

    #[test]
    fn iterm_needs_a_session_when_only_the_locale_identifies_it() {
        let kitty = [ProtocolType::Kitty];
        assert_eq!(blacklist(Some("iTerm.app"), None, None), kitty);
        assert_eq!(blacklist(Some("tmux"), Some("iTerm2"), Some("id")), kitty);
        assert!(blacklist(Some("tmux"), Some("iTerm2"), Some("")).is_empty());
        assert!(blacklist(Some("tmux"), None, Some("id")).is_empty());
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
    fn late_strings_end_before_the_next_real_key() {
        let mut replies =
            LateReplies { until: Some(Instant::now() + LATE_REPLY_WINDOW), inside: false };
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
    fn halfblocks_blend_partial_rows_into_the_resolved_background() {
        use ratatui::{buffer::Buffer, layout::Rect, style::Color, widgets::Widget};
        use ratatui_image::{Image, Resize};

        let caps = resolve(
            &TerminalConfig::default(),
            Picker::halfblocks(),
            Some(WHITE),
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
        let result = resolve(&config, Picker::halfblocks(), Some(rgb), ColorDepth::Indexed);
        assert_eq!(result.picker.protocol_type(), ProtocolType::Kitty);
        assert_eq!(result.background, rgb);
        assert_eq!(result.colors, ColorDepth::Indexed);

        let config = TerminalConfig {
            background: Background::Light,
            colors: Colors::Ansi,
            ..Default::default()
        };
        let result = resolve(&config, result.picker, None, ColorDepth::Truecolor);
        assert_eq!(result.picker.protocol_type(), ProtocolType::Kitty);
        assert_eq!(result.background, WHITE);
        assert_eq!(result.colors, ColorDepth::Ansi);
    }
}
