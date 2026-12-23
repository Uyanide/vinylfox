//! The track table every track list draws: columns from the responsive plan, one row per
//! track.
//!
//! A one-cell gutter left of the columns marks the current row and queued ones; dividers sit
//! between columns.
//!
//! Before the title, which survives every width, goes what style and gutter cannot say: the
//! sign of a row marked for a command on several rows, then the track's mark.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::symbols;
use ratatui::text::{Line, Span};

use crate::rows::TrackRow;
use crate::views::layout::{Column, DIVIDER, GUTTER};
use crate::views::strings;
use crate::views::text;
use crate::views::theme::Theme;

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
    /// Could not play; shown as a mark unless the track has one of its own, which says more.
    pub failed: bool,
    /// Under the cursor.
    pub selected: bool,
}

/// Draws the column names on `y`, on a band that runs unbroken across the dividers.
pub fn header(frame: &mut Frame, area: Rect, y: u16, columns: &[(Column, u16)], theme: Theme) {
    let band = Rect { x: area.x + GUTTER, y, height: 1, width: area.width.saturating_sub(GUTTER) };
    frame.buffer_mut().set_style(band, theme.table_header());
    let cells = columns.iter().map(|&(column, _)| vec![Span::raw(strings::column(column))]);
    draw(
        frame,
        area,
        y,
        track_cells(columns, cells, |_| theme.table_header()),
        theme.header_divider(),
    );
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
    // The cursor bar stays one style; elsewhere the columns that back up the track recede,
    // and a mark stands in plain text between its signs.
    let on_bar = |own: Style| if look.selected { style } else { own };
    let mark = row.mark.map(strings::mark).or(look.failed.then_some(strings::FAILED_MARK));
    let cells = columns.iter().map(|&(column, _)| {
        let mut spans = Vec::new();
        if column == Column::Title {
            if look.marked {
                spans.push(Span::styled(strings::MARKED_SIGN, on_bar(theme.marked())));
            }
            if let Some(mark) = mark {
                spans.push(Span::styled(strings::MARK_SIGN, on_bar(theme.attention())));
                spans.push(Span::raw(mark));
                spans.push(Span::styled(strings::MARK_END, on_bar(theme.attention())));
            }
        }
        spans.push(Span::raw(cell(row, column)));
        spans
    });
    let backing = on_bar(theme.detail());
    let column_style = |column| match column {
        Column::Title | Column::Artist | Column::Album => style,
        Column::Duration | Column::Source => backing,
    };
    let divider = on_bar(theme.divider());
    draw(frame, area, y, track_cells(columns, cells, column_style), divider);
}

fn cell(row: &TrackRow, column: Column) -> String {
    let info = &row.info;
    match column {
        Column::Title => info.title.clone().unwrap_or_else(|| strings::UNKNOWN_TRACK.to_owned()),
        Column::Artist => info.artists.join(strings::ARTIST_JOINER),
        Column::Album => info.album.clone().unwrap_or_default(),
        Column::Duration => info.duration.map(strings::clock).unwrap_or_default(),
        Column::Source => strings::provider(row.source).to_owned(),
    }
}

pub struct Cell {
    pub width: u16,
    /// Right-aligned.
    pub number: bool,
    pub spans: Vec<Span<'static>>,
    pub style: Style,
}

fn track_cells<'a>(
    columns: &'a [(Column, u16)],
    cells: impl Iterator<Item = Vec<Span<'static>>> + 'a,
    style: impl Fn(Column) -> Style + 'a,
) -> impl Iterator<Item = Cell> + 'a {
    columns.iter().zip(cells).map(move |(&(column, width), spans)| Cell {
        width,
        number: column == Column::Duration,
        spans,
        style: style(column),
    })
}

pub enum Band {
    Header,
    Item { selected: bool },
}

impl Band {
    pub fn styles(self, theme: Theme) -> (Style, Style, Style) {
        match self {
            Band::Header => (theme.table_header(), theme.table_header(), theme.header_divider()),
            Band::Item { selected: true } => (theme.selected(), theme.selected(), theme.selected()),
            Band::Item { selected: false } => (theme.text(), theme.detail(), theme.divider()),
        }
    }
}

/// The middle cell absorbs the album slot and its divider when the slot is visible.
pub fn group(
    frame: &mut Frame,
    area: Rect,
    y: u16,
    columns: &[(Column, u16)],
    values: &[&str],
    band: Band,
    theme: Theme,
) {
    if values.is_empty() {
        return;
    }
    let mut widths = [0; 3];
    for &(column, width) in columns {
        match column {
            Column::Title => widths[0] = width,
            Column::Artist => widths[1] = width,
            Column::Album => widths[1] += DIVIDER + width,
            Column::Duration => widths[2] = width,
            _ => {}
        }
    }
    let (style, number, divider) = band.styles(theme);
    let width = widths[..values.len()].iter().sum::<u16>() + DIVIDER * (values.len() as u16 - 1);
    frame.buffer_mut().set_style(Rect::new(area.x + GUTTER, y, width, 1), style);
    let cells = values.iter().zip(widths).enumerate().map(|(i, (value, width))| Cell {
        width,
        number: i == 2,
        spans: vec![Span::raw((*value).to_owned())],
        style: if i == 2 { number } else { style },
    });
    draw(frame, area, y, cells, divider);
}

/// Draws `cells` on `y` right of the gutter, with dividers between them.
pub fn draw(
    frame: &mut Frame,
    area: Rect,
    y: u16,
    cells: impl Iterator<Item = Cell>,
    divider: Style,
) {
    let mut x = area.x + GUTTER;
    let mut cells = cells.peekable();
    while let Some(Cell { width, number, spans, style }) = cells.next() {
        let width = width.min(area.right().saturating_sub(x));
        let cell = Line::from(text::fit_spans(spans, width)).style(style);
        let used = u16::try_from(cell.width()).unwrap_or(width);
        let pad = if number { width.saturating_sub(used) } else { 0 };
        frame.render_widget(cell, Rect::new(x + pad, y, used, 1));
        x = x.saturating_add(width);
        if cells.peek().is_none() || x >= area.right() {
            break;
        }
        let line = Line::from(symbols::line::VERTICAL).style(divider);
        frame.render_widget(line, Rect::new(x, y, DIVIDER, 1));
        x = x.saturating_add(DIVIDER);
    }
}
