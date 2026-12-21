//! The current track as the card and the Play page show it: cover, the track's details, the
//! progress bar, the playback controls and the volume.

use std::time::Duration;

use provider::AudioQuality;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::views::chrome;
use crate::views::keys::{Action, Keymap};
use crate::views::mouse::{self, Target, Targets};
use crate::views::theme::{GROUP_GAP, LABEL_GAP, SPACING, Theme};
use crate::views::{strings, text};
use ::queue::Repeat;
use playback::player::Phase;
use playback::session::Session;
use store::read::Details;

/// Title; artists with album.
const DETAIL_ROWS: u16 = 2;
/// Quality with source, the bar, and the times under it.
const PROGRESS_ROWS: u16 = 3;
const VOLUME_ROWS: u16 = 1;
/// Played part and the rest of a bar.
const FILLED: &str = "━";
const EMPTY: &str = "─";
/// A bar's cell under the pointer: blank, so the hover style's reversal fills it whole.
const MARK: &str = " ";
/// The controls by group: transport, then modes. Side by side when they fit, else stacked
/// with their columns lined up.
const GROUPS: [[Action; 3]; 2] = [
    [Action::Previous, Action::PlayPause, Action::Next],
    [Action::Shuffle, Action::Repeat, Action::Like],
];

/// How far playback is with the current track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Stopped,
    /// Chosen, not heard yet.
    Loading,
    Buffering,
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
    /// Playback goes on or is starting, so a click on play/pause pauses.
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
    /// Live, of what was just heard.
    pub bitrate: Option<u32>,
    pub provider: &'static str,
}

/// The live bitrate as the time row shows it: taken again whenever the shown second
/// changes, so the two refresh together.
#[derive(Debug, Default)]
pub struct LiveBitrate {
    second: Option<u64>,
    shown: Option<u32>,
}

impl LiveBitrate {
    /// Puts the bitrate sampled for `now`'s shown second in place of the live one.
    pub fn apply(&mut self, now: &mut Now) {
        let Some(track) = &mut now.track else { return };
        let second = track.position.map(|at| at.as_secs());
        // None means nothing of this track measured yet: a new track must not keep the last.
        if track.bitrate.is_none() || self.shown.is_none() || second != self.second {
            self.second = second;
            self.shown = track.bitrate;
        }
        track.bitrate = self.shown;
    }
}

impl Now {
    pub fn of(
        session: Option<&Session>,
        details: Option<&Details>,
        position: Option<Duration>,
    ) -> Self {
        let Some(session) = session else { return Self::default() };
        let player = session.player();
        let queue = player.queue();
        let track = queue.current().map(|pick| {
            let state = match player.phase() {
                Phase::Idle => State::Stopped,
                _ if player.is_running() && player.buffering() => State::Buffering,
                Phase::Loading => State::Loading,
                Phase::Loaded if !player.is_running() => State::Paused,
                Phase::Loaded => State::Playing,
            };
            let heard = player.heard_info();
            let stored = details.and_then(|details| details.info.as_ref());
            Track {
                details: details.cloned(),
                state,
                position,
                duration: heard
                    .and_then(|info| info.duration)
                    .or_else(|| stored.and_then(|info| info.duration)),
                quality: heard.and_then(|info| info.quality),
                bitrate: player.bitrate(),
                provider: strings::provider(provider::provider_name(
                    player.providers(),
                    &pick.track.provider,
                )),
            }
        });
        Self {
            playback: player.engine().is_some(),
            track,
            running: player.is_running(),
            shuffle: session.shuffle(),
            repeat: queue.repeat(),
            volume: session.volume(),
        }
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
        DETAIL_ROWS
            + SPACING
            + PROGRESS_ROWS
            + SPACING
            + self.control_rows(width)
            + SPACING
            + VOLUME_ROWS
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
        y += SPACING;
        row(frame, self.caption(area.width).centered(), y);
        let (bar_y, times_y) = (y + 1, y + 2);
        let track = self.now.track.as_ref();
        let (position, duration) = (track.and_then(|t| t.position), self.now.duration());
        let played = match (position, duration) {
            (Some(at), Some(of)) if !of.is_zero() => at.as_secs_f64() / of.as_secs_f64(),
            _ => 0.0,
        };
        let bar = Rect { y: bar_y, height: 1, ..area };
        // Without a position, as when stopped, there is nothing to seek.
        let seekable = position.is_some() && duration.is_some() && bar_y < area.bottom();
        let mark = targets.pointer_x(bar, Target::Seek).filter(|_| seekable);
        row(frame, self.bar(played, area.width, mark.map(|x| x - bar.x)), bar_y);
        if seekable {
            targets.add(bar, Target::Seek);
        }
        let preview = mark.zip(duration).map(|(x, of)| mouse::seek_to(of, mouse::share(bar, x)));
        let middle = match (preview, track.and_then(|t| t.bitrate)) {
            (Some(to), _) => Some(self.middle(strings::clock(to), self.theme.hover())),
            (None, Some(kbps)) => {
                Some(self.middle(strings::live_bitrate(kbps), self.theme.detail()))
            }
            (None, None) => None,
        };
        row(frame, self.times(position, duration, middle, area.width), times_y);
        y += PROGRESS_ROWS + SPACING;
        self.controls(frame, Rect { y, height: area.bottom().saturating_sub(y), ..area }, targets);
        y += self.control_rows(area.width) + SPACING;
        if self.now.playback && y < area.bottom() {
            self.volume(frame, Rect { y, height: 1, ..area }, targets);
        }
    }

    fn details(&self, width: u16) -> [Line<'static>; 2] {
        let fit = |text: &str| text::fit(text, width);
        let theme = self.theme;
        let Some(track) = &self.now.track else {
            let title = Line::styled(fit(strings::NOT_PLAYING), theme.title());
            return [title, Line::default()];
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
        [
            Line::styled(fit(&title), theme.title()),
            Line::styled(credits(&artists, &album, width), theme.text()),
        ]
    }

    /// The heard track's quality with its source, above the bar.
    fn caption(&self, width: u16) -> Line<'static> {
        let Some(track) = &self.now.track else {
            return Line::default();
        };
        let quality = match (track.state, &track.quality) {
            (State::Buffering, _) => Some(strings::BUFFERING.to_owned()),
            (State::Loading, _) => Some(strings::LOADING.to_owned()),
            (_, Some(quality)) => Some(strings::quality(quality)),
            (_, None) => None,
        };
        let caption: Vec<&str> = quality.as_deref().into_iter().chain([track.provider]).collect();
        Line::styled(text::fit(&caption.join(strings::SEPARATOR), width), self.theme.detail())
    }

    /// A bar `share` (`0.0..=1.0`) filled, its cell `mark` (counted from 0) under the pointer.
    fn bar(&self, share: f64, width: u16, mark: Option<u16>) -> Line<'static> {
        let filled = (share.clamp(0.0, 1.0) * f64::from(width)).round() as u16;
        let cell = |i: u16| match i {
            _ if Some(i) == mark => Span::styled(MARK, self.theme.hover()),
            _ if i < filled => Span::styled(FILLED, self.theme.meter()),
            _ => Span::styled(EMPTY, self.theme.meter_track()),
        };
        Line::from((0..width).map(cell).collect::<Vec<_>>())
    }

    /// `text` as the time row's middle item, padded like a label.
    fn middle(&self, text: String, style: Style) -> Line<'static> {
        let label = chrome::padded(vec![Span::raw(text)]);
        Line::from(label.spans.into_iter().map(|span| span.style(style)).collect::<Vec<_>>())
    }

    /// Position at the left, duration at the right; between them, centered, `middle` (the
    /// seek a click would make, else the live bitrate), when it fits with a blank each side.
    fn times(
        &self,
        position: Option<Duration>,
        duration: Option<Duration>,
        middle: Option<Line<'static>>,
        width: u16,
    ) -> Line<'static> {
        if self.now.track.is_none() {
            return Line::default();
        }
        let left = strings::clock(position.unwrap_or_default());
        let right = duration.map(strings::clock).unwrap_or_default();
        let width = usize::from(width);
        let (left_width, right_width) = (text::width(&left), text::width(&right));
        if let Some(label) = middle {
            let start = width.saturating_sub(label.width()) / 2;
            let end = start + label.width();
            if start > left_width && end < width.saturating_sub(right_width) {
                let mut spans = vec![
                    Span::styled(left, self.theme.text()),
                    Span::raw(" ".repeat(start - left_width)),
                ];
                spans.extend(label.spans);
                spans.push(Span::raw(" ".repeat(width - right_width - end)));
                spans.push(Span::styled(right, self.theme.text()));
                return Line::from(spans);
            }
        }
        let gap = width.saturating_sub(left_width + right_width);
        let line = format!("{left}{}{right}", " ".repeat(gap.max(1)));
        Line::styled(text::fit(&line, u16::try_from(width).unwrap_or(u16::MAX)), self.theme.text())
    }

    /// `音量` and its bar, the level at the right; under the pointer, the level a click would
    /// set takes the level's place.
    fn volume(&self, frame: &mut Frame, area: Rect, targets: &mut Targets) {
        let label = format!("{} ", strings::VOLUME);
        let used = text::width(&label) + 1 + text::width(&strings::volume_level(1.0));
        let bar_width = u16::try_from(usize::from(area.width).saturating_sub(used)).unwrap_or(0);
        let x = area.x + u16::try_from(text::width(&label)).unwrap_or(0);
        let bar_area = Rect { x, width: bar_width, ..area };
        let mark = targets.pointer_x(bar_area, Target::Volume);
        let preview = mark.map(|x| mouse::volume_percent(mouse::share(bar_area, x)));
        let (level, style) = match preview {
            Some(percent) => (f32::from(percent) / 100.0, self.theme.hover()),
            None => (self.now.volume, self.theme.text()),
        };
        let bar = self.bar(f64::from(self.now.volume), bar_width, mark.map(|at| at - x));
        let mut spans = vec![Span::styled(label, self.theme.text())];
        spans.extend(bar.spans);
        spans.push(Span::raw(" "));
        spans.push(Span::styled(strings::volume_level(level), style));
        frame.render_widget(Line::from(spans), area);
        targets.add(bar_area, Target::Volume);
    }

    /// What a control says; one text in every state, which selection shows.
    fn label(&self, action: Action) -> &'static str {
        match action {
            Action::Previous => strings::PREVIOUS,
            Action::Next => strings::NEXT,
            Action::PlayPause => strings::PLAY,
            Action::Shuffle => strings::SHUFFLE,
            Action::Repeat => strings::repeat(self.now.repeat),
            _ => strings::FAVORITE,
        }
    }

    /// A control written as a tab label is, its key spelled by `key`.
    fn chip(&self, action: Action, key: impl FnOnce(String) -> Span<'static>) -> Line<'static> {
        let spelling =
            self.keys.and_then(|keys| keys.keys(action).first().map(ToString::to_string));
        chrome::label(spelling.map(key), self.label(action))
    }

    fn active(&self, action: Action) -> bool {
        match action {
            // On while a click would pause, so what is shown and what a click does agree.
            Action::PlayPause => self.now.running,
            Action::Shuffle => self.now.shuffle,
            Action::Repeat => self.now.repeat != Repeat::Off,
            Action::Like => self.now.favorite(),
            _ => false,
        }
    }

    /// Width of each control's cell, by group: its own when the groups sit side by side;
    /// stacked, the wider of the two in its column, so the columns line up.
    fn cells(&self, width: u16) -> ([[u16; 3]; 2], bool) {
        let own = GROUPS.map(|group| {
            group.map(|action| u16::try_from(self.chip(action, Span::raw).width()).unwrap_or(0))
        });
        if own.iter().map(group_width).sum::<u16>() + GROUP_GAP <= width {
            return (own, false);
        }
        let columns: [u16; 3] = std::array::from_fn(|i| own[0][i].max(own[1][i]));
        ([columns; 2], true)
    }

    fn control_rows(&self, width: u16) -> u16 {
        if self.cells(width).1 { 2 } else { 1 }
    }

    /// The controls, centered: one row when it fits, else transport over modes.
    fn controls(&self, frame: &mut Frame, area: Rect, targets: &mut Targets) {
        let (cells, stacked) = self.cells(area.width);
        let rows: &[&[usize]] = if stacked { &[&[0], &[1]] } else { &[&[0, 1]] };
        for (y, groups) in (area.y..area.bottom()).zip(rows) {
            let gaps = GROUP_GAP * u16::try_from(groups.len() - 1).unwrap_or(0);
            let total = groups.iter().map(|&g| group_width(&cells[g])).sum::<u16>() + gaps;
            let mut x = area.x + area.width.saturating_sub(total) / 2;
            for (n, &g) in groups.iter().enumerate() {
                if n > 0 {
                    x += GROUP_GAP;
                }
                for (i, (&action, &width)) in GROUPS[g].iter().zip(&cells[g]).enumerate() {
                    if i > 0 {
                        x += LABEL_GAP;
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
    }

    /// One control centered in `width` cells: selected when its mode is on, hovered under the
    /// pointer (bold when also on), else its key in the key color.
    fn control(&self, action: Action, width: u16, hovered: bool) -> Line<'static> {
        let theme = self.theme;
        let style = match (self.active(action), hovered) {
            (true, true) => Some(theme.selected_hover()),
            (true, false) => Some(theme.selected()),
            (false, true) => Some(theme.hover()),
            (false, false) => None,
        };
        let mut line = match style {
            Some(_) => self.chip(action, Span::raw),
            None => self.chip(action, |key| Span::styled(key, theme.key())),
        };
        let spare = usize::from(width).saturating_sub(line.width());
        line.spans.insert(0, Span::raw(" ".repeat(spare / 2)));
        line.spans.push(Span::raw(" ".repeat(spare - spare / 2)));
        line.style(style.unwrap_or_else(|| theme.text()))
    }
}

/// Artists, then the album, on one row; when too long the artists give way first, the
/// album keeping up to half the row.
fn credits(artists: &str, album: &str, width: u16) -> String {
    if artists.is_empty() || album.is_empty() {
        return text::fit(if album.is_empty() { artists } else { album }, width);
    }
    let whole = format!("{artists}{}{album}", strings::SEPARATOR);
    if text::width(&whole) <= usize::from(width) {
        return whole;
    }
    let album_room = u16::try_from(text::width(album)).unwrap_or(u16::MAX).min(width / 2);
    let separator = u16::try_from(text::width(strings::SEPARATOR)).unwrap_or(0);
    let artists_room = width.saturating_sub(album_room + separator);
    let (artists, album) = (text::fit(artists, artists_room), text::fit(album, album_room));
    format!("{artists}{}{album}", strings::SEPARATOR)
}

/// Cells one group of controls takes on a row.
fn group_width(cells: &[u16; 3]) -> u16 {
    let gaps = u16::try_from(cells.len() - 1).unwrap_or(0);
    cells.iter().sum::<u16>() + gaps * LABEL_GAP
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(now: &Now) -> Block<'_> {
        Block { now, keys: None, theme: Theme::new(4) }
    }

    #[test]
    fn play_is_on_while_a_click_would_pause() {
        let running = Now { running: true, ..Now::default() };
        assert!(block(&running).active(Action::PlayPause));
        assert!(!block(&Now::default()).active(Action::PlayPause));
    }

    #[test]
    fn credits_cut_the_artists_before_the_album() {
        assert_eq!(credits("A / B", "Album", 40), "A / B · Album");
        assert_eq!(credits("Artist One / Artist Two", "Album", 20), "Artist One … · Album");
        assert_eq!(credits("", "Album", 20), "Album");
    }

    #[test]
    fn stacked_controls_line_up_in_columns() {
        let now = Now::default();
        let block = block(&now);
        let (_, side_by_side) = block.cells(u16::MAX);
        assert!(!side_by_side);
        let (cells, stacked) = block.cells(20);
        assert!(stacked);
        assert_eq!(cells[0], cells[1]);
    }

    #[test]
    fn the_seek_preview_sits_centered_between_the_times_while_it_fits() {
        let now = Now { track: Some(track()), ..Now::default() };
        let block = block(&now);
        let (at, of) = (secs(5), secs(200));
        let to = || Some(block.middle(strings::clock(secs(135)), Style::new()));
        let line = block.times(Some(at), Some(of), to(), 20).to_string();
        assert_eq!(line, "0:05    2:15    3:20");
        let line = block.times(Some(at), Some(of), to(), 14).to_string();
        assert_eq!(line, "0:05      3:20");
    }

    #[test]
    fn the_live_bitrate_changes_with_the_shown_second_only() {
        let mut live = LiveBitrate::default();
        let mut shown = |at: u64, kbps: u32| {
            let track = Track { position: Some(secs(at)), bitrate: Some(kbps), ..track() };
            let mut now = Now { track: Some(track), ..Now::default() };
            live.apply(&mut now);
            now.track.unwrap().bitrate
        };
        assert_eq!(shown(1, 900), Some(900));
        assert_eq!(shown(1, 950), Some(900));
        assert_eq!(shown(2, 950), Some(950));
    }

    fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    fn track() -> Track {
        Track {
            details: None,
            state: State::Playing,
            position: None,
            duration: None,
            quality: None,
            bitrate: None,
            provider: "",
        }
    }
}
