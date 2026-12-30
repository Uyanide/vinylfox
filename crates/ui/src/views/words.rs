//! Timed phrases in the playback area shared by Play and the card.

use super::text::{wrap, wrap_with};
use super::{Command, Now, Outcome, View};
use super::{
    strings::lyrics as s,
    theme::{SPACING, Theme},
};
use lyrics::{Cursor, Group, Timeline};
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    text::{Line, Span},
};
use unicode_segmentation::UnicodeSegmentation;

fn step_target(view: &View, group: &Group) -> Option<Outcome> {
    let playback = view.playback.as_ref()?;
    if !playback.enabled || view.position.is_none() {
        return None;
    }
    let duration = Now::of(Some(playback), view.details, view.position).duration()?;
    let at = group.start(view.lyric_state?.offset, duration)?;
    Some(Outcome::Run(Command::SeekTo(view.current_item()?, at)))
}

pub(super) fn step(view: &View, previous: bool) -> Option<Outcome> {
    let (timeline, cursor) = view.lyrics?;
    let i = timeline.neighbor(cursor.map(|c| c.group), previous)?;
    step_target(view, &timeline.groups()[i])
}

fn rows(
    group: &Group,
    width: u16,
    cursor: Option<Cursor>,
    theme: Theme,
    translation: bool,
    align: Alignment,
) -> Vec<Line<'_>> {
    // A line style also paints the margins, which would mask the spectrum there.
    let mut rows = Vec::new();
    for (i, line) in group.lines.iter().enumerate() {
        let end = cursor.map_or(0, |c| group.highlighted(i, c));
        rows.extend(wrap_with(line, usize::from(width), |start, row| {
            let sung = end.saturating_sub(start);
            let line = if sung == 0 {
                Line::from(Span::styled(row, theme.text()))
            } else if sung < row.len()
                && let Some((split, _)) = row.grapheme_indices(true).find(|(i, _)| *i >= sung)
            {
                // Keep a combining or emoji sequence with its first character.
                Line::from(vec![
                    Span::styled(&row[..split], theme.current()),
                    Span::styled(&row[split..], theme.text()),
                ])
            } else {
                Line::from(Span::styled(row, theme.current()))
            };
            line.alignment(align)
        }));
    }
    if translation {
        for line in &group.translation {
            rows.extend(
                wrap(line, usize::from(width))
                    .into_iter()
                    .map(|row| Line::from(Span::styled(row, theme.detail())).alignment(align)),
            );
        }
    }
    rows
}

pub fn placeholder(
    frame: &mut Frame,
    area: Rect,
    message: &'static str,
    theme: Theme,
    align: Alignment,
) {
    let line = Line::from(Span::styled(message, theme.detail())).alignment(align);
    frame.render_widget(line, Rect::new(area.x, area.y + (area.height - 1) / 2, area.width, 1));
}

pub fn draw(
    frame: &mut Frame,
    area: Option<Rect>,
    lyrics: Option<(&Timeline, Option<Cursor>)>,
    theme: Theme,
    translation: bool,
    align: Alignment,
) {
    let (Some(area), Some((timeline, cursor))) = (area, lyrics) else { return };
    if area.is_empty() {
        return;
    }
    let middle = area.y + (area.height - 1) / 2;
    let current = cursor.map(|c| c.group);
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
        let progress = cursor.filter(|c| c.group == i);
        let lines = rows(group, area.width, progress, theme, translation, align);
        if progress.is_some() {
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
        let lines = rows(group, area.width, None, theme, translation, align);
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
    use std::time::Duration;
    fn at(t: &Timeline, index: usize) -> Option<Cursor> {
        t.cursor(Some(Duration::from_millis(t.groups()[index].at as u64)), 0)
    }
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
                        Some((timeline, at(timeline, current))),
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
    fn lyric_margins_stay_clear_as_highlighting_advances() {
        let t = lyrics::parse("[0:00]a<0:01>b\n[0:02]end", Some("[0:00]译")).unwrap();
        let mut term = Terminal::new(TestBackend::new(8, 9)).unwrap();
        for sec in 0..=2 {
            let cursor = t.cursor(Some(Duration::from_secs(sec)), 0);
            let frame = term
                .draw(|f| {
                    draw(
                        f,
                        Some(f.area()),
                        Some((&t, cursor)),
                        Theme::new(5),
                        true,
                        Alignment::Left,
                    )
                })
                .unwrap();
            for row in frame.buffer.content.chunks(8) {
                assert_eq!(row[7], ratatui::buffer::Cell::EMPTY);
            }
        }
    }

    #[test]
    fn cumulative_style_follows_wrapped_text_and_resets_on_the_next_group() {
        let t = lyrics::parse("[0:00]一二  三<0:01>四\n[0:02]end", Some("[0:00]text")).unwrap();
        let theme = Theme::new(5);
        let mut term = Terminal::new(TestBackend::new(4, 11)).unwrap();
        for ms in [0, 1000, 2000, 999] {
            let cursor = t.cursor(Some(Duration::from_millis(ms)), 0);
            let frame = term
                .draw(|f| draw(f, Some(f.area()), Some((&t, cursor)), theme, true, Alignment::Left))
                .unwrap();
            let cell = |symbol: &str| {
                frame.buffer.content.iter().find(|c| c.symbol() == symbol).unwrap().fg
            };
            let sung = theme.current().fg.unwrap();
            let normal = theme.text().fg.unwrap();
            assert_eq!(cell("三"), if ms < 2000 { sung } else { normal });
            assert_eq!(cell("四"), if ms == 1000 { sung } else { normal });
            assert_eq!(cell("t"), theme.detail().fg.unwrap());
            assert_eq!(cell("n"), if ms == 2000 { sung } else { normal });
        }
    }

    #[test]
    fn marks_inside_graphemes_keep_the_first_character_style() {
        for (text, cluster) in [("e<0:01>\u{301}x", "e\u{301}"), ("👩<0:01>‍🎤x", "👩‍🎤")]
        {
            let t = lyrics::parse(&format!("[0:00]{text}"), None).unwrap();
            let lines = rows(&t.groups()[0], 8, at(&t, 0), Theme::new(5), false, Alignment::Left);
            assert_eq!(lines[0].spans[0].content, cluster);
            assert_eq!(lines[0].spans[1].content, "x");
        }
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
                        Some((&t, index.and_then(|i| at(&t, i)))),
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
