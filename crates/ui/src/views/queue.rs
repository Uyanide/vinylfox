//! The Queue page: 待播, what plays next in the order it plays, over the queue's source in
//! its own order.

use crate::views::chrome::{Hint, Title};
use provider::TrackRef;
use ratatui::Frame;
use ratatui::layout::Rect;

use crate::action::{Command, QueueEdit};
use crate::rows::Rows;
use crate::views::Done;
use crate::views::Outcome;
use crate::views::chrome;
use crate::views::keys::{Action, Keymap};
use crate::views::layout::Column;
use crate::views::list::List;
use crate::views::mouse::{self, Target, Targets};
use crate::views::overlay::{AddTo, Confirm, Overlay};
use crate::views::page::Page;
use crate::views::strings;
use crate::views::table::{self, Look};
use ::queue::{Ahead, EntryId, Origin, Queue, SourceEntry, StackEntry, StackId};
use playback::session::PlaybackView;
use playback::state::Source;

use crate::views::theme::Theme;

/// Upcoming rows 待播 lists after the current track: the stack first, the play order fills
/// the rest, so a stack this long or longer shows alone.
const AHEAD: usize = 5;
/// Rows the queue pane keeps on a short terminal; 待播 gives up rows before it goes below.
const QUEUE_MIN_ROWS: u16 = 3;
/// The pages an empty queue points to, where tracks are chosen to play.
const CHOOSE_ON: [Page; 3] = [Page::Search, Page::Playlists, Page::Local];

/// Whether the page has anything to list: the queue's entries, or a track playing.
pub fn listed(playback: Option<&PlaybackView<'_>>) -> bool {
    playback.is_some_and(|playback| {
        let queue = playback.queue;
        !queue.is_empty() || queue.current().is_some()
    })
}

#[derive(Debug, Default)]
pub struct QueuePage {
    focus: Pane,
    next_up: List,
    queue: List,
    /// The rows under the cursors, which they follow as the queue changes.
    next_anchor: Option<Anchor>,
    queue_anchor: Option<EntryId>,
    /// Put the cursor on the current track at the next draw.
    locate: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Pane {
    NextUp,
    #[default]
    Queue,
}

/// A row of 待播.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Current,
    /// Index in stack play order.
    Stack(usize),
    /// Index among the source entries left in this pass.
    Ahead(usize),
    /// Index among the opening entries of the next pass.
    NextPass(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Anchor {
    Current,
    Stack(StackId),
    Ahead(EntryId),
    NextPass(EntryId),
}

/// What 待播 lists: the current track, the stack, then the source entries that follow.
struct NextUp<'a> {
    current: Option<&'a TrackRef>,
    stack: &'a [StackEntry],
    ahead: Ahead<'a>,
}

impl<'a> NextUp<'a> {
    fn of(queue: &'a Queue) -> Self {
        let stack = queue.stack();
        let ahead = queue.ahead(AHEAD.saturating_sub(stack.len()));
        Self { current: queue.current().map(|pick| &pick.track), stack, ahead }
    }

    fn len(&self) -> usize {
        let ahead = self.ahead.this_pass.len() + self.ahead.next_pass.len();
        usize::from(self.current.is_some()) + self.stack.len() + ahead
    }

    fn row(&self, at: usize) -> Row {
        let at = match (self.current, at) {
            (Some(_), 0) => return Row::Current,
            (Some(_), _) => at - 1,
            (None, _) => at,
        };
        let this_pass = self.stack.len() + self.ahead.this_pass.len();
        match at {
            _ if at < self.stack.len() => Row::Stack(at),
            _ if at < this_pass => Row::Ahead(at - self.stack.len()),
            _ => Row::NextPass(at - this_pass),
        }
    }

    fn index(&self, row: Row) -> usize {
        let current = usize::from(self.current.is_some());
        match row {
            Row::Current => 0,
            Row::Stack(at) => current + at,
            Row::Ahead(at) => current + self.stack.len() + at,
            Row::NextPass(at) => current + self.stack.len() + self.ahead.this_pass.len() + at,
        }
    }

    fn track(&self, row: Row) -> Option<&'a TrackRef> {
        match row {
            Row::Current => self.current,
            Row::Stack(at) => self.stack.get(at).map(|entry| &entry.track),
            Row::Ahead(at) => self.ahead.this_pass.get(at).map(|entry| &entry.track),
            Row::NextPass(at) => self.ahead.next_pass.get(at).map(|entry| &entry.track),
        }
    }

    /// The row under a cursor at `at`, if the pane has rows.
    fn at(&self, at: usize) -> Option<Row> {
        (self.len() > 0).then(|| self.row(at))
    }

    fn anchor(&self, row: Row) -> Option<Anchor> {
        match row {
            Row::Current => Some(Anchor::Current),
            Row::Stack(at) => self.stack.get(at).map(|entry| Anchor::Stack(entry.id)),
            Row::Ahead(at) => self.ahead.this_pass.get(at).map(|entry| Anchor::Ahead(entry.id)),
            Row::NextPass(at) => {
                self.ahead.next_pass.get(at).map(|entry| Anchor::NextPass(entry.id))
            }
        }
    }

    fn find(&self, anchor: Anchor) -> Option<usize> {
        let row = match anchor {
            Anchor::Current => self.current.map(|_| Row::Current)?,
            Anchor::Stack(id) => Row::Stack(self.stack.iter().position(|entry| entry.id == id)?),
            Anchor::Ahead(id) => Row::Ahead(position(&self.ahead.this_pass, id)?),
            Anchor::NextPass(id) => Row::NextPass(position(&self.ahead.next_pass, id)?),
        };
        Some(self.index(row))
    }
}

impl QueuePage {
    /// Puts the cursor on the current track at the next draw, as when the page opens.
    pub fn locate(&mut self) {
        self.locate = true;
    }

    /// Focuses `pane` and, given a row, puts its cursor there.
    pub fn point(
        &mut self,
        pane: mouse::Pane,
        at: Option<usize>,
        playback: Option<&PlaybackView<'_>>,
    ) {
        let Some(queue) = playback.map(|playback| playback.queue) else { return };
        self.focus = if pane == mouse::Pane::NextUp { Pane::NextUp } else { Pane::Queue };
        let Some(at) = at else { return };
        match self.focus {
            Pane::NextUp => {
                let next = NextUp::of(queue);
                self.next_up.select(at);
                self.next_anchor = next.at(at).and_then(|row| next.anchor(row));
            }
            Pane::Queue => {
                self.queue.select(at);
                self.queue_anchor = queue.entries().get(at).map(|entry| entry.id);
            }
        }
    }

    pub fn key(
        &mut self,
        action: Action,
        playback: Option<&PlaybackView<'_>>,
        rows: &Rows,
    ) -> Done {
        let Some(queue) = playback.map(|playback| playback.queue) else {
            return Done::Page(Outcome::Ignored);
        };
        if action == Action::LeaveStation
            && matches!(playback.and_then(|s| s.source), Some(playback::Source::Station { .. }))
        {
            return Done::Page(Outcome::Run(Command::LeaveStation(queue.source_id())));
        }
        if action == Action::ClearQueue {
            if !listed(playback) {
                return Done::Page(Outcome::Ignored);
            }
            let message = strings::CONFIRM_CLEAR_QUEUE.to_owned();
            let command = Command::Queue(QueueEdit::Clear(queue.source_id()));
            return Done::Open(Box::new(Overlay::Confirm(Confirm::new(message, command))));
        }
        if action == Action::QueueAddTo {
            let next = self.resolve(queue);
            let track = match self.focus {
                Pane::NextUp => next.at(self.next_up.selected()).and_then(|row| next.track(row)),
                Pane::Queue => queue.entries().get(self.queue.selected()).map(|e| &e.track),
            };
            let Some(track) = track else { return Done::Page(Outcome::Ignored) };
            let title = rows.get(track).and_then(|row| row.info.title.clone());
            let title = title.unwrap_or_else(|| strings::UNKNOWN_TRACK.to_owned());
            let head = strings::adding(Some(&title), 1);
            return Done::Open(Box::new(Overlay::AddTo(AddTo::new(
                head,
                vec![track.clone()],
                None,
            ))));
        }
        Done::Page(self.navigate(action, queue))
    }

    fn navigate(&mut self, action: Action, queue: &Queue) -> Outcome {
        let next = self.resolve(queue);
        let edit = |edit| Outcome::Run(Command::Queue(edit));
        match action {
            Action::Locate => {
                self.locate = true;
                return Outcome::Redraw;
            }
            Action::SwitchPane => {
                self.focus = match self.focus {
                    Pane::NextUp => Pane::Queue,
                    Pane::Queue => Pane::NextUp,
                };
                return Outcome::Redraw;
            }
            _ => {}
        }
        match self.focus {
            Pane::NextUp => {
                let row = next.at(self.next_up.selected());
                match (action, row) {
                    (Action::Confirm, Some(Row::Stack(at))) => {
                        edit(QueueEdit::PlayNow(next.stack[at].id))
                    }
                    (Action::Confirm, Some(Row::Ahead(at))) => {
                        edit(QueueEdit::Pick(queue.source_id(), next.ahead.this_pass[at].id))
                    }
                    (Action::Confirm, Some(Row::NextPass(at))) => {
                        edit(QueueEdit::Pick(queue.source_id(), next.ahead.next_pass[at].id))
                    }
                    (Action::RemoveNext, Some(Row::Stack(at))) => {
                        edit(QueueEdit::Remove(next.stack[at].id))
                    }
                    (Action::RemoveNext, Some(Row::Ahead(at))) => {
                        edit(QueueEdit::Skip(queue.source_id(), next.ahead.this_pass[at].id))
                    }
                    // A skip lasts one pass, so the next pass has none to take.
                    (Action::RemoveNext, Some(Row::NextPass(_))) => Outcome::Ignored,
                    _ => {
                        if !self.next_up.act(action, next.len(), |_| true) {
                            return Outcome::Ignored;
                        }
                        let row = next.at(self.next_up.selected());
                        self.next_anchor = row.and_then(|row| next.anchor(row));
                        Outcome::Redraw
                    }
                }
            }
            Pane::Queue => {
                let entries = queue.entries();
                match (action, entries.get(self.queue.selected())) {
                    (Action::Confirm, Some(entry)) => {
                        edit(QueueEdit::Pick(queue.source_id(), entry.id))
                    }
                    (Action::AddNext, Some(entry)) => {
                        edit(QueueEdit::Push(queue.source_id(), entry.id))
                    }
                    _ => {
                        if !self.queue.act(action, entries.len(), |_| true) {
                            return Outcome::Ignored;
                        }
                        self.queue_anchor = entries.get(self.queue.selected()).map(|e| e.id);
                        Outcome::Redraw
                    }
                }
            }
        }
    }

    /// Draws the panes in `area`; tracks drawn without a known row go to `wanted`.
    #[expect(clippy::too_many_arguments, reason = "one draw call, one place it is made from")]
    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        columns: &[(Column, u16)],
        playback: Option<&PlaybackView<'_>>,
        known: &Rows,
        keymap: &Keymap,
        theme: Theme,
        wanted: &mut Vec<TrackRef>,
        targets: &mut Targets,
    ) {
        let Some(playback) = playback.filter(|&playback| listed(Some(playback))) else {
            let key = |page: Page| keymap.keys(page.action()).first().copied();
            let pages = CHOOSE_ON.map(|page| (key(page), page));
            let guide = strings::choose_tracks(&pages);
            chrome::empty(frame, area, strings::QUEUE_EMPTY, &guide, theme, targets);
            return;
        };
        let queue = playback.queue;
        let next = self.resolve(queue);
        table::header(frame, area, area.y, columns, theme);
        // Below the header: 待播's title and rows, then the queue's title and rows.
        let body = area.height.saturating_sub(1);
        let next_rows = (1 + AHEAD as u16).min(body.saturating_sub(2 + QUEUE_MIN_ROWS)).max(1);
        let next_title = area.y + 1;
        let next_area = Rect::new(area.x, next_title + 1, area.width, next_rows);
        let queue_title = next_area.bottom();
        let queue_area = Rect {
            y: queue_title + 1,
            height: area.bottom().saturating_sub(queue_title + 1),
            ..area
        };
        if queue_title >= area.bottom() {
            return;
        }
        let mut row = |y: u16, track: &TrackRef, look: Look| {
            let found = known.get(track);
            if found.is_none() {
                wanted.push(track.clone());
            }
            table::row(frame, area, y, columns, found, look, theme);
        };

        let current = match queue.current().map(|pick| pick.origin) {
            Some(Origin::Source(id)) => Some(id),
            _ => None,
        };
        let focused = self.focus == Pane::NextUp;
        let window = self.next_up.window(next.len(), usize::from(next_area.height));
        // A pane's title line takes the pointer as its rows do.
        let pane_area = |rows: Rect| Rect { y: rows.y - 1, height: rows.height + 1, ..rows };
        targets.add(pane_area(next_area), Target::Pane(mouse::Pane::NextUp));
        for (y, at) in (next_area.y..next_area.bottom()).zip(window) {
            targets.add(Rect { y, height: 1, ..area }, Target::Row(mouse::Pane::NextUp, at));
            let shown = next.row(at);
            let Some(track) = next.track(shown) else { continue };
            let selected = focused && at == self.next_up.selected();
            let is_current = shown == Row::Current;
            let queued = matches!(shown, Row::Stack(_));
            let failed = playback.unavailable.contains(track)
                || (is_current && current.is_some_and(|id| queue.failed(id)));
            let look = Look { current: is_current, queued, failed, selected, ..Look::default() };
            row(y, track, look);
        }
        let focused = self.focus == Pane::Queue;
        let entries = queue.entries();
        let window = self.queue.window(entries.len(), usize::from(queue_area.height));
        targets.add(pane_area(queue_area), Target::Pane(mouse::Pane::Queue));
        for (y, at) in (queue_area.y..queue_area.bottom()).zip(window) {
            targets.add(Rect { y, height: 1, ..area }, Target::Row(mouse::Pane::Queue, at));
            let entry = &entries[at];
            let failed = queue.failed(entry.id) || playback.unavailable.contains(&entry.track);
            let look = Look {
                current: current == Some(entry.id),
                queued: false,
                played: queue.passed(entry.id) && !failed,
                failed,
                selected: focused && at == self.queue.selected(),
                marked: false,
            };
            row(y, &entry.track, look);
        }
        if entries.is_empty() {
            chrome::empty(frame, queue_area, strings::SOURCE_EMPTY, &[], theme, targets);
        }

        let selected = next.at(self.next_up.selected());
        let titles = self.titles(playback, selected, keymap);
        for ((title, hints), y) in titles.into_iter().zip([next_title, queue_title]) {
            title.draw(frame, area, y, hints.into_iter().flatten(), theme, targets);
        }
    }

    fn titles(
        &self,
        playback: &PlaybackView<'_>,
        selected: Option<Row>,
        keymap: &Keymap,
    ) -> [(Title, [Option<Hint>; 3]); 2] {
        let queue = playback.queue;
        let hint = |action, label| Hint::of(keymap, action, label);
        let mut state = Vec::new();
        if queue.shuffle() {
            state.push(strings::SHUFFLE);
        }
        state.extend(strings::repeat_state(queue.repeat()));
        let add_to = hint(Action::QueueAddTo, strings::ADD_TO_PLAYLIST);
        let hints = match selected {
            Some(Row::Stack(_)) => [
                hint(Action::Confirm, strings::ROW_PLAY),
                hint(Action::RemoveNext, strings::ROW_REMOVE),
                add_to.clone(),
            ],
            Some(Row::Ahead(_)) => [
                hint(Action::Confirm, strings::ROW_PLAY),
                hint(Action::RemoveNext, strings::ROW_SKIP),
                add_to.clone(),
            ],
            Some(Row::NextPass(_)) => {
                [hint(Action::Confirm, strings::ROW_PLAY), add_to.clone(), None]
            }
            Some(Row::Current) => [add_to.clone(), None, None],
            None => [None, None, None],
        };
        let title = Title {
            name: strings::NEXT_UP.to_owned(),
            state: state.join(strings::SEPARATOR),
            focused: self.focus == Pane::NextUp,
            pane: mouse::Pane::NextUp,
        };
        let next = (title, hints);

        let mut state = Vec::new();
        match playback.source {
            Some(source) if source.bound().is_some() => state.push(strings::BOUND),
            Some(Source::Deleted { .. }) => state.push(strings::DELETED),
            _ => {}
        }
        let hints = match queue.entries().is_empty() {
            true => [None, None, None],
            false => [
                hint(Action::Confirm, strings::ROW_PLAY),
                hint(Action::AddNext, strings::action(Action::AddNext)),
                add_to,
            ],
        };
        let name = strings::source(playback.source);
        let title = Title {
            name,
            state: state.join(strings::SEPARATOR),
            focused: self.focus == Pane::Queue,
            pane: mouse::Pane::Queue,
        };
        [next, (title, hints)]
    }

    /// 待播's rows, with the cursors back on their anchors, or on the current track when
    /// asked to locate it.
    fn resolve<'a>(&mut self, queue: &'a Queue) -> NextUp<'a> {
        let next = NextUp::of(queue);
        let entries = queue.entries();
        if self.locate {
            let in_source = match queue.current().map(|pick| pick.origin) {
                Some(Origin::Source(id)) => queue.source_position(id),
                _ => None,
            };
            if let Some(at) = in_source {
                self.focus = Pane::Queue;
                self.queue.center(at);
            } else if next.current.is_some() {
                self.focus = Pane::NextUp;
                self.next_up.center(0);
            }
            self.locate = false;
        } else {
            if let Some(at) = self.queue_anchor.and_then(|id| queue.source_position(id)) {
                self.queue.select(at);
            }
            if let Some(at) = self.next_anchor.and_then(|anchor| next.find(anchor)) {
                self.next_up.select(at);
            }
        }
        self.queue.settle(entries.len(), |_| true);
        self.next_up.settle(next.len(), |_| true);
        self.queue_anchor = entries.get(self.queue.selected()).map(|entry| entry.id);
        self.next_anchor = next.at(self.next_up.selected()).and_then(|row| next.anchor(row));
        next
    }
}

fn position(entries: &[&SourceEntry], id: EntryId) -> Option<usize> {
    entries.iter().position(|entry| entry.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_up_rows_and_indices_agree() {
        let track = TrackRef { provider: "test".into(), id: "1".into() };
        let mut queue = Queue::new(fastrand::Rng::with_seed(1));
        queue.push_next(track.clone());
        let entry = SourceEntry { id: EntryId(1), track: track.clone() };
        let stack = queue.stack();
        // A short source shows an entry in both passes.
        let ahead = Ahead { this_pass: vec![&entry], next_pass: vec![&entry] };
        let next = NextUp { current: Some(&track), stack, ahead };
        let rows: Vec<Row> = (0..next.len()).map(|at| next.row(at)).collect();
        assert_eq!(rows, [Row::Current, Row::Stack(0), Row::Ahead(0), Row::NextPass(0)]);
        for (at, row) in rows.iter().enumerate() {
            assert_eq!(next.index(*row), at);
            assert_eq!(next.anchor(*row).and_then(|anchor| next.find(anchor)), Some(at));
        }
    }
}
