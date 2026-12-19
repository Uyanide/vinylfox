//! A one-line text input; its editing keys are fixed, outside the keymap.

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::{Line, Span};
use unicode_segmentation::UnicodeSegmentation;

use crate::views::key::Key;
use crate::views::mouse::Targets;
use crate::views::text;
use crate::views::theme::Theme;

/// The fixed editing keys with what they do, as the help lists them.
/// The key that submits, as [`EDIT_KEYS`] spells it.
pub const SUBMIT_KEY: &str = "enter";

pub const LEAVE_KEY: &str = "esc";
pub const SOURCE_KEY: &str = "tab";
pub const EDIT_KEYS: &[(&str, Edit)] = &[
    ("left", Edit::Left),
    ("right", Edit::Right),
    ("home", Edit::Home),
    ("end", Edit::End),
    ("backspace", Edit::Backspace),
    ("delete", Edit::Delete),
    ("ctrl+w", Edit::DeleteWord),
    ("ctrl+u", Edit::DeleteToStart),
    (SUBMIT_KEY, Edit::Submit),
    (LEAVE_KEY, Edit::Leave),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    Left,
    Right,
    Home,
    End,
    Backspace,
    Delete,
    DeleteWord,
    DeleteToStart,
    /// Leaves the input, acting on its text.
    Submit,
    /// Leaves the input, keeping its text.
    Leave,
}

/// What a key did to the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Changed,
    /// Only the cursor moved, or nothing at all.
    Moved,
    Submit,
    Leave,
}

#[derive(Debug, Default)]
pub struct Input {
    text: String,
    /// Byte offset into `text`, on a char boundary.
    cursor: usize,
}

impl Input {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text before and after the cursor.
    pub fn split(&self) -> (&str, &str) {
        self.text.split_at(self.cursor)
    }

    /// Draws the text after `prompt` on the first row of `area`, with the cursor's cell marked
    /// and recorded while `focused`.
    pub fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        prompt: &'static str,
        focused: bool,
        theme: Theme,
        targets: &mut Targets,
    ) {
        let row = Rect { height: area.height.min(1), ..area };
        let (line, caret) = self.line(prompt, focused, row.width, theme);
        frame.render_widget(line, row);
        let at = Position::new(row.x.saturating_add(caret), row.y);
        if focused && row.intersection(frame.area()).contains(at) {
            targets.set_caret(at);
        }
    }

    /// The line `draw` shows in `width` cells, with the cursor's column in it; text before the
    /// cursor gives way at the front to keep the cursor in view.
    fn line(
        &self,
        prompt: &'static str,
        focused: bool,
        width: u16,
        theme: Theme,
    ) -> (Line<'static>, u16) {
        let (mut before, after) = self.split();
        if focused {
            let room = usize::from(width).saturating_sub(text::width(prompt) + 1);
            let over = text::width(before).saturating_sub(room);
            let start = before
                .grapheme_indices(true)
                .scan(over, |left, (at, grapheme)| {
                    (*left > 0).then(|| {
                        *left = left.saturating_sub(text::width(grapheme));
                        at + grapheme.len()
                    })
                })
                .last()
                .unwrap_or(0);
            before = &before[start..];
        }
        let caret = u16::try_from(text::width(prompt) + text::width(before)).unwrap_or(u16::MAX);
        let mut spans =
            vec![Span::styled(prompt, theme.key()), Span::styled(before.to_owned(), theme.text())];
        if focused {
            let mut rest = after.chars();
            let under = rest.next().map_or_else(|| " ".to_owned(), String::from);
            spans.push(Span::styled(under, theme.cursor()));
            spans.push(Span::styled(rest.as_str().to_owned(), theme.text()));
        } else {
            spans.push(Span::styled(after.to_owned(), theme.text()));
        }
        (Line::from(spans), caret)
    }

    /// Inserts pasted text at the cursor; line breaks become spaces, as the input holds one line.
    pub fn paste(&mut self, text: &str) {
        let line: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        self.text.insert_str(self.cursor, &line);
        self.cursor += line.len();
    }

    pub fn key(&mut self, key: Key) -> Outcome {
        if let Some(c) = key.typed() {
            self.text.insert(self.cursor, c);
            self.cursor += c.len_utf8();
            return Outcome::Changed;
        }
        let Some(edit) = edit(key) else { return Outcome::Moved };
        let before = self.text.len();
        match edit {
            Edit::Left => self.cursor = self.prev_boundary(),
            Edit::Right => self.cursor = self.next_boundary(),
            Edit::Home => self.cursor = 0,
            Edit::End => self.cursor = self.text.len(),
            Edit::Backspace => {
                let start = self.prev_boundary();
                self.text.replace_range(start..self.cursor, "");
                self.cursor = start;
            }
            Edit::Delete => {
                let end = self.next_boundary();
                self.text.replace_range(self.cursor..end, "");
            }
            Edit::DeleteWord => {
                let head = &self.text[..self.cursor];
                // Whitespace may be wider than a byte, e.g. the ideographic space.
                let word = head.trim_end();
                let start = word
                    .char_indices()
                    .rfind(|(_, c)| c.is_whitespace())
                    .map_or(0, |(at, c)| at + c.len_utf8());
                self.text.replace_range(start..self.cursor, "");
                self.cursor = start;
            }
            Edit::DeleteToStart => {
                self.text.replace_range(..self.cursor, "");
                self.cursor = 0;
            }
            Edit::Submit => return Outcome::Submit,
            Edit::Leave => return Outcome::Leave,
        }
        if self.text.len() == before { Outcome::Moved } else { Outcome::Changed }
    }

    fn prev_boundary(&self) -> usize {
        self.text[..self.cursor].char_indices().next_back().map_or(0, |(at, _)| at)
    }

    fn next_boundary(&self) -> usize {
        self.text[self.cursor..].chars().next().map_or(self.cursor, |c| self.cursor + c.len_utf8())
    }
}

fn edit(key: Key) -> Option<Edit> {
    EDIT_KEYS.iter().find(|(spelled, _)| key == fixed_key(spelled)).map(|&(_, edit)| edit)
}

/// A fixed key as [`EDIT_KEYS`] spells it; `esc` is no binding a user may write, so it
/// bypasses the spelling check.
pub fn fixed_key(spelled: &str) -> Key {
    if spelled == LEAVE_KEY {
        return Key::from_event(KeyCode::Esc.into()).expect("esc is a key");
    }
    spelled.parse().unwrap_or_else(|err| panic!("edit key `{spelled}`: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(input: &mut Input, spelled: &str) -> Outcome {
        input.key(fixed_key(spelled))
    }

    #[test]
    fn a_long_text_keeps_the_cursor_in_view() {
        let mut input = Input::default();
        input.paste("abcdefghij");
        let shown = |input: &Input| -> (String, u16) {
            let (line, caret) = input.line("/ ", true, 6, Theme::new(4));
            (line.spans.iter().map(|span| span.content.as_ref()).collect(), caret)
        };
        assert_eq!(shown(&input), ("/ hij ".into(), 5));
        press(&mut input, "home");
        assert_eq!(shown(&input), ("/ abcdefghij".into(), 2));
        let mut wide = Input::default();
        wide.paste("周杰");
        assert_eq!(shown(&wide), ("/ 杰 ".into(), 4), "a wide character takes two cells");
    }

    #[test]
    fn edits_at_the_cursor() {
        let mut input = Input::default();
        input.paste("周杰伦 qing\ntian");
        assert_eq!(input.text(), "周杰伦 qing tian");
        press(&mut input, "ctrl+w");
        press(&mut input, "home");
        press(&mut input, "right");
        press(&mut input, "delete");
        assert_eq!(input.split(), ("周", "伦 qing "));
        press(&mut input, "backspace");
        assert_eq!(press(&mut input, "backspace"), Outcome::Moved, "nothing before the cursor");
        assert_eq!(input.key("晴".parse().unwrap()), Outcome::Changed);
        press(&mut input, "end");
        press(&mut input, "ctrl+u");
        assert_eq!(input.text(), "");
        assert_eq!(press(&mut input, "esc"), Outcome::Leave);
    }

    #[test]
    fn deletes_a_word_after_a_wide_space() {
        let mut input = Input::default();
        input.paste("周杰伦\u{3000}晴天");
        press(&mut input, "ctrl+w");
        assert_eq!(input.text(), "周杰伦\u{3000}");
    }

    #[test]
    fn edit_keys_parse() {
        for (spelled, _) in EDIT_KEYS {
            fixed_key(spelled);
        }
    }
}
