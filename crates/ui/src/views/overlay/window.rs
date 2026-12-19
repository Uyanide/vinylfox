use crate::views::chrome::{self, Hint};
use crate::views::input;
use crate::views::keys::{Action, Keymap};
use crate::views::layout::MIN_TERMINAL_HEIGHT;
use crate::views::mouse::Targets;
use crate::views::strings;
use crate::views::text;
use crate::views::theme::{CONTENT_INSET, GAP, LABEL_INSET, LABEL_PADDING, SPACING, Theme};
use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear};

/// Cells between a window and the page area's edges.
pub const OVERLAY_MARGIN: Margin = Margin { horizontal: 2, vertical: 1 };
/// Widest a small dialog grows, borders included.
const DIALOG_MAX_WIDTH: u16 = 64;

const BODY_EDGES: u16 = 2 * (1 + CONTENT_INSET);
const LABEL_EDGES: u16 = 2 * (LABEL_INSET + LABEL_PADDING);
pub const PANE_GAP: u16 = 2 * (GAP / 2) + 1;

#[derive(Clone, Copy)]
pub struct Window {
    rect: Rect,
    padding: u16,
}

/// Keep at least as many list rows as an unpadded window on the shortest terminal.
pub fn page_window(area: Rect, terminal_height: u16) -> Window {
    let padding = if terminal_height >= MIN_TERMINAL_HEIGHT + 2 * SPACING { SPACING } else { 0 };
    Window { rect: area.inner(OVERLAY_MARGIN), padding }
}

fn footer_room(window: Window) -> u16 {
    window.rect.width.saturating_sub(LABEL_EDGES)
}

pub fn body_limit(area: Rect) -> u16 {
    area.inner(OVERLAY_MARGIN).width.saturating_sub(BODY_EDGES)
}

/// Fit the body and the complete row of hints independently inside the page margins.
pub fn content_window(
    area: Rect,
    width: usize,
    rows: usize,
    hints: &[Hint],
    leave: &'static str,
) -> Window {
    let bounds = area.inner(OVERLAY_MARGIN);
    let exit = Hint::new(input::fixed_key(input::LEAVE_KEY), leave);
    let footer = hints.iter().fold(exit.width(), |sum, hint| sum + GAP + hint.width());
    let width = u16::try_from(width)
        .unwrap_or(u16::MAX)
        .saturating_add(BODY_EDGES)
        .max(footer + LABEL_EDGES)
        .min(bounds.width);
    centered(bounds, width, u16::try_from(rows).unwrap_or(u16::MAX))
}

/// Reserve the last hint for Esc even when the page shares the terminal with the card.
pub fn hinted_window(
    frame: &mut Frame,
    rect: Window,
    title: &str,
    hints: impl Iterator<Item = Hint>,
    leave: &'static str,
    theme: Theme,
    pointer: &mut Targets,
) -> Rect {
    let exit = Hint::new(input::fixed_key(input::LEAVE_KEY), leave);
    let mut room = footer_room(rect).saturating_sub(exit.width());
    let hints = hints.take_while(|hint| {
        let Some(left) = room.checked_sub(hint.width() + GAP) else { return false };
        room = left;
        true
    });
    hinted(frame, rect, title, hints.chain([exit]), theme, pointer)
}

/// A window at `rect` with `hints` on its bottom border, as many as fit.
pub(super) fn hinted(
    frame: &mut Frame,
    rect: Window,
    title: &str,
    hints: impl Iterator<Item = Hint>,
    theme: Theme,
    pointer: &mut Targets,
) -> Rect {
    let room = footer_room(rect);
    let hints = chrome::fitting(hints, room, theme, true);
    let inner = window(frame, rect, title, hints.line(), theme, pointer);
    hints.take_pointer(frame, footer_at(rect), None, theme, pointer);
    inner
}

/// Where `window` puts the first cell of the footer of a window at `rect`.
pub fn footer_at(window: Window) -> (u16, u16) {
    let rect = window.rect;
    (rect.x + LABEL_INSET + LABEL_PADDING, rect.bottom().saturating_sub(1))
}

/// A dialog's hints: the key that does `what`, when bound, and the one that cancels.
pub(super) fn dialog_hints(
    confirm: Option<Hint>,
    what: &'static str,
) -> impl Iterator<Item = Hint> {
    let cancel = Hint::new(input::fixed_key(input::LEAVE_KEY), strings::CANCEL);
    confirm.map(|hint| Hint { label: what, ..hint }).into_iter().chain([cancel])
}

/// Draws the full-height divider and returns the pane to its right.
pub fn right_pane(frame: &mut Frame, inner: Rect, left_width: u16, theme: Theme) -> Rect {
    let divider_x = inner.x + left_width + GAP / 2;
    for y in inner.y..inner.bottom() {
        let line = Line::styled(ratatui::symbols::line::VERTICAL, theme.divider());
        frame.render_widget(line, Rect::new(divider_x, y, 1, 1));
    }
    let x = inner.x + left_width + PANE_GAP;
    Rect::new(x, inner.y, inner.right().saturating_sub(x), inner.height)
}

/// Draws a window's border with `title` and `footer` on it; returns the area inside, inset.
pub fn window(
    frame: &mut Frame,
    window: Window,
    title: &str,
    footer: Line<'static>,
    theme: Theme,
    pointer: &mut Targets,
) -> Rect {
    let block = Block::bordered().border_style(theme.popup_border());
    let Window { rect: window, padding } = window;
    let inner = block.inner(window).inner(Margin::new(CONTENT_INSET, padding));
    pointer.window(window);
    frame.render_widget(Clear, window);
    frame.render_widget(block, window);
    let title = chrome::padded(vec![Span::raw(title.to_owned())]).style(theme.heading());
    let right = window.right().saturating_sub(LABEL_INSET);
    chrome::put(frame, title, window.x + LABEL_INSET, window.y, right);
    if !footer.spans.is_empty() {
        let footer = chrome::padded(footer.spans);
        chrome::put(
            frame,
            footer,
            window.x + LABEL_INSET,
            window.bottom().saturating_sub(1),
            right,
        );
    }
    inner
}

/// Draws `line` on the top row of `area`; returns the rows below it, past a spacing row.
pub fn top_line(frame: &mut Frame, area: Rect, line: Line<'static>) -> Rect {
    frame.render_widget(line, Rect { height: 1, ..area });
    let taken = (1 + SPACING).min(area.height);
    Rect { y: area.y + taken, height: area.height - taken, ..area }
}

/// A small dialog's window for `rows` rows of content, centered in `area`.
pub(super) fn dialog(area: Rect, rows: u16) -> Window {
    let width = DIALOG_MAX_WIDTH.min(area.width.saturating_sub(2 * OVERLAY_MARGIN.horizontal));
    centered(area, width, rows)
}

fn centered(area: Rect, width: u16, rows: u16) -> Window {
    let required = rows.saturating_add(2);
    let padding = if area.height.saturating_sub(required) >= 2 * SPACING { SPACING } else { 0 };
    let height = required.min(area.height) + 2 * padding;
    let x = area.x + (area.width - width) / 2;
    let y = area.y + (area.height - height) / 2;
    Window { rect: Rect::new(x, y, width, height), padding }
}

/// Content width inside a dialog of `area`.
pub(super) fn dialog_inner_width(area: Rect) -> u16 {
    dialog(area, 1).rect.width.saturating_sub(BODY_EDGES)
}

/// The first key of `list.confirm`, its label still to be given.
pub(super) fn confirm_hint(keymap: &Keymap) -> Option<Hint> {
    Hint::of(keymap, Action::Confirm, "")
}

/// Rows `message` takes when wrapped to `width` cells; whole characters, as CJK text wraps.
pub(super) fn wrapped_rows(message: &str, width: u16) -> u16 {
    let cells = u16::try_from(text::width(message)).unwrap_or(u16::MAX);
    cells.div_ceil(width.max(1)).max(1)
}
