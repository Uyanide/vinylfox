use super::{
    strings::lyrics as s,
    text,
    theme::{SPACING, Theme},
};
use lyrics::{Group, Timeline};
use ratatui::{Frame, layout::Rect, style::Style, text::Line};
use unicode_segmentation::UnicodeSegmentation;

fn rows(group: &Group, width: u16, style: Style, theme: Theme, translation: bool) -> Vec<Line<'_>> {
    let mut rows = Vec::new();
    let translated = if translation { group.translation.as_slice() } else { &[] };
    for (lines, style) in [(group.lines.as_slice(), style), (translated, theme.detail())] {
        for line in lines {
            let mut start = 0;
            let mut used = 0;
            for (i, g) in line.grapheme_indices(true) {
                let cells = text::width(g);
                if used + cells > usize::from(width) && i > start {
                    rows.push(Line::styled(&line[start..i], style).centered());
                    start = i;
                    used = 0;
                }
                used += cells;
            }
            rows.push(Line::styled(&line[start..], style).centered());
        }
    }
    rows
}

pub fn placeholder(frame: &mut Frame, area: Rect, message: &'static str, theme: Theme) {
    let line = Line::styled(message, theme.detail()).centered();
    frame.render_widget(line, Rect::new(area.x, area.y + (area.height - 1) / 2, area.width, 1));
}

pub fn draw(
    frame: &mut Frame,
    area: Option<Rect>,
    lyrics: Option<(&Timeline, Option<usize>)>,
    theme: Theme,
    translation: bool,
) {
    let (Some(area), Some((timeline, current))) = (area, lyrics) else { return };
    if area.is_empty() {
        return;
    }
    let middle = area.y + (area.height - 1) / 2;
    let groups = timeline.groups();
    let gap = current.is_none_or(|i| groups[i].lines.is_empty());
    if gap {
        placeholder(frame, area, s::INTERLUDE, theme);
    }
    let mut paint = |line, y| frame.render_widget(line, Rect::new(area.x, y, area.width, 1));
    let mut y = middle;
    for group in groups[..current.unwrap_or(0)].iter().rev().filter(|g| !g.lines.is_empty()) {
        if y <= area.y + SPACING {
            break;
        }
        y -= SPACING;
        for line in rows(group, area.width, theme.text(), theme, translation).into_iter().rev() {
            if y == area.y {
                break;
            }
            y -= 1;
            paint(line, y);
        }
    }
    let mut y = if gap { middle + 1 + SPACING } else { middle };
    for (i, group) in groups.iter().enumerate().skip(current.unwrap_or(0)) {
        if y >= area.bottom() {
            return;
        }
        if group.lines.is_empty() {
            continue;
        }
        let style = if Some(i) == current { theme.current() } else { theme.text() };
        for line in rows(group, area.width, style, theme, translation) {
            if y >= area.bottom() {
                return;
            }
            paint(line, y);
            y += 1;
        }
        y += SPACING;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    #[test]
    fn one_gap_between_phrases_with_or_without_translation() {
        let t = lyrics::parse("[0:01]a\n[0:02]b\n[0:03]c", Some("[0:02]B")).unwrap();
        let mut term = Terminal::new(TestBackend::new(1, 9)).unwrap();
        for (show, expected) in [(true, "  a bB c "), (false, "  a b c  ")] {
            let frame = term
                .draw(|f| draw(f, Some(f.area()), Some((&t, Some(1))), Theme::new(5), show))
                .unwrap();
            let lines: String = frame.buffer.content.iter().map(|c| c.symbol()).collect();
            assert_eq!(lines, expected);
        }
    }

    #[test]
    fn bilingual_wrap_and_gap() {
        let t = lyrics::parse("[0:01]一二三\n[0:02]\n[0:03]end", Some("[0:01]abc")).unwrap();
        let mut term = Terminal::new(TestBackend::new(4, 7)).unwrap();
        for (index, expected) in [(None, s::INTERLUDE), (Some(0), "一"), (Some(1), s::INTERLUDE)] {
            let frame = term
                .draw(|f| draw(f, Some(f.area()), Some((&t, index)), Theme::new(5), true))
                .unwrap();
            assert_eq!(frame.buffer[(u16::from(index != Some(0)), 3)].symbol(), expected);
            if index == Some(0) {
                assert_eq!(frame.buffer[(1, 4)].symbol(), "三");
                assert_eq!(frame.buffer[(0, 5)].symbol(), "a");
            }
        }
    }
}
