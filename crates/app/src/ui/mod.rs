//! Terminal UI: pages, the card beside them, notices.

mod chrome;
mod help;
mod input;
mod key;
pub mod keys;
pub mod layout;
mod notice;
mod page;
pub mod strings;
mod theme;

use std::path::{Path, PathBuf};
use std::time::Instant;

use crossterm::event::{KeyEvent, KeyEventKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};

use crate::action::{Command, Playback};
use crate::config::UiConfig;
use crate::ui::help::Help;
use crate::ui::key::Key;
use crate::ui::keys::{Action, Keymap, Scope};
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
    Run(Command),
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
    keymap: Keymap,
    notices: Notices,
    /// The open overlay; while it is, only its keys and `Esc` act.
    help: Option<Help>,
    config_file: PathBuf,
}

impl Ui {
    pub fn new(config: &UiConfig, keymap: Keymap, config_file: &Path) -> Self {
        Self {
            page: Page::Play,
            theme: Theme::new(config.accent),
            keymap,
            notices: Notices::default(),
            help: None,
            config_file: config_file.to_owned(),
        }
    }

    pub fn key(&mut self, event: KeyEvent, now: Instant) -> Outcome {
        let key = match (event.kind, Key::from_event(event)) {
            (KeyEventKind::Press, Some(key)) => key,
            _ => return Outcome::Ignored,
        };
        if let Some(help) = &mut self.help {
            return match help.key(key, self.page, &self.keymap) {
                help::Outcome::Close => {
                    self.help = None;
                    Outcome::Redraw
                }
                help::Outcome::Redraw => Outcome::Redraw,
                help::Outcome::Ignored => Outcome::Ignored,
            };
        }
        let page_scope = Scope::of_page(self.page);
        let action = self
            .keymap
            .action(Scope::Global, key)
            .or_else(|| page_scope.and_then(|scope| self.keymap.action(scope, key)));
        let Some(action) = action else { return Outcome::Ignored };
        let playback = |playback| Outcome::Run(Command::Playback(playback));
        match action {
            Action::PagePlay => self.show(Page::Play),
            Action::PageQueue => self.show(Page::Queue),
            Action::PageSearch => self.show(Page::Search),
            Action::PagePlaylists => self.show(Page::Playlists),
            Action::PageLocal => self.show(Page::Local),
            Action::Quit => Outcome::Quit,
            Action::Help => {
                self.help = Some(Help::new(&self.config_file));
                Outcome::Redraw
            }
            Action::PlayPause => playback(Playback::PlayPause),
            Action::Next => playback(Playback::Next),
            Action::Previous => playback(Playback::Previous),
            Action::SeekBackward => playback(Playback::SeekBackward),
            Action::SeekForward => playback(Playback::SeekForward),
            Action::VolumeDown => playback(Playback::VolumeDown),
            Action::VolumeUp => playback(Playback::VolumeUp),
            Action::Shuffle => playback(Playback::ToggleShuffle),
            Action::Repeat => playback(Playback::CycleRepeat),
            Action::Rescan => {
                self.notify(strings::RESCAN_STARTED.to_owned(), now);
                Outcome::Run(Command::Rescan)
            }
            // Pages without a list ignore list keys; overlays handle their own.
            Action::Up
            | Action::Down
            | Action::First
            | Action::Last
            | Action::PageUp
            | Action::PageDown
            | Action::Confirm
            | Action::HelpSearch
            | Action::HelpClose => Outcome::Ignored,
        }
    }

    /// Pasted text goes to a focused input; elsewhere it is dropped, so it never fires
    /// actions.
    pub fn paste(&mut self, text: &str) -> Outcome {
        let pasted = self.help.as_mut().is_some_and(|help| help.paste(text));
        if pasted { Outcome::Redraw } else { Outcome::Ignored }
    }

    fn show(&mut self, page: Page) -> Outcome {
        if page == self.page {
            return Outcome::Ignored;
        }
        self.page = page;
        Outcome::Redraw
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
            chrome::play(frame, area, &self.keymap, self.theme)
        } else {
            let plan = layout::plan(area.width, &TRACK_TABLE, chrome::tabs_width(&self.keymap));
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
            chrome::page_box(frame, page_area, self.page, &self.keymap, self.theme, counts);
            page_area
        };
        if let Some(help) = &self.help {
            help.draw(frame, page_area, self.page, &self.keymap, self.theme);
        }
        self.notices.draw(frame, page_area, self.theme);
    }
}
