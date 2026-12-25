//! Responsive layout: which parts a page shows at a given width.

use crate::views::theme::CONTENT_INSET;
use ratatui::layout::Rect;

/// Below this the app draws only a "terminal too small" message.
pub const MIN_TERMINAL_WIDTH: u16 = 60;
pub const MIN_TERMINAL_HEIGHT: u16 = 16;
/// Now-playing card beside every page but Play, borders included; inside its inset it
/// holds the playback controls in two rows.
pub const CARD_WIDTH: u16 = 30;
/// Rows of a page's list pane beside its track table (the Playlists page's playlists);
/// a divider with the content inset on each side sets it apart from the table.
pub const LIST_PANE_WIDTH: u16 = 22;
/// Cells a list pane takes beside its rows: the divider and an inset on each side of it.
const LIST_PANE_CHROME: u16 = 2 * CONTENT_INSET + DIVIDER;
/// Cells left of a table's columns, where the current row's mark goes.
pub const GUTTER: u16 = 1;
/// Cells between two table columns: the divider line, with no padding beside it.
pub const DIVIDER: u16 = 1;
/// Two borders and the content inset on either side.
const PAGE_BOX_CHROME: u16 = 2 + 2 * CONTENT_INSET;
/// Track table columns in display order; spare width goes 3:2:2 to title, artist, album.
/// The source column's `min` is a placeholder: `plan` takes it from the provider names.
const COLUMNS: &[ColumnSpec] = &[
    ColumnSpec { column: Column::Title, min: 18, flex: 3 },
    ColumnSpec { column: Column::Artist, min: 10, flex: 2 },
    ColumnSpec { column: Column::Album, min: 10, flex: 2 },
    ColumnSpec { column: Column::Duration, min: 5, flex: 0 },
    ColumnSpec { column: Column::Source, min: 0, flex: 0 },
];
/// Hidden first to last until a page fits; the title always stays.
/// One order over card, list pane and columns keeps a wider terminal from ever showing less.
const HIDE_ORDER: &[Part] = &[
    Part::Column(Column::Album),
    Part::Column(Column::Source),
    Part::ListPane,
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
    Source,
}

#[derive(Debug, Clone, Copy)]
pub struct ColumnSpec<C = Column> {
    pub column: C,
    pub min: u16,
    /// Share of the spare width; 0 keeps the column at `min`.
    pub flex: u16,
}

/// What the hide order removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Card,
    /// A list pane beside the table; once hidden, the page shows one pane at a time.
    ListPane,
    Column(Column),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub card: bool,
    /// Whether the page's list pane shows beside its table; false for pages without one.
    pub list_pane: bool,
    /// Shown columns with their widths, in display order.
    pub columns: Vec<(Column, u16)>,
}

/// The columns of a list that may hold tracks of any provider: each row names its source,
/// whatever the rows on screen happen to share.
///
/// No column for quality: a listing cannot tell it for a remote track.
pub const TRACK_TABLE: [Column; 5] =
    [Column::Title, Column::Artist, Column::Album, Column::Duration, Column::Source];
/// The columns of a list that holds tracks of one source named elsewhere.
pub const SINGLE_SOURCE_TABLE: [Column; 4] =
    [Column::Title, Column::Artist, Column::Album, Column::Duration];

/// Share the pane's inset with the playback mark so the table aligns with
/// the pane title and with lists that have no playback marks.
pub fn pane_table(area: Rect) -> Rect {
    const { assert!(GUTTER <= CONTENT_INSET) }
    debug_assert!(area.x >= GUTTER);
    Rect { x: area.x - GUTTER, width: area.width + GUTTER, ..area }
}

/// Hides parts in `HIDE_ORDER` until the page's `columns` (and list pane, when it has one)
/// fit `width` and its box is at least `min_box` wide.
///
/// The source column is `source` cells wide.
///
/// The spare width goes to the columns.
///
/// A title that cannot fit even alone gets what is left.
pub fn plan(width: u16, columns: &[Column], source: u16, list_pane: bool, min_box: u16) -> Plan {
    let mut card = true;
    let mut pane = list_pane;
    // A pane table keeps its inset even when the directory is hidden.
    let gutter = if list_pane { 0 } else { GUTTER };
    let mut shown: Vec<ColumnSpec> = COLUMNS
        .iter()
        .filter(|spec| columns.contains(&spec.column))
        .map(|&spec| match spec.column {
            Column::Source => ColumnSpec { min: source, ..spec },
            _ => spec,
        })
        .collect();
    let mut hide = HIDE_ORDER.iter();
    loop {
        let card_width = if card { CARD_WIDTH } else { 0 };
        let box_width = width.saturating_sub(card_width);
        let pane_width = if pane { LIST_PANE_WIDTH + LIST_PANE_CHROME } else { 0 };
        let room = box_width.saturating_sub(PAGE_BOX_CHROME + pane_width + gutter);
        let fits = needed(&shown) <= room && box_width >= min_box;
        let next = if fits { None } else { hide.next() };
        match next {
            Some(Part::Card) => card = false,
            Some(Part::ListPane) => pane = false,
            Some(Part::Column(column)) => shown.retain(|spec| spec.column != *column),
            None => return Plan { card, list_pane: pane, columns: spread(room, &shown) },
        }
    }
}

/// How a track table sizes `column`, for tables that add columns of their own.
pub fn spec(column: Column) -> ColumnSpec {
    COLUMNS.iter().copied().find(|spec| spec.column == column).expect("every column has a spec")
}

/// Column widths for a table alone in `room`, dropping columns in `hide` order until the
/// rest fit.
pub fn fitted<C: Copy + PartialEq>(
    room: u16,
    columns: &[ColumnSpec<C>],
    hide: &[C],
) -> Vec<(C, u16)> {
    let mut shown = columns.to_vec();
    for column in hide {
        if needed(&shown) <= room {
            break;
        }
        shown.retain(|spec| spec.column != *column);
    }
    spread(room, &shown)
}

fn needed<C>(shown: &[ColumnSpec<C>]) -> u16 {
    shown.iter().map(|spec| spec.min).sum::<u16>() + gaps(shown.len())
}

fn gaps(columns: usize) -> u16 {
    DIVIDER * u16::try_from(columns.saturating_sub(1)).unwrap_or(u16::MAX)
}

/// Splits spare width by flex; rounding leftovers go to the first column.
fn spread<C: Copy>(room: u16, shown: &[ColumnSpec<C>]) -> Vec<(C, u16)> {
    let spare = u32::from(room.saturating_sub(needed(shown)));
    let flex = shown.iter().map(|spec| u32::from(spec.flex)).sum::<u32>().max(1);
    let mut widths: Vec<(C, u16)> = shown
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
    fn tabs() -> u16 {
        crate::views::chrome::tabs_width(&config::Config::default().keymap)
    }
    /// What the column name 来源 takes.
    const SOURCE: u16 = 4;

    fn parts(plan: &Plan) -> usize {
        plan.columns.len() + usize::from(plan.card) + usize::from(plan.list_pane)
    }

    #[test]
    fn wider_never_shows_less() {
        for (min_box, list_pane) in [(0, false), (tabs(), false), (tabs(), true)] {
            for (columns, source) in
                [(&ALL[..], SOURCE), (&ALL, 12), (&SINGLE_SOURCE_TABLE, SOURCE)]
            {
                wider_never_shows_less_with(columns, source, min_box, list_pane);
            }
        }
    }

    fn wider_never_shows_less_with(columns: &[Column], source: u16, min_box: u16, list_pane: bool) {
        let mut last = 0;
        for width in MIN_TERMINAL_WIDTH..=400 {
            let plan = plan(width, columns, source, list_pane, min_box);
            assert!(parts(&plan) >= last, "{width}: {plan:?}");
            assert!(list_pane || !plan.list_pane, "{width}");
            if min_box != 0 {
                assert_eq!(plan.card, width >= CARD_WIDTH + min_box, "{width}: {plan:?}");
            }
            assert_eq!(plan.columns[0].0, Column::Title, "{width}");
            let card = if plan.card { CARD_WIDTH } else { 0 };
            let pane = if plan.list_pane { LIST_PANE_WIDTH + LIST_PANE_CHROME } else { 0 };
            let gaps = DIVIDER * (plan.columns.len() as u16 - 1);
            let used: u16 = plan.columns.iter().map(|(_, w)| w).sum::<u16>() + gaps;
            let content = Rect::new(CONTENT_INSET, 0, width - card - pane - PAGE_BOX_CHROME, 1);
            let table = if list_pane { pane_table(content) } else { content };
            assert_eq!(used + GUTTER, table.width, "{width}: {plan:?}");
            last = parts(&plan);
        }
        assert_eq!(last, columns.len() + 1 + usize::from(list_pane));
    }

    #[test]
    fn hides_in_order() {
        let shown = |width, list_pane| {
            let plan = plan(width, &ALL, SOURCE, list_pane, tabs());
            let columns = plan.columns.iter().map(|(column, _)| *column).collect::<Vec<_>>();
            (plan.card, plan.list_pane, columns)
        };
        use Column::*;
        assert_eq!(shown(MIN_TERMINAL_WIDTH, false), (false, false, vec![Title, Artist, Duration]));
        // The source outlasts the album.
        assert_eq!(
            shown(CARD_WIDTH + tabs(), false),
            (true, false, vec![Title, Artist, Duration, Source])
        );
        let all = vec![Title, Artist, Album, Duration, Source];
        assert_eq!(shown(120, false), (true, false, all.clone()));
        assert_eq!(shown(120, true), (true, true, all));
        // Beside a list pane the album goes first, then the source, then the pane.
        assert_eq!(shown(110, true), (true, true, vec![Title, Artist, Duration, Source]));
        assert_eq!(shown(100, true), (true, true, vec![Title, Artist, Duration]));
        assert_eq!(shown(CARD_WIDTH + tabs(), true), (true, false, vec![Title, Artist, Duration]));
        assert_eq!(shown(MIN_TERMINAL_WIDTH, true), (false, false, vec![Title, Artist, Duration]));
    }
}
