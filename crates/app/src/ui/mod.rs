//! Terminal UI: pages, the card beside them, notices.

mod chrome;
mod keys;
pub mod layout;
mod notice;
mod page;
pub mod strings;
mod theme;

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};

use crate::config::UiConfig;
use crate::ui::layout::TRACK_TABLE;
use crate::ui::layout::{CARD_WIDTH, MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};
use crate::ui::notice::Notices;
use crate::ui::page::Page;
use crate::ui::theme::Theme;

/// What a key did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ignored,
    Redraw,
    Quit,
}

/// What the pages show, owned elsewhere.
#[derive(Debug, Default)]
pub struct View {
    /// Library size, once the first index arrived.
    pub tracks: Option<usize>,
}

pub struct Ui {
    page: Page,
    theme: Theme,
    notices: Notices,
}

impl Ui {
    pub fn new(config: &UiConfig) -> Self {
        Self { page: Page::Play, theme: Theme::new(config.accent), notices: Notices::default() }
    }

    pub fn key(&mut self, key: KeyEvent) -> Outcome {
        let plain = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let (KeyEventKind::Press, KeyCode::Char(c), true) = (key.kind, key.code, plain) else {
            return Outcome::Ignored;
        };
        if c == keys::QUIT {
            return Outcome::Quit;
        }
        match Page::from_key(c) {
            Some(page) if page != self.page => {
                self.page = page;
                Outcome::Redraw
            }
            _ => Outcome::Ignored,
        }
    }

    pub fn notify(&mut self, text: String, now: Instant) {
        self.notices.push(text, now);
    }

    /// True when something changed on its own, e.g. a notice expired.
    pub fn tick(&mut self, now: Instant) -> bool {
        self.notices.expire(now)
    }

    pub fn draw(&self, frame: &mut Frame, view: &View) {
        let area = frame.area();
        if area.width < MIN_TERMINAL_WIDTH || area.height < MIN_TERMINAL_HEIGHT {
            chrome::too_small(frame, area, self.theme);
            return;
        }
        let page_area = if self.page == Page::Play {
            chrome::play(frame, area, self.page, self.theme)
        } else {
            let plan = layout::plan(area.width, &TRACK_TABLE, chrome::tabs_width());
            let page_area = if plan.card {
                let [card, rest] =
                    Layout::horizontal([Constraint::Length(CARD_WIDTH), Constraint::Fill(1)])
                        .areas(area);
                chrome::card(frame, card, self.theme);
                rest
            } else {
                area
            };
            let counts = match self.page {
                Page::Local => view.tracks.map(strings::track_count),
                _ => None,
            };
            chrome::page_box(frame, page_area, self.page, self.theme, counts);
            page_area
        };
        self.notices.draw(frame, page_area, self.theme);
    }
}
