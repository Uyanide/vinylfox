use super::Outcome;
use super::window::{confirm_hint, dialog, dialog_hints, dialog_inner_width, hinted, wrapped_rows};
use crate::action::Command;
use crate::views::key::Key;
use crate::views::keys::{Action, Keymap, Scope};
use crate::views::mouse::Targets;
use crate::views::strings;
use crate::views::theme::Theme;
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::widgets::{Paragraph, Wrap};

/// Asks before running a command.
pub struct Confirm {
    message: String,
    command: Command,
}

impl Confirm {
    pub fn new(message: String, command: Command) -> Self {
        Self { message, command }
    }

    pub fn key(&self, key: Key, keymap: &Keymap) -> Outcome {
        if key.code() == KeyCode::Esc {
            return Outcome::Close;
        }
        match keymap.action(Scope::List, key) {
            Some(Action::Confirm) => Outcome::Run(self.command.clone()),
            _ => Outcome::Ignored,
        }
    }

    pub fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        keymap: &Keymap,
        theme: Theme,
        pointer: &mut Targets,
    ) {
        let rows = wrapped_rows(&self.message, dialog_inner_width(area));
        let keys = dialog_hints(confirm_hint(keymap), strings::CONFIRM);
        let rect = dialog(area, rows);
        let inner = hinted(frame, rect, strings::CONFIRM_TITLE, keys, theme, pointer);
        let text =
            Paragraph::new(self.message.clone()).style(theme.text()).wrap(Wrap { trim: false });
        frame.render_widget(text, inner);
    }
}
