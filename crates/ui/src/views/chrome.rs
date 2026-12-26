//! What surrounds the pages: page box with tabs, card frame, Play's tab and hint lines.

use ratatui::Frame;
use ratatui::buffer::CellWidth;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::views::key::Key;
use crate::views::keys::{Action, Keymap};
use crate::views::layout::{MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};
use crate::views::mouse::{Pane, Target, Targets};
use crate::views::page::Page;
use crate::views::strings::{self, Phrase};
use crate::views::text;
use crate::views::theme::{
    CONTENT_INSET, GAP, LABEL_GAP, LABEL_INSET, LABEL_PADDING, SPACING, Theme,
};

/// Rows of a cover placeholder's vertical arms; the horizontal ones span twice as many
/// cells, so both look alike in cells twice as tall as wide.
const CORNER_ROWS: u16 = 2;

/// Actions a page hints at its bottom, each by its first key; unbound ones are left out.
///
/// `listed` tells whether the page lists anything: keys that act on what it lists go without.
/// `scannable` whether the library has roots to rescan.
fn hinted(page: Page, listed: bool, scannable: bool) -> &'static [Action] {
    match page {
        // Play's controls are on the page itself.
        Page::Play => &[Action::Lyrics],
        // Row actions sit in the pane titles, beside what they act on.
        Page::Queue if listed => &[Action::SwitchPane, Action::Locate, Action::ClearQueue],
        Page::Local => match (listed, scannable) {
            (true, true) => &[Action::Filter, Action::SaveSmart, Action::Rescan],
            (true, false) => &[Action::Filter, Action::SaveSmart],
            (false, true) => &[Action::Rescan],
            (false, false) => &[],
        },
        Page::Playlists => &[Action::PlaylistsSwitch, Action::CreatePlaylist],
        Page::Queue | Page::Search | Page::Discover => &[],
    }
}

/// A key hint, its keys then what they do; a click on a key presses it, as do the tabs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hint {
    /// Joined by `KEY_JOINER` when there are several, each pressed by a click on itself.
    pub keys: Vec<Key>,
    pub label: &'static str,
}

impl Hint {
    pub fn new(key: Key, label: &'static str) -> Self {
        Self { keys: vec![key], label }
    }

    /// The first key bound to `action`, doing `label`; `None` while unbound.
    pub fn of(keymap: &Keymap, action: Action, label: &'static str) -> Option<Self> {
        keymap.keys(action).first().map(|&key| Self::new(key, label))
    }

    pub fn width(&self) -> u16 {
        cells(&self.keys_text()) + 1 + cells(self.label)
    }

    fn keys_text(&self) -> String {
        let keys: Vec<String> = self.keys.iter().map(ToString::to_string).collect();
        keys.join(strings::KEY_JOINER)
    }
}

/// Hints fitted into a room: the spans to draw, and where each key's target lies in them.
#[derive(Debug, Default)]
pub struct Fitted {
    spans: Vec<Span<'static>>,
    /// Cells from the first span on, cells taken, the key, and the text drawn there.
    keys: Vec<(u16, u16, Key, String)>,
}

impl Fitted {
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    pub fn line(&self) -> Line<'static> {
        Line::from(self.spans.clone())
    }

    /// Cells the hints take.
    pub fn width(&self) -> u16 {
        width(&self.line())
    }

    /// Makes the hints drawn from column `x` on row `y` take the pointer, the one under it
    /// reversed as a tab is; a click focuses `pane`, if given, and presses the key.
    pub fn take_pointer(
        &self,
        frame: &mut Frame,
        (x, y): (u16, u16),
        pane: Option<Pane>,
        theme: Theme,
        targets: &mut Targets,
    ) {
        for (offset, cells, key, text) in &self.keys {
            let area = Rect::new(x.saturating_add(*offset), y, *cells, 1);
            let area = area.intersection(frame.area());
            if area.is_empty() {
                continue;
            }
            if targets.hovered(area) {
                // Redrawn whole: a dimmed label would keep its dim under the hover style.
                frame.render_widget(Clear, area);
                frame.render_widget(Line::styled(text.clone(), theme.hover()), area);
            }
            targets.add(area, Target::Hint(pane, *key));
        }
    }
}

/// Clears `area` for a window drawn over the page, and records it as one.
pub fn clear_window(frame: &mut Frame, area: Rect, targets: &mut Targets) {
    targets.window(area);
    frame.render_widget(Clear, area);
    let Some(x) = area.x.checked_sub(1) else { return };
    // A wide character reaching under the window's left edge: ratatui's diff skips the cell
    // after a wide character, so the edge would never be written.
    for y in area.y..area.bottom() {
        if let Some(cell) = frame.buffer_mut().cell_mut((x, y))
            && cell.cell_width() > 1
        {
            cell.set_symbol(" ");
        }
    }
}

/// What a page box's bottom border carries besides the page's key hints.
pub struct Footer {
    pub hints: Vec<Hint>,
    /// Shown at the right, ahead of the hints.
    pub counts: Option<String>,
}

pub fn retry_guide(keys: &Keymap, enabled: bool) -> Vec<Phrase> {
    if enabled && let Some(&key) = keys.keys(Action::Confirm).first() {
        return vec![Phrase::Key(key), Phrase::Word(format!(" {}", strings::RETRY))];
    }
    Vec::new()
}

/// A page or pane with nothing to list: `message` centered in `area`, and a row below it
/// `guide`, what to do about it, when it fits whole; its keys that act here take clicks.
pub fn empty(
    frame: &mut Frame,
    area: Rect,
    message: &str,
    guide: &[Phrase],
    theme: Theme,
    targets: &mut Targets,
) {
    if area.height == 0 {
        return;
    }
    let mut fitted = Fitted::default();
    let mut x = 0;
    for phrase in guide {
        let span = match phrase {
            Phrase::Word(word) => Span::styled(word.clone(), theme.detail()),
            Phrase::Key(key) => {
                let text = key.to_string();
                fitted.keys.push((x, cells(&text), *key, text.clone()));
                Span::styled(text, theme.key())
            }
            Phrase::Elsewhere(key) => Span::styled(key.to_string(), theme.key()),
        };
        x += cells(&span.content);
        fitted.spans.push(span);
    }
    let guide = fitted.line();
    let guided_rows = 1 + SPACING + 1;
    let guided =
        !guide.spans.is_empty() && width(&guide) <= area.width && area.height >= guided_rows;
    let rows = if guided { guided_rows } else { 1 };
    let [middle] = Layout::vertical([Constraint::Length(rows)]).flex(Flex::Center).areas(area);
    let message = Line::styled(text::fit(message, area.width), theme.text()).centered();
    frame.render_widget(message, Rect { height: 1, ..middle });
    if guided {
        let y = middle.y + 1 + SPACING;
        // Where ratatui puts a centered line.
        let x = middle.x + (middle.width - width(&guide)) / 2;
        frame.render_widget(guide.centered(), Rect { y, height: 1, ..middle });
        fitted.take_pointer(frame, (x, y), None, theme, targets);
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
    box_hints(frame, area, footer.hints, theme, hints_end, targets);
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

pub fn directory_row(
    frame: &mut Frame,
    line: Rect,
    label: &str,
    count: Option<usize>,
    selected: bool,
    focused: bool,
    theme: Theme,
) {
    let style = match (selected, focused) {
        (true, true) => theme.selected(),
        (true, false) => theme.heading(),
        (false, _) => theme.text(),
    };
    frame.buffer_mut().set_style(line, style);
    let mut room = line.width;
    if let Some(count) = count {
        let count = count.to_string();
        let width = (count.len() as u16).min(room);
        room = room.saturating_sub(width + GAP / 2);
        let number = if selected { style } else { theme.detail() };
        frame.render_widget(
            Line::styled(count, number),
            Rect { x: line.right() - width, width, ..line },
        );
    }
    frame.render_widget(Line::from(text::fit(label, room)), Rect { width: room, ..line });
}

/// At narrow widths the focused pane takes the entire page.
pub fn panes(
    frame: &mut Frame,
    area: Rect,
    both: bool,
    right: bool,
    theme: Theme,
) -> (Option<Rect>, Option<Rect>) {
    use crate::views::layout::{DIVIDER, LIST_PANE_WIDTH};
    let split = split(frame, area, area.y + 1, theme);
    if !both {
        return ((!right).then_some(area), right.then_some(area));
    }
    let divider = area.x + LIST_PANE_WIDTH + CONTENT_INSET;
    divide(frame, divider, area, split.y, theme);
    let list = Rect { width: LIST_PANE_WIDTH, ..area };
    let x = divider + DIVIDER + CONTENT_INSET;
    let entries = Rect { x, width: area.right().saturating_sub(x), ..area };
    (Some(list), Some(entries))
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

/// Marks a cover square that has no image by its four corners: the square keeps its place, and
/// a full frame would read as a box around nothing.
pub fn corners(frame: &mut Frame, area: Rect, theme: Theme) {
    let (rows, cells) = (CORNER_ROWS.min(area.height / 2), (2 * CORNER_ROWS).min(area.width / 2));
    if rows == 0 || cells == 0 {
        return;
    }
    let (left, right, top, bottom) = (area.x, area.right() - 1, area.y, area.bottom() - 1);
    let buf = frame.buffer_mut();
    let style = theme.border();
    for (x, y, corner, toward_x, toward_y) in [
        (left, top, symbols::line::TOP_LEFT, 1, 1),
        (right, top, symbols::line::TOP_RIGHT, -1, 1),
        (left, bottom, symbols::line::BOTTOM_LEFT, 1, -1),
        (right, bottom, symbols::line::BOTTOM_RIGHT, -1, -1),
    ] {
        buf[(x, y)].set_symbol(corner).set_style(style);
        for i in 1..cells {
            let at = x.saturating_add_signed(toward_x * i.cast_signed());
            buf[(at, y)].set_symbol(symbols::line::HORIZONTAL).set_style(style);
        }
        for i in 1..rows {
            let at = y.saturating_add_signed(toward_y * i.cast_signed());
            buf[(x, at)].set_symbol(symbols::line::VERTICAL).set_style(style);
        }
    }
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
    config: &config::Config,
    global: Vec<Hint>,
    theme: Theme,
    targets: &mut Targets,
) -> Rect {
    tabs(frame, area, Page::Play, &config.keymap, theme, targets);
    let right = area.right().saturating_sub(LABEL_INSET);
    box_hints(frame, area, hints(Page::Play, true, true, config, global), theme, right, targets);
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
        targets.add(shown, Target::Action(each.action()));
        x = shown.right() + LABEL_GAP;
    }
}

/// Hints of what acts on every page, for a page to put after its own.
pub fn global_hints(keymap: &Keymap, can_detach: bool) -> Vec<Hint> {
    [Action::Quit, Action::Detach, Action::Settings, Action::Help]
        .into_iter()
        .filter(|&action| can_detach || action != Action::Detach)
        .filter_map(|action| Hint::of(keymap, action, strings::action(action)))
        .collect()
}

pub fn hints(
    page: Page,
    listed: bool,
    scannable: bool,
    config: &config::Config,
    global: Vec<Hint>,
) -> Vec<Hint> {
    hinted(page, listed, scannable)
        .iter()
        .filter(|&&action| super::available(action, config.lyrics.enabled))
        .filter_map(|&action| Hint::of(&config.keymap, action, strings::action(action)))
        .chain(global)
        .collect()
}

fn box_hints(
    frame: &mut Frame,
    area: Rect,
    items: Vec<Hint>,
    theme: Theme,
    right: u16,
    targets: &mut Targets,
) {
    let x = area.x + LABEL_INSET;
    let room = right.saturating_sub(x).saturating_sub(2 * LABEL_PADDING);
    let hints = fitting(items.into_iter(), room, theme, true);
    if !hints.is_empty() {
        let y = area.bottom() - 1;
        put(frame, padded(hints.line()).style(theme.text()), x, y, right);
        hints.take_pointer(frame, (x + LABEL_PADDING, y), None, theme, targets);
    }
}

/// The first key switching to `page`; none when unbound.
fn tab_key(keymap: &Keymap, page: Page) -> Option<Span<'static>> {
    keymap.keys(page.action()).first().map(|key| Span::raw(key.to_string()))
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
pub fn fitting(items: impl Iterator<Item = Hint>, room: u16, theme: Theme, active: bool) -> Fitted {
    let key_style = if active { theme.key() } else { theme.detail() };
    let mut fitted = Fitted::default();
    let mut used = 0;
    for hint in items {
        let keys = hint.keys_text();
        let gap = if fitted.spans.is_empty() { 0 } else { GAP };
        let item = Line::from(vec![Span::raw(keys.clone()), Span::raw(" "), Span::raw(hint.label)]);
        let start = used + gap;
        used = start + width(&item);
        if used > room {
            break;
        }
        if gap > 0 {
            fitted.spans.push(Span::raw(" ".repeat(GAP.into())));
        }
        if let [key] = hint.keys[..] {
            // One key: the whole hint is pressable, as a tab is.
            fitted.keys.push((start, width(&item), key, format!("{keys} {}", hint.label)));
        } else {
            let mut x = start;
            for (i, key) in hint.keys.iter().enumerate() {
                if i > 0 {
                    x += cells(strings::KEY_JOINER);
                }
                let text = key.to_string();
                fitted.keys.push((x, cells(&text), *key, text.clone()));
                x += cells(&text);
            }
        }
        fitted.spans.push(Span::styled(keys, key_style));
        fitted.spans.push(Span::raw(" "));
        fitted.spans.push(Span::styled(hint.label, theme.detail()));
    }
    fitted
}

fn cells(text: &str) -> u16 {
    u16::try_from(text::width(text)).unwrap_or(u16::MAX)
}

/// A border label: `LABEL_PADDING` blanks on each side keep it off the border line.
pub fn padded(line: impl Into<Line<'static>>) -> Line<'static> {
    let mut line = line.into();
    let pad = " ".repeat(LABEL_PADDING.into());
    line.spans.insert(0, Span::raw(pad.clone()));
    line.spans.push(Span::raw(pad));
    line
}

/// Renders `line` at `x` on row `y`, cut at `right`; returns where it ends.
pub fn put(frame: &mut Frame, line: Line<'_>, x: u16, y: u16, right: u16) -> u16 {
    let shown = width(&line).min(right.saturating_sub(x));
    frame.render_widget(line, Rect::new(x, y, shown, 1));
    x + shown
}

pub fn width(line: &Line<'_>) -> u16 {
    u16::try_from(line.width()).unwrap_or(u16::MAX)
}
/// A pane's title, on a line that splits the page box above the pane: its name and state on
/// the left, the hints for its cursor's row on the right, dimmed while out of focus.
pub struct Title {
    pub name: String,
    pub state: String,
    pub focused: bool,
    /// The list the hints act on; a click on one focuses it first.
    pub pane: Pane,
}

impl Title {
    pub fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        y: u16,
        hints: impl Iterator<Item = Hint>,
        theme: Theme,
        targets: &mut Targets,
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
        let line = padded(hints.line());
        let x = right.saturating_sub(width(&line));
        put(frame, line, x, y, right);
        hints.take_pointer(frame, (x + LABEL_PADDING, y), Some(self.pane), theme, targets);
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;

    #[test]
    fn only_play_hints_lyrics_before_quit() {
        let config = config::Config::default();
        for page in Page::ALL {
            let global = global_hints(&config.keymap, true);
            let items = hints(page, true, true, &config, global);
            let at = |action| items.iter().position(|hint| hint.keys == config.keymap.keys(action));
            if page == Page::Play {
                assert_eq!(at(Action::Lyrics).unwrap() + 1, at(Action::Quit).unwrap());
            } else {
                assert_eq!(at(Action::Lyrics), None);
            }
        }
    }

    #[test]
    fn detaching_is_hinted_only_where_it_works() {
        let keymap = &config::Config::default().keymap;
        for can_detach in [true, false] {
            let hinted = global_hints(keymap, can_detach)
                .iter()
                .any(|hint| hint.keys == keymap.keys(Action::Detach));
            assert_eq!(hinted, can_detach);
        }
    }

    #[test]
    fn each_key_takes_the_cells_it_is_drawn_in() {
        let key = |spelled: &str| spelled.parse::<Key>().unwrap();
        let hints = [
            Hint::new(key("enter"), "播放"),
            Hint { keys: vec![key("J"), key("K")], label: "移动" },
            Hint::new(key("q"), "退出"),
        ];
        // `enter 播放` is 10 cells, `J/K 移动` 8: the third goes past 20.
        let fitted = fitting(hints.into_iter(), 20, Theme::new(4), true);
        let taken: Vec<_> = fitted.keys.iter().map(|(x, w, key, _)| (*x, *w, *key)).collect();
        assert_eq!(taken, [(0, 10, key("enter")), (12, 1, key("J")), (14, 1, key("K"))]);
    }

    #[test]
    fn a_window_edge_shows_over_half_a_wide_character() {
        let mut terminal = Terminal::new(TestBackend::new(4, 1)).unwrap();
        for open in [false, true] {
            let drawn = terminal.draw(|frame| {
                frame.render_widget("a世b", frame.area());
                if open {
                    let window = Rect::new(2, 0, 2, 1);
                    clear_window(frame, window, &mut Targets::default());
                    frame.render_widget("││", window);
                }
            });
            drawn.unwrap();
        }
        terminal.backend().assert_buffer_lines(["a ││"]);
    }
}
