//! The Queue page: the Next-Up stack over the source in play order, in one list.

use provider::TrackRef;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::action::{Command, QueueEdit};
use crate::queue::{EntryId, Origin, Queue, StackId};
use crate::rows::Rows;
use crate::session::Session;
use crate::state::Source;
use crate::ui::Outcome;
use crate::ui::chrome;
use crate::ui::keys::Action;
use crate::ui::layout::Column;
use crate::ui::list::List;
use crate::ui::strings;
use crate::ui::table;
use crate::ui::theme::{GAP, SPACING, Theme};

#[derive(Debug, Default)]
pub struct QueuePage {
    list: List,
    /// The entry under the cursor, which it follows as the queue changes.
    anchor: Option<Anchor>,
    /// Put the cursor on the current track at the next draw.
    locate: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Anchor {
    Playing,
    Stack(StackId),
    Source(EntryId),
}

/// One row of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    StackHeader,
    /// The current track, taken from the stack.
    Playing,
    /// Index in stack play order.
    Stack(usize),
    /// Between the sections.
    Gap,
    SourceHeader,
    /// Index in source play order.
    Source(usize),
}

impl Row {
    fn selectable(self) -> bool {
        matches!(self, Self::Playing | Self::Stack(_) | Self::Source(_))
    }
}

/// Where each part of the list sits; the stack section shows while it has rows.
#[derive(Debug, Clone, Copy)]
struct Sections {
    playing: bool,
    stack: usize,
    source: usize,
}

impl Sections {
    fn of(queue: &Queue) -> Self {
        let playing = queue.current().is_some_and(|pick| matches!(pick.origin, Origin::Stack(_)));
        Self { playing, stack: queue.stack().len(), source: queue.play_order().len() }
    }

    fn stacked(self) -> bool {
        self.playing || self.stack > 0
    }

    /// Index of the source header.
    fn source_header(self) -> usize {
        if self.stacked() { 1 + usize::from(self.playing) + self.stack + 1 } else { 0 }
    }

    fn len(self) -> usize {
        self.source_header() + 1 + self.source
    }

    fn row(self, at: usize) -> Row {
        let header = self.source_header();
        if at >= header {
            return if at == header { Row::SourceHeader } else { Row::Source(at - header - 1) };
        }
        let playing = usize::from(self.playing);
        match at {
            0 => Row::StackHeader,
            1 if self.playing => Row::Playing,
            _ if at == header - 1 => Row::Gap,
            _ => Row::Stack(at - 1 - playing),
        }
    }

    fn index(self, row: Row) -> usize {
        let playing = usize::from(self.playing);
        match row {
            Row::StackHeader => 0,
            Row::Playing => 1,
            Row::Stack(at) => 1 + playing + at,
            Row::Gap => self.source_header() - 1,
            Row::SourceHeader => self.source_header(),
            Row::Source(at) => self.source_header() + 1 + at,
        }
    }
}

impl QueuePage {
    /// Puts the cursor on the current track at the next draw, as when the page opens.
    pub fn locate(&mut self) {
        self.locate = true;
    }

    pub fn key(&mut self, action: Action, session: Option<&Session>) -> Outcome {
        let Some(queue) = session.map(|session| session.player().queue()) else {
            return Outcome::Ignored;
        };
        let rows = self.resolve(queue);
        let edit = |edit| Outcome::Run(Command::Queue(edit));
        let row = rows.row(self.list.selected());
        let stack_id = |at: usize| queue.stack()[at].id;
        match (action, row) {
            (Action::Locate, _) => {
                self.locate = true;
                Outcome::Redraw
            }
            (Action::Confirm, Row::Source(at)) => {
                source_id(queue, at).map_or(Outcome::Ignored, |id| edit(QueueEdit::Pick(id)))
            }
            (Action::Confirm, Row::Stack(at)) => edit(QueueEdit::PlayNow(stack_id(at))),
            (Action::AddNext, Row::Source(at)) => {
                source_id(queue, at).map_or(Outcome::Ignored, |id| edit(QueueEdit::Push(id)))
            }
            (Action::RemoveNext, Row::Stack(at)) => edit(QueueEdit::Remove(stack_id(at))),
            (Action::MoveUp, Row::Stack(at)) if at > 0 => {
                edit(QueueEdit::Move { id: stack_id(at), to: at - 1 })
            }
            (Action::MoveDown, Row::Stack(at)) if at + 1 < rows.stack => {
                edit(QueueEdit::Move { id: stack_id(at), to: at + 1 })
            }
            _ => {
                let selectable = |at| rows.row(at).selectable();
                if !self.list.act(action, rows.len(), selectable) {
                    return Outcome::Ignored;
                }
                self.anchor = anchor(queue, rows.row(self.list.selected()));
                Outcome::Redraw
            }
        }
    }

    /// Draws the list in `area`; tracks drawn without a known row go to `wanted`.
    #[expect(clippy::too_many_arguments, reason = "one draw call, one place it is made from")]
    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        columns: &[(Column, u16)],
        session: Option<&Session>,
        known: &Rows,
        theme: Theme,
        wanted: &mut Vec<TrackRef>,
    ) {
        let listed = |session: &&Session| {
            let queue = session.player().queue();
            !queue.is_empty() || queue.current().is_some()
        };
        let Some(session) = session.filter(listed) else {
            let line = Line::from(strings::QUEUE_EMPTY).style(theme.text());
            chrome::put(frame, line, area.x, area.y, area.right());
            return;
        };
        let queue = session.player().queue();
        table::header(frame, area, area.y, columns, theme);
        let top = area.y + 1 + SPACING;
        let height = area.bottom().saturating_sub(top);
        let rows = self.resolve(queue);
        let order = queue.play_order();
        let window = self.list.window(rows.len(), usize::from(height));
        for (y, at) in (top..area.bottom()).zip(window) {
            let selected = at == self.list.selected();
            let row = rows.row(at);
            let (track, style) = match row {
                Row::StackHeader => {
                    let count = Span::styled(queue.stack().len().to_string(), theme.detail());
                    header(frame, area, y, Span::styled(strings::NEXT_UP, theme.heading()), count);
                    continue;
                }
                Row::SourceHeader => {
                    let name = strings::source(session.source());
                    let mut state = Vec::new();
                    if queue.shuffle() {
                        state.push(strings::SHUFFLE);
                    }
                    match session.source() {
                        Some(source) if source.bound().is_some() => state.push(strings::BOUND),
                        Some(Source::Deleted { .. }) => state.push(strings::DELETED),
                        _ => {}
                    }
                    let state = Span::styled(state.join(strings::SEPARATOR), theme.detail());
                    header(frame, area, y, Span::styled(name, theme.heading()), state);
                    continue;
                }
                Row::Gap => continue,
                Row::Playing => {
                    let Some(pick) = queue.current() else { continue };
                    (&pick.track, theme.current())
                }
                Row::Stack(at) => (&queue.stack()[at].track, theme.text()),
                Row::Source(at) => {
                    let Some(entry) = order.get(at) else { continue };
                    let style = if order.current == Some(at) {
                        theme.current()
                    } else if at < order.played {
                        theme.detail()
                    } else {
                        theme.text()
                    };
                    (&entry.track, style)
                }
            };
            let style = if selected { theme.selected() } else { style };
            let row = known.get(track);
            if row.is_none() {
                wanted.push(track.clone());
            }
            table::row(frame, area, y, columns, row, style);
        }
    }

    /// The list's rows with the cursor back on its anchor, or on the current track when
    /// asked to locate it.
    fn resolve(&mut self, queue: &Queue) -> Sections {
        let rows = Sections::of(queue);
        let order = queue.play_order();
        let current =
            if rows.playing { Some(Row::Playing) } else { order.current.map(Row::Source) };
        if self.locate {
            if let Some(current) = current {
                self.list.center(rows.index(current));
            }
            self.locate = false;
        } else if let Some(found) = self.anchor.and_then(|anchor| find(queue, rows, anchor)) {
            self.list.select(found);
        }
        self.list.settle(rows.len(), |at| rows.row(at).selectable());
        self.anchor = anchor(queue, rows.row(self.list.selected()));
        rows
    }
}

fn source_id(queue: &Queue, at: usize) -> Option<EntryId> {
    queue.play_order().get(at).map(|entry| entry.id)
}

fn anchor(queue: &Queue, row: Row) -> Option<Anchor> {
    match row {
        Row::Playing => Some(Anchor::Playing),
        Row::Stack(at) => queue.stack().get(at).map(|entry| Anchor::Stack(entry.id)),
        Row::Source(at) => source_id(queue, at).map(Anchor::Source),
        Row::StackHeader | Row::Gap | Row::SourceHeader => None,
    }
}

/// The row of `anchor`, if its entry is still there.
fn find(queue: &Queue, rows: Sections, anchor: Anchor) -> Option<usize> {
    let row = match anchor {
        Anchor::Playing => rows.playing.then_some(Row::Playing)?,
        Anchor::Stack(id) => Row::Stack(queue.stack().iter().position(|entry| entry.id == id)?),
        Anchor::Source(id) => Row::Source(queue.play_order().position(id)?),
    };
    Some(rows.index(row))
}

/// A section header: its title, then what backs it up.
fn header(frame: &mut Frame, area: Rect, y: u16, title: Span<'static>, after: Span<'static>) {
    let gap = Span::raw(" ".repeat(GAP.into()));
    chrome::put(frame, Line::from(vec![title, gap, after]), area.x, y, area.right());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_place_the_sections() {
        let rows = Sections { playing: true, stack: 2, source: 3 };
        let all: Vec<Row> = (0..rows.len()).map(|at| rows.row(at)).collect();
        use Row::*;
        assert_eq!(
            all,
            [
                StackHeader,
                Playing,
                Stack(0),
                Stack(1),
                Gap,
                SourceHeader,
                Source(0),
                Source(1),
                Source(2)
            ]
        );
        for (at, row) in all.iter().enumerate() {
            assert_eq!(rows.index(*row), at);
        }
        let plain = Sections { playing: false, stack: 0, source: 2 };
        assert_eq!(plain.row(0), SourceHeader);
        assert_eq!(plain.row(2), Source(1));
    }
}
