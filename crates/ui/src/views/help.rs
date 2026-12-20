//! The help overlay: every effective binding, searchable; read-only, since bindings are
//! edited in the config file.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

use crate::views::chrome::{self, Hint};
use crate::views::input::{self, EDIT_KEYS, Input};
use crate::views::key::Key;
use crate::views::keys::{Action, Keymap, Scope};
use crate::views::mouse::{Pane, Target, Targets};
use crate::views::overlay::{self, Outcome};
use crate::views::page::Page;
use crate::views::strings;
use crate::views::theme::{GAP, Theme};

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct MultipleSources {
    pub search: bool,
    pub discover: bool,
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
    multiple_sources: MultipleSources,
    lyrics_enabled: bool,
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
    pub(super) fn new(
        config_file: &Path,
        multiple_sources: MultipleSources,
        lyrics_enabled: bool,
    ) -> Self {
        Self {
            query: Input::default(),
            focused: false,
            scroll: 0,
            viewport: Cell::new(1),
            config_file: config_file.to_owned(),
            multiple_sources,
            lyrics_enabled,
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
        match action {
            Some(action) => self.act(action, page, keymap),
            None => Outcome::Ignored,
        }
    }

    /// Runs a help or list action, as its key would.
    pub fn act(&mut self, action: Action, page: Page, keymap: &Keymap) -> Outcome {
        let page_rows = self.viewport.get().max(1);
        let last =
            rows(page, keymap, self.query.text(), self.multiple_sources, self.lyrics_enabled)
                .len()
                .saturating_sub(page_rows);
        self.scroll = match action {
            Action::HelpClose => return Outcome::Close,
            Action::HelpSearch => {
                self.focused = true;
                return Outcome::Redraw;
            }
            Action::Up => self.scroll.saturating_sub(1),
            Action::Down => self.scroll + 1,
            Action::First => 0,
            Action::Last => last,
            Action::PageUp => self.scroll.saturating_sub(page_rows),
            Action::PageDown => self.scroll + page_rows,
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
    pub fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        page: Page,
        keymap: &Keymap,
        theme: Theme,
        pointer: &mut Targets,
    ) {
        // `esc` leads, so a long path is what the border cuts.
        let close = Hint::new(input::fixed_key(input::LEAVE_KEY), strings::CLOSE);
        let hints = chrome::fitting([close].into_iter(), u16::MAX, theme, true);
        let path = strings::config_file(&self.config_file.display().to_string());
        let mut footer = hints.line();
        footer.push_span(Span::raw(" ".repeat(GAP.into())));
        footer.push_span(Span::styled(path, theme.detail()));
        let rect = overlay::page_window(area, frame.area().height);
        let inner = overlay::window(frame, rect, strings::HELP_TITLE, footer, theme, pointer);
        hints.take_pointer(frame, overlay::footer_at(rect), None, theme, pointer);

        let mut table = inner;
        if self.focused || !self.query.text().is_empty() {
            let (row, rest) = overlay::top_row(inner);
            self.query.draw(frame, row, strings::QUERY_PROMPT, self.focused, theme, pointer);
            table = rest;
        }

        let rows =
            rows(page, keymap, self.query.text(), self.multiple_sources, self.lyrics_enabled);
        self.viewport.set(usize::from(table.height));
        pointer.add(table, Target::Pane(Pane::Help));
        if rows.is_empty() {
            frame.render_widget(Line::from(strings::NO_MATCHING_KEYS).style(theme.text()), table);
            return;
        }
        // Widths from every row, so columns stay put while the query changes.
        let all = self::rows(page, keymap, "", self.multiple_sources, self.lyrics_enabled);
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
fn rows(
    page: Page,
    keymap: &Keymap,
    query: &str,
    multiple_sources: MultipleSources,
    lyrics_enabled: bool,
) -> Vec<Row> {
    let current = page.scope();
    let mut scopes: Vec<Scope> = current.into_iter().collect();
    scopes.extend([Scope::Global, Scope::List]);
    for scope in Page::ALL.into_iter().filter_map(Page::scope) {
        if !scopes.contains(&scope) {
            scopes.push(scope);
        }
    }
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
        if scope == Scope::LyricsOverlay && !lyrics_enabled {
            continue;
        }
        let mut bindings: Vec<Row> = Action::ALL
            .iter()
            .filter(|action| {
                super::available(**action, lyrics_enabled)
                    && action.scope() == scope
                    && match action {
                        Action::SwitchSource => multiple_sources.search,
                        Action::DiscoverSource => multiple_sources.discover,
                        _ => true,
                    }
            })
            .map(|&action| Row::Binding {
                keys: joined(keymap.keys(action)),
                description: strings::action(action),
                config_key: action.config_key(),
            })
            .collect();
        if scope == Scope::Search {
            bindings.push(fixed(input::LEAVE_KEY, strings::SEARCH_ESCAPE));
        }
        if (scope == Scope::Search && multiple_sources.search) || scope == Scope::LyricsOverlay {
            bindings.push(fixed(config::keys::SOURCE_KEY, strings::INPUT_SWITCH));
        }
        match scope {
            Scope::Discover => bindings.push(fixed(input::LEAVE_KEY, strings::BACK)),
            Scope::Playlists => bindings.push(fixed(input::LEAVE_KEY, strings::BACK_TO_LIST)),
            Scope::SettingsOverlay | Scope::FilterOverlay => {
                bindings.push(fixed(input::LEAVE_KEY, strings::BACK_OR_CLOSE));
            }
            _ if scope.is_overlay() => bindings.push(fixed(input::LEAVE_KEY, strings::CLOSE)),
            _ => {}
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

fn fixed(spelling: &str, description: &'static str) -> Row {
    let keys = input::fixed_key(spelling).to_string();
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
        rows(page, &Keymap::default(), query, Default::default(), true)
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
    fn disabled_lyrics_leave_no_bindings_or_overlay_section() {
        let keys = Keymap::default();
        let listing = rows(Page::Local, &keys, "", Default::default(), false);
        assert!(!listing.iter().any(|row| match row {
            Row::Section { title, .. } => *title == strings::scope(Scope::LyricsOverlay),
            Row::Binding { config_key, .. } => config_key.contains("lyrics"),
            Row::Blank => false,
        }));
    }

    #[test]
    fn current_page_comes_first() {
        let rows = rows(Page::Local, &Keymap::default(), "", Default::default(), true);
        assert!(matches!(rows[0], Row::Section { current: true, .. }));
        assert!(
            matches!(&rows[1], Row::Binding { config_key, .. } if config_key == "keybindings.local.filter")
        );
    }
}
