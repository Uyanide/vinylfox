//! The current track as the card and the Play page show it: cover, title, artists, album,
//! progress with times, then status as text.

use std::time::Duration;

use provider::AudioQuality;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::nowplaying::Details;
use crate::player::Phase;
use crate::queue::Repeat;
use crate::session::Session;
use crate::ui::theme::Theme;
use crate::ui::{cover, strings, text};

/// Rows under the cover: title, artists, album, blank, bar, times, blank, four status lines.
pub const INFO_ROWS: u16 = 11;
/// A cover shorter than this reads as noise, not as a picture, and is left out.
const MIN_COVER_ROWS: u16 = 3;
/// Played part and the rest of the progress bar.
const PLAYED: &str = "━";
const UNPLAYED: &str = "─";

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
    /// `None` with nothing current.
    pub track: Option<Track>,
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
            let bitrate = if state == State::Playing || state == State::Paused {
                engine.position().and_then(|position| position.bitrate_kbps)
            } else {
                None
            };
            Track {
                details: details.cloned(),
                state,
                position: player.position(),
                duration: heard
                    .and_then(|info| info.duration)
                    .or_else(|| stored.and_then(|info| info.duration)),
                quality: heard.and_then(|info| info.quality),
                bitrate,
                provider: strings::provider(&pick.track.provider),
            }
        });
        Self { track, shuffle: queue.shuffle(), repeat: queue.repeat(), volume: session.volume() }
    }

    pub fn state(&self) -> State {
        self.track.as_ref().map_or(State::Stopped, |track| track.state)
    }
}

/// Draws `now` into `area` from the top; returns the rows left below it.
pub fn draw(frame: &mut Frame, area: Rect, now: &Now, theme: Theme) -> Rect {
    let mut y = area.y;
    let cover_rows = (area.width / 2).min(area.height.saturating_sub(INFO_ROWS + 1));
    if cover_rows >= MIN_COVER_ROWS {
        let width = cover_rows * 2;
        let x = area.x + (area.width - width) / 2;
        cover::placeholder(frame, Rect::new(x, y, width, cover_rows), theme);
        y += cover_rows + 1;
    }
    for line in lines(now, area.width, theme) {
        if y >= area.bottom() {
            return Rect { y: area.bottom(), height: 0, ..area };
        }
        frame.render_widget(line, Rect::new(area.x, y, area.width, 1));
        y += 1;
    }
    Rect { y, height: area.bottom() - y, ..area }
}

fn lines(now: &Now, width: u16, theme: Theme) -> Vec<Line<'static>> {
    let fit = |text: &str| text::fit(text, width);
    let mut lines = Vec::with_capacity(usize::from(INFO_ROWS));
    match &now.track {
        None => {
            lines.push(Line::styled(fit(strings::NOT_PLAYING), theme.title()));
            lines.extend([Line::default(), Line::default(), Line::default()]);
            lines.push(progress(None, None, width, theme));
            lines.push(Line::default());
        }
        Some(track) => {
            let info = track.details.as_ref().map(|details| details.info.as_ref());
            let (title, artists, album) = match info {
                None => (String::new(), String::new(), String::new()),
                Some(None) => (strings::UNKNOWN_TRACK.to_owned(), String::new(), String::new()),
                Some(Some(info)) => (
                    info.title.clone().unwrap_or_default(),
                    info.artists.join(strings::ARTIST_JOINER),
                    info.album.clone().unwrap_or_default(),
                ),
            };
            lines.push(Line::styled(fit(&title), theme.title()));
            lines.push(Line::styled(fit(&artists), theme.text()));
            lines.push(Line::styled(fit(&album), theme.text()));
            lines.push(Line::default());
            lines.push(progress(track.position, track.duration, width, theme));
            lines.push(times(track.position, track.duration, width, theme));
        }
    }
    lines.push(Line::default());
    lines.extend(status(now).into_iter().map(|text| Line::styled(fit(&text), theme.text())));
    lines
}

/// The bar, played part first; all unplayed without a known duration.
fn progress(
    position: Option<Duration>,
    duration: Option<Duration>,
    width: u16,
    theme: Theme,
) -> Line<'static> {
    let played = match (position, duration) {
        (Some(position), Some(duration)) if !duration.is_zero() => {
            let share = (position.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0);
            (share * f64::from(width)).round() as usize
        }
        _ => 0,
    };
    let rest = usize::from(width) - played;
    Line::from(vec![
        Span::styled(PLAYED.repeat(played), theme.meter()),
        Span::styled(UNPLAYED.repeat(rest), theme.meter_track()),
    ])
}

/// Position at the left, duration at the right.
fn times(
    position: Option<Duration>,
    duration: Option<Duration>,
    width: u16,
    theme: Theme,
) -> Line<'static> {
    let left = strings::clock(position.unwrap_or_default());
    let right = duration.map(strings::clock).unwrap_or_default();
    let used = text::width(&left) + text::width(&right);
    let gap = usize::from(width).saturating_sub(used).max(1);
    Line::styled(text::fit(&format!("{left}{}{right}", " ".repeat(gap)), width), theme.text())
}

/// Playing state and favorite; shuffle and repeat; volume; quality and source.
fn status(now: &Now) -> [String; 4] {
    let join = |items: Vec<String>| items.join(strings::SEPARATOR);
    let mut first = vec![strings::state(now.state()).to_owned()];
    let mut last = Vec::new();
    if let Some(track) = &now.track {
        if track.details.as_ref().is_some_and(|details| details.favorite) {
            first.push(strings::FAVORITE.to_owned());
        }
        if let Some(quality) = &track.quality {
            last.push(strings::quality(quality, track.bitrate));
        }
        last.push(track.provider.clone());
    }
    let mut order = Vec::new();
    if now.shuffle {
        order.push(strings::SHUFFLE.to_owned());
    }
    order.push(strings::repeat(now.repeat).to_owned());
    [join(first), join(order), strings::volume(now.volume), join(last)]
}
