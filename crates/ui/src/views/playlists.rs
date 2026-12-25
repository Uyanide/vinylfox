//! The Playlists page: the playlists grouped by where they come from, beside the entries of
//! the one under the cursor.
//!
//! Both are read off the main thread; the page shows the last reads and asks again whenever
//! a command or the library may have changed them.

mod draw;
mod edit;
mod read;
mod remote;
#[cfg(test)]
mod tests;

use edit::Pending;
pub use read::{EntriesRead, Request};
use std::borrow::Cow;
use std::time::Instant;

use super::track;
use crate::action::Command;
use crate::rows::{Rows, TrackRow};
use crate::views::Done;
use crate::views::Outcome;
use crate::views::keys::Action;
use crate::views::list::List;
use crate::views::mouse;
use crate::views::overlay::{AddTo, Confirm, Naming, Overlay, Prompt};
use crate::views::strings;
use ::queue::EntryId;
use provider::ProviderNames;
use store::index::Mark;
use store::playlists::{Entry, Kind, Playlist, PlaylistId};
use store::refs::Total;

#[derive(Debug, Default)]
pub struct PlaylistsPage {
    sources: ProviderNames,
    remote: Vec<remote::Group>,
    remote_seq: u64,
    focus: Pane,
    /// Cursor over the list pane's rows, group labels and blanks included.
    list: List,
    /// The playlists with their track counts; `None` until first read.
    summaries: Option<Vec<(Playlist, usize)>>,
    /// The playlist under the cursor, which the cursor follows across reads.
    anchor: Option<PlaylistId>,
    /// Numbers the reads of the list; only the latest one's result is taken.
    list_seq: u64,
    list_stale: bool,
    list_retry: Option<Instant>,
    shown: Option<Shown>,
    entries: List,
    /// The entry under the cursor, which the cursor follows across reads and moves.
    entry_anchor: Option<EntryId>,
    entries_seq: u64,
    /// The playlist whose entries were last asked for; asked again when the cursor leaves it.
    asked: Option<PlaylistId>,
    entries_stale: bool,
    entries_retry: Option<Instant>,
    /// Moves shown but not yet written.
    ///
    /// Each bound edit also reads the full playlist to reconcile the queue.
    pending: Option<Pending>,
    edits: Vec<PlaylistId>,
    /// An entry was removed and the entries are not read since: the next removal or move
    /// waits for the read, as the indices shown are those before the removal.
    removed: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Pane {
    #[default]
    List,
    Entries,
}

/// The entries of a playlist as last read.
#[derive(Debug)]
struct Shown {
    id: PlaylistId,
    entries: Vec<Entry>,
    total: Total,
}

/// A row of the list pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Group(&'static str),
    Status(&'static str),
    Blank,
    /// Index in the summaries.
    Playlist(usize),
    Remote(usize, usize),
}

impl Row {
    fn selectable(self) -> bool {
        matches!(self, Self::Playlist(_) | Self::Remote(..))
    }
}
impl PlaylistsPage {
    pub fn new() -> Self {
        Self { list_stale: true, entries_stale: true, ..Self::default() }
    }

    pub fn summaries(&self) -> &[(Playlist, usize)] {
        self.summaries.as_deref().unwrap_or_default()
    }

    pub fn open(&mut self, id: PlaylistId) {
        if let Some(at) = self
            .rows()
            .iter()
            .position(|row| matches!(row, Row::Playlist(i) if self.id(*i) == Some(id)))
        {
            self.list.select(at);
            self.anchor = Some(id);
            self.focus = Pane::Entries;
        }
    }

    /// Puts the cursor on playlist `id` once the list holds it, in the list pane.
    pub fn select(&mut self, id: PlaylistId) {
        self.anchor = Some(id);
        self.focus = Pane::List;
        self.list_stale = true;
    }

    fn writable_targets(&self, except: Option<PlaylistId>) -> impl Iterator<Item = &Playlist> {
        self.summaries()
            .iter()
            .map(|(playlist, _)| playlist)
            .filter(move |playlist| playlist.kind.editable() && Some(playlist.id) != except)
    }

    /// The playlists that take entries, named as the list shows them, but `except`; `None`
    /// until the list is read.
    pub fn targets(&self, except: Option<PlaylistId>) -> Option<Vec<(PlaylistId, String)>> {
        self.summaries.as_ref()?;
        let targets = self
            .writable_targets(except)
            .map(|playlist| (playlist.id, name(playlist).to_owned()))
            .collect();
        Some(targets)
    }

    /// The counts at the bottom: the shown playlist's tracks and length.
    pub fn counts(&self) -> Option<String> {
        if let Some(s) = self.saved() {
            return matches!(s.status, remote::Load::Ready)
                .then(|| strings::list_counts(s.tracks.len(), None));
        }
        let shown = self.current_entries()?;
        Some(strings::list_counts(shown.entries.len(), Some(shown.total)))
    }

    /// Focuses `pane` and, given a row, puts its cursor there.
    pub fn point(&mut self, pane: mouse::Pane, at: Option<usize>) {
        self.focus = if pane == mouse::Pane::Entries { Pane::Entries } else { Pane::List };
        let Some(at) = at else { return };
        match self.focus {
            Pane::List => {
                self.list.select(at);
                self.anchor = self.selected().map(|(playlist, _)| playlist.id);
            }
            Pane::Entries => {
                if let Some((g, i)) = self.remote_row() {
                    self.remote[g].lists[i].cursor.select(at);
                    return;
                }
                self.entries.select(at);
                let shown = self.current_entries();
                self.entry_anchor = shown.and_then(|shown| shown.entries.get(at)).map(|e| e.id);
            }
        }
    }

    pub fn back(&mut self) -> bool {
        let changed = self.focus == Pane::Entries;
        self.focus = Pane::List;
        changed
    }

    pub fn key(&mut self, action: Action, rows: &Rows, now: Instant) -> Done {
        let page = Done::Page;
        if action == Action::RefreshLibrary && self.has_remote() {
            self.refresh();
            return page(Outcome::Redraw);
        }
        if self.focus == Pane::List {
            let list = self.rows();
            if self.list.act(action, list.len(), |at| list[at].selectable()) {
                self.anchor = self.selected().map(|(playlist, _)| playlist.id);
                return page(Outcome::Redraw);
            }
        }
        match action {
            Action::CreatePlaylist => return create(),
            Action::PlaylistsSwitch => {
                self.focus = match self.focus {
                    Pane::List => Pane::Entries,
                    Pane::Entries => Pane::List,
                };
                return page(Outcome::Redraw);
            }
            _ => {}
        }
        if let Some((g, i)) = self.remote_row() {
            if self.focus == Pane::Entries {
                return self.remote_key(g, i, action, rows);
            }
            if action == Action::Confirm {
                self.focus = Pane::Entries;
                return page(Outcome::Redraw);
            }
            return page(Outcome::Ignored);
        }
        let Some((playlist, count)) = self.selected() else { return page(Outcome::Ignored) };
        let id = playlist.id;
        let list = playlist.kind.editable();
        if self.focus == Pane::List {
            let builtin = playlist.kind.builtin();
            return match action {
                Action::Confirm => {
                    self.focus = Pane::Entries;
                    page(Outcome::Redraw)
                }
                Action::RenamePlaylist if !builtin => {
                    let prompt = Prompt::new(Naming::Rename(id), name(playlist));
                    Done::Open(Box::new(Overlay::Prompt(prompt)))
                }
                Action::Delete if playlist.kind == Kind::History && count > 0 => {
                    let message = strings::CONFIRM_CLEAR_HISTORY.to_owned();
                    let confirm = Confirm::new(message, Command::ClearHistory);
                    Done::Open(Box::new(Overlay::Confirm(confirm)))
                }
                Action::Delete if !builtin => {
                    let name = name(playlist).to_owned();
                    let message = strings::confirm_delete(&name);
                    let command = Command::DeletePlaylist { id, name };
                    Done::Open(Box::new(Overlay::Confirm(Confirm::new(message, command))))
                }
                _ => page(Outcome::Ignored),
            };
        }
        let Some(shown) = self.current_entries() else { return page(Outcome::Ignored) };
        let len = shown.entries.len();
        let at = self.entries.selected();
        let Some(entry) = shown.entries.get(at).cloned() else { return page(Outcome::Ignored) };
        let row = self.entry_row(&entry, rows);
        let row = row.as_deref();
        match action {
            Action::Confirm | Action::EntryAddTo if gone(&entry, rows) => {
                Done::Refuse(strings::TRACK_GONE)
            }
            Action::Confirm => {
                page(Outcome::Run(Command::PlayPlaylist { id, start: Some(entry.id) }))
            }
            Action::PushEntry => track::push(row, entry.track, entry.info),
            Action::EntryAddTo => {
                if self.writable_targets(Some(id)).next().is_none() {
                    return Done::Refuse(strings::NO_OTHER_PLAYLISTS);
                }
                let head = strings::adding(Some(&title(row)), 1);
                track::add(AddTo::one(head, entry.track, entry.info, Some(id)))
            }
            Action::Delete if list => page(self.remove(id, entry.id)),
            Action::MoveDown if list && at + 1 < len => page(self.shift(at, at + 1, now)),
            Action::MoveUp if list && at > 0 => page(self.shift(at, at - 1, now)),
            _ => {
                if !self.entries.act(action, len, |_| true) {
                    return page(Outcome::Ignored);
                }
                let shown = self.current_entries();
                let under = shown.and_then(|shown| shown.entries.get(self.entries.selected()));
                self.entry_anchor = under.map(|entry| entry.id);
                page(Outcome::Redraw)
            }
        }
    }

    /// The list pane's rows: Favorites, the history and lists, then smart playlists when there
    /// are any.
    fn rows(&self) -> Vec<Row> {
        let Some(summaries) = &self.summaries else { return Vec::new() };
        let mut rows = vec![Row::Group(strings::REGULAR_GROUP)];
        let smart = |i: &usize| summaries[*i].0.kind.smart();
        rows.extend((0..summaries.len()).filter(|i| !smart(i)).map(Row::Playlist));
        let smart: Vec<Row> = (0..summaries.len()).filter(smart).map(Row::Playlist).collect();
        if !smart.is_empty() {
            rows.extend([Row::Blank, Row::Group(strings::SMART_GROUP)]);
            rows.extend(smart);
        }
        for (g, group) in self.remote.iter().enumerate() {
            rows.extend([Row::Blank, Row::Group(group.name)]);
            if group.lists.is_empty() {
                rows.push(Row::Status(group.status.message()));
            }
            rows.extend((0..group.lists.len()).map(|i| Row::Remote(g, i)));
        }
        rows
    }

    fn id(&self, at: usize) -> Option<PlaylistId> {
        self.summaries.as_ref()?.get(at).map(|(playlist, _)| playlist.id)
    }

    /// The playlist under the list cursor, with its track count.
    fn selected(&self) -> Option<(&Playlist, usize)> {
        let rows = self.rows();
        let Some(Row::Playlist(at)) = rows.get(self.list.selected()) else { return None };
        self.summaries.as_ref()?.get(*at).map(|(playlist, count)| (playlist, *count))
    }

    /// The entries read for the selected playlist; an older read of another one is not shown.
    fn current_entries(&self) -> Option<&Shown> {
        let playlist = self.selected()?.0;
        if playlist.kind == Kind::Unavailable {
            return None;
        }
        let id = playlist.id;
        self.shown.as_ref().filter(|shown| shown.id == id)
    }

    /// The row of `entry`; `None` until a library track is looked up. One the store does not
    /// know shows by the entry's own snapshot.
    ///
    /// Tracks of other providers always show by it: no ref may name one the history lists, and
    /// looking it up would leave an empty row for every page once it is queued.
    fn entry_row<'a>(&self, entry: &Entry, rows: &'a Rows) -> Option<Cow<'a, TrackRow>> {
        if let Some(info) = &entry.info
            && entry.track.provider != store::LOCAL_PROVIDER
        {
            let source = self.sources.get(entry.track.provider.as_str()).copied();
            return Some(Cow::Owned(TrackRow { info: info.clone(), source, mark: None }));
        }
        let row = rows.get(&entry.track)?;
        match &entry.info {
            Some(info) if gone(entry, rows) => {
                let mark = Some(Mark::Missing);
                Some(Cow::Owned(TrackRow { info: info.clone(), source: row.source, mark }))
            }
            _ => Some(Cow::Borrowed(row)),
        }
    }
}

/// Opens the name prompt for a new list.
fn create() -> Done {
    Done::Open(Box::new(Overlay::Prompt(Prompt::new(Naming::Create, ""))))
}

/// A playlist by its name; a built-in one by the UI's.
fn name(playlist: &Playlist) -> &str {
    strings::playlist_name(playlist)
}

/// The store no longer knows the entry's track; only the history lists such ones.
fn gone(entry: &Entry, rows: &Rows) -> bool {
    entry.track.provider == store::LOCAL_PROVIDER
        && rows.get(&entry.track).is_some_and(|row| row.info.title.is_none())
}

fn title(row: Option<&TrackRow>) -> String {
    row.and_then(|row| row.info.title.clone()).unwrap_or_else(|| strings::UNKNOWN_TRACK.to_owned())
}
