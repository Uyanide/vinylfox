use super::Outcome;
use super::window::{confirm_hint, dialog, dialog_hints, dialog_inner_width, hinted, wrapped_rows};
use crate::action::Command;
use crate::views::CandidateRequest;
use crate::views::key::Key;
use crate::views::keys::{Action, Keymap, Scope};
use crate::views::list::List;
use crate::views::mouse::{self, Target, Targets};
use crate::views::strings;
use crate::views::text;
use crate::views::theme::{SPACING, Theme};
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Wrap};
use store::read::Candidate;

/// Chooses where a lost track's references move: a candidate, or a track picked from the
/// list.
pub struct Relink {
    request: CandidateRequest,
    sent: bool,
    title: String,
    candidates: Result<Vec<Candidate>, &'static str>,
    list: List,
}

impl Relink {
    pub fn new(request: CandidateRequest, title: String) -> Self {
        Self {
            request,
            sent: false,
            title,
            candidates: Err(strings::LOOKING_UP),
            list: List::default(),
        }
    }

    pub fn into_title(self) -> String {
        self.title
    }

    pub fn take_request(&mut self) -> Option<CandidateRequest> {
        (!std::mem::replace(&mut self.sent, true)).then_some(self.request)
    }

    pub fn receive(&mut self, request: CandidateRequest, candidates: Option<Vec<Candidate>>) {
        if self.request == request {
            self.found(candidates);
        }
    }

    fn found(&mut self, candidates: Option<Vec<Candidate>>) {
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
                    Outcome::Run(Command::Relink { lost: self.request.lost, to: candidate.id })
                }
                None => Outcome::PickTarget(self.request.lost),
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
        let mut relink = Relink::new(CandidateRequest { lost: 1, seq: 1 }, String::new());
        let press = |relink: &mut Relink, key: &str| relink.key(key.parse().unwrap(), &keymap);
        // The note while looking up takes no cursor: picking from the list is the only row.
        assert!(matches!(press(&mut relink, "enter"), Outcome::PickTarget(1)));
        let live = relink.take_request().unwrap();
        assert!(relink.take_request().is_none());
        relink.receive(CandidateRequest { seq: 0, ..live }, None);
        assert_eq!(relink.candidates.as_ref().unwrap_err(), &strings::LOOKING_UP);
        relink.receive(live, None);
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
