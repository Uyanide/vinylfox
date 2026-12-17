//! What surrounds the pages: page box with tabs, card frame, Play's tab and hint lines.

use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use crate::ui::keys::{Action, Keymap};
use crate::ui::layout::{MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};
use crate::ui::mouse::{Target, Targets};
use crate::ui::page::Page;
use crate::ui::strings::{self, Phrase};
use crate::ui::text;
use crate::ui::theme::{CONTENT_INSET, GAP, LABEL_GAP, LABEL_INSET, LABEL_PADDING, SPACING, Theme};

/// Actions a page hints at its bottom, each by its first key; unbound ones are left out.
///
/// `listed` tells whether the page lists anything: keys that act on what it lists go without.
/// `scannable` whether the library has roots to rescan.
fn hinted(page: Page, listed: bool, scannable: bool) -> &'static [Action] {
    match page {
        // Play's controls are on the page itself.
        Page::Play => &[Action::Quit, Action::Help],
        // Row actions sit in the pane titles, beside what they act on.
        Page::Queue if listed => {
            &[Action::SwitchPane, Action::Locate, Action::ClearQueue, Action::Quit, Action::Help]
        }
        Page::Local => match (listed, scannable) {
            (true, true) => {
                &[Action::Filter, Action::SaveSmart, Action::Rescan, Action::Quit, Action::Help]
            }
            (true, false) => &[Action::Filter, Action::SaveSmart, Action::Quit, Action::Help],
            (false, true) => &[Action::Rescan, Action::Quit, Action::Help],
            (false, false) => &[Action::Quit, Action::Help],
        },
        Page::Playlists => {
            &[Action::PlaylistsSwitch, Action::CreatePlaylist, Action::Quit, Action::Help]
        }
        Page::Queue | Page::Search => &[Action::Quit, Action::Help],
    }
}

/// What a page box's bottom border carries besides the page's key hints.
pub struct Footer {
    pub hints: Vec<(String, &'static str)>,
    /// Shown at the right, ahead of the hints.
    pub counts: Option<String>,
}

/// A page or pane with nothing to list: `message` centered in `area`, and a row below it
/// `guide`, what to do about it, when it fits whole.
pub fn empty(frame: &mut Frame, area: Rect, message: &str, guide: &[Phrase], theme: Theme) {
    if area.height == 0 {
        return;
    }
    let guide: Line = guide
        .iter()
        .map(|phrase| match phrase {
            Phrase::Word(word) => Span::styled(word.clone(), theme.detail()),
            Phrase::Key(key) => Span::styled(key.clone(), theme.key()),
        })
        .collect();
    let guided_rows = 1 + SPACING + 1;
    let guided =
        !guide.spans.is_empty() && width(&guide) <= area.width && area.height >= guided_rows;
    let rows = if guided { guided_rows } else { 1 };
    let [middle] = Layout::vertical([Constraint::Length(rows)]).flex(Flex::Center).areas(area);
    let message = Line::styled(text::fit(message, area.width), theme.text()).centered();
    frame.render_widget(message, Rect { height: 1, ..middle });
    if guided {
        let y = middle.y + 1 + SPACING;
        frame.render_widget(guide.centered(), Rect { y, height: 1, ..middle });
    }
}

pub fn too_small(frame: &mut Frame, area: Rect, theme: Theme) {
    let text = strings::too_small(area.width, area.height, MIN_TERMINAL_WIDTH, MIN_TERMINAL_HEIGHT);
    let [middle] = Layout::vertical([Constraint::Length(1)]).flex(Flex::Center).areas(area);
    frame.render_widget(Paragraph::new(text).style(theme.text()).centered(), middle);
}

/// Width the tab labels take in a page box's top border, insets included.
pub fn tabs_width(keymap: &Keymap) -> u16 {
    let labels: u16 =
        Page::ALL.into_iter().map(|page| width(&tab(tab_key(keymap, page), page))).sum();
    let gaps = LABEL_GAP * u16::try_from(Page::ALL.len() - 1).unwrap_or(0);
    labels + gaps + 2 * LABEL_INSET
}

/// Draws the box of `page` with its tabs and its bottom border; returns the area inside.
pub fn page_box(
    frame: &mut Frame,
    area: Rect,
    page: Page,
    keymap: &Keymap,
    theme: Theme,
    footer: Footer,
    targets: &mut Targets,
) -> Rect {
    let block = Block::bordered().border_style(theme.border());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    tabs(frame, area, page, keymap, theme, targets);
    // Counts come first; hints that do not fit before them are left out whole.
    let mut hints_end = area.right().saturating_sub(LABEL_INSET);
    if let Some(counts) = footer.counts {
        let line = padded(vec![Span::raw(counts)]).style(theme.detail());
        let x = area.right().saturating_sub(LABEL_INSET + width(&line));
        put(frame, line, x, area.bottom() - 1, area.right());
        hints_end = x.saturating_sub(LABEL_GAP);
    }
    box_hints(frame, area, footer.hints, theme, hints_end);
    inner
}

/// Splits the page box at row `y` with a line joined to both borders; `content` is the area
/// inside the box and its inset. Returns the row the box spans there.
pub fn split(frame: &mut Frame, content: Rect, y: u16, theme: Theme) -> Rect {
    let reach = CONTENT_INSET + 1;
    let x = content.x.saturating_sub(reach);
    let width = content.right().saturating_add(reach).saturating_sub(x);
    let row = Rect::new(x, y, width, 1);
    let inner = usize::from(width.saturating_sub(2));
    let line = format!(
        "{}{}{}",
        symbols::line::VERTICAL_RIGHT,
        symbols::line::HORIZONTAL.repeat(inner),
        symbols::line::VERTICAL_LEFT
    );
    frame.render_widget(Line::from(line).style(theme.border()), row);
    row
}

/// Frame of the now-playing card.
pub fn card(frame: &mut Frame, area: Rect, theme: Theme) -> Rect {
    let block = Block::bordered().border_style(theme.border());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    inner
}

/// Draws Play's tabs on the top line and its key hints on the bottom line, where the page
/// box has them; returns the rows between.
pub fn play(
    frame: &mut Frame,
    area: Rect,
    keymap: &Keymap,
    theme: Theme,
    targets: &mut Targets,
) -> Rect {
    tabs(frame, area, Page::Play, keymap, theme, targets);
    let right = area.right().saturating_sub(LABEL_INSET);
    box_hints(frame, area, hints(Page::Play, true, true, keymap), theme, right);
    Rect { y: area.y + 1, height: area.height.saturating_sub(2), ..area }
}

/// The tab labels on `area`'s top row, `page` highlighted, the one under the pointer
/// reversed; each switches to its page on a click.
fn tabs(
    frame: &mut Frame,
    area: Rect,
    page: Page,
    keymap: &Keymap,
    theme: Theme,
    targets: &mut Targets,
) {
    let mut x = area.x + LABEL_INSET;
    // Long keys may push the labels past the inset on the right, which keeps the corner.
    let right = area.right().saturating_sub(LABEL_INSET);
    for each in Page::ALL {
        let key = tab_key(keymap, each);
        let full = width(&tab(key.clone(), each));
        let shown = Rect::new(x, area.y, full.min(right.saturating_sub(x)), 1);
        let label = if each == page {
            tab(key, each).style(theme.selected())
        } else if targets.hovered(shown) {
            tab(key, each).style(theme.hover())
        } else {
            let key = key.map(|key| key.style(theme.key()));
            labeled(key, Span::styled(each.label(), theme.detail())).style(theme.text())
        };
        put(frame, label, x, area.y, right);
        targets.add(shown, Target::Action(Action::page(each)));
        x = shown.right() + LABEL_GAP;
    }
}

pub fn hints(
    page: Page,
    listed: bool,
    scannable: bool,
    keymap: &Keymap,
) -> Vec<(String, &'static str)> {
    hinted(page, listed, scannable)
        .iter()
        .filter_map(|&action| {
            keymap.keys(action).first().map(|key| (key.to_string(), strings::action(action)))
        })
        .collect()
}

fn box_hints(
    frame: &mut Frame,
    area: Rect,
    items: Vec<(String, &'static str)>,
    theme: Theme,
    right: u16,
) {
    let x = area.x + LABEL_INSET;
    let room = right.saturating_sub(x).saturating_sub(2 * LABEL_PADDING);
    let spans = fitting(items.into_iter(), room, theme, true);
    if !spans.is_empty() {
        put(frame, padded(spans).style(theme.text()), x, area.bottom() - 1, right);
    }
}

/// The first key switching to `page`; none when unbound.
fn tab_key(keymap: &Keymap, page: Page) -> Option<Span<'static>> {
    keymap.keys(Action::page(page)).first().map(|key| Span::raw(key.to_string()))
}

/// "1 播放" inside its label padding.
fn tab(key: Option<Span<'static>>, page: Page) -> Line<'static> {
    label(key, page.label())
}

/// `key`, when given, then `text`, inside the label padding: how tabs and controls read.
pub fn label(key: Option<Span<'static>>, text: &'static str) -> Line<'static> {
    labeled(key, Span::raw(text))
}

/// `label` with the text styled apart from the key.
fn labeled(key: Option<Span<'static>>, text: Span<'static>) -> Line<'static> {
    let mut spans: Vec<Span<'static>> =
        key.into_iter().flat_map(|key| [key, Span::raw(" ")]).collect();
    spans.push(text);
    padded(spans)
}

/// Key hints, each key then its label, `GAP` apart: as many whole ones as fit in `room`
/// cells. `active` false dims the keys too, for hints of what is not in focus.
pub fn fitting(
    items: impl Iterator<Item = (String, &'static str)>,
    room: u16,
    theme: Theme,
    active: bool,
) -> Vec<Span<'static>> {
    let key_style = if active { theme.key() } else { theme.detail() };
    let mut spans = Vec::new();
    let mut used = 0;
    for (key, label) in items {
        let gap = if spans.is_empty() { 0 } else { GAP };
        let item = Line::from(vec![Span::raw(key.clone()), Span::raw(" "), Span::raw(label)]);
        used += gap + width(&item);
        if used > room {
            break;
        }
        if gap > 0 {
            spans.push(Span::raw(" ".repeat(GAP.into())));
        }
        spans.push(Span::styled(key, key_style));
        spans.push(Span::raw(" "));
        spans.push(Span::styled(label, theme.detail()));
    }
    spans
}

/// A border label: `LABEL_PADDING` blanks on each side keep it off the border line.
pub fn padded(mut spans: Vec<Span<'static>>) -> Line<'static> {
    let pad = " ".repeat(LABEL_PADDING.into());
    spans.insert(0, Span::raw(pad.clone()));
    spans.push(Span::raw(pad));
    Line::from(spans)
}

/// Renders `line` at `x` on row `y`, cut at `right`; returns where it ends.
pub fn put(frame: &mut Frame, line: Line<'_>, x: u16, y: u16, right: u16) -> u16 {
    let shown = width(&line).min(right.saturating_sub(x));
    frame.render_widget(line, Rect::new(x, y, shown, 1));
    x + shown
}

fn width(line: &Line<'_>) -> u16 {
    u16::try_from(line.width()).unwrap_or(u16::MAX)
}
/// A pane's title, on a line that splits the page box above the pane: its name and state on
/// the left, the hints for its cursor's row on the right, dimmed while out of focus.
pub struct Title {
    pub name: String,
    pub state: String,
    pub focused: bool,
}

impl Title {
    pub fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        y: u16,
        hints: impl Iterator<Item = (String, &'static str)>,
        theme: Theme,
    ) {
        let line = split(frame, area, y, theme);
        let (left, right) = (line.x + LABEL_INSET, line.right().saturating_sub(LABEL_INSET));
        let style = if self.focused { theme.heading() } else { theme.text() };
        let state = &self.state;
        let state_width = match state.is_empty() {
            true => 0,
            false => GAP.saturating_add(u16::try_from(text::width(state)).unwrap_or(u16::MAX)),
        };
        // The name gives way first: the state is short and says what the source is.
        let room = right.saturating_sub(left + 2 * LABEL_PADDING).saturating_sub(state_width);
        let mut spans = vec![Span::styled(text::fit(&self.name, room), style)];
        if !state.is_empty() {
            spans.push(Span::raw(" ".repeat(GAP.into())));
            spans.push(Span::styled(state.clone(), theme.detail()));
        }
        let end = put(frame, padded(spans), left, y, right);
        let room = right.saturating_sub(end + LABEL_GAP + 2 * LABEL_PADDING);
        let hints = fitting(hints, room, theme, self.focused);
        if hints.is_empty() {
            return;
        }
        let hints = padded(hints);
        let width = u16::try_from(hints.width()).unwrap_or(0);
        put(frame, hints, right.saturating_sub(width), y, right);
    }
}
