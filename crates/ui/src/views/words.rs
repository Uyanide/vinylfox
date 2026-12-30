//! Timed phrases in the playback area shared by Play and the card.

use super::text::{wrap, wrap_with};
use super::{Command, LyricView, Now, Outcome, Target, Targets, View};
use super::{
    strings::lyrics as s,
    theme::{SPACING, Theme},
};
use lyrics::{Cursor, Group};
use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    text::{Line, Span},
};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;

const FOLLOW_DELAY: Duration = Duration::from_secs(3);

#[derive(Clone, Copy)]
struct Seek {
    item: queue::ItemId,
    duration: Duration,
    offset: i64,
}

impl Seek {
    fn of(view: &View) -> Option<Self> {
        let playback = view.playback.as_ref()?;
        if !playback.enabled || view.clock.at.is_none() {
            return None;
        }
        Some(Self {
            item: view.current_item()?,
            duration: Now::track_duration(playback, view.details)?,
            offset: view.lyric_state?.offset,
        })
    }

    fn target(self, group: &Group) -> Option<Outcome> {
        let at = group.start(self.offset, self.duration)?;
        Some(Outcome::Run(Command::SeekTo(self.item, at)))
    }
}

pub(super) fn step(view: &View, previous: bool) -> Option<Outcome> {
    let lyrics = view.lyrics?;
    let i = lyrics.timeline.neighbor(lyrics.cursor.map(|c| c.group), previous)?;
    Seek::of(view)?.target(&lyrics.timeline.groups()[i])
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity {
    item: queue::ItemId,
    revision: u64,
}

impl Identity {
    fn of(view: &View) -> Option<Self> {
        Some(Self { item: view.current_item()?, revision: view.lyrics?.revision })
    }
}

#[derive(Clone, Copy)]
struct Browse {
    seeks: u64,
    group: usize,
    row: usize,
    until: Instant,
}

#[derive(Default)]
pub(super) struct Viewport {
    shown: Option<Identity>,
    /// A wheel burst starts from the frame on screen and can outpace subsequent draws.
    anchor: Option<usize>,
    area: Rect,
    browse: Option<Browse>,
}

impl Viewport {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn follow(&mut self, view: &View, now: Instant) -> bool {
        if self.shown.is_some() && self.shown != Identity::of(view) {
            let browsing = self.browse.is_some();
            self.clear();
            return browsing;
        }
        !view.clock.seeking
            && self.browse.take_if(|b| b.seeks != view.clock.seeks || now >= b.until).is_some()
    }

    pub fn click(&self, view: &View, i: usize) -> Option<Outcome> {
        if self.shown? != Identity::of(view)? {
            return None;
        }
        Seek::of(view)?.target(view.lyrics?.timeline.groups().get(i)?)
    }

    pub fn scroll(&mut self, view: &View, up: bool, now: Instant) -> Outcome {
        let Some(lyrics) = view.lyrics else { return Outcome::Ignored };
        if self.shown.is_none() || self.shown != Identity::of(view) {
            return Outcome::Ignored;
        }
        let from = self.browse.map(|b| b.group).or(self.anchor);
        let row = self.browse.map_or(0, |b| b.row);
        let last = |i: usize| {
            let g = &lyrics.timeline.groups()[i];
            let translations = g.translation.iter().filter(|_| view.config.ui.lyrics_translation);
            g.lines
                .iter()
                .chain(translations)
                .map(|s| wrap(s, usize::from(self.area.width)).len())
                .sum::<usize>()
                .saturating_sub(usize::from(self.area.height))
        };
        let next = match from {
            Some(i) if up && row > 0 => Some((i, row - 1)),
            Some(i) if !up && row < last(i) => Some((i, row + 1)),
            _ => lyrics.timeline.neighbor(from, up).map(|i| (i, if up { last(i) } else { 0 })),
        };
        let until = now + FOLLOW_DELAY;
        if let Some((group, row)) = next {
            self.browse = Some(Browse { seeks: view.clock.seeks, group, row, until });
        } else if let Some(b) = &mut self.browse {
            b.until = until;
        }
        Outcome::Redraw
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        view: &View,
        theme: Theme,
        align: Alignment,
        targets: &mut Targets,
    ) {
        let Some(lyrics) = view.lyrics else { return };
        if area.is_empty() {
            return;
        }
        let id = Identity::of(view);
        if self.shown != id {
            self.browse = None;
        }
        self.shown = id;
        self.anchor = lyrics.cursor.map(|c| c.group);
        self.area = area;
        targets.add(area, Target::Lyrics);
        let panel = Panel {
            theme,
            align,
            translation: view.config.ui.lyrics_translation,
            seek: Seek::of(view),
        };
        panel.paint(frame, area, lyrics, &mut self.browse, targets);
    }
}

struct Panel {
    theme: Theme,
    align: Alignment,
    translation: bool,
    seek: Option<Seek>,
}

fn rows(
    group: &Group,
    width: u16,
    cursor: Option<Cursor>,
    theme: Theme,
    translation: bool,
) -> Vec<Line<'_>> {
    // A line style also paints the margins, which would mask the spectrum there.
    let mut rows = Vec::new();
    for (i, line) in group.lines.iter().enumerate() {
        let end = cursor.map_or(0, |c| group.highlighted(i, c));
        rows.extend(wrap_with(line, usize::from(width), |start, row| {
            let sung = end.saturating_sub(start);
            if sung == 0 {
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
            }
        }));
    }
    if translation {
        for line in &group.translation {
            rows.extend(
                wrap(line, usize::from(width))
                    .into_iter()
                    .map(|row| Line::from(Span::styled(row, theme.detail()))),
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

impl Panel {
    fn paint(
        &self,
        frame: &mut Frame,
        area: Rect,
        lyrics: LyricView,
        browse: &mut Option<Browse>,
        targets: &mut Targets,
    ) {
        let groups = lyrics.timeline.groups();
        let current = browse.map(|b| b.group).or_else(|| lyrics.cursor.map(|c| c.group));
        let middle = area.y + (area.height - 1) / 2;
        let gap = current.is_none_or(|i| groups[i].lines.is_empty());
        if gap {
            placeholder(frame, area, s::INTERLUDE, self.theme, self.align);
        }
        let lines = |i: usize| {
            rows(
                &groups[i],
                area.width,
                lyrics.cursor.filter(|c| c.group == i),
                self.theme,
                self.translation,
            )
        };
        let mut paint = |i: usize, y, lines: &mut [Line<'_>]| {
            let row = |n: usize, line: &Line<'_>| {
                let width = u16::try_from(line.width()).unwrap_or(u16::MAX).min(area.width);
                let indent = match self.align {
                    Alignment::Center => (area.width - width) / 2,
                    Alignment::Right => area.width - width,
                    Alignment::Left => 0,
                };
                Rect::new(area.x + indent, y + n as u16, width, 1)
            };
            let mut hover = false;
            if self.seek.and_then(|seek| seek.target(&groups[i])).is_some() {
                for (n, line) in lines.iter().enumerate() {
                    let rect = row(n, line);
                    targets.add(rect, Target::Phrase(i));
                    hover |= targets.hovered(rect);
                }
            }
            for (n, line) in lines.iter_mut().enumerate() {
                if hover {
                    for span in &mut line.spans {
                        span.style = span.style.patch(self.theme.lyric_hover());
                    }
                }
                frame.render_widget(&*line, row(n, line));
            }
        };
        let mut top = middle;
        let mut y = if gap { middle + 1 + SPACING } else { middle };
        for (i, group) in groups.iter().enumerate().skip(current.unwrap_or(0)) {
            if y >= area.bottom() {
                break;
            }
            if group.lines.is_empty() {
                continue;
            }
            let mut lines = lines(i);
            let mut start = 0;
            if current == Some(i) {
                let height = lines.len().min(usize::from(area.height));
                top = middle.min(area.bottom() - height as u16);
                y = top;
                if let Some(b) = browse {
                    b.row = b.row.min(lines.len() - height);
                    start = b.row;
                }
            }
            let count = (lines.len() - start).min(usize::from(area.bottom() - y));
            paint(i, y, &mut lines[start..start + count]);
            y = (y + count as u16).saturating_add(SPACING);
        }
        // A preview can end mid-phrase, but a trailing translation alone loses its context.
        let mut y = top;
        for i in (0..current.unwrap_or(0)).rev() {
            if y <= area.y + SPACING {
                break;
            }
            if groups[i].lines.is_empty() {
                continue;
            }
            y -= SPACING;
            let mut lines = lines(i);
            if lines.len() > usize::from(y - area.y) {
                break;
            }
            y -= lines.len() as u16;
            paint(i, y, &mut lines);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyrics::Timeline;
    fn draw(
        frame: &mut Frame,
        lyrics: (&Timeline, Option<Cursor>),
        theme: Theme,
        translation: bool,
        align: Alignment,
    ) {
        let (timeline, cursor) = lyrics;
        Panel { theme, translation, align, seek: None }.paint(
            frame,
            frame.area(),
            LyricView { timeline, cursor, revision: 1 },
            &mut None,
            &mut Targets::default(),
        );
    }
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
                        (timeline, at(timeline, current)),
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
            let frame =
                term.draw(|f| draw(f, (&t, cursor), Theme::new(5), true, Alignment::Left)).unwrap();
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
            let frame = term.draw(|f| draw(f, (&t, cursor), theme, true, Alignment::Left)).unwrap();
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
            let lines = rows(&t.groups()[0], 8, at(&t, 0), Theme::new(5), false);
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
                        (&t, index.and_then(|i| at(&t, i))),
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
