//! Where the cover, the track block and the lyrics go: on the Play page and in the card.

use ratatui::layout::{Alignment, Rect};

use crate::views::theme::{CONTENT_INSET, GROUP_GAP, SPACING};

/// Widest the left column grows; wider, the block's lines get too long to read at a glance.
const COLUMN_MAX: u16 = 64;
/// The widest cover slot, in cells.
pub const MAX_COVER_WIDTH: u16 = COLUMN_MAX;
/// A cover shorter than this reads as a stamp, not a picture, and is left out.
const MIN_COVER_ROWS: u16 = 6;
/// Play keeps one row in `MARGIN_SHARE` blank above the content and as many below, room for
/// a visualizer behind the page to show at both edges.
///
/// A short page gives this up for the cover's and the lyrics' minimums, down to `SPACING`.
const MARGIN_SHARE: u16 = 8;
/// The left column is as wide as the cover slot, never narrower than this: the block's floor.
const BLOCK_MIN_WIDTH: u16 = 55;
/// The lyric column's width, where its lines wrap and the right margin is measured to.
const LYRICS_WIDTH: u16 = 48;
/// Narrower than this, the lyrics stack under the block; the card's lyrics are this wide.
const LYRICS_MIN_WIDTH: u16 = 24;

const LYRICS_MIN_ROWS: u16 = 3;
const LYRICS_MAX_ROWS: u16 = 9;

/// A terminal cell in pixels. Only the ratio matters here: it makes the cover slot a square.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellSize {
    width: u16,
    height: u16,
}

impl Default for CellSize {
    fn default() -> Self {
        Self { width: 10, height: 20 }
    }
}

impl CellSize {
    /// The default when a side is zero, as a terminal may report.
    pub fn new(width: u16, height: u16) -> Self {
        if width == 0 || height == 0 { Self::default() } else { Self { width, height } }
    }

    /// Rows of a square slot `width` cells wide. Both ways round up, as the image does when it
    /// is laid out in cells: rounding down would leave it a cell short of the other side.
    fn rows(self, width: u16) -> u16 {
        scale(width, self.width, self.height)
    }

    /// Cells across a square slot of `rows`.
    fn columns(self, rows: u16) -> u16 {
        scale(rows, self.height, self.width)
    }
}

fn scale(cells: u16, from: u16, to: u16) -> u16 {
    let cells = (u32::from(cells) * u32::from(from)).div_ceil(u32::from(to));
    u16::try_from(cells).unwrap_or(u16::MAX)
}

/// Where a frame places the cover image; `None` when the layout has no cover square.
///
/// A square whatever the artwork's shape, so every track lays out alike; other shapes leave slack
/// around them rather than being cropped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoverPlace {
    pub at: Option<Rect>,
}

impl CoverPlace {
    fn drawn(at: Option<Rect>) -> Self {
        Self { at }
    }
}

pub struct Areas {
    pub lyrics: Option<Rect>,
    /// How lyric lines sit in their area.
    pub align: Alignment,
    pub cover: CoverPlace,
    pub block: Rect,
}

/// The left column's rows: margins, cover and block, all following its width.
struct Column {
    width: u16,
    block: u16,
    margin: u16,
    cover: Option<u16>,
}

/// The left column (cover over block) is as wide as the cover slot, at least `BLOCK_MIN_WIDTH`.
/// Cover and block are centered together between the margins.
///
/// With lyrics beside it, the pair is centered, so the cover's left edge and the lyric column's
/// right edge are equally far from the sides; the current line sits on the group's middle row.
pub fn layout(
    area: Rect,
    cell: CellSize,
    lyrics: bool,
    cover_enabled: bool,
    block_rows: impl Fn(u16) -> u16,
) -> Areas {
    let inner = area.width.saturating_sub(2 * CONTENT_INSET);
    let wide = lyrics && inner >= BLOCK_MIN_WIDTH + GROUP_GAP + LYRICS_MIN_WIDTH;
    let widest = if wide { inner - GROUP_GAP - LYRICS_MIN_WIDTH } else { inner }.min(COLUMN_MAX);
    let stacked_lyrics = lyrics && !wide;
    let fit = |width: u16| {
        let block = block_rows(width);
        let open = area.height.saturating_sub(2 * SPACING);
        // Fewer rows than this read as a cut-off fragment; the page then lays out as without
        // lyrics.
        let stacked = stacked_lyrics && block + SPACING + LYRICS_MIN_ROWS <= open;
        let least = block + if stacked { SPACING + LYRICS_MIN_ROWS } else { 0 };
        let fits_cover = cover_enabled
            && cell.rows(width) >= MIN_COVER_ROWS
            && least + MIN_COVER_ROWS + SPACING <= open;
        let floor = least + if fits_cover { MIN_COVER_ROWS + SPACING } else { 0 };
        let margin =
            (area.height / MARGIN_SHARE).min(area.height.saturating_sub(floor) / 2).max(SPACING);
        let room = area.height.saturating_sub(2 * margin + least + SPACING);
        let cover = Some(cell.rows(width).min(room))
            .filter(|&rows| cover_enabled && rows >= MIN_COVER_ROWS);
        (Column { width, block, margin, cover }, stacked)
    };
    // A narrower column may fold the block's controls, and the taller block leaves the cover
    // fewer rows: narrow until the column is as wide as its cover.
    let (mut column, mut stacked) = fit(widest);
    loop {
        let width =
            column.cover.map_or(0, |rows| cell.columns(rows)).max(BLOCK_MIN_WIDTH).min(widest);
        if width >= column.width {
            break;
        }
        (column, stacked) = fit(width);
    }
    let Column { width, block, margin, cover } = column;
    let lyric_width = if wide { (inner - width - GROUP_GAP).min(LYRICS_WIDTH) } else { 0 };
    let used = if wide { width + GROUP_GAP + lyric_width } else { width };
    let x = area.x + (area.width - used) / 2;
    let top = area.y + margin;
    let height = area.height.saturating_sub(2 * margin);
    let group = cover.map_or(0, |rows| rows + SPACING) + block;
    let rows = if stacked { (height - group - SPACING).min(LYRICS_MAX_ROWS) } else { 0 };
    let used = group + if stacked { SPACING + rows } else { 0 };
    let mut y = top + height.saturating_sub(used) / 2;
    let middle = y + group.saturating_sub(1) / 2;
    let cover = cover.map(|rows| {
        let across = cell.columns(rows).min(width);
        let rect = Rect::new(x + (width - across) / 2, y, across, rows);
        y += rows + SPACING;
        rect
    });
    let block = Rect::new(x, y, width, block.min(area.bottom().saturating_sub(y)));
    let (lyrics, align) = if wide {
        // An odd height puts the lyrics' middle row on the group's.
        let reach = (middle - top).min((top + height).saturating_sub(middle + 1));
        let rect = Rect::new(x + width + GROUP_GAP, middle - reach, lyric_width, 2 * reach + 1);
        (Some(rect), Alignment::Left)
    } else {
        let lyric_width = inner.min(LYRICS_WIDTH.max(width));
        let x = area.x + (area.width - lyric_width) / 2;
        let rect = Rect::new(x, block.bottom() + SPACING, lyric_width, rows);
        (stacked.then_some(rect), Alignment::Center)
    };
    Areas { cover: CoverPlace::drawn(cover), block, lyrics, align }
}

/// The card's layout follows the settings only, so every track looks alike. Only the lyrics
/// grow with the card.
///
/// With lyrics, the cover and block sit at the top and the lyrics take the rest; without, the
/// cover and block are centered together.
pub fn card(
    area: Rect,
    cell: CellSize,
    lyrics: bool,
    cover_enabled: bool,
    block_rows: impl Fn(u16) -> u16,
) -> Areas {
    let block = block_rows(area.width);
    let reserve = if lyrics { LYRICS_MIN_ROWS + SPACING } else { 0 };
    let cover =
        cell.rows(area.width).min(area.height.saturating_sub(block + 3 * SPACING + reserve));
    let cover = (cover_enabled && cover >= MIN_COVER_ROWS).then_some(cover);
    let top = cover.map_or(0, |rows| rows + SPACING) + block;
    let rows = area.height.saturating_sub(top + 3 * SPACING);
    // An odd count keeps the current line on the middle row.
    let rows = rows.saturating_sub(1 - rows % 2);
    // Fewer rows than this read as a cut-off fragment; the card then lays out as without lyrics.
    let lyrics = lyrics && rows >= LYRICS_MIN_ROWS;
    let mut y =
        if lyrics { area.y + SPACING } else { area.y + area.height.saturating_sub(top) / 2 };
    let cover = cover.map(|rows| {
        let across = cell.columns(rows).min(area.width);
        let rect = Rect::new(area.x + (area.width - across) / 2, y, across, rows);
        y += rows + SPACING;
        rect
    });
    let block = Rect::new(area.x, y, area.width, block.min(area.bottom().saturating_sub(y)));
    let lyrics = lyrics.then(|| Rect::new(area.x, block.bottom() + SPACING, area.width, rows));
    Areas { cover: CoverPlace::drawn(cover), block, lyrics, align: Alignment::Center }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_tops_with_lyrics_and_centers_without() {
        let area = Rect::new(0, 0, 26, 36);
        let with = card(area, CellSize::default(), true, true, |_| 12);
        let cover = with.cover.at.unwrap();
        assert_eq!(cover.y, SPACING);
        assert_eq!(with.block.y, cover.bottom() + SPACING);
        let lyrics = with.lyrics.unwrap();
        assert_eq!(lyrics.y, with.block.bottom() + SPACING);
        assert!(lyrics.bottom() + SPACING <= area.bottom());
        assert!(area.bottom() - lyrics.bottom() <= SPACING + 1);
        let without = card(area, CellSize::default(), false, true, |_| 12);
        let top = without.cover.at.unwrap().y;
        assert_eq!(top - area.y, area.bottom() - without.block.bottom());
        assert!(without.lyrics.is_none());
        let off = card(area, CellSize::default(), true, false, |_| 12);
        assert_eq!(off.cover, CoverPlace::default());
        assert!(off.lyrics.unwrap().height > lyrics.height);
        // Too short for lyrics: laid out as without them.
        let short = card(Rect { height: 16, ..area }, CellSize::default(), true, false, |_| 12);
        assert!(short.lyrics.is_none());
        assert_eq!(short.block.y, 2);
    }
}

#[test]
fn lyric_columns_and_short_layouts() {
    let area = |width, height| Rect::new(0, 0, width + 2 * CONTENT_INSET, height);
    let two = BLOCK_MIN_WIDTH + GROUP_GAP + LYRICS_MIN_WIDTH;
    let narrow = layout(area(two - 1, 20), CellSize::default(), true, true, |_| 8);
    assert!(narrow.lyrics.unwrap().y > narrow.block.bottom());
    assert_eq!(narrow.align, Alignment::Center);
    let wide = layout(area(two, 20), CellSize::default(), true, true, |_| 8);
    let lyrics = wide.lyrics.unwrap();
    assert_eq!(lyrics.x, wide.block.right() + GROUP_GAP);
    assert_eq!(wide.align, Alignment::Left);
    let cover = wide.cover.at.unwrap();
    assert_eq!(lyrics.y + lyrics.height / 2, cover.y + (wide.block.bottom() - cover.y - 1) / 2);
    // Stacked lyrics take their minimum before the margins shrink to one row, never below.
    let short = layout(area(two - 1, 16), CellSize::default(), true, true, |_| 10);
    assert_eq!(short.lyrics.unwrap().height, 3);
    assert_eq!(short.block.y, SPACING);
    assert_eq!(short.lyrics.unwrap().bottom(), 16 - SPACING);
    assert!(layout(area(two - 1, 15), CellSize::default(), true, true, |_| 10).lyrics.is_none());
    assert!(card(area(26, 12), CellSize::default(), true, true, |_| 10).lyrics.is_none());
}

#[test]
fn left_column_follows_the_cover_and_the_pair_is_centered() {
    // Controls fold below the floor's width plus ten cells, a taller block.
    let block = |width| if width < BLOCK_MIN_WIDTH + 10 { 11 } else { 9 };
    for (width, height) in [(156, 43), (196, 48), (236, 58), (116, 28)] {
        let page = Rect::new(0, 0, width, height);
        let areas = layout(page, CellSize::default(), true, true, block);
        let (cover, lyrics) = (areas.cover.at.unwrap(), areas.lyrics.unwrap());
        assert_eq!(areas.block.width, cover.width.max(BLOCK_MIN_WIDTH), "{page:?}");
        assert!(lyrics.width <= LYRICS_WIDTH);
        let (left, right) = (areas.block.x, page.right() - lyrics.right());
        assert!(left.abs_diff(right) <= 1, "{page:?}: {left} left, {right} right");
        let alone = layout(page, CellSize::default(), false, true, block);
        assert_eq!(alone.block.width, alone.cover.at.unwrap().width.max(BLOCK_MIN_WIDTH));
    }
}

#[test]
fn margins_frame_the_content_alike() {
    let area = |width, height| Rect::new(0, 0, width, height);
    for (page, lyrics) in [(area(156, 43), false), (area(116, 28), true), (area(60, 18), false)] {
        let areas = layout(page, CellSize::default(), lyrics, true, |_| 10);
        let top = areas.cover.at.map_or(areas.block.y, |cover| cover.y);
        let bottom = areas.lyrics.filter(|_| page.width < 80).unwrap_or(areas.block).bottom();
        let (above, below) = (top - page.y, page.bottom() - bottom);
        assert!(above.abs_diff(below) <= 1, "{page:?}: {above} above, {below} below");
        assert!(above.min(below) >= (page.height / MARGIN_SHARE).max(SPACING), "{page:?}");
    }
    // The share gives way to the cover's minimum, one row of margin staying.
    let tight = layout(area(60, 19), CellSize::default(), false, true, |_| 10);
    assert_eq!(tight.cover.at.unwrap().y, SPACING);
}

#[test]
fn a_square_cover_fills_its_slot_whatever_the_cell() {
    for (w, h) in [(10, 20), (9, 20), (14, 34), (10, 18)] {
        let cell = CellSize::new(w, h);
        for (width, height) in [(80, 24), (61, 51), (100, 28), (156, 43), (236, 58)] {
            let page = Rect::new(0, 0, width, height);
            let side = Rect::new(0, 0, 24, height);
            for areas in
                [layout(page, cell, true, true, |_| 9), card(side, cell, false, true, |_| 9)]
            {
                let slot = areas.cover.at.unwrap();
                let pixels = (slot.width * w).min(slot.height * h);
                let image = (pixels.div_ceil(w), pixels.div_ceil(h));
                assert_eq!(image, (slot.width, slot.height), "{cell:?} {page:?}");
            }
        }
    }
}
