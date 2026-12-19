use super::{
    strings::lyrics as s,
    text,
    theme::{SPACING, Theme},
};
use lyrics::{Group, Timeline};
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::Style,
    text::Line,
};
use unicode_segmentation::UnicodeSegmentation;

/// Rows of `line` at most `width` cells wide, broken at word boundaries (each CJK
/// ideograph is one) and within a word only when it alone is wider than a row.
fn wrap(line: &str, width: usize) -> Vec<&str> {
    let mut rows = Vec::new();
    let (mut start, mut end, mut used) = (0, 0, 0);
    for (at, word) in line.split_word_bound_indices() {
        let cells = text::width(word);
        if word.trim().is_empty() {
            if used == 0 {
                start = at + word.len();
            } else if used + cells > width {
                rows.push(&line[start..end]);
                (start, used) = (at + word.len(), 0);
            } else {
                used += cells;
            }
            continue;
        }
        if used > 0 && used + cells > width {
            rows.push(line[start..end].trim_end());
            (start, used) = (at, 0);
        }
        if cells <= width {
            (end, used) = (at + word.len(), used + cells);
            continue;
        }
        for (i, g) in word.grapheme_indices(true) {
            let cells = text::width(g);
            if used > 0 && used + cells > width {
                rows.push(&line[start..at + i]);
                (start, used) = (at + i, 0);
            }
            used += cells;
        }
        end = at + word.len();
    }
    if used > 0 || rows.is_empty() {
        rows.push(line[start..end.max(start)].trim_end());
    }
    rows
}

fn rows(
    group: &Group,
    width: u16,
    style: Style,
    theme: Theme,
    translation: bool,
    align: Alignment,
) -> Vec<Line<'_>> {
    let translated = if translation { group.translation.as_slice() } else { &[] };
    [(group.lines.as_slice(), style), (translated, theme.detail())]
        .into_iter()
        .flat_map(|(lines, style)| lines.iter().map(move |line| (line, style)))
        .flat_map(|(line, style)| {
            wrap(line, usize::from(width))
                .into_iter()
                .map(move |row| Line::styled(row, style).alignment(align))
        })
        .collect()
}

pub fn placeholder(
    frame: &mut Frame,
    area: Rect,
    message: &'static str,
    theme: Theme,
    align: Alignment,
) {
    let line = Line::styled(message, theme.detail()).alignment(align);
    frame.render_widget(line, Rect::new(area.x, area.y + (area.height - 1) / 2, area.width, 1));
}

pub fn draw(
    frame: &mut Frame,
    area: Option<Rect>,
    lyrics: Option<(&Timeline, Option<usize>)>,
    theme: Theme,
    translation: bool,
    align: Alignment,
) {
    let (Some(area), Some((timeline, current))) = (area, lyrics) else { return };
    if area.is_empty() {
        return;
    }
    let middle = area.y + (area.height - 1) / 2;
    let groups = timeline.groups();
    let gap = current.is_none_or(|i| groups[i].lines.is_empty());
    if gap {
        placeholder(frame, area, s::INTERLUDE, theme, align);
    }
    let mut paint = |line, y| frame.render_widget(line, Rect::new(area.x, y, area.width, 1));
    let mut top = middle;
    let mut y = if gap { middle + 1 + SPACING } else { middle };
    'below: for (i, group) in groups.iter().enumerate().skip(current.unwrap_or(0)) {
        if y >= area.bottom() {
            break;
        }
        if group.lines.is_empty() {
            continue;
        }
        let active = Some(i) == current;
        let style = if active { theme.current() } else { theme.text() };
        let lines = rows(group, area.width, style, theme, translation, align);
        if active {
            // Keep the first line steady until the group needs the space above it.
            let height = u16::try_from(lines.len()).unwrap_or(u16::MAX).min(area.height);
            top = middle.min(area.bottom() - height);
            y = top;
        }
        for line in lines {
            if y >= area.bottom() {
                break 'below;
            }
            paint(line, y);
            y += 1;
        }
        y += SPACING;
    }

    // A preview can end mid-phrase, but a trailing translation alone loses its context.
    let mut y = top;
    for group in groups[..current.unwrap_or(0)].iter().rev().filter(|g| !g.lines.is_empty()) {
        if y <= area.y + SPACING {
            break;
        }
        y -= SPACING;
        let lines = rows(group, area.width, theme.text(), theme, translation, align);
        if lines.len() > usize::from(y - area.y) {
            break;
        }
        for line in lines.into_iter().rev() {
            y -= 1;
            paint(line, y);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    #[test]
    fn lyric_rows_around_the_current_phrase() {
        let t = lyrics::parse("[0:01]a\n[0:02]b\n[0:03]c", Some("[0:02]B")).unwrap();
        let long = lyrics::parse("[0:01]abc", Some("[0:01]D")).unwrap();
        for (timeline, current, show, expected) in [
            (&t, 1, true, "  a bB c "),
            (&t, 1, false, "  a b c  "),
            (&t, 2, true, "  c  "),
            (&t, 2, true, "bB c   "),
            (&t, 0, true, "  a b"),
            (&long, 0, true, " abcD"),
            (&long, 0, true, "abc"),
        ] {
            let height = u16::try_from(expected.len()).unwrap();
            let mut term = Terminal::new(TestBackend::new(1, height)).unwrap();
            let frame = term
                .draw(|f| {
                    draw(
                        f,
                        Some(f.area()),
                        Some((timeline, Some(current))),
                        Theme::new(5),
                        show,
                        Alignment::Center,
                    )
                })
                .unwrap();
            let lines: String = frame.buffer.content.iter().map(|c| c.symbol()).collect();
            assert_eq!(lines, expected);
        }
    }

    #[test]
    fn wraps_between_words() {
        assert_eq!(wrap("hello  world", 8), ["hello", "world"]);
        assert_eq!(wrap("a bc", 4), ["a bc"]);
        assert_eq!(wrap("abcdefgh x", 3), ["abc", "def", "gh", "x"]);
        assert_eq!(wrap("一二三 go", 4), ["一二", "三", "go"]);
    }

    #[test]
    fn bilingual_wrap_and_gap() {
        let t = lyrics::parse("[0:01]一二三\n[0:02]\n[0:03]end", Some("[0:01]abc")).unwrap();
        let mut term = Terminal::new(TestBackend::new(4, 7)).unwrap();
        for (index, expected) in [(None, s::INTERLUDE), (Some(0), "一"), (Some(1), s::INTERLUDE)] {
            let frame = term
                .draw(|f| {
                    draw(
                        f,
                        Some(f.area()),
                        Some((&t, index)),
                        Theme::new(5),
                        true,
                        Alignment::Center,
                    )
                })
                .unwrap();
            assert_eq!(frame.buffer[(u16::from(index != Some(0)), 3)].symbol(), expected);
            if index == Some(0) {
                assert_eq!(frame.buffer[(1, 4)].symbol(), "三");
                assert_eq!(frame.buffer[(0, 5)].symbol(), "a");
            }
        }
    }
}
