//! Auto-dismissing notices, stacked at the top right of the page area.

use std::collections::VecDeque;
use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, Padding, Paragraph};

use crate::consts::{NOTICE_LIFETIME, NOTICE_MAX_SHOWN, NOTICE_MAX_WIDTH};
use crate::ui::theme::Theme;

#[derive(Debug, Default)]
pub struct Notices {
    /// Oldest first.
    shown: VecDeque<(String, Instant)>,
}

impl Notices {
    /// The oldest notice gives way once `NOTICE_MAX_SHOWN` are up.
    pub fn push(&mut self, text: String, now: Instant) {
        if self.shown.len() == NOTICE_MAX_SHOWN {
            self.shown.pop_front();
        }
        self.shown.push_back((text, now + NOTICE_LIFETIME));
    }

    /// Drops expired notices; true when any went.
    pub fn expire(&mut self, now: Instant) -> bool {
        let before = self.shown.len();
        self.shown.retain(|(_, until)| *until > now);
        self.shown.len() != before
    }

    /// Newest on top, inside `area`'s border; a long text is cut at the box edge.
    pub fn draw(&self, frame: &mut Frame, area: Rect, theme: Theme) {
        let mut y = area.y + 1;
        for (text, _) in self.shown.iter().rev() {
            let line = Line::from(text.as_str());
            let inner = u16::try_from(line.width()).unwrap_or(u16::MAX).saturating_add(2);
            let width = inner.saturating_add(2).min(NOTICE_MAX_WIDTH).min(area.width - 2);
            if y + 3 > area.bottom() - 1 {
                break;
            }
            let rect = Rect::new(area.right() - 1 - width, y, width, 3);
            let block = Block::bordered().border_style(theme.accent());
            frame.render_widget(Clear, rect);
            frame.render_widget(
                Paragraph::new(line).block(block.padding(Padding::horizontal(1))),
                rect,
            );
            y += 3;
        }
    }
}
