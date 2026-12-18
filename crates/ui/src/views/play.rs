//! Where the cover, the track block and the spectrum go: on the Play page and in the card.

use std::ops::RangeInclusive;

use ratatui::layout::{Rect, Size};

use crate::views::theme::{CONTENT_INSET, GROUP_GAP, SPACING};

/// Widest the column grows; wider, the lines get too long to read at a glance.
const COLUMN_MAX: u16 = 64;
/// The tallest cover slot: half the widest column, as a slot is twice as wide as tall.
pub const MAX_COVER_ROWS: u16 = COLUMN_MAX / 2;
/// A cover shorter than this reads as a stamp, not a picture, and is left out.
const MIN_COVER_ROWS: u16 = 6;
/// Spectrum rows: one per `SPECTRUM_SHARE` rows of the page, within `SPECTRUM_ROWS`; left
/// out when it does not fit.
const SPECTRUM_SHARE: u16 = 5;
const SPECTRUM_ROWS: RangeInclusive<u16> = 3..=8;

const TWO_COLUMNS: u16 = 80;
const LYRICS_MIN_ROWS: u16 = 3;
const LYRICS_MAX_ROWS: u16 = 9;

/// Where a frame places the cover image.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoverPlace {
    /// The square the image is encoded for, drawn or not: a layout that shows the square only
    /// with an image needs the image first.
    pub slot: Option<Size>,
    /// Where the image goes; `None` while the layout gives the square to other content.
    pub at: Option<Rect>,
}

impl CoverPlace {
    fn drawn(at: Option<Rect>) -> Self {
        Self { slot: at.map(Rect::as_size), at }
    }
}

pub struct Areas {
    pub lyrics: Option<Rect>,
    pub cover: CoverPlace,
    pub block: Rect,
    pub spectrum: Option<Rect>,
}

pub fn layout(
    area: Rect,
    spectrum: bool,
    lyrics: bool,
    cover_enabled: bool,
    block_rows: impl Fn(u16) -> u16,
) -> Areas {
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
    let cover = (cover_enabled && cover >= MIN_COVER_ROWS).then_some(cover);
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
    Areas { cover: CoverPlace::drawn(cover), block, spectrum, lyrics }
}

pub fn card(
    area: Rect,
    lyrics: bool,
    cover_enabled: bool,
    has_cover: bool,
    block_rows: impl Fn(u16) -> u16,
) -> Areas {
    let block = block_rows(area.width);
    let reserve = LYRICS_MIN_ROWS + SPACING;
    let cover = (area.width / 2).min(area.height.saturating_sub(block + 3 * SPACING + reserve));
    let cover = (cover_enabled && cover >= MIN_COVER_ROWS).then_some(cover);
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
    if !lyrics || rows < LYRICS_MIN_ROWS {
        if has_cover && cover.is_some() {
            return Areas { cover: CoverPlace::drawn(cover), block, spectrum: None, lyrics: None };
        }
        let block = Rect { y: area.y + area.height.saturating_sub(block.height) / 2, ..block };
        let cover = CoverPlace { slot: cover.map(Rect::as_size), at: None };
        return Areas { cover, block, spectrum: None, lyrics: None };
    }
    let lyrics = Some(Rect::new(area.x, y, area.width, rows));
    Areas { cover: CoverPlace::drawn(cover), block, spectrum: None, lyrics }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_prioritizes_lyrics_and_centers_the_block_without_them() {
        let area = Rect::new(0, 0, 26, 24);
        let areas = card(area, true, true, false, |_| 12);
        assert!(areas.cover.at.is_none());
        assert!(areas.lyrics.unwrap().height >= LYRICS_MIN_ROWS);
        assert!(card(Rect { height: 32, ..area }, true, true, false, |_| 12).cover.at.is_some());
        assert!(areas.block.bottom() + SPACING <= area.bottom(), "{:?}", areas.block);
        assert_eq!(areas.block.height, 12);
        let centered = card(area, false, true, false, |_| 12);
        assert_eq!(centered.block.y, 6);
        assert!(centered.lyrics.is_none());
        let tall = Rect { height: 36, ..area };
        let empty = card(tall, false, true, false, |_| 12);
        let illustrated = card(tall, false, true, true, |_| 12);
        assert_eq!(empty.block.y, 12);
        assert!(illustrated.block.y > illustrated.cover.at.unwrap().bottom());
        assert!(empty.cover.at.is_none());
        assert_eq!(empty.cover.slot, illustrated.cover.slot);
        let off = card(tall, true, false, true, |_| 12);
        assert_eq!(off.cover, CoverPlace::default());
        assert!(
            off.lyrics.unwrap().height
                > card(tall, true, true, true, |_| 12).lyrics.unwrap().height
        );
    }
}

#[test]
fn lyric_columns_and_short_layouts() {
    let area = |width, height| Rect::new(0, 0, width + 2 * CONTENT_INSET, height);
    let narrow = layout(area(79, 20), true, true, true, |_| 8);
    assert!(narrow.lyrics.unwrap().y > narrow.block.bottom());
    let wide = layout(area(80, 20), true, true, true, |_| 8);
    assert_eq!(wide.lyrics.unwrap().x, wide.block.right() + GROUP_GAP);
    assert_eq!(wide.lyrics.unwrap().width, wide.block.width);
    assert_eq!(layout(area(79, 14), true, true, true, |_| 10).lyrics.unwrap().height, 3);
    assert!(layout(area(79, 13), true, true, true, |_| 10).lyrics.is_none());
    assert!(card(area(26, 12), true, true, false, |_| 10).lyrics.is_none());
}
