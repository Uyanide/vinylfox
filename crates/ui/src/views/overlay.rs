//! Windows over the page: the help, the filter dialog and the small dialogs. While one is
//! open, only its own keys, list keys and `Esc` act, and only what it draws takes the pointer.

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};

use crate::action::{Command, PlaylistTracks, SmartFilter, Tracks};
use crate::views::chrome::{self, Hint};
use crate::views::filter::FilterDialog;
use crate::views::help::Help;
use crate::views::input::{self, Input};
use crate::views::key::Key;
use crate::views::keys::{Action, Keymap, Scope};
use crate::views::list::List;
use crate::views::mouse::{self, Target, Targets};
use crate::views::strings;
use crate::views::text;
use crate::views::theme::{CONTENT_INSET, GAP, LABEL_INSET, LABEL_PADDING, SPACING, Theme};
use provider::TrackRef;
use store::playlists::PlaylistId;
use store::read::Candidate;

/// Cells between a page-sized window and the page area's edges.
pub const OVERLAY_MARGIN: Margin = Margin { horizontal: 2, vertical: 1 };
/// Widest a small dialog grows, borders included.
const DIALOG_MAX_WIDTH: u16 = 64;

pub enum Overlay {
    Settings(super::settings::Settings),
    Help(Help),
    Filter(FilterDialog),
    Prompt(Prompt),
    Confirm(Confirm),
    Relink(Relink),
    AddTo(AddTo),
}

/// What a key did while an overlay is open.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Save(config::Setting, config::Value),
    ListDevices,
    Close,
    Redraw,
    Ignored,
    /// Closes the overlay and runs the command.
    Run(Command),
    /// Runs the command and leaves the overlay open: what the command did decides.
    Submit(Command),
    /// Closes the overlay; the page takes the relink target of lost track `lost` from its
    /// cursor.
    PickTarget(i64),
}

/// Page-sized dialog with the highest priority bindings first.
pub fn hinted_window(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    hints: impl Iterator<Item = Hint>,
    theme: Theme,
    pointer: &mut Targets,
) -> Rect {
    hinted(frame, area.inner(OVERLAY_MARGIN), title, hints, theme, pointer)
}

/// A window at `rect` with `hints` on its bottom border, as many as fit.
fn hinted(
    frame: &mut Frame,
    rect: Rect,
    title: &str,
    hints: impl Iterator<Item = Hint>,
    theme: Theme,
    pointer: &mut Targets,
) -> Rect {
    let room = rect.width.saturating_sub(2 * (LABEL_INSET + LABEL_PADDING));
    let hints = chrome::fitting(hints, room, theme, true);
    let inner = window(frame, rect, title, hints.line(), theme);
    hints.take_pointer(frame, footer_at(rect), None, theme, pointer);
    inner
}

/// Where `window` puts the first cell of the footer of a window at `rect`.
pub fn footer_at(rect: Rect) -> (u16, u16) {
    (rect.x + LABEL_INSET + LABEL_PADDING, rect.bottom().saturating_sub(1))
}

/// A dialog's hints: the key that does `what`, when bound, and the one that cancels.
fn dialog_hints(confirm: Option<Hint>, what: &'static str) -> impl Iterator<Item = Hint> {
    let cancel = Hint::new(input::fixed_key(input::LEAVE_KEY), strings::CANCEL);
    confirm.map(|hint| Hint { label: what, ..hint }).into_iter().chain([cancel])
}

/// Draws the full-height divider and returns the pane to its right.
pub fn right_pane(frame: &mut Frame, inner: Rect, left_width: u16, theme: Theme) -> Rect {
    let divider_x = inner.x + left_width + GAP / 2;
    for y in inner.y..inner.bottom() {
        let line = Line::styled(ratatui::symbols::line::VERTICAL, theme.divider());
        frame.render_widget(line, Rect::new(divider_x, y, 1, 1));
    }
    let x = divider_x + 1 + GAP / 2;
    Rect::new(x, inner.y, inner.right().saturating_sub(x), inner.height)
}

/// Draws a window's border with `title` and `footer` on it; returns the area inside, inset.
pub fn window(
    frame: &mut Frame,
    window: Rect,
    title: &str,
    footer: Line<'static>,
    theme: Theme,
) -> Rect {
    let block = Block::bordered().border_style(theme.popup_border());
    let inner = block.inner(window).inner(Margin::new(CONTENT_INSET, 0));
    frame.render_widget(Clear, window);
    frame.render_widget(block, window);
    let title = chrome::padded(vec![Span::raw(title.to_owned())]).style(theme.heading());
    let right = window.right().saturating_sub(LABEL_INSET);
    chrome::put(frame, title, window.x + LABEL_INSET, window.y, right);
    if !footer.spans.is_empty() {
        let footer = chrome::padded(footer.spans);
        chrome::put(
            frame,
            footer,
            window.x + LABEL_INSET,
            window.bottom().saturating_sub(1),
            right,
        );
    }
    inner
}

/// Draws `line` on the top row of `area`; returns the rows below it, past a spacing row.
pub fn top_line(frame: &mut Frame, area: Rect, line: Line<'static>) -> Rect {
    frame.render_widget(line, Rect { height: 1, ..area });
    let taken = (1 + SPACING).min(area.height);
    Rect { y: area.y + taken, height: area.height - taken, ..area }
}

/// A small dialog's window for `rows` rows of content, centered in `area`.
fn dialog(area: Rect, rows: u16) -> Rect {
    let width = DIALOG_MAX_WIDTH.min(area.width.saturating_sub(2 * OVERLAY_MARGIN.horizontal));
    let height = (rows + 2).min(area.height);
    let x = area.x + (area.width - width) / 2;
    let y = area.y + (area.height - height) / 2;
    Rect::new(x, y, width, height)
}

/// Content width inside a dialog of `area`.
fn dialog_inner_width(area: Rect) -> u16 {
    dialog(area, 1).width.saturating_sub(2 + 2 * CONTENT_INSET)
}

/// The first key of `list.confirm`, its label still to be given.
fn confirm_hint(keymap: &Keymap) -> Option<Hint> {
    Hint::of(keymap, Action::Confirm, "")
}

/// Rows `message` takes when wrapped to `width` cells; whole characters, as CJK text wraps.
fn wrapped_rows(message: &str, width: u16) -> u16 {
    let cells = u16::try_from(text::width(message)).unwrap_or(u16::MAX);
    cells.div_ceil(width.max(1)).max(1)
}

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

/// Chooses the playlist tracks are added to, among those that take entries.
pub struct AddTo {
    /// What is added, as the head line says it.
    head: String,
    tracks: PlaylistTracks,
    /// The playlist the tracks are shown in, left out of the choices.
    except: Option<PlaylistId>,
    /// `None` until the playlists are read.
    targets: Option<Vec<(PlaylistId, String)>>,
    list: List,
}

impl AddTo {
    pub fn new(head: String, tracks: Vec<TrackRef>, except: Option<PlaylistId>) -> Self {
        let tracks = tracks.into_iter().map(|track| (track, None)).collect();
        Self { head, tracks, except, targets: None, list: List::default() }
    }

    pub fn search(head: String, item: provider::SearchTrack) -> Self {
        Self {
            head,
            tracks: [(item.track, item.info)].into(),
            except: None,
            targets: None,
            list: List::default(),
        }
    }

    pub fn except(&self) -> Option<PlaylistId> {
        self.except
    }

    /// The playlists to choose from, named as the list shows them; each read of the
    /// playlists gives them again.
    pub fn targets(&mut self, targets: Vec<(PlaylistId, String)>) {
        self.targets = Some(targets);
    }

    pub fn key(&mut self, key: Key, keymap: &Keymap) -> Outcome {
        if key.code() == KeyCode::Esc {
            return Outcome::Close;
        }
        let Some(action) = keymap.action(Scope::List, key) else { return Outcome::Ignored };
        self.act(action)
    }

    /// Puts the cursor on row `at`, if given.
    pub fn point(&mut self, at: Option<usize>) {
        if let Some(at) = at {
            self.list.select(at);
        }
    }

    /// Runs a list action, as its key would.
    pub fn act(&mut self, action: Action) -> Outcome {
        let targets = self.targets.as_deref().unwrap_or_default();
        if action == Action::Confirm {
            let Some((id, name)) = targets.get(self.list.selected()) else {
                return Outcome::Ignored;
            };
            let tracks = Tracks(self.tracks.clone());
            return Outcome::Run(Command::AddToPlaylist { id: *id, name: name.clone(), tracks });
        }
        if self.list.act(action, targets.len(), |_| true) {
            Outcome::Redraw
        } else {
            Outcome::Ignored
        }
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        keymap: &Keymap,
        theme: Theme,
        pointer: &mut Targets,
    ) {
        let width = dialog_inner_width(area);
        let head = wrapped_rows(&self.head, width);
        let shown = self.targets.as_ref().map_or(1, |targets| targets.len().max(1));
        let rows = head + SPACING + u16::try_from(shown).unwrap_or(u16::MAX);
        let keys = dialog_hints(confirm_hint(keymap), strings::ADD);
        let rect = dialog(area, rows);
        let inner = hinted(frame, rect, strings::ADD_TO_PLAYLIST, keys, theme, pointer);
        let text = Paragraph::new(self.head.clone()).style(theme.text()).wrap(Wrap { trim: false });
        frame.render_widget(text, Rect { height: head.min(inner.height), ..inner });
        let list = Rect {
            y: inner.y + head + SPACING,
            height: inner.height.saturating_sub(head + SPACING),
            ..inner
        };
        let Some(targets) = &self.targets else {
            let line = Line::styled(strings::LOOKING_UP, theme.detail());
            frame.render_widget(line, Rect { height: 1.min(list.height), ..list });
            return;
        };
        self.list.settle(targets.len(), |_| true);
        let selected = self.list.selected();
        let window = self.list.window(targets.len(), usize::from(list.height));
        pointer.add(list, Target::Pane(mouse::Pane::Picker));
        for (y, at) in (list.y..list.bottom()).zip(window) {
            pointer.add(Rect { y, height: 1, ..list }, Target::Row(mouse::Pane::Picker, at));
            let style = if at == selected { theme.selected() } else { theme.text() };
            let line = Line::styled(text::fit(&targets[at].1, list.width), style);
            frame.render_widget(line, Rect::new(list.x, y, list.width, 1));
        }
    }
}

/// Chooses where a lost track's references move: a candidate, or a track picked from the
/// list.
pub struct Relink {
    lost: i64,
    title: String,
    candidates: Result<Vec<Candidate>, &'static str>,
    list: List,
}

impl Relink {
    pub fn new(lost: i64, title: String) -> Self {
        Self { lost, title, candidates: Err(strings::LOOKING_UP), list: List::default() }
    }

    pub fn into_title(self) -> String {
        self.title
    }

    pub fn lost(&self) -> i64 {
        self.lost
    }

    pub fn found(&mut self, candidates: Option<Vec<Candidate>>) {
        self.candidates = candidates.ok_or(strings::READ_FAILED);
        // The rows under the cursor changed: start at the first candidate, not at what took
        // the cursor's place.
        self.list.select(0);
    }

    /// The dialog's rows, with whether the cursor may rest on them: the candidates, or a note
    /// while there are none, then the row that picks from the list.
    fn rows(&self) -> Vec<(String, bool)> {
        let mut rows: Vec<(String, bool)> = match &self.candidates {
            Err(note) => vec![((*note).to_owned(), false)],
            Ok(found) if found.is_empty() => vec![(strings::NO_CANDIDATES.to_owned(), false)],
            Ok(found) => {
                found.iter().map(|c| (strings::candidate(&c.path, c.cue_track), true)).collect()
            }
        };
        rows.push((strings::PICK_OTHER.to_owned(), true));
        rows
    }

    pub fn key(&mut self, key: Key, keymap: &Keymap) -> Outcome {
        if key.code() == KeyCode::Esc {
            return Outcome::Close;
        }
        let Some(action) = keymap.action(Scope::List, key) else { return Outcome::Ignored };
        self.act(action)
    }

    /// Puts the cursor on row `at`, if given.
    pub fn point(&mut self, at: Option<usize>) {
        if let Some(at) = at {
            self.list.select(at);
        }
    }

    /// Runs a list action, as its key would.
    pub fn act(&mut self, action: Action) -> Outcome {
        let rows = self.rows();
        self.list.settle(rows.len(), |at| rows[at].1);
        if action == Action::Confirm {
            // Candidates are the leading rows whenever there are any.
            let candidates = self.candidates.as_deref().unwrap_or_default();
            return match candidates.get(self.list.selected()) {
                Some(candidate) => {
                    Outcome::Run(Command::Relink { lost: self.lost, to: candidate.id })
                }
                None => Outcome::PickTarget(self.lost),
            };
        }
        if self.list.act(action, rows.len(), |at| rows[at].1) {
            Outcome::Redraw
        } else {
            Outcome::Ignored
        }
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        keymap: &Keymap,
        theme: Theme,
        pointer: &mut Targets,
    ) {
        let from = strings::relink_from(&self.title);
        let width = dialog_inner_width(area);
        let head = wrapped_rows(&from, width);
        let shown = self.candidates.as_ref().map_or(1, |found| found.len().max(1));
        let rows = head + SPACING + u16::try_from(shown).unwrap_or(u16::MAX) + 1;
        let keys = dialog_hints(confirm_hint(keymap), strings::CHOOSE);
        let rect = dialog(area, rows);
        let inner = hinted(frame, rect, strings::RELINK_TITLE, keys, theme, pointer);
        let text = Paragraph::new(from).style(theme.text()).wrap(Wrap { trim: false });
        frame.render_widget(text, Rect { height: head.min(inner.height), ..inner });
        let list = Rect {
            y: inner.y + head + SPACING,
            height: inner.height.saturating_sub(head + SPACING),
            ..inner
        };
        let lines = self.rows();
        self.list.settle(lines.len(), |at| lines[at].1);
        let selected = self.list.selected();
        let window = self.list.window(lines.len(), usize::from(list.height));
        pointer.add(list, Target::Pane(mouse::Pane::Relink));
        for (y, at) in (list.y..list.bottom()).zip(window) {
            let (text, row) = &lines[at];
            // A note takes no cursor, so no click: a double click there would confirm another
            // row, the one under the cursor.
            if *row {
                pointer.add(Rect { y, height: 1, ..list }, Target::Row(mouse::Pane::Relink, at));
            }
            let style = match (at == selected, row) {
                (true, _) => theme.selected(),
                (false, true) => theme.text(),
                (false, false) => theme.detail(),
            };
            let line = Line::styled(text::fit(text, list.width), style);
            frame.render_widget(line, Rect::new(list.x, y, list.width, 1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relink_rows_map_to_their_targets() {
        let keymap = Keymap::default();
        let mut relink = Relink::new(1, String::new());
        let press = |relink: &mut Relink, key: &str| relink.key(key.parse().unwrap(), &keymap);
        // The note while looking up takes no cursor: picking from the list is the only row.
        assert!(matches!(press(&mut relink, "enter"), Outcome::PickTarget(1)));
        relink.found(None);
        assert_eq!(relink.rows()[0].0, strings::READ_FAILED);
        relink.found(Some(Vec::new()));
        assert_eq!(relink.rows()[0].0, strings::NO_CANDIDATES);
        let candidate = |id| Candidate { id, path: String::new(), cue_track: None };
        relink.found(Some(vec![candidate(7), candidate(8)]));
        assert!(matches!(press(&mut relink, "down"), Outcome::Redraw));
        assert!(matches!(
            press(&mut relink, "enter"),
            Outcome::Run(Command::Relink { lost: 1, to: 8 })
        ));
        press(&mut relink, "down");
        assert!(matches!(press(&mut relink, "enter"), Outcome::PickTarget(1)));
    }
}
