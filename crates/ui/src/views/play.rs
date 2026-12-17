//! Where the cover, the track block and the spectrum go: on the Play page and in the card.

use std::ops::RangeInclusive;

use ratatui::layout::Rect;

use crate::views::theme::{CONTENT_INSET, SPACING};

/// Widest the column grows; wider, the lines get too long to read at a glance.
const COLUMN_MAX: u16 = 64;
/// A cover shorter than this reads as a stamp, not a picture, and is left out.
const MIN_COVER_ROWS: u16 = 6;
/// Spectrum rows: one per `SPECTRUM_SHARE` rows of the page, within `SPECTRUM_ROWS`; left
/// out when it does not fit.
const SPECTRUM_SHARE: u16 = 5;
const SPECTRUM_ROWS: RangeInclusive<u16> = 3..=8;

pub struct Areas {
    /// Kept blank for the cover image.
    #[expect(dead_code, reason = "first reader is the cover image")]
    pub cover: Option<Rect>,
    pub block: Rect,
    pub spectrum: Option<Rect>,
}

/// Lays out Play's rows between its tab and hint lines: one column, centered as a whole,
/// a blank row around it; `block_rows` gives the block's height at a column width.
pub fn layout(area: Rect, spectrum: bool, block_rows: impl Fn(u16) -> u16) -> Areas {
    let width = area.width.saturating_sub(2 * CONTENT_INSET).min(COLUMN_MAX);
    let x = area.x + (area.width - width) / 2;
    let height = area.height.saturating_sub(2 * SPACING);
    let block = block_rows(width);
    let bars = (area.height / SPECTRUM_SHARE).clamp(*SPECTRUM_ROWS.start(), *SPECTRUM_ROWS.end());
    let bars = (spectrum && block + SPACING + bars <= height).then_some(bars);
    let below = bars.map_or(0, |bars| bars + SPACING);
    let cover = (width / 2).min(height.saturating_sub(block + below + SPACING));
    let cover = (cover >= MIN_COVER_ROWS).then_some(cover);
    let used = cover.map_or(0, |rows| rows + SPACING) + block + below;
    let mut y = area.y + SPACING + height.saturating_sub(used) / 2;
    let cover = cover.map(|rows| {
        let rect = Rect::new(x + (width - rows * 2) / 2, y, rows * 2, rows);
        y += rows + SPACING;
        rect
    });
    let block = Rect::new(x, y, width, block.min(area.bottom().saturating_sub(y)));
    y += block.height + SPACING;
    let spectrum = bars.map(|rows| Rect::new(x, y, width, rows));
    Areas { cover, block, spectrum }
}

/// Lays out the card's inside from the top: the cover square over the block, a blank row
/// above, between and below them.
pub fn card(area: Rect, block_rows: impl Fn(u16) -> u16) -> Areas {
    let block = block_rows(area.width);
    let cover = (area.width / 2).min(area.height.saturating_sub(block + 3 * SPACING));
    let cover = (cover >= MIN_COVER_ROWS).then_some(cover);
    let mut y = area.y + SPACING;
    let cover = cover.map(|rows| {
        let rect = Rect::new(area.x + (area.width - rows * 2) / 2, y, rows * 2, rows);
        y += rows + SPACING;
        rect
    });
    let block = Rect::new(area.x, y, area.width, block.min(area.bottom().saturating_sub(y)));
    Areas { cover, block, spectrum: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_cut_short_keeps_a_blank_row_under_its_block() {
        let area = Rect::new(0, 0, 26, 24);
        let areas = card(area, |_| 12);
        // A cover sits above the block.
        assert!(areas.block.y >= SPACING + MIN_COVER_ROWS, "{:?}", areas.block);
        assert!(areas.block.bottom() + SPACING <= area.bottom(), "{:?}", areas.block);
        assert_eq!(areas.block.height, 12);
    }
}
