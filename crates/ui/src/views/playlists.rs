//! The Playlists page: the playlists grouped by where they come from, beside the entries of
//! the one under the cursor.
//!
//! Both are read off the main thread; the page shows the last reads and asks again whenever
//! a command or the library may have changed them.

use std::time::{Duration, Instant};

use provider::TrackRef;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::symbols;
use ratatui::text::{Line, Span};

use super::track;
use crate::action::Command;
use crate::rows::ROW_RETRY_DELAY;
use crate::rows::{Rows, TrackRow};
use crate::views::Done;
use crate::views::Outcome;
use crate::views::chrome::{self, Hint};
use crate::views::keys::{Action, Keymap};
use crate::views::layout::{Column, DIVIDER, LIST_PANE_WIDTH};
use crate::views::list::List;
use crate::views::mouse::{self, Target, Targets};
use crate::views::overlay::{AddTo, Confirm, Naming, Overlay, Prompt};
use crate::views::page::Page;
use crate::views::strings;
use crate::views::table::{self, Look};
use crate::views::text;
use crate::views::theme::{CONTENT_INSET, GAP, Theme};
use ::queue::{EntryId, Origin};
use playback::session::Session;
use store::playlists::{Entry, Kind, Playlist, PlaylistId};
use store::refs::Total;

/// The pages an empty playlist points to, with the action that adds tracks there.
const ADD_ON: [(Page, Action); 2] =
    [(Page::Local, Action::LocalAddTo), (Page::Queue, Action::QueueAddTo)];
/// How long the move keys rest before the moves they made are written.
///
/// Longer than a held key's repeat interval, so a held key makes one write.
const MOVE_SETTLE: Duration = Duration::from_millis(250);

#[derive(Debug, Default)]
pub struct PlaylistsPage {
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

/// The moves of one entry shown and not yet written.
#[derive(Debug, Clone, Copy)]
struct Pending {
    entry: EntryId,
    /// Where it is in the playlist as written, and where it is shown.
    from: usize,
    to: usize,
    /// When it got to `to`.
    at: Instant,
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
    Blank,
    /// Index in the summaries.
    Playlist(usize),
}

/// A read the page asks for.
pub enum Request {
    List { seq: u64 },
    Entries { seq: u64, id: PlaylistId },
}

/// How a [`Request::Entries`] read ended: a playlist deleted meanwhile is `Gone`.
#[derive(Debug)]
pub enum EntriesRead {
    Found(Vec<Entry>, Total),
    Gone,
    Failed,
}

impl PlaylistsPage {
    pub fn new() -> Self {
        Self { list_stale: true, entries_stale: true, ..Self::default() }
    }

    /// Something may have changed the playlists or their tracks: read both again.
    pub fn changed(&mut self) {
        self.list_stale = true;
        self.entries_stale = true;
    }

    pub fn edit_started(&mut self, id: PlaylistId) {
        self.edits.push(id);
        if self.asked == Some(id) {
            self.entries_seq += 1;
        }
    }

    pub fn edit_finished(&mut self, id: PlaylistId) {
        if let Some(at) = self.edits.iter().position(|&editing| editing == id) {
            self.edits.swap_remove(at);
        }
        if self.asked == Some(id) {
            self.entries_stale = true;
        }
    }

    pub fn retry_due(&mut self, now: Instant) -> bool {
        let list = self.list_retry.take_if(|at| *at <= now).is_some();
        let entries = self.entries_retry.take_if(|at| *at <= now).is_some();
        self.list_stale |= list;
        self.entries_stale |= entries;
        list || entries
    }

    /// The reads to run, once per change; the entries only while `shown`, the list always,
    /// as the playlist picker lists from it.
    pub fn take_requests(&mut self, shown: bool) -> Vec<Request> {
        let mut requests = Vec::new();
        if std::mem::take(&mut self.list_stale) {
            self.list_retry = None;
            self.list_seq += 1;
            requests.push(Request::List { seq: self.list_seq });
        }
        let selected = self.selected().map(|(playlist, _)| playlist.id);
        // A read now would undo the moves shown and not yet written.
        if let Some(id) = selected
            && shown
            && self.pending.is_none()
            && !self.edits.contains(&id)
            && (self.entries_stale || self.asked != Some(id))
        {
            self.entries_retry = None;
            self.entries_stale = false;
            self.asked = Some(id);
            self.entries_seq += 1;
            requests.push(Request::Entries { seq: self.entries_seq, id });
        }
        requests
    }

    /// Takes the playlists read by request `seq` when it is the latest.
    pub fn listed(
        &mut self,
        seq: u64,
        summaries: Option<Vec<(Playlist, usize)>>,
        now: Instant,
    ) -> bool {
        if seq != self.list_seq {
            return false;
        }
        let Some(summaries) = summaries else {
            self.list_retry = Some(now + ROW_RETRY_DELAY);
            return false;
        };
        self.summaries = Some(summaries);
        let rows = self.rows();
        let at = self.anchor.and_then(|id| {
            rows.iter().position(|row| matches!(row, Row::Playlist(i) if self.id(*i) == Some(id)))
        });
        if let Some(at) = at {
            self.list.select(at);
        }
        self.list.settle(rows.len(), |at| matches!(rows[at], Row::Playlist(_)));
        self.anchor = self.selected().map(|(playlist, _)| playlist.id);
        // A deleted playlist leaves the entries pane with nothing to show.
        if self.anchor.is_none() {
            self.focus = Pane::List;
        }
        true
    }

    /// Takes the entries read by request `seq` when it is the latest.
    pub fn entries_read(&mut self, seq: u64, id: PlaylistId, read: EntriesRead, now: Instant) {
        if seq != self.entries_seq || self.pending.is_some() || self.edits.contains(&id) {
            return;
        }
        let (entries, total) = match read {
            EntriesRead::Found(entries, total) => (entries, total),
            EntriesRead::Failed => {
                self.entries_retry = Some(now + ROW_RETRY_DELAY);
                return;
            }
            EntriesRead::Gone => return,
        };
        if self.shown.as_ref().is_some_and(|shown| shown.id == id) {
            let anchor = self.entry_anchor;
            if let Some(at) = anchor.and_then(|anchor| entries.iter().position(|e| e.id == anchor))
            {
                self.entries.select(at);
            }
        } else {
            // The anchor is another playlist's entry; a smart playlist's may share its id.
            self.entries.center(0);
        }
        self.removed = false;
        self.entries.settle(entries.len(), |_| true);
        self.entry_anchor = entries.get(self.entries.selected()).map(|entry| entry.id);
        self.shown = Some(Shown { id, entries, total });
    }

    /// The write of the moves shown, once the move keys have rested for `MOVE_SETTLE`, or
    /// at once when `now` is `None`.
    pub fn settle(&mut self, now: Option<Instant>) -> Option<Command> {
        let Pending { entry, from, to, at } = self.pending?;
        if now.is_some_and(|now| now < at + MOVE_SETTLE) {
            return None;
        }
        self.pending = None;
        let id = self.current_entries().map(|shown| shown.id)?;
        (from != to).then_some(Command::MoveEntry { id, entry, to })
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
        self.summaries().iter().map(|(playlist, _)| playlist).filter(move |playlist| {
            !matches!(playlist.kind, Kind::Smart(_)) && Some(playlist.id) != except
        })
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
                self.entries.select(at);
                let shown = self.current_entries();
                self.entry_anchor = shown.and_then(|shown| shown.entries.get(at)).map(|e| e.id);
            }
        }
    }

    pub fn key(&mut self, action: Action, rows: &Rows, now: Instant) -> Done {
        let page = Done::Page;
        let Some(playlist) = self.selected().map(|(playlist, _)| playlist.clone()) else {
            return match action {
                Action::CreatePlaylist => create(),
                _ => page(Outcome::Ignored),
            };
        };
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
        let id = playlist.id;
        let list = !matches!(playlist.kind, Kind::Smart(_));
        if self.focus == Pane::List {
            let builtin = playlist.kind == Kind::Favorites;
            return match action {
                Action::Confirm => {
                    self.focus = Pane::Entries;
                    page(Outcome::Redraw)
                }
                Action::RenamePlaylist if !builtin => {
                    let prompt = Prompt::new(Naming::Rename(id), name(&playlist));
                    Done::Open(Box::new(Overlay::Prompt(prompt)))
                }
                Action::Delete if !builtin => {
                    let name = name(&playlist).to_owned();
                    let message = strings::confirm_delete(&name);
                    let command = Command::DeletePlaylist { id, name };
                    Done::Open(Box::new(Overlay::Confirm(Confirm::new(message, command))))
                }
                _ => {
                    let rows = self.rows();
                    let selectable = |at: usize| matches!(rows[at], Row::Playlist(_));
                    if !self.list.act(action, rows.len(), selectable) {
                        return page(Outcome::Ignored);
                    }
                    self.anchor = self.selected().map(|(playlist, _)| playlist.id);
                    page(Outcome::Redraw)
                }
            };
        }
        let Some(shown) = self.current_entries() else { return page(Outcome::Ignored) };
        let len = shown.entries.len();
        let at = self.entries.selected();
        let Some(entry) = shown.entries.get(at).cloned() else { return page(Outcome::Ignored) };
        let row = rows.get(&entry.track);
        match action {
            Action::Confirm => {
                page(Outcome::Run(Command::PlayPlaylist { id, start: Some(entry.id) }))
            }
            Action::PushEntry => track::push(row, entry.track, entry.info),
            Action::EntryAddTo => {
                if self.writable_targets(Some(id)).next().is_none() {
                    return Done::Refuse(strings::NO_OTHER_PLAYLISTS);
                }
                let head = strings::adding(Some(&title(row)), 1);
                track::add(AddTo::new(head, vec![entry.track], Some(id)))
            }
            Action::Delete if list && !self.removed => {
                self.removed = true;
                page(Outcome::Run(Command::RemoveEntry { id, entry: entry.id }))
            }
            Action::MoveDown if list && !self.removed && at + 1 < len => {
                page(self.shift(at, at + 1, now))
            }
            Action::MoveUp if list && !self.removed && at > 0 => page(self.shift(at, at - 1, now)),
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

    /// Swaps the shown entry at `from` with its neighbor at `to`, to be written once the
    /// move keys rest.
    fn shift(&mut self, from: usize, to: usize, now: Instant) -> Outcome {
        let Some(shown) = self.shown.as_mut() else { return Outcome::Ignored };
        shown.entries.swap(from, to);
        let entry = shown.entries[to].id;
        // The keys between moves settle them, so the pending moves are this entry's.
        let from = self.pending.map_or(from, |pending| pending.from);
        self.pending = Some(Pending { entry, from, to, at: now });
        self.entries.select(to);
        Outcome::Redraw
    }

    /// Draws the page in `area`: both panes when `list_pane`, else the one in focus.
    #[expect(clippy::too_many_arguments, reason = "one draw call, one place it is made from")]
    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        columns: &[(Column, u16)],
        list_pane: bool,
        session: Option<&Session>,
        known: &Rows,
        keymap: &Keymap,
        theme: Theme,
        wanted: &mut Vec<TrackRef>,
        targets: &mut Targets,
    ) {
        if area.height < 3 || self.summaries.is_none() {
            return;
        }
        let selected = self.selected().map(|(playlist, _)| playlist.clone());
        let bound = selected.as_ref().is_some_and(|playlist| {
            session.and_then(|s| s.source()).and_then(|source| source.bound()) == Some(playlist.id)
        });
        // Each pane has its own column, title line included, so a title reads as its pane's
        // and the playlist's name as the entries pane's.
        let split = chrome::split(frame, area, area.y + 1, theme);
        let (list_area, entries_area) = if list_pane {
            let divider = area.x + LIST_PANE_WIDTH + CONTENT_INSET;
            divide(frame, divider, area, split.y, theme);
            let list = Rect { width: LIST_PANE_WIDTH, ..area };
            let x = divider + DIVIDER + CONTENT_INSET;
            let entries = Rect { x, width: area.right().saturating_sub(x), ..area };
            (Some(list), Some(entries))
        } else {
            match self.focus {
                Pane::List => (Some(area), None),
                Pane::Entries => (None, Some(area)),
            }
        };
        let body = |pane: Rect| Rect { y: pane.y + 2, height: pane.height - 2, ..pane };
        if let Some(list_area) = list_area {
            targets.add(list_area, Target::Pane(mouse::Pane::Playlists));
            let keys = (known, keymap);
            self.title_line(frame, list_area, Pane::List, None, keys, theme, targets);
            self.draw_list(frame, body(list_area), theme, targets);
        }
        if let Some(entries_area) = entries_area {
            let state = if bound { strings::BOUND } else { "" };
            let name = selected.as_ref().map(|playlist| (name(playlist), state));
            targets.add(entries_area, Target::Pane(mouse::Pane::Entries));
            let keys = (known, keymap);
            self.title_line(frame, entries_area, Pane::Entries, name, keys, theme, targets);
            let current = current(session, bound);
            let body = body(entries_area);
            let (known, keys) = (known, keymap);
            self.draw_entries(frame, body, columns, current, known, keys, theme, wanted, targets);
        }
    }

    /// A pane's title line atop `area`: its title and state, if any, on the left, the keys
    /// for the row under its cursor on the right, taking at most half a titled line.
    ///
    /// As on the Queue page, the focused pane's title is a heading and the other's keys dim.
    #[expect(clippy::too_many_arguments, reason = "one draw call, one place it is made from")]
    fn title_line(
        &self,
        frame: &mut Frame,
        area: Rect,
        pane: Pane,
        title: Option<(&str, &str)>,
        (known, keymap): (&Rows, &Keymap),
        theme: Theme,
        targets: &mut Targets,
    ) {
        let top = Rect { height: 1, ..area };
        let focused = self.focus == pane;
        let room = if title.is_some() { area.width / 2 } else { area.width };
        let hints = chrome::fitting(self.row_hints(pane, known, keymap), room, theme, focused);
        let hints_width = hints.width();
        let gap = if hints_width == 0 { 0 } else { GAP };
        let room = area.width.saturating_sub(hints_width + gap);
        if let Some((name, state)) = title {
            let state_width = match state.is_empty() {
                true => 0,
                false => GAP + u16::try_from(text::width(state)).unwrap_or(u16::MAX),
            };
            // The name gives way first: the state is short and says what the queue does.
            let name = text::fit(name, room.saturating_sub(state_width));
            let style = if focused { theme.heading() } else { theme.text() };
            let mut spans = vec![Span::styled(name, style)];
            if !state.is_empty() {
                spans.push(Span::raw(" ".repeat(GAP.into())));
                spans.push(Span::styled(state, theme.detail()));
            }
            frame.render_widget(Line::from(spans), Rect { width: room.min(top.width), ..top });
        }
        let at = Rect { x: top.right().saturating_sub(hints_width), width: hints_width, ..top };
        frame.render_widget(hints.line(), at);
        let pane = match pane {
            Pane::List => mouse::Pane::Playlists,
            Pane::Entries => mouse::Pane::Entries,
        };
        hints.take_pointer(frame, (at.x, at.y), Some(pane), theme, targets);
    }

    /// Keys for the row under `pane`'s cursor.
    fn row_hints(&self, pane: Pane, known: &Rows, keymap: &Keymap) -> impl Iterator<Item = Hint> {
        let key = |action| keymap.keys(action).first().copied();
        let hint = |action, label| Hint::of(keymap, action, label);
        let mut hints = Vec::new();
        let Some((playlist, _)) = self.selected() else { return hints.into_iter().flatten() };
        let list = !matches!(playlist.kind, Kind::Smart(_));
        // `enter` on a playlist only moves into its entries, which every two-pane view does,
        // so it is not hinted.
        match pane {
            Pane::List => {
                if playlist.kind != Kind::Favorites {
                    hints.push(hint(Action::RenamePlaylist, strings::ROW_RENAME));
                    hints.push(hint(Action::Delete, strings::ROW_DELETE));
                }
            }
            Pane::Entries => {
                let shown = self.current_entries();
                let Some(entry) =
                    shown.and_then(|shown| shown.entries.get(self.entries.selected()))
                else {
                    return hints.into_iter().flatten();
                };
                // What only this page does comes first: the line keeps what fits of them.
                hints.push(hint(Action::Confirm, strings::ROW_PLAY));
                if list {
                    hints.push(hint(Action::Delete, strings::ROW_REMOVE));
                    let keys: Vec<_> = [key(Action::MoveDown), key(Action::MoveUp)]
                        .into_iter()
                        .flatten()
                        .collect();
                    if !keys.is_empty() {
                        hints.push(Some(Hint { keys, label: strings::ROW_MOVE }));
                    }
                }
                hints.extend(track::hints(
                    known.get(&entry.track),
                    keymap,
                    Action::PushEntry,
                    self.writable_targets(Some(playlist.id)).next().map(|_| Action::EntryAddTo),
                ));
            }
        }
        hints.into_iter().flatten()
    }

    fn draw_list(&mut self, frame: &mut Frame, area: Rect, theme: Theme, targets: &mut Targets) {
        let rows = self.rows();
        self.list.settle(rows.len(), |at| matches!(rows[at], Row::Playlist(_)));
        let selected = self.list.selected();
        let window = self.list.window(rows.len(), usize::from(area.height));
        let Some(summaries) = &self.summaries else { return };
        for (y, at) in (area.y..area.bottom()).zip(window) {
            let line = Rect { y, height: 1, ..area };
            match rows[at] {
                Row::Blank => {}
                Row::Group(label) => {
                    frame.render_widget(Line::styled(label, theme.heading()), line);
                }
                Row::Playlist(i) => {
                    // Only a playlist takes the cursor, so only it takes a click: a double
                    // click on a heading would open the playlist under the cursor.
                    targets.add(line, Target::Row(mouse::Pane::Playlists, at));
                    let (playlist, count) = &summaries[i];
                    let style = match (at == selected, self.focus) {
                        (true, Pane::List) => theme.selected(),
                        // As the filter dialog's dimension the values belong to.
                        (true, Pane::Entries) => theme.heading(),
                        (false, _) => theme.text(),
                    };
                    frame.buffer_mut().set_style(line, style);
                    let count = count.to_string();
                    let count_width = u16::try_from(count.len()).unwrap_or(u16::MAX);
                    // One cell in from the group label, and one off the right edge, so the
                    // cursor bar reaches past the text on both sides.
                    let inner = Rect { x: line.x + 1, width: line.width.saturating_sub(2), ..line };
                    let room = inner.width.saturating_sub(count_width + GAP / 2);
                    let name = Line::from(text::fit(name(playlist), room));
                    frame.render_widget(name, Rect { width: room, ..inner });
                    let count_style = if at == selected { style } else { theme.detail() };
                    let x = inner.right().saturating_sub(count_width);
                    frame.render_widget(
                        Line::styled(count, count_style),
                        Rect { x, width: count_width, ..inner },
                    );
                }
            }
        }
    }

    #[expect(clippy::too_many_arguments, reason = "one draw call, one place it is made from")]
    fn draw_entries(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        columns: &[(Column, u16)],
        current: Current<'_>,
        known: &Rows,
        keymap: &Keymap,
        theme: Theme,
        wanted: &mut Vec<TrackRef>,
        targets: &mut Targets,
    ) {
        let smart = matches!(self.selected().map(|(p, _)| &p.kind), Some(Kind::Smart(_)));
        let Some(shown) = self.current_entries() else { return };
        let len = shown.entries.len();
        if len == 0 {
            let (message, guide) = if smart {
                (strings::NO_MATCHES, Vec::new())
            } else {
                let key = |action| keymap.keys(action).first().copied();
                let pages: Vec<_> = ADD_ON
                    .iter()
                    .filter_map(|&(page, add)| Some((key(page.action()), page, key(add)?)))
                    .collect();
                (strings::PLAYLIST_EMPTY, strings::add_tracks_on(&pages))
            };
            chrome::empty(frame, area, message, &guide, theme, targets);
            return;
        }
        table::header(frame, area, area.y, columns, theme);
        let rows = Rect { y: area.y + 1, height: area.height.saturating_sub(1), ..area };
        self.entries.settle(len, |_| true);
        let focused = self.focus == Pane::Entries;
        let window = self.entries.window(len, usize::from(rows.height));
        let Some(shown) = self.current_entries() else { return };
        for (y, at) in (rows.y..rows.bottom()).zip(window) {
            targets.add(Rect { y, height: 1, ..rows }, Target::Row(mouse::Pane::Entries, at));
            let entry = &shown.entries[at];
            let found = known.get(&entry.track);
            if found.is_none() {
                wanted.push(entry.track.clone());
            }
            let is_current = match current {
                Current::Entry(id) => entry.id == id,
                Current::Track(track) => &entry.track == track,
                Current::None => false,
            };
            let look = Look {
                current: is_current,
                selected: focused && at == self.entries.selected(),
                ..Look::default()
            };
            table::row(frame, rows, y, columns, found, look, theme);
        }
    }

    /// The list pane's rows: Favorites and lists, then smart playlists when there are any.
    fn rows(&self) -> Vec<Row> {
        let Some(summaries) = &self.summaries else { return Vec::new() };
        let mut rows = vec![Row::Group(strings::LOCAL_GROUP)];
        let smart = |i: &usize| matches!(summaries[*i].0.kind, Kind::Smart(_));
        rows.extend((0..summaries.len()).filter(|i| !smart(i)).map(Row::Playlist));
        let smart: Vec<Row> = (0..summaries.len()).filter(smart).map(Row::Playlist).collect();
        if !smart.is_empty() {
            rows.extend([Row::Blank, Row::Group(strings::SMART_GROUP)]);
            rows.extend(smart);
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
        let id = self.selected()?.0.id;
        self.shown.as_ref().filter(|shown| shown.id == id)
    }
}

/// What playing now an entry row may be.
#[derive(Debug, Clone, Copy)]
enum Current<'a> {
    /// The queue is bound to the shown playlist: the entry it plays.
    Entry(EntryId),
    /// Otherwise any entry holding the current track.
    Track(&'a TrackRef),
    None,
}

fn current(session: Option<&Session>, bound: bool) -> Current<'_> {
    let Some(pick) = session.and_then(|session| session.player().queue().current()) else {
        return Current::None;
    };
    match (bound, pick.origin) {
        (true, Origin::Source(id)) => Current::Entry(id),
        (true, _) => Current::None,
        (false, _) => Current::Track(&pick.track),
    }
}

/// Opens the name prompt for a new list.
fn create() -> Done {
    Done::Open(Box::new(Overlay::Prompt(Prompt::new(Naming::Create, ""))))
}

/// The divider between the panes at column `x`, through `area` from its title line down.
///
/// It crosses the split line on `split` and joins the page box's borders where no label
/// covers them.
fn divide(frame: &mut Frame, x: u16, area: Rect, split: u16, theme: Theme) {
    let buffer = frame.buffer_mut();
    let joint = |buffer: &mut ratatui::buffer::Buffer, y: u16, symbol: &str| {
        if let Some(cell) = buffer.cell_mut((x, y))
            && cell.symbol() == symbols::line::HORIZONTAL
        {
            cell.set_symbol(symbol);
        }
    };
    joint(buffer, area.y.saturating_sub(1), symbols::line::HORIZONTAL_DOWN);
    for y in area.y..area.bottom() {
        if y == split {
            joint(buffer, y, symbols::line::CROSS);
        } else if let Some(cell) = buffer.cell_mut((x, y)) {
            cell.set_symbol(symbols::line::VERTICAL).set_style(theme.border());
        }
    }
    joint(buffer, area.bottom(), symbols::line::HORIZONTAL_UP);
}

/// A playlist by its name; Favorites by the UI's.
fn name(playlist: &Playlist) -> &str {
    strings::playlist_name(playlist.name.as_deref())
}

fn title(row: Option<&TrackRow>) -> String {
    row.and_then(|row| row.info.title.clone()).unwrap_or_else(|| strings::UNKNOWN_TRACK.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::refs;

    fn entries(ids: &[u64]) -> Vec<Entry> {
        let entry =
            |&id: &u64| Entry { id: EntryId(id), track: refs::local(id.cast_signed()), info: None };
        ids.iter().map(entry).collect()
    }

    fn order(page: &PlaylistsPage) -> Vec<u64> {
        page.current_entries().unwrap().entries.iter().map(|entry| entry.id.0).collect()
    }

    #[test]
    fn only_failed_reads_retry() {
        let mut page = PlaylistsPage::new();
        let now = Instant::now();
        let Request::List { seq } = page.take_requests(true).remove(0) else { panic!() };
        page.listed(seq, None, now);
        assert!(page.take_requests(true).is_empty());
        let later = now + ROW_RETRY_DELAY;
        assert!(page.retry_due(later));
        let Request::List { seq } = page.take_requests(true).remove(0) else { panic!() };
        let list = Playlist { id: PlaylistId(7), name: None, kind: Kind::Favorites };
        page.listed(seq, Some(vec![(list, 1)]), later);
        let Request::Entries { seq, id } = page.take_requests(true).remove(0) else { panic!() };
        page.entries_read(seq, id, EntriesRead::Failed, later);
        assert!(!page.retry_due(later));
        assert!(page.take_requests(true).is_empty());
        let retry = later + ROW_RETRY_DELAY;
        assert!(page.retry_due(retry));
        let Request::Entries { seq, id } = page.take_requests(true).remove(0) else { panic!() };
        page.entries_read(seq, id, EntriesRead::Gone, retry);
        assert!(!page.retry_due(retry + ROW_RETRY_DELAY));
        assert!(page.take_requests(true).is_empty());
    }

    #[test]
    fn held_moves_make_one_write() {
        let mut page = PlaylistsPage::new();
        let list = Playlist { id: PlaylistId(7), name: Some("l".into()), kind: Kind::Normal };
        let Request::List { seq } = page.take_requests(true).remove(0) else { panic!() };
        page.listed(seq, Some(vec![(list, 3)]), Instant::now());
        let Request::Entries { seq, id } = page.take_requests(true).remove(0) else { panic!() };
        page.entries_read(
            seq,
            id,
            EntriesRead::Found(entries(&[1, 2, 3]), Total::default()),
            Instant::now(),
        );
        page.key(Action::PlaylistsSwitch, &Rows::default(), Instant::now());
        let start = Instant::now();
        page.key(Action::MoveDown, &Rows::default(), start);
        page.key(Action::MoveDown, &Rows::default(), start);
        assert_eq!(order(&page), [2, 3, 1], "shown at once");
        page.changed();
        assert!(page.take_requests(true).iter().all(|r| matches!(r, Request::List { .. })));
        assert_eq!(page.settle(Some(start)), None, "keys not yet at rest");
        let write = page.settle(Some(start + MOVE_SETTLE));
        assert_eq!(write, Some(Command::MoveEntry { id, entry: EntryId(1), to: 2 }));
        page.edit_started(id);
        page.entries_read(
            seq,
            id,
            EntriesRead::Found(entries(&[1, 2, 3]), Total::default()),
            start,
        );
        assert_eq!(order(&page), [2, 3, 1]);
        assert!(page.take_requests(true).is_empty());
        page.edit_finished(id);
        assert!(matches!(page.take_requests(true)[..], [Request::Entries { .. }]), "read again");
    }
}
