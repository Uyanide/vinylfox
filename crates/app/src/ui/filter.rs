//! The filter dialog: dimensions on the left with their chosen count, on the right the
//! chosen dimension's values with counts, chosen ones pinned on top, searchable.
//!
//! Changes apply at once: the page under it filters as values are chosen.

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::symbols;
use ratatui::text::{Line, Span};

use crate::library::catalog::Choice;
use crate::library::filter::FilterSet;
use crate::library::filter::{Dimension, Value};
use crate::text;
use crate::ui::input::{self, Input};
use crate::ui::key::Key;
use crate::ui::keys::{Action, Keymap, Scope};
use crate::ui::list::List;
use crate::ui::local::LocalPage;
use crate::ui::overlay::{self, OVERLAY_MARGIN, Outcome};
use crate::ui::strings;
use crate::ui::text as cells;
use crate::ui::theme::{GAP, LABEL_INSET, LABEL_PADDING, Theme};

/// Actions the dialog hints at on its bottom border, most needed first, as hints that do
/// not fit are dropped from the end: both panes are in sight, and `esc` closes too.
const HINTED: [Action; 7] = [
    Action::Select,
    Action::FilterExclude,
    Action::FilterSearch,
    Action::FilterClear,
    Action::FilterClearAll,
    Action::FilterSwitch,
    Action::FilterClose,
];

#[derive(Debug, Default)]
pub struct FilterDialog {
    focus: Pane,
    dimensions: List,
    values: List,
    query: Input,
    /// Keys type into the query.
    typing: bool,
    /// The values chosen when the dimension's list was first shown, which lead it: a value
    /// toggled while there keeps its row, so the cursor stays on it.
    pinned: Option<FilterSet>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Pane {
    #[default]
    Dimensions,
    Values,
}

/// A row of the value list.
pub(super) struct Row<'a> {
    choice: &'a Choice,
    pub(super) name: String,
    chosen: bool,
}

impl FilterDialog {
    fn dimension(&self) -> Dimension {
        Dimension::ALL[self.dimensions.selected().min(Dimension::ALL.len() - 1)]
    }

    pub fn key(&mut self, key: Key, keymap: &Keymap, local: &mut LocalPage) -> Outcome {
        self.pin(local);
        if self.typing {
            match self.query.key(key) {
                input::Outcome::Changed => self.values.select(0),
                input::Outcome::Moved => {}
                input::Outcome::Submit | input::Outcome::Leave => self.typing = false,
            }
            return Outcome::Redraw;
        }
        if key.code() == KeyCode::Esc {
            return Outcome::Close;
        }
        let action = keymap.action(Scope::FilterOverlay, key).or(keymap.action(Scope::List, key));
        let Some(action) = action else { return Outcome::Ignored };
        match action {
            Action::FilterClose => return Outcome::Close,
            Action::FilterSwitch => {
                self.focus = match self.focus {
                    Pane::Dimensions => Pane::Values,
                    Pane::Values => Pane::Dimensions,
                };
                return Outcome::Redraw;
            }
            Action::FilterSearch => {
                self.focus = Pane::Values;
                self.typing = true;
                return Outcome::Redraw;
            }
            Action::FilterExclude => {
                local.toggle_excluded(self.dimension());
                return Outcome::Redraw;
            }
            Action::FilterClear => {
                local.clear(self.dimension());
                return Outcome::Redraw;
            }
            Action::FilterClearAll => {
                Dimension::ALL.into_iter().for_each(|dimension| local.clear(dimension));
                return Outcome::Redraw;
            }
            _ => {}
        }
        match self.focus {
            Pane::Dimensions => {
                if action == Action::Confirm {
                    self.focus = Pane::Values;
                    return Outcome::Redraw;
                }
                let before = self.dimensions.selected();
                if !self.dimensions.act(action, Dimension::ALL.len(), |_| true) {
                    return Outcome::Ignored;
                }
                if self.dimensions.selected() != before {
                    self.values = List::default();
                    self.query = Input::default();
                    self.pinned = Some(local.filter().clone());
                }
                Outcome::Redraw
            }
            Pane::Values => {
                let rows = self.rows(local);
                if matches!(action, Action::Select | Action::Confirm) {
                    let Some(row) = rows.get(self.values.selected()) else {
                        return Outcome::Ignored;
                    };
                    let value: Value = row.choice.value.clone();
                    local.toggle(value);
                    return Outcome::Redraw;
                }
                if self.values.act(action, rows.len(), |_| true) {
                    Outcome::Redraw
                } else {
                    Outcome::Ignored
                }
            }
        }
    }

    pub fn paste(&mut self, text: &str) -> bool {
        if self.typing {
            self.query.paste(text);
            self.values.select(0);
        }
        self.typing
    }

    /// Takes the values that lead the list when the dialog opens.
    fn pin(&mut self, local: &LocalPage) {
        if self.pinned.is_none() {
            self.pinned = Some(local.filter().clone());
        }
    }

    /// The chosen dimension's values the query matches: chosen ones first, each part in
    /// the dimension's order.
    pub(super) fn rows<'a>(&self, local: &'a LocalPage) -> Vec<Row<'a>> {
        let terms = text::terms(self.query.text());
        let matches = |name: &str| {
            let name = text::joined(name);
            terms.iter().all(|term| text::contains(&name, term))
        };
        let filter = local.filter();
        let pinned = self.pinned.as_ref().unwrap_or(filter);
        let rows = local.choices(self.dimension()).iter().map(|choice| Row {
            name: strings::choice(&choice.name),
            chosen: filter.contains(&choice.value),
            choice,
        });
        let (mut chosen, rest): (Vec<_>, Vec<_>) = rows
            .filter(|row| row.chosen || row.choice.count > 0)
            .partition(|row| pinned.contains(&row.choice.value));
        chosen.extend(rest);
        chosen.retain(|row| matches(&row.name));
        chosen
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        local: &LocalPage,
        keymap: &Keymap,
        theme: Theme,
    ) {
        self.pin(local);
        let window = area.inner(OVERLAY_MARGIN);
        let excluded = local.filter().is_excluded(self.dimension());
        let hints = HINTED.into_iter().filter_map(|action| {
            let label = strings::filter_hint(action, excluded);
            keymap.keys(action).first().map(|key| (key.to_string(), label))
        });
        let room = window.width.saturating_sub(2 * (LABEL_INSET + LABEL_PADDING));
        let footer = Line::from(crate::ui::chrome::fitting(hints, room, theme, true));
        let inner = overlay::window(frame, window, strings::FILTER_TITLE, footer, theme);
        if inner.height == 0 {
            return;
        }

        // Dimensions, each with its chosen count at the column's right edge, so the ones
        // with a selection stand out.
        //
        // An excluding one signs its count, faint while nothing is chosen: it excludes nothing.
        let filter = local.filter();
        let labels: Vec<(&str, String, bool)> = Dimension::ALL
            .into_iter()
            .map(|dimension| {
                let count = match filter.count(dimension) {
                    0 => String::new(),
                    count => count.to_string(),
                };
                let excluding = filter.is_excluded(dimension);
                let active = !count.is_empty();
                let count =
                    if excluding { format!("{}{count}", strings::EXCLUDING) } else { count };
                (strings::dimension(dimension), count, active)
            })
            .collect();
        // Room for a count and the exclusion sign is kept beside the longest name whether
        // or not one is chosen, so choosing never shifts the panes.
        let name_width = labels.iter().map(|(name, ..)| cells::width(name)).max().unwrap_or(0);
        let digits = labels.iter().map(|(_, count, _)| cells::width(count)).max().unwrap_or(0);
        let count_width = digits.max(cells::width(strings::EXCLUDING) + 1);
        let left_width = name_width + usize::from(GAP / 2) + count_width;
        let left_width = u16::try_from(left_width).unwrap_or(u16::MAX).min(inner.width / 3);
        self.dimensions.settle(Dimension::ALL.len(), |_| true);
        for (y, (at, (name, count, active))) in
            (inner.y..inner.bottom()).zip(labels.iter().enumerate())
        {
            let (name_style, count_style) = if at == self.dimensions.selected() {
                let style =
                    if self.focus == Pane::Dimensions { theme.selected() } else { theme.heading() };
                (style, style)
            } else if *active {
                (theme.text(), theme.key())
            } else {
                (theme.text(), theme.detail())
            };
            let count_width = u16::try_from(cells::width(count)).unwrap_or(u16::MAX);
            let name_width = left_width.saturating_sub(count_width);
            let row = Rect::new(inner.x, y, left_width, 1);
            frame.render_widget(Line::styled(" ".repeat(left_width.into()), name_style), row);
            frame.render_widget(Line::styled(cells::fit(name, name_width), name_style), row);
            let count_at =
                Rect { x: row.right().saturating_sub(count_width), width: count_width, ..row };
            frame.render_widget(Line::styled(count.clone(), count_style), count_at);
        }
        let divider_x = inner.x + left_width + GAP / 2;
        for y in inner.y..inner.bottom() {
            let line = Line::styled(symbols::line::VERTICAL, theme.divider());
            frame.render_widget(line, Rect::new(divider_x, y, 1, 1));
        }

        // Values of the chosen dimension.
        let x = divider_x + 1 + GAP / 2;
        let mut right = Rect::new(x, inner.y, inner.right().saturating_sub(x), inner.height);
        if self.typing || !self.query.text().is_empty() {
            let line = self.query.line(strings::QUERY_PROMPT, self.typing, right.width, theme);
            right = overlay::top_line(frame, right, line);
        }
        let rows = self.rows(local);
        if rows.is_empty() {
            let line = Line::styled(cells::fit(strings::NO_CHOICES, right.width), theme.detail());
            frame.render_widget(line, Rect { height: 1.min(right.height), ..right });
            return;
        }
        self.values.settle(rows.len(), |_| true);
        let focused = self.focus == Pane::Values;
        let window = self.values.window(rows.len(), usize::from(right.height));
        for (y, at) in (right.y..right.bottom()).zip(window) {
            let row = &rows[at];
            let selected = focused && at == self.values.selected();
            let count = row.choice.count.to_string();
            let count_width = u16::try_from(count.len()).unwrap_or(0);
            let mark = match (row.chosen, excluded) {
                (false, _) => strings::NOT_CHOSEN,
                (true, false) => strings::CHOSEN,
                (true, true) => strings::EXCLUDED,
            };
            let mark_width = u16::try_from(cells::width(mark)).unwrap_or(0);
            let name_room = right.width.saturating_sub(mark_width + GAP + count_width);
            let style = if selected { theme.selected() } else { theme.text() };
            let line_area = Rect::new(right.x, y, right.width, 1);
            frame.buffer_mut().set_style(line_area, style);
            let name = Line::from(vec![
                Span::styled(mark, style),
                Span::styled(cells::fit(&row.name, name_room), style),
            ]);
            frame.render_widget(name, line_area);
            let count_style = if selected { style } else { theme.detail() };
            let count_x = right.right().saturating_sub(count_width);
            frame.render_widget(
                Line::styled(count, count_style),
                Rect::new(count_x, y, count_width, 1),
            );
        }
    }
}
