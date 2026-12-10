//! The current track as the card and the Play page show it: cover, the track's details, the
//! progress bar, the playback controls and the volume.

use std::time::Duration;

use provider::AudioQuality;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::nowplaying::Details;
use crate::player::Phase;
use crate::queue::Repeat;
use crate::session::Session;
use crate::ui::keys::{Action, Keymap};
use crate::ui::mouse::{Target, Targets};
use crate::ui::theme::Theme;
use crate::ui::{strings, text};

/// Title, artists, album, quality with source.
const DETAIL_ROWS: u16 = 4;
/// The bar and the times under it.
const PROGRESS_ROWS: u16 = 2;
/// Played part and the rest of a bar.
const FILLED: &str = "━";
const EMPTY: &str = "─";
/// Cells between two controls, and between the transport and the mode groups.
const CONTROL_GAP: u16 = 1;
const GROUP_GAP: u16 = 3;
/// Controls in their two groups: transport, then modes.
const CONTROLS: [Action; 6] = [
    Action::Previous,
    Action::PlayPause,
    Action::Next,
    Action::Shuffle,
    Action::Repeat,
    Action::Like,
];

/// How far playback is with the current track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Stopped,
    /// Chosen, not heard yet.
    Loading,
    Playing,
    Paused,
}

/// What is shown of the current track and the playback settings.
#[derive(Debug, Default)]
pub struct Now {
    /// False when playback could not start: the controls then act on nothing.
    pub playback: bool,
    /// `None` with nothing current.
    pub track: Option<Track>,
    /// A click on play/pause pauses.
    pub running: bool,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub volume: f32,
}

#[derive(Debug)]
pub struct Track {
    /// `None` until the store answered.
    pub details: Option<Details>,
    pub state: State,
    pub position: Option<Duration>,
    pub duration: Option<Duration>,
    /// Measured once heard.
    pub quality: Option<AudioQuality>,
    pub bitrate: Option<u32>,
    pub provider: String,
}

impl Now {
    pub fn of(session: Option<&Session>, details: Option<&Details>) -> Self {
        let Some(session) = session else { return Self::default() };
        let player = session.player();
        let queue = player.queue();
        let track = queue.current().map(|pick| {
            let engine = player.engine();
            let state = match player.phase() {
                Phase::Idle => State::Stopped,
                Phase::Loading => State::Loading,
                Phase::Loaded if engine.is_paused() => State::Paused,
                Phase::Loaded => State::Playing,
            };
            let heard = player.heard_info();
            let stored = details.and_then(|details| details.info.as_ref());
            Track {
                details: details.cloned(),
                state,
                position: player.position(),
                duration: heard
                    .and_then(|info| info.duration)
                    .or_else(|| stored.and_then(|info| info.duration)),
                quality: heard.and_then(|info| info.quality),
                bitrate: player.bitrate(),
                provider: strings::provider(&pick.track.provider),
            }
        });
        Self {
            playback: true,
            track,
            running: player.is_running(),
            shuffle: queue.shuffle(),
            repeat: queue.repeat(),
            volume: session.volume(),
        }
    }

    pub fn state(&self) -> State {
        self.track.as_ref().map_or(State::Stopped, |track| track.state)
    }

    pub fn duration(&self) -> Option<Duration> {
        self.track.as_ref().and_then(|track| track.duration)
    }

    fn favorite(&self) -> bool {
        let details = self.track.as_ref().and_then(|track| track.details.as_ref());
        details.is_some_and(|details| details.favorite)
    }
}

/// Draws the track's details, progress, controls and volume; the cover goes above them.
pub struct Block<'a> {
    pub now: &'a Now,
    /// Controls show their first key when given.
    pub keys: Option<&'a Keymap>,
    pub theme: Theme,
}

impl Block<'_> {
    /// Rows the block takes at `width`.
    pub fn rows(&self, width: u16) -> u16 {
        DETAIL_ROWS + 1 + PROGRESS_ROWS + 1 + self.control_rows(width) + 1 + 1
    }

    /// Draws from `area`'s top; elements that act on a click go to `targets`.
    pub fn draw(&self, frame: &mut Frame, area: Rect, targets: &mut Targets) {
        let mut y = area.y;
        let row = |frame: &mut Frame, line: Line<'_>, y: u16| {
            if y < area.bottom() {
                frame.render_widget(line, Rect { y, height: 1, ..area });
            }
        };
        for line in self.details(area.width) {
            row(frame, line.centered(), y);
            y += 1;
        }
        y += 1;
        let track = self.now.track.as_ref();
        let (position, duration) = (track.and_then(|t| t.position), self.now.duration());
        let played = match (position, duration) {
            (Some(at), Some(of)) if !of.is_zero() => at.as_secs_f64() / of.as_secs_f64(),
            _ => 0.0,
        };
        let bar = Rect { y, height: 1, ..area };
        row(frame, self.bar(played, area.width), y);
        // Without a position, as when stopped, there is nothing to seek.
        if position.is_some() && duration.is_some() && y < area.bottom() {
            targets.add(bar, Target::Seek);
        }
        row(frame, self.times(position, duration, area.width), y + 1);
        y += PROGRESS_ROWS + 1;
        self.controls(frame, Rect { y, height: area.bottom().saturating_sub(y), ..area }, targets);
        y += self.control_rows(area.width) + 1;
        if self.now.playback && y < area.bottom() {
            self.volume(frame, Rect { y, height: 1, ..area }, targets);
        }
    }

    fn details(&self, width: u16) -> [Line<'static>; 4] {
        let fit = |text: &str| text::fit(text, width);
        let theme = self.theme;
        let Some(track) = &self.now.track else {
            let title = Line::styled(fit(strings::NOT_PLAYING), theme.title());
            return [title, Line::default(), Line::default(), Line::default()];
        };
        let (title, artists, album) = match track.details.as_ref().map(|d| d.info.as_ref()) {
            None => (String::new(), String::new(), String::new()),
            Some(None) => (strings::UNKNOWN_TRACK.to_owned(), String::new(), String::new()),
            Some(Some(info)) => (
                info.title.clone().unwrap_or_else(|| strings::UNKNOWN_TRACK.to_owned()),
                info.artists.join(strings::ARTIST_JOINER),
                info.album.clone().unwrap_or_default(),
            ),
        };
        let quality = match (track.state, &track.quality) {
            (State::Loading, _) => Some(strings::LOADING.to_owned()),
            (_, Some(quality)) => Some(strings::quality(quality, track.bitrate)),
            (_, None) => None,
        };
        let caption: Vec<String> = quality.into_iter().chain([track.provider.clone()]).collect();
        [
            Line::styled(fit(&title), theme.title()),
            Line::styled(fit(&artists), theme.text()),
            Line::styled(fit(&album), theme.text()),
            Line::styled(fit(&caption.join(strings::SEPARATOR)), theme.text()),
        ]
    }

    /// A bar `share` (`0.0..=1.0`) filled.
    fn bar(&self, share: f64, width: u16) -> Line<'static> {
        let filled = (share.clamp(0.0, 1.0) * f64::from(width)).round() as usize;
        let rest = usize::from(width) - filled;
        Line::from(vec![
            Span::styled(FILLED.repeat(filled), self.theme.meter()),
            Span::styled(EMPTY.repeat(rest), self.theme.meter_track()),
        ])
    }

    /// Position at the left, duration at the right.
    fn times(
        &self,
        position: Option<Duration>,
        duration: Option<Duration>,
        width: u16,
    ) -> Line<'static> {
        if self.now.track.is_none() {
            return Line::default();
        }
        let left = strings::clock(position.unwrap_or_default());
        let right = duration.map(strings::clock).unwrap_or_default();
        let gap = usize::from(width).saturating_sub(text::width(&left) + text::width(&right));
        let line = format!("{left}{}{right}", " ".repeat(gap.max(1)));
        Line::styled(text::fit(&line, width), self.theme.text())
    }

    /// `音量` and its bar, the level at the right.
    fn volume(&self, frame: &mut Frame, area: Rect, targets: &mut Targets) {
        let label = format!("{} ", strings::VOLUME);
        let level = format!(" {:>3}", (self.now.volume * 100.0).round() as u32);
        let used = text::width(&label) + text::width(&level);
        let bar_width = u16::try_from(usize::from(area.width).saturating_sub(used)).unwrap_or(0);
        let bar = self.bar(f64::from(self.now.volume), bar_width);
        let mut spans = vec![Span::styled(label.clone(), self.theme.text())];
        spans.extend(bar.spans);
        spans.push(Span::styled(level, self.theme.text()));
        frame.render_widget(Line::from(spans), area);
        let x = area.x + u16::try_from(text::width(&label)).unwrap_or(0);
        targets.add(Rect { x, width: bar_width, ..area }, Target::Volume);
    }

    /// Text of a control, padded like a tab label.
    fn chip(&self, action: Action) -> String {
        let label = match action {
            Action::Previous => strings::PREVIOUS,
            Action::Next => strings::NEXT,
            Action::PlayPause if self.now.running => strings::PAUSE,
            Action::PlayPause => strings::PLAY,
            Action::Shuffle => strings::SHUFFLE,
            Action::Repeat => strings::repeat(self.now.repeat),
            _ => strings::FAVORITE,
        };
        match self.key(action) {
            Some(key) => format!(" {key} {label} "),
            None => format!(" {label} "),
        }
    }

    fn key(&self, action: Action) -> Option<String> {
        self.keys?.keys(action).first().map(ToString::to_string)
    }

    fn active(&self, action: Action) -> bool {
        match action {
            Action::Shuffle => self.now.shuffle,
            Action::Repeat => self.now.repeat != Repeat::Off,
            Action::Like => self.now.favorite(),
            _ => false,
        }
    }

    /// Width of each control's cell: its own on one row; on two rows, the wider of the
    /// two in its column, so the columns line up.
    fn cells(&self, width: u16) -> (Vec<u16>, u16) {
        let own: Vec<u16> = CONTROLS
            .iter()
            .map(|&action| u16::try_from(text::width(&self.chip(action))).unwrap_or(u16::MAX))
            .collect();
        let one_row = own.iter().sum::<u16>() + 4 * CONTROL_GAP + GROUP_GAP;
        if one_row <= width {
            return (own, 1);
        }
        let columns: Vec<u16> = (0..3).map(|i| own[i].max(own[i + 3])).collect();
        (columns.iter().chain(&columns).copied().collect(), 2)
    }

    fn control_rows(&self, width: u16) -> u16 {
        self.cells(width).1
    }

    /// The controls, centered: one row when it fits, else transport over modes.
    fn controls(&self, frame: &mut Frame, area: Rect, targets: &mut Targets) {
        let (cells, rows) = self.cells(area.width);
        let per_row = CONTROLS.len() / usize::from(rows);
        for (row, actions) in CONTROLS.chunks(per_row).enumerate() {
            let y = area.y + u16::try_from(row).unwrap_or(0);
            if y >= area.bottom() {
                return;
            }
            let widths = &cells[row * per_row..(row + 1) * per_row];
            let gaps: u16 =
                (1..per_row).map(|i| if i == 3 { GROUP_GAP } else { CONTROL_GAP }).sum();
            let total = widths.iter().sum::<u16>() + gaps;
            let mut x = area.x + area.width.saturating_sub(total) / 2;
            for (i, (&action, &width)) in actions.iter().zip(widths).enumerate() {
                if i > 0 {
                    x += if i == 3 { GROUP_GAP } else { CONTROL_GAP };
                }
                let cell = Rect::new(x, y, width.min(area.right().saturating_sub(x)), 1);
                let hovered = self.now.playback && targets.hovered(cell);
                frame.render_widget(self.control(action, width, hovered), cell);
                if self.now.playback {
                    targets.add(cell, Target::Action(action));
                }
                x += width;
            }
        }
    }

    /// One control centered in `width` cells: selected when its mode is on, reversed under
    /// the pointer, else its key in the key color.
    fn control(&self, action: Action, width: u16, hovered: bool) -> Line<'static> {
        let chip = self.chip(action);
        let spare = usize::from(width).saturating_sub(text::width(&chip));
        let (left, right) = (" ".repeat(spare / 2), " ".repeat(spare - spare / 2));
        let theme = self.theme;
        if self.active(action) || hovered {
            let style = if self.active(action) { theme.selected() } else { theme.hover() };
            return Line::styled(format!("{left}{chip}{right}"), style);
        }
        let mut spans = vec![Span::raw(format!("{left} "))];
        let label = match self.key(action) {
            Some(key) => {
                let rest = chip[key.len() + 1..].to_owned();
                spans.push(Span::styled(key, theme.key()));
                rest
            }
            None => chip[1..].to_owned(),
        };
        spans.push(Span::raw(format!("{label}{right}")));
        Line::from(spans).style(theme.text())
    }
}
