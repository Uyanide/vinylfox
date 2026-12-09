//! What surrounds the pages: page box with tabs, card frame, Play's hint line.

use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::consts::{BOX_TITLE_INSET, MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH, QUIT_KEY};
use crate::ui::page::Page;
use crate::ui::strings;
use crate::ui::theme::Theme;

pub fn too_small(frame: &mut Frame, area: Rect, theme: Theme) {
    let text = strings::too_small(area.width, area.height, MIN_TERMINAL_WIDTH, MIN_TERMINAL_HEIGHT);
    let [middle] = Layout::vertical([Constraint::Length(1)]).flex(Flex::Center).areas(area);
    frame.render_widget(Paragraph::new(text).style(theme.dim()).centered(), middle);
}

/// Width the tab labels take in a page box's top border, insets included.
pub fn tabs_width() -> u16 {
    let labels: u16 = Page::ALL.into_iter().map(|page| width(&tab(page))).sum();
    let gaps = u16::try_from(Page::ALL.len() - 1).unwrap_or(0);
    labels + gaps + 2 * BOX_TITLE_INSET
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

    let mut x = area.x + BOX_TITLE_INSET;
    for each in Page::ALL {
        let label = tab(each);
        let styled = if each == page {
            label.style(theme.highlight())
        } else {
            Line::from(vec![label.spans[0].clone().style(theme.dim()), label.spans[1].clone()])
        };
        x = put(frame, styled, x, area.y, area.right()) + 1;
    }

    put(frame, hints(theme), area.x + BOX_TITLE_INSET, area.bottom() - 1, area.right());
    if let Some(counts) = counts {
        let line = Line::from(format!(" {counts} ")).style(theme.dim());
        let x = area.right().saturating_sub(BOX_TITLE_INSET + width(&line));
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
    let mut spans = Vec::new();
    for page in Page::ALL {
        spans.push(Span::styled(page.key().to_string(), theme.accent()));
        spans.push(Span::styled(format!(" {}  ", page.label()), theme.dim()));
    }
    spans.extend(hints(theme).spans);
    frame.render_widget(Line::from(spans).centered(), bottom);
    page
}

/// " 1 播放 ": the key and the label as two spans.
fn tab(page: Page) -> Line<'static> {
    Line::from(vec![
        Span::raw(format!(" {}", page.key())),
        Span::raw(format!(" {} ", page.label())),
    ])
}

/// Key hints; quitting is the only key until bindings exist.
fn hints(theme: Theme) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!(" {QUIT_KEY}"), theme.accent()),
        Span::styled(format!(" {} ", strings::QUIT), theme.dim()),
    ])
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
