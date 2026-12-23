//! The table of lyric candidates: what each names, and how far its length is from the track's.

use crate::views::layout::{self, Column, ColumnSpec, GUTTER, fitted, pane_table};
use crate::views::strings::{self, lyrics as s};
use crate::views::table::{Band, Cell, draw};
use crate::views::text;
use crate::views::theme::Theme;
use provider::TrackInfo;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Span;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq)]
enum Field {
    Track(Column),
    Difference,
}

/// Hidden first to last while the table is too narrow. Both lengths stay: they tell versions
/// of one title apart.
const HIDE_ORDER: &[Field] =
    &[Field::Track(Column::Album), Field::Track(Column::Source), Field::Track(Column::Artist)];

impl Field {
    fn name(self) -> &'static str {
        match self {
            Self::Track(column) => strings::column(column),
            Self::Difference => s::DIFFERENCE,
        }
    }

    fn number(self) -> bool {
        matches!(self, Self::Track(Column::Duration) | Self::Difference)
    }
}

/// A length worth showing; sources give zero for one they do not know.
pub fn length(info: &TrackInfo) -> Option<Duration> {
    info.duration.filter(|duration| !duration.is_zero())
}

pub struct Table {
    area: Rect,
    columns: Vec<(Field, u16)>,
    /// The playing track's length, as [`length`] gives it.
    duration: Option<Duration>,
}

impl Table {
    /// A table in `area` whose source column holds each of `sources` whole.
    pub fn new<'a>(
        area: Rect,
        sources: impl Iterator<Item = &'a str>,
        duration: Option<Duration>,
    ) -> Self {
        let cells = |text: &str| u16::try_from(text::width(text)).unwrap_or(u16::MAX);
        let source =
            sources.map(cells).fold(cells(strings::column(Column::Source)), |a, b| a.max(b));
        let track = |column| {
            let ColumnSpec { min, flex, .. } = layout::spec(column);
            ColumnSpec { column: Field::Track(column), min, flex }
        };
        let specs = [
            track(Column::Title),
            track(Column::Artist),
            track(Column::Album),
            track(Column::Duration),
            ColumnSpec { column: Field::Difference, min: cells(s::DIFFERENCE), flex: 0 },
            ColumnSpec { min: source, ..track(Column::Source) },
        ];
        let columns = fitted(area.width, &specs, HIDE_ORDER);
        Self { area: pane_table(area), columns, duration }
    }

    pub fn header(&self, frame: &mut Frame, y: u16, theme: Theme) {
        let (style, _, divider) = Band::Header.styles(theme);
        self.band(frame, y, style);
        let cells = self.columns.iter().map(|&(field, width)| Cell {
            width,
            number: field.number(),
            spans: vec![Span::raw(field.name())],
            style,
        });
        draw(frame, self.area, y, cells, divider);
    }

    pub fn row(
        &self,
        frame: &mut Frame,
        y: u16,
        source: &str,
        info: &TrackInfo,
        selected: bool,
        theme: Theme,
    ) {
        let (style, backing, divider) = Band::Item { selected }.styles(theme);
        self.band(frame, y, style);
        let lengths = self.duration.zip(length(info));
        let near = lengths.is_some_and(|(track, other)| lyrics::same_length(track, other));
        let cells = self.columns.iter().map(|&(field, width)| {
            let value = match field {
                Field::Track(Column::Title) => info.title.clone().unwrap_or_default(),
                Field::Track(Column::Artist) => info.artists.join(strings::ARTIST_JOINER),
                Field::Track(Column::Album) => info.album.clone().unwrap_or_default(),
                Field::Track(Column::Duration) => {
                    length(info).map(strings::clock).unwrap_or_default()
                }
                Field::Track(Column::Source) => source.to_owned(),
                Field::Difference => {
                    lengths.map(|(track, other)| s::difference(track, other)).unwrap_or_default()
                }
            };
            let style = match field {
                Field::Track(Column::Source) => backing,
                _ if field.number() && !near => backing,
                _ => style,
            };
            let spans = vec![Span::raw(s::clean(&value))];
            Cell { width, number: field.number(), spans, style }
        });
        draw(frame, self.area, y, cells, divider);
    }

    /// Paints across the dividers, so the row reads as one bar.
    fn band(&self, frame: &mut Frame, y: u16, style: ratatui::style::Style) {
        let width = self.area.width.saturating_sub(GUTTER);
        frame.buffer_mut().set_style(Rect::new(self.area.x + GUTTER, y, width, 1), style);
    }
}
