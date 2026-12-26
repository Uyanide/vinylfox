//! The core's picture of a terminal: what it can show, and the frames drawn for it. `host` and
//! `probe` are the other half, which touches the terminal itself.

pub mod host;
mod probe;

use std::cell::RefCell;
use std::io::{self, Write};
use std::rc::Rc;
use std::sync::mpsc::Sender;

use anyhow::Result;
use config::{Colors, Graphics, TerminalConfig};
use crossterm::cursor::MoveTo;
use crossterm::queue;
use crossterm::terminal::{BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate};
use ratatui::backend::CrosstermBackend;
use ratatui::buffer::{Buffer, Cell, CellDiffOption, CellWidth};
use ratatui::layout::{Position, Rect, Size};
use ratatui::{Frame, Terminal, TerminalOptions, Viewport};
use ratatui_image::picker::{Picker, ProtocolType};
use ui::Canvas;
use ui::colors::ColorDepth;

use crate::consts::APP_NAME;
use crate::link::{TerminalInfo, ToTerminal};

/// What to draw with, once the settings applied to what the terminal reported.
pub struct Capabilities {
    pub picker: Picker,
    pub canvas: Canvas,
}

impl Capabilities {
    pub fn resolve(config: &TerminalConfig, info: &TerminalInfo) -> Self {
        let detected = info.graphics;
        let graphics = match config.graphics {
            Graphics::Auto => detected,
            Graphics::Kitty => ProtocolType::Kitty,
            Graphics::Sixel => ProtocolType::Sixel,
            Graphics::Iterm2 => ProtocolType::Iterm2,
            Graphics::Halfblocks => ProtocolType::Halfblocks,
        };
        if graphics != detected {
            tracing::warn!(?detected, forced = ?graphics, "overriding terminal graphics protocol");
        }
        let depth = match config.colors {
            Colors::Auto => info.depth,
            Colors::Truecolor => ColorDepth::Truecolor,
            Colors::Indexed => ColorDepth::Indexed,
            Colors::Ansi => ColorDepth::Ansi,
        };
        let mut picker = Picker::from_known(graphics, info.cell, info.tmux);
        let canvas = Canvas::resolve(config.background, info.colors, depth);
        if graphics == ProtocolType::Halfblocks {
            // Halfblocks discard alpha after filtering the padding into edge pixels.
            let [r, g, b] = canvas.rgb();
            picker.set_background_color(Some([r, g, b, u8::MAX]));
        }
        tracing::info!(
            elapsed = ?info.probe.elapsed, tmux = info.tmux, retried = info.probe.retried,
            fallback = info.probe.fallback, ?detected, ?graphics,
            cell = %format_args!("{}x{}", info.cell.width, info.cell.height),
            osc10 = ?info.colors.foreground, osc11 = ?info.colors.background,
            background = ?canvas.rgb(), colors = ?canvas.depth(),
            "terminal probe"
        );
        Self { picker, canvas }
    }
}

/// Collects a frame's bytes until it is complete.
#[derive(Clone, Default)]
struct Pending(Rc<RefCell<Vec<u8>>>);

impl Write for Pending {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    /// The backend flushes several times a frame; `Screen::draw` sends the whole.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Draws frames in memory for a terminal elsewhere.
pub struct Screen {
    tui: Terminal<CrosstermBackend<Pending>>,
    pending: Pending,
    /// The last frame, to compare the next one against.
    last: Option<Buffer>,
    terminal: Sender<ToTerminal>,
}

/// A blank screen of a given size: any other viewport asks this process's own terminal for it.
fn blank(size: Size, pending: &Pending) -> io::Result<Terminal<CrosstermBackend<Pending>>> {
    let viewport = Viewport::Fixed(Rect::from((Position::ORIGIN, size)));
    Terminal::with_options(CrosstermBackend::new(pending.clone()), TerminalOptions { viewport })
}

impl Screen {
    /// For a `terminal` that shows nothing yet.
    pub fn new(size: Size, terminal: Sender<ToTerminal>) -> io::Result<Self> {
        let pending = Pending::default();
        Ok(Self { tui: blank(size, &pending)?, pending, last: None, terminal })
    }

    /// Draws a frame; `repaint` first clears the terminal, which has that size now.
    ///
    /// A wide character drawn over the left half of another makes the terminal blank that one's
    /// right half, which both buffers hold alike, so ratatui never repaints it.
    ///
    /// [issue: ratatui/ratatui#2933, open; drop this once a release fixes it]
    ///
    /// `render` returns the cell text is typed at, if any. Terminals open the IME window at
    /// their cursor even while it is hidden, so every frame ends with the cursor there.
    ///
    /// The synchronized update hides the places the cursor passes while drawing.
    pub fn draw(
        &mut self,
        repaint: Option<Size>,
        render: impl FnOnce(&mut Frame) -> Option<Position>,
    ) -> Result<()> {
        let Self { tui, pending, last, terminal } = self;
        if let Some(size) = repaint {
            queue!(pending, Clear(ClearType::All))?;
            *tui = blank(size, pending)?;
            *last = None;
        }
        let mut caret = None;
        let completed = tui.try_draw(|frame| -> io::Result<()> {
            caret = render(frame);
            if let Some(last) = last.as_ref() {
                rewrite_orphans(last, frame.buffer_mut());
            }
            if caret.is_some() {
                queue!(pending, BeginSynchronizedUpdate)?;
            }
            Ok(())
        })?;
        if let Some(Position { x, y }) = caret {
            queue!(pending, MoveTo(x, y), EndSynchronizedUpdate)?;
        }
        *last = Some(completed.buffer.clone());
        // A terminal half that is gone says so itself.
        let _ = terminal.send(ToTerminal::Frame(pending.0.take()));
        Ok(())
    }
}

/// Marks for rewriting every cell where `prev` had the right half of a wide character whose
/// left half `next` covers with another wide character or with an image.
///
/// Under an image the left half is only erased (sixel and iTerm2 clear their area with ECH),
/// and Windows Terminal then keeps the right half's background.
fn rewrite_orphans(prev: &Buffer, next: &mut Buffer) {
    if prev.area != next.area {
        return;
    }
    let row = usize::from(next.area.width).max(1);
    for (prev, next) in prev.content.chunks(row).zip(next.content.chunks_mut(row)) {
        let mut i = 0;
        while i < next.len() {
            let covered = (i + usize::from(next[i].cell_width()).max(1)).min(next.len());
            // Where the old characters starting under the new cell's right half end; an image
            // cell prints no character, so one starting under it counts too.
            let from = if image(&next[i]) { i } else { i + 1 };
            let old_end = (from..covered)
                .zip(&prev[from..covered])
                .map(|(at, cell)| at + usize::from(cell.cell_width()))
                .max()
                .unwrap_or(covered)
                .min(next.len());
            for orphan in next.get_mut(covered..old_end).into_iter().flatten() {
                if !image(orphan) {
                    orphan.diff_option = CellDiffOption::AlwaysUpdate;
                }
            }
            i = covered;
        }
    }
}

/// A cell an over-grid image owns: ratatui-image writes its sequence into the first cell
/// (forced to width 1) and skips the rest.
fn image(cell: &Cell) -> bool {
    matches!(cell.diff_option, CellDiffOption::Skip | CellDiffOption::ForcedWidth(_))
}

/// Writes a line to stderr; never panics when the terminal is gone.
pub fn report(message: &str) {
    let _ = writeln!(io::stderr(), "{APP_NAME}: {message}");
}

#[cfg(test)]
mod tests {
    use config::Background;
    use ratatui::style::Style;
    use ratatui_image::FontSize;
    use ui::TerminalColors;

    use super::*;

    #[test]
    fn rewrites_the_half_a_shifted_wide_character_leaves() {
        let area = Rect::new(0, 0, 4, 1);
        let mut prev = Buffer::empty(area);
        prev.set_string(1, 0, "队", Style::new().reversed());
        let mut next = Buffer::empty(area);
        next.set_string(0, 0, "地", Style::new());
        rewrite_orphans(&prev, &mut next);
        let marked: Vec<_> = next.content.iter().map(|cell| cell.diff_option).collect();
        let always = CellDiffOption::AlwaysUpdate;
        let none = CellDiffOption::None;
        assert_eq!(marked, [none, none, always, none]);
    }

    #[test]
    fn rewrites_the_half_an_image_edge_leaves() {
        let area = Rect::new(0, 0, 4, 1);
        let mut prev = Buffer::empty(area);
        prev.set_string(1, 0, "队", Style::new().reversed());
        let mut next = Buffer::empty(area);
        next[(0, 0)].set_diff_option(CellDiffOption::ForcedWidth(1.try_into().unwrap()));
        next[(1, 0)].set_diff_option(CellDiffOption::Skip);
        rewrite_orphans(&prev, &mut next);
        let marked: Vec<_> = next.content.iter().map(|cell| cell.diff_option).collect();
        assert_eq!(marked[2..], [CellDiffOption::AlwaysUpdate, CellDiffOption::None]);
    }

    fn info(colors: TerminalColors) -> TerminalInfo {
        TerminalInfo {
            graphics: ProtocolType::Halfblocks,
            cell: FontSize::new(10, 20),
            tmux: false,
            colors,
            depth: ColorDepth::Truecolor,
            size: Size::new(80, 24),
            probe: Default::default(),
        }
    }

    #[test]
    fn halfblocks_blend_partial_rows_into_the_resolved_background() {
        use ratatui::{style::Color, widgets::Widget};
        use ratatui_image::{Image, Resize};

        let colors = TerminalColors { background: Some([u8::MAX; 3]), ..Default::default() };
        let caps = Capabilities::resolve(&TerminalConfig::default(), &info(colors));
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
        let info = TerminalInfo { depth: ColorDepth::Indexed, ..info(reported) };
        let result = Capabilities::resolve(&config, &info);
        assert_eq!(result.picker.protocol_type(), ProtocolType::Kitty);
        assert_eq!(result.canvas.rgb(), rgb);
        assert_eq!(result.canvas.depth(), ColorDepth::Indexed);

        let config = TerminalConfig {
            background: Background::Light,
            colors: Colors::Ansi,
            ..Default::default()
        };
        let info = TerminalInfo { graphics: ProtocolType::Sixel, ..info };
        let result = Capabilities::resolve(&config, &info);
        assert_eq!(result.picker.protocol_type(), ProtocolType::Sixel);
        assert_eq!(
            result.canvas,
            Canvas::resolve(Background::Light, info.colors, ColorDepth::Ansi)
        );
    }

    #[test]
    fn frames_have_the_size_given_and_a_repaint_draws_everything_again() {
        let (tx, frames) = std::sync::mpsc::channel();
        let mut screen = Screen::new(Size::new(3, 2), tx).unwrap();
        let mut draw = |repaint| {
            let mut size = None;
            screen
                .draw(repaint, |frame| {
                    size = Some(frame.area().as_size());
                    frame.buffer_mut().set_string(0, 0, "x", Style::new());
                    None
                })
                .unwrap();
            let Ok(ToTerminal::Frame(frame)) = frames.try_recv() else { panic!() };
            (size.unwrap(), String::from_utf8(frame).unwrap())
        };
        let (size, first) = draw(None);
        assert_eq!(size, Size::new(3, 2));
        assert!(first.contains('x') && !first.contains("\x1b[2J"));
        assert!(!draw(None).1.contains('x'));
        let (size, again) = draw(Some(Size::new(5, 4)));
        assert_eq!(size, Size::new(5, 4));
        assert!(again.starts_with("\x1b[2J") && again.contains('x'));
    }
}
