//! The track table every track list draws: columns from the responsive plan, one row per
//! track, a mark in place of the last column's value.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;

use crate::rows::TrackRow;
use crate::ui::layout::Column;
use crate::ui::strings;
use crate::ui::text;
use crate::ui::theme::{GAP, Theme};

/// Draws the column names on `y`.
pub fn header(frame: &mut Frame, area: Rect, y: u16, columns: &[(Column, u16)], theme: Theme) {
    let cells = columns.iter().map(|&(column, _)| strings::column(column).to_owned());
    draw(frame, area, y, columns, cells, theme.detail());
}

/// Draws `row` on `y`; a row not looked up yet stays blank.
pub fn row(
    frame: &mut Frame,
    area: Rect,
    y: u16,
    columns: &[(Column, u16)],
    row: Option<&TrackRow>,
    style: Style,
) {
    let line = Rect { y, height: 1, ..area };
    // Painted across the gaps too, so a reversed row reads as one bar.
    frame.buffer_mut().set_style(line, style);
    let Some(row) = row else { return };
    let last = columns.len().saturating_sub(1);
    let cells = columns.iter().enumerate().map(|(at, &(column, _))| match row.mark {
        Some(mark) if at == last => strings::mark(mark).to_owned(),
        _ => cell(row, column),
    });
    draw(frame, area, y, columns, cells, style);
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

/// Puts each cell in its column, cut to fit; durations align right.
fn draw(
    frame: &mut Frame,
    area: Rect,
    y: u16,
    columns: &[(Column, u16)],
    cells: impl Iterator<Item = String>,
    style: Style,
) {
    let mut x = area.x;
    for (&(column, width), cell) in columns.iter().zip(cells) {
        let width = width.min(area.right().saturating_sub(x));
        let cell = text::fit(&cell, width);
        let used = u16::try_from(text::width(&cell)).unwrap_or(width);
        let pad = if column == Column::Duration { width.saturating_sub(used) } else { 0 };
        frame.render_widget(Line::from(cell).style(style), Rect::new(x + pad, y, used, 1));
        x = x.saturating_add(width + GAP);
        if x >= area.right() {
            break;
        }
    }
}
