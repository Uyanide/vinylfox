//! Display width of text and cutting it to fit, measured as ratatui measures it.

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::ui::strings::ELLIPSIS;

/// Cells `text` takes.
pub fn width(text: &str) -> usize {
    text.width()
}

/// `text` within `cells`; cut text ends in the ellipsis.
pub fn fit(text: &str, cells: u16) -> String {
    let cells = usize::from(cells);
    if text.width() <= cells {
        return text.to_owned();
    }
    let room = cells.saturating_sub(ELLIPSIS.width());
    let mut used = 0;
    let mut cut: String = text
        .chars()
        .take_while(|ch| {
            used += ch.width().unwrap_or(0);
            used <= room
        })
        .collect();
    if cells >= ELLIPSIS.width() {
        cut.push_str(ELLIPSIS);
    }
    cut
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_by_cells_never_splitting_a_wide_character() {
        assert_eq!(fit("晴天", 4), "晴天");
        assert_eq!(fit("可惜没如果", 6), "可惜…");
        assert_eq!(fit("可惜没如果", 5), "可惜…");
        assert_eq!(fit("abc", 0), "");
    }
}
