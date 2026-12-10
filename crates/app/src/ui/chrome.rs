//! What surrounds the pages: page box with tabs, card frame, Play's hint line.

use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::ui::keys;
use crate::ui::layout::{MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};
use crate::ui::page::Page;
use crate::ui::strings;
use crate::ui::theme::{GAP, LABEL_GAP, LABEL_INSET, LABEL_PADDING, Theme};

/// Keys every page box hints; quitting is the only one until bindings exist.
const BOX_HINTS: &[(char, &str)] = &[(keys::QUIT, strings::QUIT)];

pub fn too_small(frame: &mut Frame, area: Rect, theme: Theme) {
    let text = strings::too_small(area.width, area.height, MIN_TERMINAL_WIDTH, MIN_TERMINAL_HEIGHT);
    let [middle] = Layout::vertical([Constraint::Length(1)]).flex(Flex::Center).areas(area);
    frame.render_widget(Paragraph::new(text).style(theme.dim()).centered(), middle);
}

/// Width the tab labels take in a page box's top border, insets included.
pub fn tabs_width() -> u16 {
    let labels: u16 =
        Page::ALL.into_iter().map(|page| width(&tab(page.key().to_string().into(), page))).sum();
    let gaps = LABEL_GAP * u16::try_from(Page::ALL.len() - 1).unwrap_or(0);
    labels + gaps + 2 * LABEL_INSET
}

/// Draws the box of `page` with its tabs, key hints and `counts`; returns the area inside.
pub fn page_box(
    frame: &mut Frame,
    area: Rect,
    page: Page,
    theme: Theme,
    counts: Option<String>,
) -> Rect {
    let block = Block::bordered().border_style(theme.border());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut x = area.x + LABEL_INSET;
    for each in Page::ALL {
        let key = Span::raw(each.key().to_string());
        let label = if each == page {
            tab(key, each).style(theme.highlight())
        } else {
            tab(key.style(theme.dim()), each)
        };
        x = put(frame, label, x, area.y, area.right()) + LABEL_GAP;
    }

    let hints = padded(hints(BOX_HINTS.iter().copied(), theme));
    put(frame, hints, area.x + LABEL_INSET, area.bottom() - 1, area.right());
    if let Some(counts) = counts {
        let line = padded(vec![Span::raw(counts)]).style(theme.dim());
        let x = area.right().saturating_sub(LABEL_INSET + width(&line));
        put(frame, line, x, area.bottom() - 1, area.right());
    }
    inner
}

/// Frame of the now-playing card.
pub fn card(frame: &mut Frame, area: Rect, theme: Theme) -> Rect {
    let block = Block::bordered().border_style(theme.border());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    inner
}

/// Draws Play's bottom line mapping keys to pages; returns the area above it.
pub fn play(frame: &mut Frame, area: Rect, theme: Theme) -> Rect {
    let [page, bottom] = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
    let pages = Page::ALL.into_iter().map(|page| (page.key(), page.label()));
    let line = Line::from(hints(pages.chain(BOX_HINTS.iter().copied()), theme));
    frame.render_widget(line.centered(), bottom);
    page
}

/// "1 播放" inside its label padding.
fn tab(key: Span<'static>, page: Page) -> Line<'static> {
    padded(vec![key, Span::raw(" "), Span::raw(page.label())])
}

/// Each key in the accent, then its label; items `GAP` apart.
fn hints(items: impl Iterator<Item = (char, &'static str)>, theme: Theme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (key, label) in items {
        if !spans.is_empty() {
            spans.push(Span::raw(" ".repeat(GAP.into())));
        }
        spans.push(Span::styled(key.to_string(), theme.accent()));
        spans.push(Span::styled(format!(" {label}"), theme.dim()));
    }
    spans
}

/// A border label: `LABEL_PADDING` blanks on each side keep it off the border line.
fn padded(mut spans: Vec<Span<'static>>) -> Line<'static> {
    let pad = " ".repeat(LABEL_PADDING.into());
    spans.insert(0, Span::raw(pad.clone()));
    spans.push(Span::raw(pad));
    Line::from(spans)
}

/// Renders `line` at `x` on row `y`, cut at `right`; returns where it ends.
fn put(frame: &mut Frame, line: Line<'_>, x: u16, y: u16, right: u16) -> u16 {
    let shown = width(&line).min(right.saturating_sub(x));
    frame.render_widget(line, Rect::new(x, y, shown, 1));
    x + shown
}

fn width(line: &Line<'_>) -> u16 {
    u16::try_from(line.width()).unwrap_or(u16::MAX)
}
