//! The track table every track list draws: columns from the responsive plan, one row per
//! track, a mark in place of the last column's value.
//!
//! A one-cell gutter left of the columns marks the current row and queued ones; dividers sit
//! between columns.
//!
//! A row marked for a command carries a sign before its title: it may also be the current
//! or a queued one.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::symbols;
use ratatui::text::{Line, Span};

use crate::rows::TrackRow;
use crate::ui::layout::{Column, DIVIDER, GUTTER};
use crate::ui::strings;
use crate::ui::text;
use crate::ui::theme::Theme;

/// What a row is to the list showing it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Look {
    /// Playing now.
    pub current: bool,
    /// Queued to play next, ahead of the play order.
    pub queued: bool,
    /// Done with in this pass.
    pub played: bool,
    /// Marked for a command on several rows.
    pub marked: bool,
    /// Could not play; shown as a mark unless the track has one of its own.
    pub failed: bool,
    /// Under the cursor.
    pub selected: bool,
}

/// Draws the column names on `y`, on a band that runs unbroken across the dividers.
pub fn header(frame: &mut Frame, area: Rect, y: u16, columns: &[(Column, u16)], theme: Theme) {
    let band = Rect { x: area.x + GUTTER, y, height: 1, width: area.width.saturating_sub(GUTTER) };
    frame.buffer_mut().set_style(band, theme.table_header());
    let cells = columns.iter().map(|&(column, _)| vec![Span::raw(strings::column(column))]);
    draw(frame, area, y, columns, cells, |_| theme.table_header(), theme.header_divider());
}

/// Draws `row` on `y`; a row not looked up yet stays blank.
pub fn row(
    frame: &mut Frame,
    area: Rect,
    y: u16,
    columns: &[(Column, u16)],
    row: Option<&TrackRow>,
    look: Look,
    theme: Theme,
) {
    let style = if look.selected {
        theme.selected()
    } else if look.current {
        theme.current()
    } else if look.played {
        theme.detail()
    } else {
        theme.text()
    };
    let mark = match look {
        Look { current: true, .. } => Some((symbols::block::HALF, theme.current())),
        Look { queued: true, .. } => Some((symbols::block::ONE_EIGHTH, theme.queued())),
        _ => None,
    };
    if let Some((mark, style)) = mark
        && area.width > 0
    {
        frame.render_widget(Line::from(mark).style(style), Rect::new(area.x, y, 1, 1));
    }
    let line = Rect { x: area.x + GUTTER, y, height: 1, width: area.width.saturating_sub(GUTTER) };
    // Painted across the dividers too, so a reversed row reads as one bar.
    frame.buffer_mut().set_style(line, style);
    let Some(row) = row else { return };
    let last = columns.len().saturating_sub(1);
    // The cursor bar stays one style; elsewhere the columns that back up the track recede,
    // and a mark stands in plain text after its sign.
    let sign = if look.selected { style } else { theme.attention() };
    let mark = row.mark.map(strings::mark).or(look.failed.then_some(strings::FAILED_MARK));
    let marked_sign = if look.selected { style } else { theme.marked() };
    let cells = columns.iter().enumerate().map(|(at, &(column, _))| match mark {
        Some(mark) if at == last => vec![Span::styled(strings::MARK_SIGN, sign), Span::raw(mark)],
        _ if look.marked && column == Column::Title => {
            vec![Span::styled(strings::MARKED_SIGN, marked_sign), Span::raw(cell(row, column))]
        }
        _ => vec![Span::raw(cell(row, column))],
    });
    let backing = if look.selected { style } else { theme.detail() };
    let marked = mark.and(columns.last()).map(|&(column, _)| column);
    let column_style = |column| match column {
        _ if marked == Some(column) => style,
        Column::Title | Column::Artist | Column::Album => style,
        Column::Duration | Column::Source | Column::Quality => backing,
    };
    let divider = if look.selected { style } else { theme.divider() };
    draw(frame, area, y, columns, cells, column_style, divider);
}

fn cell(row: &TrackRow, column: Column) -> String {
    let info = &row.info;
    match column {
        Column::Title => info.title.clone().unwrap_or_else(|| strings::UNKNOWN_TRACK.to_owned()),
        Column::Artist => info.artists.join(strings::ARTIST_JOINER),
        Column::Album => info.album.clone().unwrap_or_default(),
        Column::Duration => info.duration.map(strings::clock).unwrap_or_default(),
        Column::Source => strings::provider(row.source).to_owned(),
        Column::Quality => row.quality.as_ref().map(strings::quality).unwrap_or_default(),
    }
}

/// Puts each cell in its column, cut to fit, with a divider after every column but the last;
/// durations align right.
fn draw(
    frame: &mut Frame,
    area: Rect,
    y: u16,
    columns: &[(Column, u16)],
    cells: impl Iterator<Item = Vec<Span<'static>>>,
    style: impl Fn(Column) -> Style,
    divider: Style,
) {
    let mut x = area.x + GUTTER;
    let last = columns.len().saturating_sub(1);
    for (at, (&(column, width), cell)) in columns.iter().zip(cells).enumerate() {
        let width = width.min(area.right().saturating_sub(x));
        let style = style(column);
        let cell = Line::from(text::fit_spans(cell, width)).style(style);
        let used = u16::try_from(cell.width()).unwrap_or(width);
        let pad = if column == Column::Duration { width.saturating_sub(used) } else { 0 };
        frame.render_widget(cell, Rect::new(x + pad, y, used, 1));
        x = x.saturating_add(width);
        if at == last || x >= area.right() {
            break;
        }
        let line = Line::from(symbols::line::VERTICAL).style(divider);
        frame.render_widget(line, Rect::new(x, y, DIVIDER, 1));
        x = x.saturating_add(DIVIDER);
    }
}
