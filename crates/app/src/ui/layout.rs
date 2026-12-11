//! Responsive layout: which parts a page shows at a given width.

use crate::ui::theme::CONTENT_INSET;

/// Below this the app draws only a "terminal too small" message.
pub const MIN_TERMINAL_WIDTH: u16 = 60;
pub const MIN_TERMINAL_HEIGHT: u16 = 16;
/// Now-playing card beside every page but Play, borders included; inside its inset it
/// holds the playback controls in two rows.
pub const CARD_WIDTH: u16 = 30;
/// Cells left of a table's columns, where the current row's mark goes.
pub const GUTTER: u16 = 1;
/// Cells between two table columns: the divider line, with no padding beside it.
pub const DIVIDER: u16 = 1;
/// Cells a page box takes beside its columns: two borders, the content inset, the gutter.
const PAGE_BOX_CHROME: u16 = 2 + 2 * CONTENT_INSET + GUTTER;
/// Track table columns in display order; spare width goes 3:2:2 to title, artist, album.
const COLUMNS: &[ColumnSpec] = &[
    ColumnSpec { column: Column::Title, min: 18, flex: 3 },
    ColumnSpec { column: Column::Artist, min: 10, flex: 2 },
    ColumnSpec { column: Column::Album, min: 14, flex: 2 },
    ColumnSpec { column: Column::Duration, min: 5, flex: 0 },
    ColumnSpec { column: Column::Quality, min: 12, flex: 0 },
];
/// Hidden first to last until a page fits; the title always stays.
/// One order over card and columns keeps a wider terminal from ever showing less.
const HIDE_ORDER: &[Part] = &[
    Part::Column(Column::Quality),
    Part::Column(Column::Album),
    Part::Card,
    Part::Column(Column::Duration),
    Part::Column(Column::Artist),
];

/// Columns of a track table, in display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    Title,
    Artist,
    Album,
    Duration,
    Quality,
}

#[derive(Debug, Clone, Copy)]
pub struct ColumnSpec {
    pub column: Column,
    pub min: u16,
    /// Share of the spare width; 0 keeps the column at `min`.
    pub flex: u16,
}

/// What the hide order removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Card,
    Column(Column),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub card: bool,
    /// Shown columns with their widths, in display order.
    pub columns: Vec<(Column, u16)>,
}

/// The columns of a full track table.
pub const TRACK_TABLE: [Column; 5] =
    [Column::Title, Column::Artist, Column::Album, Column::Duration, Column::Quality];

/// Hides parts in `HIDE_ORDER` until the page's `columns` fit `width` and its box is at
/// least `min_box` wide, then spreads the spare width.
///
/// A title that cannot fit even alone gets what is left.
pub fn plan(width: u16, columns: &[Column], min_box: u16) -> Plan {
    let mut card = true;
    let mut shown: Vec<ColumnSpec> =
        COLUMNS.iter().copied().filter(|spec| columns.contains(&spec.column)).collect();
    let mut hide = HIDE_ORDER.iter();
    loop {
        let card_width = if card { CARD_WIDTH } else { 0 };
        let room = width.saturating_sub(card_width + PAGE_BOX_CHROME);
        let fits = needed(&shown) <= room && room + PAGE_BOX_CHROME >= min_box;
        let next = if fits { None } else { hide.next() };
        match next {
            Some(Part::Card) => card = false,
            Some(Part::Column(column)) => shown.retain(|spec| spec.column != *column),
            None => return Plan { card, columns: spread(room, &shown) },
        }
    }
}

fn needed(shown: &[ColumnSpec]) -> u16 {
    shown.iter().map(|spec| spec.min).sum::<u16>() + gaps(shown.len())
}

fn gaps(columns: usize) -> u16 {
    DIVIDER * u16::try_from(columns.saturating_sub(1)).unwrap_or(u16::MAX)
}

/// Splits spare width by flex; rounding leftovers go to the first column.
fn spread(room: u16, shown: &[ColumnSpec]) -> Vec<(Column, u16)> {
    let spare = u32::from(room.saturating_sub(needed(shown)));
    let flex = shown.iter().map(|spec| u32::from(spec.flex)).sum::<u32>().max(1);
    let mut widths: Vec<(Column, u16)> = shown
        .iter()
        .map(|spec| {
            let extra = spare * u32::from(spec.flex) / flex;
            (spec.column, spec.min + u16::try_from(extra).unwrap_or(0))
        })
        .collect();
    let used = widths.iter().map(|(_, width)| *width).sum::<u16>() + gaps(shown.len());
    if let Some((_, first)) = widths.first_mut() {
        *first = first.saturating_add(room).saturating_sub(used);
    }
    widths
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Column; 5] = TRACK_TABLE;
    /// About what the tab labels take.
    const TABS: u16 = 48;

    fn parts(plan: &Plan) -> usize {
        plan.columns.len() + usize::from(plan.card)
    }

    #[test]
    fn wider_never_shows_less() {
        for min_box in [0, TABS] {
            wider_never_shows_less_with(min_box);
        }
    }

    fn wider_never_shows_less_with(min_box: u16) {
        let mut last = 0;
        for width in MIN_TERMINAL_WIDTH..=400 {
            let plan = plan(width, &ALL, min_box);
            assert!(parts(&plan) >= last, "{width}: {plan:?}");
            assert_eq!(plan.columns[0].0, Column::Title, "{width}");
            let card = if plan.card { CARD_WIDTH } else { 0 };
            let gaps = DIVIDER * (plan.columns.len() as u16 - 1);
            let used: u16 = plan.columns.iter().map(|(_, w)| w).sum::<u16>() + gaps;
            assert_eq!(used, width - card - PAGE_BOX_CHROME, "{width}: {plan:?}");
            last = parts(&plan);
        }
        assert_eq!(last, ALL.len() + 1);
    }

    #[test]
    fn hides_in_order() {
        let shown = |width| {
            let plan = plan(width, &ALL, TABS);
            (plan.card, plan.columns.iter().map(|(column, _)| *column).collect::<Vec<_>>())
        };
        use Column::*;
        assert_eq!(shown(MIN_TERMINAL_WIDTH), (false, vec![Title, Artist, Duration]));
        assert_eq!(shown(80), (true, vec![Title, Artist, Duration]));
        assert_eq!(shown(120), (true, vec![Title, Artist, Album, Duration, Quality]));
    }
}
