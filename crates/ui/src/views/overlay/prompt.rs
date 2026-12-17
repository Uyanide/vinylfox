use super::Outcome;
use super::window::{dialog, dialog_hints, hinted};
use crate::action::{Command, SmartFilter};
use crate::views::chrome::Hint;
use crate::views::input::{self, Input};
use crate::views::key::Key;
use crate::views::mouse::Targets;
use crate::views::strings;
use crate::views::theme::Theme;
use ratatui::Frame;
use ratatui::layout::Rect;
use store::playlists::PlaylistId;

/// Asks for a playlist's name.
pub struct Prompt {
    input: Input,
    naming: Naming,
}

/// What the name is for.
#[derive(Debug, Clone)]
pub enum Naming {
    /// A smart playlist saved from this filter set.
    Smart(SmartFilter),
    /// A new list.
    Create,
    Rename(PlaylistId),
}

impl Prompt {
    /// `name` is the text the input starts with, the cursor after it.
    pub fn new(naming: Naming, name: &str) -> Self {
        let mut input = Input::default();
        input.paste(name);
        Self { input, naming }
    }

    /// Every key edits the name: the input keeps focus until the dialog closes.
    pub fn key(&mut self, key: Key) -> Outcome {
        match self.input.key(key) {
            // A refused name stays in the input to correct; saving closes the dialog.
            input::Outcome::Submit => {
                let name = self.input.text().to_owned();
                Outcome::Submit(match &self.naming {
                    Naming::Smart(filter) => Command::SaveSmart { name, filter: filter.clone() },
                    Naming::Create => Command::CreatePlaylist { name },
                    Naming::Rename(id) => Command::RenamePlaylist { id: *id, name },
                })
            }
            input::Outcome::Leave => Outcome::Close,
            input::Outcome::Changed | input::Outcome::Moved => Outcome::Redraw,
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.input.paste(text);
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, theme: Theme, pointer: &mut Targets) {
        let (title, what) = match self.naming {
            Naming::Smart(_) => (strings::SAVE_SMART_TITLE, strings::SAVE),
            Naming::Create => (strings::NEW_PLAYLIST_TITLE, strings::CREATE),
            Naming::Rename(_) => (strings::RENAME_PLAYLIST_TITLE, strings::RENAME),
        };
        let submit = Hint::new(input::fixed_key(input::SUBMIT_KEY), what);
        let keys = dialog_hints(Some(submit), what);
        let inner = hinted(frame, dialog(area, 1), title, keys, theme, pointer);
        let line = self.input.line(strings::PLAYLIST_NAME_PROMPT, true, inner.width, theme);
        frame.render_widget(line, Rect { height: 1, ..inner });
    }
}
