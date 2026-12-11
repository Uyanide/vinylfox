//! The help overlay: every effective binding, searchable; read-only, since bindings are
//! edited in the config file.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear};

use crate::text;
use crate::ui::chrome;
use crate::ui::input::{self, EDIT_KEYS, Input};
use crate::ui::key::Key;
use crate::ui::keys::{Action, Keymap, Scope};
use crate::ui::page::Page;
use crate::ui::strings;
use crate::ui::theme::{CONTENT_INSET, GAP, LABEL_INSET, Theme};

/// Cells between the overlay and the page area's edges, horizontal then vertical.
const OVERLAY_MARGIN: Margin = Margin { horizontal: 2, vertical: 1 };

/// What a key did while the help is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Close,
    Redraw,
    Ignored,
}

#[derive(Debug)]
pub struct Help {
    query: Input,
    /// Keys type into the query.
    focused: bool,
    /// First shown row.
    scroll: usize,
    /// Rows the last draw had room for; paging moves by it.
    viewport: Cell<usize>,
    config_file: PathBuf,
}

/// One row of the listing.
#[derive(Debug)]
enum Row {
    /// Between sections.
    Blank,
    Section {
        title: &'static str,
        current: bool,
    },
    Binding {
        keys: String,
        description: &'static str,
        config_key: String,
    },
}

impl Help {
    pub fn new(config_file: &Path) -> Self {
        Self {
            query: Input::default(),
            focused: false,
            scroll: 0,
            viewport: Cell::new(1),
            config_file: config_file.to_owned(),
        }
    }

    pub fn key(&mut self, key: Key, page: Page, keymap: &Keymap) -> Outcome {
        if self.focused {
            match self.query.key(key) {
                input::Outcome::Changed => self.scroll = 0,
                input::Outcome::Moved => {}
                input::Outcome::Submit | input::Outcome::Leave => self.focused = false,
            }
            return Outcome::Redraw;
        }
        if key.code() == KeyCode::Esc {
            return Outcome::Close;
        }
        let action = keymap.action(Scope::HelpOverlay, key).or(keymap.action(Scope::List, key));
        let page_rows = self.viewport.get().max(1);
        let last = rows(page, keymap, self.query.text()).len().saturating_sub(page_rows);
        self.scroll = match action {
            Some(Action::HelpClose) => return Outcome::Close,
            Some(Action::HelpSearch) => {
                self.focused = true;
                return Outcome::Redraw;
            }
            Some(Action::Up) => self.scroll.saturating_sub(1),
            Some(Action::Down) => self.scroll + 1,
            Some(Action::First) => 0,
            Some(Action::Last) => last,
            Some(Action::PageUp) => self.scroll.saturating_sub(page_rows),
            Some(Action::PageDown) => self.scroll + page_rows,
            _ => return Outcome::Ignored,
        }
        .min(last);
        Outcome::Redraw
    }

    pub fn paste(&mut self, text: &str) -> bool {
        if self.focused {
            self.query.paste(text);
            self.scroll = 0;
        }
        self.focused
    }

    /// Draws the overlay inside `area`, the page area.
    pub fn draw(&self, frame: &mut Frame, area: Rect, page: Page, keymap: &Keymap, theme: Theme) {
        let window = area.inner(OVERLAY_MARGIN);
        let block = Block::bordered().border_style(theme.popup_border());
        let inner = block.inner(window).inner(Margin::new(CONTENT_INSET, 0));
        frame.render_widget(Clear, window);
        frame.render_widget(block, window);
        let title = chrome::padded(vec![Span::raw(strings::HELP_TITLE)]).style(theme.heading());
        chrome::put(frame, title, window.x + LABEL_INSET, window.y, window.right());
        let path = strings::config_file(&self.config_file.display().to_string());
        let path = chrome::padded(vec![Span::raw(path)]).style(theme.detail());
        let right = window.right().saturating_sub(LABEL_INSET);
        chrome::put(frame, path, window.x + LABEL_INSET, window.bottom() - 1, right);

        let mut table = inner;
        if self.focused || !self.query.text().is_empty() {
            let (before, after) = self.query.split();
            let mut spans = vec![
                Span::styled(strings::QUERY_PROMPT, theme.key()),
                Span::styled(before.to_owned(), theme.text()),
            ];
            if self.focused {
                let mut rest = after.chars();
                let under = rest.next().map_or_else(|| " ".to_owned(), String::from);
                spans.push(Span::styled(under, theme.cursor()));
                spans.push(Span::styled(rest.as_str().to_owned(), theme.text()));
            } else {
                spans.push(Span::styled(after.to_owned(), theme.text()));
            }
            frame.render_widget(Line::from(spans), Rect { height: 1, ..inner });
            table.y += 2;
            table.height = table.height.saturating_sub(2);
        }

        let rows = rows(page, keymap, self.query.text());
        self.viewport.set(usize::from(table.height));
        if rows.is_empty() {
            frame.render_widget(Line::from(strings::NO_MATCHING_KEYS).style(theme.text()), table);
            return;
        }
        // Widths from every row, so columns stay put while the query changes.
        let all = self::rows(page, keymap, "");
        let widest = |pick: fn(&Row) -> usize| all.iter().map(pick).max().unwrap_or(0);
        let keys_width = cells(widest(|row| match row {
            Row::Binding { keys, .. } => Line::from(keys.as_str()).width(),
            Row::Section { .. } | Row::Blank => 0,
        }));
        let description_width = cells(widest(|row| match row {
            Row::Binding { description, .. } => Line::from(*description).width(),
            Row::Section { .. } | Row::Blank => 0,
        }));
        let config_width = cells(widest(|row| match row {
            Row::Binding { config_key, .. } => config_key.len(),
            Row::Section { .. } | Row::Blank => 0,
        }));
        // The config key column hides first when narrow.
        let show_config = keys_width + description_width + config_width + 2 * GAP <= table.width;
        let description_x = table.x + keys_width + GAP;
        let config_x = description_x + description_width + GAP;
        // A resize may leave room below the last row.
        let scroll = self.scroll.min(rows.len().saturating_sub(usize::from(table.height)));
        for (y, row) in (table.y..table.bottom()).zip(rows.iter().skip(scroll)) {
            match row {
                Row::Blank => {}
                Row::Section { title, current } => {
                    let style = if *current { theme.selected() } else { theme.heading() };
                    let line = Line::from(Span::styled(*title, style));
                    chrome::put(frame, line, table.x, y, table.right());
                }
                Row::Binding { keys, description, config_key } => {
                    let keys = Line::from(Span::styled(keys.as_str(), theme.key()));
                    chrome::put(frame, keys, table.x, y, description_x.min(table.right()));
                    let description = Line::from(*description).style(theme.text());
                    chrome::put(frame, description, description_x, y, table.right());
                    if show_config && !config_key.is_empty() {
                        let line = Line::from(config_key.as_str()).style(theme.detail());
                        chrome::put(frame, line, config_x, y, table.right());
                    }
                }
            }
        }
    }
}

/// Sections in order: the current page, global, list, the other pages in page order,
/// overlays, the fixed input keys; with a query, only matching rows and their sections.
fn rows(page: Page, keymap: &Keymap, query: &str) -> Vec<Row> {
    let current = Scope::of_page(page);
    let mut scopes: Vec<Scope> = current.into_iter().collect();
    scopes.extend([Scope::Global, Scope::List]);
    scopes.extend(Page::ALL.into_iter().filter_map(Scope::of_page).filter(|s| Some(*s) != current));
    scopes.extend(Scope::ALL.iter().copied().filter(|scope| scope.is_overlay()));

    let matcher = Matcher::new(query);
    let mut rows = Vec::new();
    let mut section = |title, current, bindings: Vec<Row>| {
        let hits: Vec<Row> = bindings.into_iter().filter(|row| matcher.matches(row)).collect();
        if !hits.is_empty() {
            if !rows.is_empty() {
                rows.push(Row::Blank);
            }
            rows.push(Row::Section { title, current });
            rows.extend(hits);
        }
    };
    for scope in scopes {
        let mut bindings: Vec<Row> = Action::ALL
            .iter()
            .filter(|action| action.scope() == scope && action.is_built())
            .map(|&action| Row::Binding {
                keys: joined(keymap.keys(action)),
                description: strings::action(action),
                config_key: action.config_key(),
            })
            .collect();
        if scope.is_overlay() {
            bindings.push(fixed(KeyCode::Esc, strings::CLOSE));
        }
        section(strings::scope(scope), Some(scope) == current, bindings);
    }
    let edits = EDIT_KEYS
        .iter()
        .map(|&(keys, edit)| Row::Binding {
            keys: keys.to_owned(),
            description: strings::edit(edit),
            config_key: String::new(),
        })
        .collect();
    section(strings::INPUT_SECTION, false, edits);
    rows
}

fn fixed(code: KeyCode, description: &'static str) -> Row {
    let keys = Key::from_event(code.into()).map(|key| key.to_string()).unwrap_or_default();
    Row::Binding { keys, description, config_key: String::new() }
}

fn joined(keys: &[Key]) -> String {
    keys.iter().map(Key::to_string).collect::<Vec<_>>().join(" ")
}

fn cells(width: usize) -> u16 {
    u16::try_from(width).unwrap_or(u16::MAX)
}

/// Keys and config keys match as case-insensitive substrings, descriptions as names do
/// everywhere (folding and pinyin).
struct Matcher {
    lowered: String,
    terms: Vec<Box<[char]>>,
}

impl Matcher {
    fn new(query: &str) -> Self {
        Self { lowered: query.trim().to_lowercase(), terms: text::terms(query) }
    }

    fn matches(&self, row: &Row) -> bool {
        let Row::Binding { keys, description, config_key } = row else { return false };
        if self.lowered.is_empty() {
            return true;
        }
        let description = text::joined(description);
        keys.to_lowercase().contains(&self.lowered)
            || config_key.contains(&self.lowered)
            || (!self.terms.is_empty()
                && self.terms.iter().all(|term| text::contains(&description, term)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptions(page: Page, query: &str) -> Vec<&'static str> {
        rows(page, &Keymap::default(), query)
            .into_iter()
            .filter_map(|row| match row {
                Row::Binding { description, .. } => Some(description),
                Row::Section { .. } | Row::Blank => None,
            })
            .collect()
    }

    #[test]
    fn query_matches_keys_descriptions_and_config_keys() {
        let next = strings::action(Action::Next);
        assert!(descriptions(Page::Play, "xiaqu").contains(&next), "pinyin");
        assert!(descriptions(Page::Play, "global.next").contains(&next), "config key");
        assert!(descriptions(Page::Play, "pagedown").contains(&strings::action(Action::PageDown)));
        assert!(descriptions(Page::Play, "zzzz").is_empty());
    }

    #[test]
    fn current_page_comes_first() {
        let rows = rows(Page::Local, &Keymap::default(), "");
        assert!(matches!(rows[0], Row::Section { current: true, .. }));
        assert!(
            matches!(&rows[1], Row::Binding { config_key, .. } if config_key == "keybindings.local.rescan")
        );
    }
}
