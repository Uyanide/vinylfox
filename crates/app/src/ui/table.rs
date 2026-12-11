//! The track table every track list draws: columns from the responsive plan, one row per
//! track, a mark in place of the last column's value.
//!
//! A one-cell gutter left of the columns marks the current row; dividers sit between columns.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::symbols;
use ratatui::text::Line;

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
    /// Done with in this pass.
    pub played: bool,
    /// Under the cursor.
    pub selected: bool,
}

/// Draws the column names on `y`, each column on the header band.
pub fn header(frame: &mut Frame, area: Rect, y: u16, columns: &[(Column, u16)], theme: Theme) {
    let cells = columns.iter().map(|&(column, _)| strings::column(column).to_owned());
    draw(frame, area, y, columns, cells, |_| theme.table_header(), theme.divider(), true);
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
    if look.current && area.width > 0 {
        let mark = Line::from(symbols::block::HALF).style(theme.current());
        frame.render_widget(mark, Rect::new(area.x, y, 1, 1));
    }
    let line = Rect { x: area.x + GUTTER, y, height: 1, width: area.width.saturating_sub(GUTTER) };
    // Painted across the dividers too, so a reversed row reads as one bar.
    frame.buffer_mut().set_style(line, style);
    let Some(row) = row else { return };
    let last = columns.len().saturating_sub(1);
    let cells = columns.iter().enumerate().map(|(at, &(column, _))| match row.mark {
        Some(mark) if at == last => strings::mark(mark).to_owned(),
        _ => cell(row, column),
    });
    // The cursor bar stays one style; elsewhere the columns that back up the track recede.
    let backing = if look.selected { style } else { style.add_modifier(Modifier::DIM) };
    let column_style = |column| match column {
        Column::Title | Column::Artist | Column::Album => style,
        Column::Duration | Column::Quality => backing,
    };
    let divider = if look.selected { style } else { theme.divider() };
    draw(frame, area, y, columns, cells, column_style, divider, false);
}

fn cell(row: &TrackRow, column: Column) -> String {
    let info = &row.info;
    match column {
        Column::Title => info.title.clone().unwrap_or_else(|| strings::UNKNOWN_TRACK.to_owned()),
        Column::Artist => info.artists.join(strings::ARTIST_JOINER),
        Column::Album => info.album.clone().unwrap_or_default(),
        Column::Duration => info.duration.map(strings::clock).unwrap_or_default(),
        Column::Quality => row.quality.as_ref().map(strings::quality).unwrap_or_default(),
    }
}

/// Puts each cell in its column, cut to fit, with a divider after every column but the last;
/// durations align right. `fill` paints each column's whole width in its style.
#[expect(clippy::too_many_arguments, reason = "one helper for header and rows")]
fn draw(
    frame: &mut Frame,
    area: Rect,
    y: u16,
    columns: &[(Column, u16)],
    cells: impl Iterator<Item = String>,
    style: impl Fn(Column) -> Style,
    divider: Style,
    fill: bool,
) {
    let mut x = area.x + GUTTER;
    let last = columns.len().saturating_sub(1);
    for (at, (&(column, width), cell)) in columns.iter().zip(cells).enumerate() {
        let width = width.min(area.right().saturating_sub(x));
        let style = style(column);
        if fill {
            frame.buffer_mut().set_style(Rect::new(x, y, width, 1), style);
        }
        let cell = text::fit(&cell, width);
        let used = u16::try_from(text::width(&cell)).unwrap_or(width);
        let pad = if column == Column::Duration { width.saturating_sub(used) } else { 0 };
        frame.render_widget(Line::from(cell).style(style), Rect::new(x + pad, y, used, 1));
        x = x.saturating_add(width);
        if at == last || x >= area.right() {
            break;
        }
        let line = Line::from(symbols::line::VERTICAL).style(divider);
        frame.render_widget(line, Rect::new(x, y, DIVIDER, 1));
        x = x.saturating_add(DIVIDER);
    }
}
