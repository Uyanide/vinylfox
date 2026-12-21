//! Display width of text and cutting it to fit, measured as ratatui measures it.

use ratatui::text::Span;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::views::strings::ELLIPSIS;

/// Cells `text` takes.
pub fn width(text: &str) -> usize {
    text.width()
}

/// Rows of `line` at most `width` cells wide, broken at word boundaries (each CJK
/// ideograph is one) and within a word only when it alone is wider than a row.
pub fn wrap(line: &str, limit: usize) -> Vec<&str> {
    wrap_with(line, limit, |_, row| row)
}

pub fn wrap_with<'a, T>(
    line: &'a str,
    limit: usize,
    mut row: impl FnMut(usize, &'a str) -> T,
) -> Vec<T> {
    let mut rows = Vec::new();
    let (mut start, mut end, mut used) = (0, 0, 0);
    for (at, word) in line.split_word_bound_indices() {
        let cells = width(word);
        if word.trim().is_empty() {
            if used == 0 {
                start = at + word.len();
            } else if used + cells > limit {
                rows.push(row(start, &line[start..end]));
                (start, used) = (at + word.len(), 0);
            } else {
                used += cells;
            }
            continue;
        }
        if used > 0 && used + cells > limit {
            rows.push(row(start, line[start..end].trim_end()));
            (start, used) = (at, 0);
        }
        if cells <= limit {
            (end, used) = (at + word.len(), used + cells);
            continue;
        }
        for (i, g) in word.grapheme_indices(true) {
            let cells = width(g);
            if used > 0 && used + cells > limit {
                rows.push(row(start, &line[start..at + i]));
                (start, used) = (at + i, 0);
            }
            used += cells;
        }
        end = at + word.len();
    }
    if used > 0 || rows.is_empty() {
        rows.push(row(start, line[start..end.max(start)].trim_end()));
    }
    rows
}

/// `text` within `cells`; cut text ends in the ellipsis.
///
/// Cuts between graphemes, which ratatui draws as one: an emoji sequence or a letter with
/// its marks is kept whole or dropped.
pub fn fit(text: &str, cells: u16) -> String {
    let cells = usize::from(cells);
    if text.width() <= cells {
        return text.to_owned();
    }
    let room = cells.saturating_sub(ELLIPSIS.width());
    let mut used = 0;
    let mut cut: String = text
        .graphemes(true)
        .take_while(|grapheme| {
            used += grapheme.width();
            used <= room
        })
        .collect();
    if cells >= ELLIPSIS.width() {
        cut.push_str(ELLIPSIS);
    }
    cut
}

/// Keep the distinguishing end of paths and device ids with a shared prefix.
pub fn fit_middle(text: &str, cells: u16) -> String {
    if width(text) <= usize::from(cells) {
        return text.to_owned();
    }
    let mut head = fit(text, cells.div_ceil(2));
    let mut room = usize::from(cells) - width(&head);
    let mut cut = text.len();
    for part in text.graphemes(true).rev() {
        if part.width() > room {
            break;
        }
        room -= part.width();
        cut -= part.len();
    }
    head.push_str(&text[cut..]);
    head
}

/// Styled `spans` within `cells`, cut as [`fit`] cuts; the ellipsis takes the style of the
/// span it ends.
pub fn fit_spans(spans: Vec<Span<'static>>, cells: u16) -> Vec<Span<'static>> {
    let total: usize = spans.iter().map(|span| span.content.width()).sum();
    if total <= usize::from(cells) {
        return spans;
    }
    let room = usize::from(cells).saturating_sub(ELLIPSIS.width());
    let mut used = 0;
    let mut fitted = Vec::new();
    for span in spans {
        let width = span.content.width();
        if used + width <= room {
            used += width;
            fitted.push(span);
            continue;
        }
        let mut cut: String = span
            .content
            .graphemes(true)
            .take_while(|grapheme| {
                used += grapheme.width();
                used <= room
            })
            .collect();
        if usize::from(cells) >= ELLIPSIS.width() {
            cut.push_str(ELLIPSIS);
        }
        fitted.push(Span::styled(cut, span.style));
        break;
    }
    fitted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_between_words() {
        assert_eq!(wrap("hello  world", 8), ["hello", "world"]);
        assert_eq!(wrap("a bc", 4), ["a bc"]);
        assert_eq!(wrap("abcdefgh x", 3), ["abc", "def", "gh", "x"]);
        assert_eq!(wrap("一二三 go", 4), ["一二", "三", "go"]);
    }

    #[test]
    fn cuts_by_cells_never_splitting_a_wide_character() {
        assert_eq!(fit("晴天", 4), "晴天");
        assert_eq!(fit("可惜没如果", 6), "可惜…");
        assert_eq!(fit("可惜没如果", 5), "可惜…");
        assert_eq!(fit("abc", 0), "");
        // Two cells as a sequence, one per character.
        assert_eq!(fit("a❤\u{fe0f}bc", 3), "a…");
    }
}
