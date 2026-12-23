use super::Outcome;
use super::window::{confirm_hint, dialog, dialog_hints, dialog_inner_width, hinted, wrapped_rows};
use crate::action::{Command, PlaylistTracks, Tracks};
use crate::views::key::Key;
use crate::views::keys::{Action, Keymap, Scope};
use crate::views::list::List;
use crate::views::mouse::{self, Target, Targets};
use crate::views::strings;
use crate::views::text;
use crate::views::theme::{SPACING, Theme};
use crossterm::event::KeyCode;
use provider::{TrackInfo, TrackRef};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};
use store::playlists::PlaylistId;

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

    /// One track with what its list knows of it, for a track the store may not hold.
    pub fn one(
        head: String,
        track: TrackRef,
        info: Option<TrackInfo>,
        except: Option<PlaylistId>,
    ) -> Self {
        Self { head, tracks: [(track, info)].into(), except, targets: None, list: List::default() }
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
