//! Auto-dismissing notices, stacked at the top right of the page area.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Block, Padding, Paragraph};

use crate::views::chrome;
use crate::views::mouse::Targets;
use crate::views::theme::{POPUP_PADDING, Theme};
use playback::player::Notice;

const NOTICE_LIFETIME: Duration = Duration::from_secs(4);
/// The oldest notice gives way to a new one beyond this.
const NOTICE_MAX_SHOWN: usize = 3;
const NOTICE_MAX_WIDTH: u16 = 48;

/// Whether a notice tells what happened as asked, or something the user may need to act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Done as asked: a scan started or ended, a playlist saved.
    Plain,
    /// Refused, failed, or gone wrong on its own.
    Attention,
}

impl Tone {
    /// Every player notice reports something gone wrong; matched in full, so a new kind
    /// gets its own decision.
    pub fn of(notice: &Notice) -> Self {
        match notice {
            Notice::Unplayable { .. }
            | Notice::PersonalizationDisabled { .. }
            | Notice::StationUnavailable
            | Notice::SignInRequired { .. }
            | Notice::Unreachable
            | Notice::NothingPlayable
            | Notice::DeviceMissing { .. }
            | Notice::DeviceLost { .. } => Self::Attention,
        }
    }
}

#[derive(Debug, Default)]
pub struct Notices {
    /// Oldest first.
    offset: Option<String>,
    shown: VecDeque<(String, Tone, Instant)>,
}

impl Notices {
    pub fn offset(&mut self, ms: i64, now: Instant) {
        let text = super::strings::lyrics::offset(ms);
        if let Some(old) = self.offset.replace(text.clone()) {
            self.shown.retain(|(s, _, _)| s != &old);
        }
        self.push(text, Tone::Plain, now);
    }

    /// The oldest notice gives way once `NOTICE_MAX_SHOWN` are up; a repeat of a shown notice
    /// replaces it as the newest.
    pub fn push(&mut self, text: String, tone: Tone, now: Instant) {
        // Requests failing together would otherwise fill the stack with one text.
        self.shown.retain(|(shown, was, _)| *shown != text || *was != tone);
        if self.shown.len() == NOTICE_MAX_SHOWN {
            self.shown.pop_front();
        }
        self.shown.push_back((text, tone, now + NOTICE_LIFETIME));
    }

    /// Drops expired notices; true when any went.
    pub fn expire(&mut self, now: Instant) -> bool {
        let before = self.shown.len();
        self.shown.retain(|(_, _, until)| *until > now);
        self.shown.len() != before
    }

    /// Newest on top, inside `area`'s border; a long text is cut at the box edge.
    pub fn draw(&self, frame: &mut Frame, area: Rect, theme: Theme, targets: &mut Targets) {
        // One text line between two borders.
        const HEIGHT: u16 = 3;
        let inside = area.inner(Margin::new(1, 1));
        let mut y = inside.y;
        for (text, tone, _) in self.shown.iter().rev() {
            if y + HEIGHT > inside.bottom() {
                break;
            }
            let line = Line::from(text.as_str()).style(theme.text());
            let text_width = u16::try_from(line.width()).unwrap_or(u16::MAX);
            let width = text_width
                .saturating_add(2 * POPUP_PADDING + 2)
                .min(NOTICE_MAX_WIDTH)
                .min(inside.width);
            let rect = Rect::new(inside.right() - width, y, width, HEIGHT);
            // The text stays plain: yellow text reads poorly on light terminal themes.
            let border = match tone {
                Tone::Plain => theme.popup_border(),
                Tone::Attention => theme.attention(),
            };
            let block =
                Block::bordered().border_style(border).padding(Padding::horizontal(POPUP_PADDING));
            chrome::clear_window(frame, rect, targets);
            frame.render_widget(Paragraph::new(line).block(block), rect);
            y += HEIGHT;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repeat_replaces_its_earlier_copy() {
        let now = Instant::now();
        let mut notices = Notices::default();
        notices.push("other".into(), Tone::Plain, now);
        for _ in 0..NOTICE_MAX_SHOWN {
            notices.push("failed".into(), Tone::Attention, now);
        }
        let texts: Vec<_> = notices.shown.iter().map(|(text, ..)| text.as_str()).collect();
        assert_eq!(texts, ["other", "failed"]);
    }
}
