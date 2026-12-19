use super::*;
use provider::TrackRef;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::symbols;
use ratatui::text::{Line, Span};

use crate::views::chrome::{self, Hint};
use crate::views::keys::{Action, Keymap};
use crate::views::layout::{Column, DIVIDER, LIST_PANE_WIDTH};
use crate::views::mouse::{Target, Targets};
use crate::views::page::Page;
use crate::views::table::{self, Look};
use crate::views::text;
use crate::views::theme::{CONTENT_INSET, GAP, Theme};
use ::queue::{EntryId, Origin};
use playback::session::Session;

/// The pages an empty playlist points to, with the action that adds tracks there.
const ADD_ON: [(Page, Action); 2] =
    [(Page::Local, Action::LocalAddTo), (Page::Queue, Action::QueueAddTo)];

impl PlaylistsPage {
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
            let name = selected
                .as_ref()
                .map(|playlist| (name(playlist), state))
                .or_else(|| self.saved().map(|s| (s.list.name.as_str(), "")));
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
        if let Some(s) = self.saved()
            && pane == Pane::Entries
            && !s.tracks.is_empty()
        {
            hints.push(hint(Action::Confirm, strings::ROW_PLAY));
            hints.extend(track::hints(None, keymap, Action::PushEntry, Some(Action::EntryAddTo)));
        }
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
        self.list.settle(rows.len(), |at| rows[at].selectable());
        let selected = self.list.selected();
        let window = self.list.window(rows.len(), usize::from(area.height));
        let Some(summaries) = &self.summaries else { return };
        for (y, at) in (area.y..area.bottom()).zip(window) {
            let line = Rect { y, height: 1, ..area };
            match rows[at] {
                Row::Blank => {}
                Row::Status(message) => {
                    let inner = Rect { x: line.x + 1, width: line.width.saturating_sub(2), ..line };
                    frame.render_widget(
                        Line::styled(text::fit(message, inner.width), theme.detail()),
                        inner,
                    );
                }
                Row::Group(label) => {
                    frame.render_widget(Line::styled(label, theme.heading()), line);
                }
                row @ (Row::Playlist(_) | Row::Remote(..)) => {
                    // Only a playlist takes the cursor, so only it takes a click: a double
                    // click on a heading would open the playlist under the cursor.
                    targets.add(line, Target::Row(mouse::Pane::Playlists, at));
                    let (label, count) = match row {
                        Row::Playlist(i) => (name(&summaries[i].0), Some(summaries[i].1)),
                        Row::Remote(g, i) => {
                            let l = &self.remote[g].lists[i].list;
                            (l.name.as_str(), l.count)
                        }
                        _ => unreachable!(),
                    };
                    let style = match (at == selected, self.focus) {
                        (true, Pane::List) => theme.selected(),
                        // As the filter dialog's dimension the values belong to.
                        (true, Pane::Entries) => theme.heading(),
                        (false, _) => theme.text(),
                    };
                    frame.buffer_mut().set_style(line, style);
                    let count = count.map(|n| n.to_string()).unwrap_or_default();
                    let count_width = u16::try_from(count.len()).unwrap_or(u16::MAX);
                    // One cell in from the group label, and one off the right edge, so the
                    // cursor bar reaches past the text on both sides.
                    let inner = Rect { x: line.x + 1, width: line.width.saturating_sub(2), ..line };
                    let room = inner.width.saturating_sub(count_width + GAP / 2);
                    let name = Line::from(text::fit(label, room));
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
        if let Some((g, i)) = self.remote_row() {
            let source = Some(self.remote[g].name);
            let s = &mut self.remote[g].lists[i];
            if s.tracks.is_empty() {
                let guide = chrome::retry_guide(
                    keymap,
                    self.focus == Pane::Entries && matches!(s.status, remote::Load::Failed(_)),
                );
                chrome::empty(frame, area, s.status.message(), &guide, theme, targets);
                return;
            }
            table::header(frame, area, area.y, columns, theme);
            let visible = s.cursor.window(s.tracks.len(), usize::from(area.height - 1));
            for (y, at) in (area.y + 1..).zip(visible) {
                let item = &s.tracks[at];
                let snapshot = item.info.as_ref().map(|info| TrackRow {
                    info: info.clone(),
                    source,
                    ..Default::default()
                });
                let row = snapshot.as_ref().or_else(|| known.get(&item.track));
                if row.is_none() {
                    wanted.push(item.track.clone());
                }
                targets.add(Rect { y, height: 1, ..area }, Target::Row(mouse::Pane::Entries, at));
                let look = Look {
                    failed: !item.playable,
                    current: matches!(current,Current::Track(t) if t==&item.track),
                    selected: self.focus == Pane::Entries && s.cursor.selected() == at,
                    ..Default::default()
                };
                table::row(frame, area, y, columns, row, look, theme);
            }
            return;
        }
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
