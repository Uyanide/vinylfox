//! Where the cover, the track block and the spectrum go: on the Play page and in the card.

use std::ops::RangeInclusive;

use ratatui::layout::Rect;

use crate::views::theme::{CONTENT_INSET, GROUP_GAP, SPACING};

/// Widest the column grows; wider, the lines get too long to read at a glance.
const COLUMN_MAX: u16 = 64;
/// A cover shorter than this reads as a stamp, not a picture, and is left out.
const MIN_COVER_ROWS: u16 = 6;
/// Spectrum rows: one per `SPECTRUM_SHARE` rows of the page, within `SPECTRUM_ROWS`; left
/// out when it does not fit.
const SPECTRUM_SHARE: u16 = 5;
const SPECTRUM_ROWS: RangeInclusive<u16> = 3..=8;

const TWO_COLUMNS: u16 = 80;
const LYRICS_MIN_ROWS: u16 = 3;
const LYRICS_MAX_ROWS: u16 = 9;

pub struct Areas {
    pub lyrics: Option<Rect>,
    /// Kept blank for the cover image.
    #[cfg_attr(not(test), expect(dead_code, reason = "first reader is the cover image"))]
    pub cover: Option<Rect>,
    pub block: Rect,
    pub spectrum: Option<Rect>,
}

pub fn layout(area: Rect, spectrum: bool, lyrics: bool, block_rows: impl Fn(u16) -> u16) -> Areas {
    let inner = area.width.saturating_sub(2 * CONTENT_INSET);
    let wide = lyrics && inner >= TWO_COLUMNS;
    let width = if wide { (inner - GROUP_GAP) / 2 } else { inner }.min(COLUMN_MAX);
    let used = if wide { 2 * width + GROUP_GAP } else { width };
    let x = area.x + (area.width - used) / 2;
    let block = block_rows(width);
    // Fewer rows than this read as a cut-off fragment; the page then lays out as without lyrics.
    let stacked = lyrics && !wide && block + SPACING + LYRICS_MIN_ROWS <= area.height;
    let margin =
        if stacked && area.height < block + 3 * SPACING + LYRICS_MIN_ROWS { 0 } else { SPACING };
    let height = area.height.saturating_sub(2 * margin);
    let reserve = if stacked { SPACING + LYRICS_MIN_ROWS } else { 0 };
    let bars = (area.height / SPECTRUM_SHARE).clamp(*SPECTRUM_ROWS.start(), *SPECTRUM_ROWS.end());
    let bars = (spectrum && block + reserve + SPACING + bars <= height).then_some(bars);
    let below = bars.map_or(0, |bars| bars + SPACING);
    let cover = (width / 2).min(height.saturating_sub(block + reserve + below + SPACING));
    let cover = (cover >= MIN_COVER_ROWS).then_some(cover);
    let used = cover.map_or(0, |rows| rows + SPACING) + block + below;
    let rows = if stacked { (height - used - SPACING).min(LYRICS_MAX_ROWS) } else { 0 };
    let used = used + if stacked { rows + SPACING } else { 0 };
    let mut y = area.y + margin + height.saturating_sub(used) / 2;
    let cover = cover.map(|rows| {
        let rect = Rect::new(x + (width - rows * 2) / 2, y, rows * 2, rows);
        y += rows + SPACING;
        rect
    });
    let block = Rect::new(x, y, width, block.min(area.bottom().saturating_sub(y)));
    y += block.height + SPACING;
    let lyrics = if wide {
        Some(Rect::new(x + width + GROUP_GAP, area.y + SPACING, width, height))
    } else if stacked {
        let rect = Rect::new(x, y, width, rows);
        y += rows + SPACING;
        Some(rect)
    } else {
        None
    };
    let spectrum = bars.map(|rows| Rect::new(x, y, width, rows));
    Areas { cover, block, spectrum, lyrics }
}

pub fn card(area: Rect, lyrics: bool, block_rows: impl Fn(u16) -> u16) -> Areas {
    let block = block_rows(area.width);
    let reserve = LYRICS_MIN_ROWS + SPACING;
    let cover = (area.width / 2).min(area.height.saturating_sub(block + 3 * SPACING + reserve));
    let cover = (cover >= MIN_COVER_ROWS).then_some(cover);
    let mut y = area.y + SPACING;
    let cover = cover.map(|rows| {
        let rect = Rect::new(area.x + (area.width - rows * 2) / 2, y, rows * 2, rows);
        y += rows + SPACING;
        rect
    });
    let block = Rect::new(area.x, y, area.width, block.min(area.bottom().saturating_sub(y)));
    let y = block.bottom() + SPACING;
    let rows = area.bottom().saturating_sub(y + SPACING);
    let rows = rows.saturating_sub(1 - rows % 2);
    // The reserved cover is blank until artwork is available.
    if !lyrics || rows < LYRICS_MIN_ROWS {
        let block = Rect { y: area.y + area.height.saturating_sub(block.height) / 2, ..block };
        return Areas { cover: None, block, spectrum: None, lyrics: None };
    }
    let lyrics = Some(Rect::new(area.x, y, area.width, rows));
    Areas { cover, block, spectrum: None, lyrics }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_prioritizes_lyrics_and_centers_the_block_without_them() {
        let area = Rect::new(0, 0, 26, 24);
        let areas = card(area, true, |_| 12);
        assert!(areas.cover.is_none());
        assert!(areas.lyrics.unwrap().height >= LYRICS_MIN_ROWS);
        assert!(card(Rect { height: 32, ..area }, true, |_| 12).cover.is_some());
        assert!(areas.block.bottom() + SPACING <= area.bottom(), "{:?}", areas.block);
        assert_eq!(areas.block.height, 12);
        let centered = card(area, false, |_| 12);
        assert_eq!(centered.block.y, 6);
        assert!(centered.lyrics.is_none());
    }
}

#[test]
fn lyric_columns_and_short_layouts() {
    let area = |width, height| Rect::new(0, 0, width + 2 * CONTENT_INSET, height);
    let narrow = layout(area(79, 20), true, true, |_| 8);
    assert!(narrow.lyrics.unwrap().y > narrow.block.bottom());
    let wide = layout(area(80, 20), true, true, |_| 8);
    assert_eq!(wide.lyrics.unwrap().x, wide.block.right() + GROUP_GAP);
    assert_eq!(wide.lyrics.unwrap().width, wide.block.width);
    assert_eq!(layout(area(79, 14), true, true, |_| 10).lyrics.unwrap().height, 3);
    assert!(layout(area(79, 13), true, true, |_| 10).lyrics.is_none());
    assert!(card(area(26, 12), true, |_| 10).lyrics.is_none());
}
