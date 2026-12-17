//! The Local page: the library's tracks under a filter, the filter shown in a line above
//! them.
//!
//! Filtering and counting run off the main thread on the catalog; the page shows the last
//! result and asks again whenever the filter or the catalog changes.

use std::collections::HashSet;
use std::sync::Arc;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::action::{Command, Tracks};
use crate::library::catalog::{Catalog, Choice, Filtered};
use crate::library::filter::{Dimension, FilterSet, Value};
use crate::library::index::Mark;
use crate::refs;
use crate::rows::{Rows, TrackRow};
use crate::ui::Outcome;
use crate::ui::chrome::{self, Hint};
use crate::ui::filter::FilterDialog;
use crate::ui::input;
use crate::ui::keys::{Action, Keymap};
use crate::ui::layout::Column;
use crate::ui::list::List;
use crate::ui::mouse::{self, Target, Targets};
use crate::ui::overlay::{AddTo, Confirm, Naming, Overlay, Prompt, Relink};
use crate::ui::strings;
use crate::ui::table::{self, Look};
use crate::ui::text;
use crate::ui::theme::{GAP, Theme};
use provider::TrackRef;

#[derive(Default)]
pub struct LocalPage {
    catalog: Option<Arc<Catalog>>,
    /// The filter as the user set it; `shown` may still be for an earlier one.
    filter: FilterSet,
    shown: Option<Shown>,
    /// Numbers the requests; only the latest one's result is taken.
    seq: u64,
    /// The filter or the catalog changed since the last request.
    stale: bool,
    list: List,
    /// The track under the cursor, which the cursor follows into a new result.
    anchor: Option<i64>,
    /// A lost track whose relink target is picked from the list, with its title.
    picking: Option<(i64, String)>,
    /// A lost track whose candidates the relink dialog waits for.
    candidates: Option<i64>,
    /// The library's roots as the last sync found them; `None` before the first one ends.
    roots: Option<Roots>,
    /// Tracks selected for adding to a playlist, all in the shown result.
    marked: HashSet<i64>,
}

/// The roots a sync found: what an empty library means depends on them.
#[derive(Clone, Copy)]
struct Roots {
    configured: usize,
    offline: usize,
}

/// The last result: what a filter set selected.
struct Shown {
    filter: FilterSet,
    tracks: Arc<[i64]>,
    /// Per dimension, in [`Dimension::ALL`] order.
    choices: Vec<Vec<Choice>>,
}

/// A filter run the page asks for.
pub struct Request {
    pub catalog: Arc<Catalog>,
    pub filter: FilterSet,
    pub seq: u64,
}

/// What a key did on the page: as any page's, or an overlay to open.
pub enum Done {
    Page(Outcome),
    Local(Value),
    Playlist(crate::playlists::PlaylistId),
    Open(Box<Overlay>),
    /// Tells why the key did nothing.
    Refuse(&'static str),
}

impl LocalPage {
    pub fn set_catalog(&mut self, catalog: Arc<Catalog>) {
        self.catalog = Some(catalog);
        self.stale = true;
    }

    /// `offline` is `None` when no walk of them finished; the last count stays.
    pub fn set_roots(&mut self, configured: usize, offline: Option<usize>) {
        let last = self.roots.map_or(0, |roots| roots.offline);
        self.roots = Some(Roots { configured, offline: offline.unwrap_or(last) });
    }

    /// Whether a rescan can find anything: `false` once a sync found no roots configured.
    pub fn scannable(&self) -> bool {
        self.roots.is_none_or(|roots| roots.configured > 0)
    }

    /// The filter run to ask for, once per change.
    pub fn take_request(&mut self) -> Option<Request> {
        let catalog = self.catalog.clone().filter(|_| self.stale)?;
        self.stale = false;
        self.seq += 1;
        Some(Request { catalog, filter: self.filter.clone(), seq: self.seq })
    }

    /// The lost track whose relink candidates to look up, once.
    pub fn take_candidates(&mut self) -> Option<i64> {
        self.candidates.take()
    }

    /// Takes the result of request `seq` when it is the latest.
    pub fn filtered(&mut self, seq: u64, filtered: Filtered) {
        if seq != self.seq {
            return;
        }
        let tracks: Arc<[i64]> = filtered.tracks.into();
        // A selected track the result hides would be acted on unseen.
        if !self.marked.is_empty() {
            let shown: HashSet<i64> = tracks.iter().copied().collect();
            self.marked.retain(|id| shown.contains(id));
        }
        let at = self.anchor.and_then(|id| tracks.iter().position(|&each| each == id));
        self.list.select(at.unwrap_or(0));
        self.list.settle(tracks.len(), |_| true);
        self.anchor = tracks.get(self.list.selected()).copied();
        self.shown = Some(Shown { filter: filtered.filter, tracks, choices: filtered.choices });
    }

    pub fn filter(&self) -> &FilterSet {
        &self.filter
    }

    /// The last result's choices of `dimension`.
    pub fn choices(&self, dimension: Dimension) -> &[Choice] {
        let at = Dimension::ALL.iter().position(|&each| each == dimension).unwrap_or(0);
        self.shown.as_ref().and_then(|shown| shown.choices.get(at)).map_or(&[], Vec::as_slice)
    }

    pub fn open(&mut self, value: Value) {
        self.filter = FilterSet::default();
        self.shown = None;
        self.marked.clear();
        self.toggle(value);
    }

    pub fn toggle(&mut self, value: Value) {
        self.filter.toggle(value);
        self.stale = true;
    }

    pub fn clear(&mut self, dimension: Dimension) {
        self.stale |= self.filter.count(dimension) > 0;
        self.filter.clear(dimension);
    }

    /// Without values chosen there, the result stays as it is.
    pub fn toggle_excluded(&mut self, dimension: Dimension) {
        self.stale |= self.filter.count(dimension) > 0;
        self.filter.toggle_excluded(dimension);
    }

    /// Whether the library has tracks to list, once read.
    pub fn listed(&self) -> bool {
        self.catalog.as_ref().is_some_and(|catalog| catalog.len() > 0)
    }

    /// The counts at the bottom: the library's tracks, the matches while filtered, and the
    /// rows selected.
    pub fn counts(&self) -> Option<String> {
        let all = self.catalog.as_ref()?.len();
        if all == 0 {
            return None;
        }
        let mut counts = match &self.shown {
            Some(shown) if !shown.filter.is_empty() => {
                strings::filtered_count(shown.tracks.len(), all)
            }
            _ => strings::track_count(all),
        };
        if !self.marked.is_empty() {
            counts.push_str(strings::SEPARATOR);
            counts.push_str(&strings::marked_count(self.marked.len()));
        }
        Some(counts)
    }

    /// Stops picking a relink target; `false` when none was being picked.
    pub fn cancel(&mut self) -> bool {
        self.picking.take().is_some()
    }

    /// Unselects every selected track; `false` when none was.
    pub fn unmark(&mut self) -> bool {
        let any = !self.marked.is_empty();
        self.marked.clear();
        any
    }

    /// Takes the relink target of lost track `lost` from the cursor.
    pub fn pick_target(&mut self, lost: i64, title: String) {
        self.picking = Some((lost, title));
    }

    /// Puts the cursor on row `at`, if given.
    pub fn point(&mut self, at: Option<usize>) {
        if let Some(at) = at {
            self.list.select(at);
            self.anchor = self.under_cursor();
        }
    }

    pub fn key(&mut self, action: Action, rows: &Rows) -> Done {
        let page = Done::Page;
        let track = self.under_cursor();
        let row = track.and_then(|id| rows.get(&refs::local(id)));
        let lost = is_lost(row);
        let title = || {
            row.and_then(|row| row.info.title.clone())
                .unwrap_or_else(|| strings::UNKNOWN_TRACK.to_owned())
        };
        let picking = self.picking.is_some();
        match action {
            // Filtering stays while picking: it narrows the list to the target.
            Action::Filter if self.listed() => {
                Done::Open(Box::new(Overlay::Filter(FilterDialog::default())))
            }
            Action::SaveSmart if self.listed() && !picking => Done::Open(Box::new(
                Overlay::Prompt(Prompt::new(Naming::Smart(Box::new(self.filter.clone())), "")),
            )),
            Action::Confirm => {
                let Some(id) = track else { return page(Outcome::Ignored) };
                if let Some((from_id, from)) = self.picking.clone() {
                    // Only a present track, known to be one, can take the references.
                    if row.is_none() || lost {
                        return Done::Refuse(strings::TARGET_NOT_PRESENT);
                    }
                    // Picking goes on until the relink runs: a cancelled confirmation picks again.
                    let message = strings::confirm_relink(&from, &title());
                    let command = Command::Relink { lost: from_id, to: id };
                    return Done::Open(Box::new(Overlay::Confirm(Confirm::new(message, command))));
                }
                let Some(shown) = &self.shown else { return page(Outcome::Ignored) };
                page(Outcome::Run(Command::PlayFilter {
                    tracks: Tracks(Arc::clone(&shown.tracks)),
                    start: Some(id),
                    name: self.describe(),
                }))
            }
            Action::PushTrack => match track {
                // Pushed, it would only be skipped with a notice when its turn comes.
                Some(_) if !picking && unplayable(row) => Done::Refuse(strings::NOT_PUSHABLE),
                Some(id) if !picking => {
                    page(Outcome::Run(Command::PushTrack(refs::local(id), None)))
                }
                _ => page(Outcome::Ignored),
            },
            Action::Select => {
                let Some(id) = track.filter(|_| !picking) else { return page(Outcome::Ignored) };
                if !self.marked.remove(&id) {
                    self.marked.insert(id);
                }
                // On to the next row, so a run of rows is selected by holding the key.
                let len = self.shown.as_ref().map_or(0, |shown| shown.tracks.len());
                self.list.act(Action::Down, len, |_| true);
                self.anchor = self.under_cursor();
                page(Outcome::Redraw)
            }
            Action::LocalAddTo if !picking => {
                let Some(shown) = &self.shown else { return page(Outcome::Ignored) };
                let tracks: Vec<i64> = match self.marked.is_empty() {
                    true => track.into_iter().collect(),
                    false => {
                        shown.tracks.iter().copied().filter(|id| self.marked.contains(id)).collect()
                    }
                };
                if tracks.is_empty() {
                    return page(Outcome::Ignored);
                }
                let one = (tracks.len() == 1).then(|| {
                    let row = rows.get(&refs::local(tracks[0]));
                    row.and_then(|row| row.info.title.clone())
                        .unwrap_or_else(|| strings::UNKNOWN_TRACK.to_owned())
                });
                let head = strings::adding(one.as_deref(), tracks.len());
                let tracks = tracks.into_iter().map(refs::local).collect();
                Done::Open(Box::new(Overlay::AddTo(AddTo::new(head, tracks, None))))
            }
            Action::Relink => match track {
                Some(id) if lost && !picking => {
                    self.candidates = Some(id);
                    Done::Open(Box::new(Overlay::Relink(Relink::new(id, title()))))
                }
                _ => page(Outcome::Ignored),
            },
            Action::Filter | Action::SaveSmart | Action::LocalAddTo => page(Outcome::Ignored),
            _ => {
                let len = self.shown.as_ref().map_or(0, |shown| shown.tracks.len());
                if !self.list.act(action, len, |_| true) {
                    return page(Outcome::Ignored);
                }
                self.anchor = self.under_cursor();
                page(Outcome::Redraw)
            }
        }
    }

    /// Keys for the row under the cursor: a missing or broken one is relinked, an
    /// unsupported one has none that helps, any other is played or queued.
    ///
    /// A track outside the library plays while its file is there, and relinks too.
    fn row_hints(&self, known: &Rows, keymap: &Keymap) -> impl Iterator<Item = Hint> {
        let hint = |action, label| Hint::of(keymap, action, label);
        let row = self.under_cursor().and_then(|id| known.get(&refs::local(id)));
        let outside = row.is_some_and(|row| row.mark == Some(Mark::Outside));
        let mut hints = match self.under_cursor() {
            None => Vec::new(),
            Some(_) if is_lost(row) && !outside => {
                vec![hint(Action::Relink, strings::ROW_RELINK)]
            }
            Some(_) if unplayable(row) => Vec::new(),
            Some(_) => vec![
                hint(Action::Confirm, strings::ROW_PLAY),
                hint(Action::PushTrack, strings::action(Action::PushTrack)),
            ],
        };
        if self.under_cursor().is_some() {
            hints.push(hint(Action::LocalAddTo, strings::ADD_TO_PLAYLIST));
        }
        if outside {
            hints.push(hint(Action::Relink, strings::ROW_RELINK));
        }
        hints.into_iter().flatten()
    }

    fn under_cursor(&self) -> Option<i64> {
        self.shown.as_ref().and_then(|shown| shown.tracks.get(self.list.selected()).copied())
    }

    /// The shown filter in words, as the filter line reads.
    fn describe(&self) -> String {
        match self.filter_parts() {
            Some(parts) => parts
                .into_iter()
                .map(|(label, values)| label + &values)
                .collect::<Vec<_>>()
                .join(strings::SEPARATOR),
            None => strings::ALL_TRACKS.to_owned(),
        }
    }

    /// The shown result's filter, a label and the chosen values per dimension; `None` for
    /// no filter.
    fn filter_parts(&self) -> Option<Vec<(String, String)>> {
        let shown = self.shown.as_ref().filter(|shown| !shown.filter.is_empty())?;
        let parts = Dimension::ALL
            .into_iter()
            .zip(&shown.choices)
            .filter(|(dimension, _)| shown.filter.count(*dimension) > 0)
            .map(|(dimension, choices)| {
                let names: Vec<String> = choices
                    .iter()
                    .filter(|choice| shown.filter.contains(&choice.value))
                    .map(|choice| strings::choice(&choice.name))
                    .collect();
                strings::filter_part(dimension, shown.filter.is_excluded(dimension), &names)
            })
            .collect();
        Some(parts)
    }

    /// The filter line: labels and separators faint, values plain.
    fn filter_line(&self, width: u16, theme: Theme) -> Line<'static> {
        let Some(parts) = self.filter_parts() else {
            return Line::styled(text::fit(strings::ALL_TRACKS, width), theme.detail());
        };
        let mut spans = Vec::new();
        for (at, (label, values)) in parts.into_iter().enumerate() {
            if at > 0 {
                spans.push(Span::styled(strings::SEPARATOR, theme.detail()));
            }
            spans.push(Span::styled(label, theme.detail()));
            spans.push(Span::styled(values, theme.text()));
        }
        Line::from(text::fit_spans(spans, width))
    }

    /// Draws the page in `area`; tracks drawn without a known row go to `wanted`.
    #[expect(clippy::too_many_arguments, reason = "one draw call, one place it is made from")]
    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        columns: &[(Column, u16)],
        current: Option<&TrackRef>,
        known: &Rows,
        keymap: &Keymap,
        theme: Theme,
        wanted: &mut Vec<TrackRef>,
        targets: &mut Targets,
    ) {
        let Some(catalog) = &self.catalog else { return };
        let key = |action| keymap.keys(action).first().copied();
        if catalog.len() == 0 {
            // Until a sync tells the roots, the empty library has no explanation yet.
            let Some(roots) = self.roots else { return };
            let (message, guide) = if roots.configured == 0 {
                (strings::NO_ROOTS, strings::add_roots(key(Action::Settings)))
            } else if roots.offline == roots.configured {
                (
                    strings::ROOTS_OFFLINE,
                    strings::rescan_when(strings::MOUNTED, key(Action::Rescan)),
                )
            } else {
                (
                    strings::LIBRARY_EMPTY,
                    strings::rescan_when(strings::FILES_ADDED, key(Action::Rescan)),
                )
            };
            chrome::empty(frame, area, message, &guide, theme, targets);
            return;
        }
        if area.height == 0 {
            return;
        }
        let top = Rect { height: 1, ..area };
        // From the filter line down, which takes the pointer as the rows do.
        targets.add(area, Target::Pane(mouse::Pane::Local));
        if self.picking.is_some() {
            let head = Line::styled(strings::PICKING_TARGET, theme.detail());
            let x = top.x + chrome::width(&head) + GAP;
            let room = top.right().saturating_sub(x);
            let hints = [
                Hint::of(keymap, Action::Confirm, strings::CONFIRM),
                Some(Hint::new(input::fixed_key(input::LEAVE_KEY), strings::CANCEL)),
            ];
            let hints = chrome::fitting(hints.into_iter().flatten(), room, theme, true);
            frame.render_widget(head, top);
            frame.render_widget(hints.line(), Rect { x, width: room, ..top });
            hints.take_pointer(frame, (x, top.y), Some(mouse::Pane::Local), theme, targets);
        } else {
            // The row's keys at the right, as the Queue page's pane titles carry them; they
            // take at most half the line, the filter the rest.
            let hints = chrome::fitting(self.row_hints(known, keymap), area.width / 2, theme, true);
            let hints_width = hints.width();
            let gap = if hints_width == 0 { 0 } else { GAP };
            // Of the shown result, not the pending one. Drawn in its own room: a line's style
            // fills the area it is drawn in, and would fade the keys drawn over it.
            let room = area.width.saturating_sub(hints_width + gap);
            let filter = self.filter_line(room, theme);
            frame.render_widget(filter, Rect { width: room.min(top.width), ..top });
            let at = Rect { x: top.right().saturating_sub(hints_width), width: hints_width, ..top };
            frame.render_widget(hints.line(), at);
            hints.take_pointer(frame, (at.x, at.y), Some(mouse::Pane::Local), theme, targets);
        }
        let Some(shown) = &self.shown else { return };
        let body = Rect { y: area.y + 1, height: area.height.saturating_sub(1), ..area };
        if shown.tracks.is_empty() {
            chrome::empty(
                frame,
                body,
                strings::NO_MATCHES,
                &strings::change_filter(key(Action::Filter)),
                theme,
                targets,
            );
            return;
        }
        if body.height == 0 {
            return;
        }
        table::header(frame, body, body.y, columns, theme);
        let rows = Rect { y: body.y + 1, height: body.height.saturating_sub(1), ..body };
        self.list.settle(shown.tracks.len(), |_| true);
        let window = self.list.window(shown.tracks.len(), usize::from(rows.height));
        for (y, at) in (rows.y..rows.bottom()).zip(window) {
            targets.add(Rect { y, height: 1, ..rows }, Target::Row(mouse::Pane::Local, at));
            let track = refs::local(shown.tracks[at]);
            let found = known.get(&track);
            if found.is_none() {
                wanted.push(track.clone());
            }
            let look = Look {
                current: current == Some(&track),
                selected: at == self.list.selected(),
                marked: self.marked.contains(&shown.tracks[at]),
                ..Look::default()
            };
            table::row(frame, rows, y, columns, found, look, theme);
        }
    }
}

/// A lost row, which can be relinked but not take references.
fn is_lost(row: Option<&TrackRow>) -> bool {
    row.is_some_and(|row| matches!(row.mark, Some(Mark::Missing | Mark::Broken | Mark::Outside)))
}

/// A row whose track is known not to play: its file is gone or its format undecoded.
pub(super) fn unplayable(row: Option<&TrackRow>) -> bool {
    row.is_some_and(|row| {
        matches!(row.mark, Some(Mark::Missing | Mark::Broken | Mark::Unsupported))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::catalog::Name;

    fn result(tracks: &[i64], artists: &[&str]) -> Filtered {
        let choice = |key: &&str| Choice {
            value: Value::Artist((*key).to_owned()),
            name: Name::Plain((*key).to_owned()),
            count: 1,
        };
        let mut choices = vec![Vec::new(); Dimension::ALL.len()];
        choices[1] = artists.iter().map(choice).collect();
        Filtered { filter: FilterSet::default(), tracks: tracks.to_vec(), choices }
    }

    #[test]
    fn only_the_latest_result_shows_and_the_cursor_follows_its_track() {
        let mut page = LocalPage::default();
        page.set_catalog(Arc::new(Catalog::default()));
        let first = page.take_request().unwrap().seq;
        page.filtered(first, result(&[1, 2, 3], &[]));
        page.key(Action::Down, &Rows::default());
        page.toggle(Value::Artist("a".into()));
        let second = page.take_request().unwrap().seq;
        assert!(page.take_request().is_none(), "asked once per change");
        page.filtered(first, result(&[9], &[]));
        page.filtered(second, result(&[5, 2], &[]));
        assert_eq!(page.under_cursor(), Some(2));
    }

    #[test]
    fn selections_leave_with_their_tracks() {
        let mut page = LocalPage::default();
        page.set_catalog(Arc::new(Catalog::default()));
        let seq = page.take_request().unwrap().seq;
        page.filtered(seq, result(&[1, 2, 3], &[]));
        page.key(Action::Select, &Rows::default());
        page.key(Action::Select, &Rows::default());
        assert_eq!(page.under_cursor(), Some(3), "selecting moves on");
        page.toggle(Value::Artist("a".into()));
        let seq = page.take_request().unwrap().seq;
        page.filtered(seq, result(&[2, 3], &[]));
        assert_eq!(page.marked, HashSet::from([2]), "1 is no longer shown");
    }

    #[test]
    fn chosen_values_come_first() {
        let mut page = LocalPage::default();
        page.set_catalog(Arc::new(Catalog::default()));
        let seq = page.take_request().unwrap().seq;
        page.filtered(seq, result(&[], &["a", "b", "c"]));
        page.toggle(Value::Artist("c".into()));
        let mut dialog = FilterDialog::default();
        dialog.key("down".parse().unwrap(), &Keymap::default(), &mut page);
        let names = |dialog: &FilterDialog, page: &LocalPage| -> Vec<String> {
            dialog.rows(page).into_iter().map(|row| row.name).collect()
        };
        assert_eq!(names(&dialog, &page), ["c", "a", "b"]);
        // A value chosen in the open list keeps its row.
        page.toggle(Value::Artist("b".into()));
        assert_eq!(names(&dialog, &page), ["c", "a", "b"]);
    }
}
