//! Where the Play page puts the current track, the lyrics and the spectrum.

use std::ops::RangeInclusive;

use ratatui::layout::Rect;

use crate::ui::nowplaying::INFO_ROWS;
use crate::ui::theme::{CONTENT_INSET, GAP};

/// From this width the track takes a left column and lyrics the rest; below, one column.
const WIDE_MIN: u16 = 80;
/// Width of the track column on a wide page: two fifths of it, within these bounds.
const TRACK_COLUMN: RangeInclusive<u16> = 30..=56;
/// Spectrum rows: a quarter of the page, within these bounds; left out when the track
/// would not fit beside it.
const SPECTRUM_ROWS: RangeInclusive<u16> = 3..=8;

pub struct Areas {
    pub track: Rect,
    /// Beside the track when wide.
    #[expect(dead_code, reason = "first reader is the lyrics view")]
    pub lyrics: Option<Rect>,
    pub spectrum: Option<Rect>,
}

/// Splits the rows between Play's tab and hint lines.
pub fn layout(area: Rect, spectrum: bool) -> Areas {
    let inner = Rect {
        x: area.x + CONTENT_INSET,
        width: area.width.saturating_sub(2 * CONTENT_INSET),
        ..area
    };
    let rows = (area.height / 4).clamp(*SPECTRUM_ROWS.start(), *SPECTRUM_ROWS.end());
    // One blank row keeps the bars off the status lines.
    let spectrum = (spectrum && inner.height >= INFO_ROWS + 1 + rows).then(|| Rect {
        y: inner.bottom() - rows,
        height: rows,
        ..inner
    });
    let top = Rect { height: inner.height - spectrum.map_or(0, |bars| bars.height + 1), ..inner };
    if top.width < WIDE_MIN {
        return Areas { track: top, lyrics: None, spectrum };
    }
    let column = (top.width * 2 / 5).clamp(*TRACK_COLUMN.start(), *TRACK_COLUMN.end());
    let track = Rect { width: column, ..top };
    let lyrics = Rect { x: top.x + column + GAP, width: top.width - column - GAP, ..top };
    Areas { track, lyrics: Some(lyrics), spectrum }
}
