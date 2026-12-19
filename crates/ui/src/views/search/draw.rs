use super::model::{Items, RowsKind, Status};
use crate::views::track;
use provider::TrackRef;
use provider::{SearchKind as Kind, SearchTrack};
use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Block;

use super::*;
use crate::rows::TrackRow;
use crate::views::chrome::Hint;
use crate::views::keys::Keymap;
use crate::views::mouse::{Pane, Target, Targets};
use crate::views::strings::Phrase;
use crate::views::theme::{CONTENT_INSET, GAP, LABEL_INSET, LABEL_PADDING, Theme};
use crate::views::{NO_ROWS, View, chrome, table};

const INPUT_HEIGHT: usize = 3;
const DISCOVERY_HEADER: usize = 1;
const GROUP_CHROME: usize = 2;

fn hint(keys: &Keymap, action: Action, label: &'static str) -> Option<Hint> {
    Hint::of(keys, action, label)
}

fn fixed(spelled: &str, label: &'static str) -> Hint {
    Hint::new(input::fixed_key(spelled), label)
}

impl Browser {
    fn visible(&self, room: usize) -> std::ops::Range<usize> {
        let n = self.groups.len();
        if !self.discover || n == 0 {
            return 0..n;
        }
        let count = (room / (GROUP_CHROME + 1)).max(1).min(n);
        let start = (self.selected / count) * count;
        start..(start + count).min(n)
    }

    fn shared_border(&self, room: usize) -> bool {
        if self.discover {
            return false;
        }
        self.before.is_none() && self.sub.is_none() && self.groups.len() * (GROUP_CHROME + 1) > room
    }

    fn layout(&mut self, room: usize) {
        let visible = self.visible(room);
        let n = visible.len();
        let selected = self.selected - visible.start;
        let room = room + usize::from(self.shared_border(room));
        let total = self.groups.len();
        let groups = &mut self.groups[visible];
        if self.before.is_some() {
            for (i, g) in groups.iter_mut().enumerate() {
                g.height = if i == selected { room - n - 1 } else { 0 };
            }
        } else if total == 1 {
            groups[0].height = room - GROUP_CHROME;
        } else {
            let mut left = room - n * (GROUP_CHROME + 1);
            for g in &mut *groups {
                g.height = 1;
            }
            while left > 0 {
                let start = left;
                for g in &mut *groups {
                    if left > 0 && g.height < g.cap().min(g.len()) {
                        g.height += 1;
                        left -= 1;
                    }
                }
                if left == start {
                    break;
                }
            }
            for g in &mut *groups {
                g.first = g.list.window(g.len(), g.height).start;
            }
        }
    }
}

impl Search {
    fn hints(&self, keys: &Keymap) -> Vec<Hint> {
        let b = &self.sources[self.active];
        let mut hints = Vec::new();
        if self.focused {
            let query = self.input.text().trim();
            if self.active != 0 {
                if !query.is_empty() && b.should_submit(query) {
                    hints.push(fixed(input::SUBMIT_KEY, strings::SUBMIT_SEARCH));
                } else if !b.should_submit(query) && !b.groups.is_empty() {
                    hints.push(fixed(input::SUBMIT_KEY, strings::BROWSE));
                }
            } else if !b.groups.is_empty() {
                hints.push(fixed(input::SUBMIT_KEY, strings::BROWSE));
            }
            hints.push(fixed(input::LEAVE_KEY, strings::END_INPUT));
        } else {
            if b.sub.is_some() || b.parent.is_some() {
                hints.push(fixed(input::LEAVE_KEY, strings::BACK));
            } else if b.before.is_some() && keys.keys(Action::Expand).is_empty() {
                hints.push(fixed(input::LEAVE_KEY, strings::COLLAPSE));
            }
            for action in [Action::Search, Action::Expand].into_iter().chain(chrome::GLOBAL_HINTS) {
                if self.discover && action == Action::Search {
                    continue;
                }
                if action != Action::Expand {
                    hints.extend(hint(keys, action, strings::action(action)));
                } else if b.before.is_some() && b.sub.is_none() {
                    hints.extend(hint(keys, action, strings::COLLAPSE));
                } else if b.expandable() {
                    hints.extend(hint(keys, action, strings::EXPAND));
                }
            }
        }
        hints
    }

    pub fn prepare(&mut self, height: u16, keys: &Keymap) -> Vec<Hint> {
        let Some(b) = self.sources.get_mut(self.active) else { return Vec::new() };
        if b.sub.is_none() {
            b.layout(
                usize::from(height) - if self.discover { DISCOVERY_HEADER } else { INPUT_HEIGHT },
            );
        }
        self.hints(keys)
    }

    #[expect(clippy::too_many_arguments, reason = "one draw call, one place it is made from")]
    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        columns: &[(Column, u16)],
        view: &View,
        keys: &Keymap,
        theme: Theme,
        wanted: &mut Vec<TrackRef>,
        targets: &mut Targets,
    ) {
        if self.sources.is_empty() {
            chrome::empty(frame, area, strings::NO_BROWSE, &[], theme, targets);
            return;
        }
        let input = Rect {
            height: if self.discover { DISCOVERY_HEADER as u16 } else { INPUT_HEIGHT as u16 },
            ..area
        };
        if !self.discover {
            targets.add(input, Target::Action(Action::Search));
            let border = if self.focused { theme.focused_border() } else { theme.border() };
            let block = Block::bordered().border_style(border);
            let inner = block.inner(input).inner(Margin::new(CONTENT_INSET, 0));
            frame.render_widget(block, input);
            self.input.draw(frame, inner, strings::QUERY_PROMPT, self.focused, theme, targets);
        }
        let multiple = self.multiple_sources();
        let b = &mut self.sources[self.active];
        if multiple || self.discover {
            let label = strings::action(Action::SwitchSource);
            let hint = if !multiple {
                None
            } else if self.focused {
                Some(fixed(input::SOURCE_KEY, label))
            } else {
                hint(keys, Action::SwitchSource, label)
            };
            let name = if self.discover && !b.query.is_empty() {
                strings::browse_title(b.provider.name(), &b.query)
            } else {
                b.provider.name().to_owned()
            };
            let name = Span::styled(
                crate::views::text::fit(
                    &name,
                    area.width.saturating_sub(2 * LABEL_INSET + 2 * LABEL_PADDING),
                ),
                theme.heading(),
            );
            let border_y = input.y;
            if self.discover {
                chrome::split(frame, area, border_y, theme);
            }
            // What the border leaves past the label's insets and padding, the name and the gap.
            let room = area.width.saturating_sub(2 * (LABEL_INSET + LABEL_PADDING) + GAP);
            let room = room.saturating_sub(chrome::width(&Line::from(name.clone())));
            let hints = chrome::fitting(hint.into_iter(), room, theme, true);
            let mut spans = vec![name.clone()];
            if !hints.is_empty() {
                spans.push(Span::raw(" ".repeat(GAP.into())));
                spans.extend(hints.line().spans);
            }
            let line = chrome::padded(spans);
            let right = area.right() - LABEL_INSET;
            let x = right.saturating_sub(chrome::width(&line)).max(area.x + LABEL_INSET);
            chrome::put(frame, line, x, border_y, right);
            let hints_x = x + LABEL_PADDING + chrome::width(&Line::from(name)) + GAP;
            hints.take_pointer(frame, (hints_x, border_y), None, theme, targets);
        }
        let shared = b.shared_border(usize::from(area.height) - INPUT_HEIGHT);
        let mut y = input.bottom() - u16::from(shared);
        let mut ctx = Context {
            area,
            columns,
            keys,
            theme,
            wanted,
            rows: view.rows.unwrap_or(&NO_ROWS),
            current: view.session.and_then(|s| s.player().queue().current()).map(|p| &p.track),
            focused: !self.focused,
        };
        if let Some(sub) = &mut b.sub {
            let pane = Rect { y, height: area.bottom() - y, ..area };
            targets.add(pane, Target::Pane(Pane::SearchList));
            let title = chrome::Title {
                name: strings::source(Some(&sub.source)),
                state: String::new(),
                focused: ctx.focused,
                pane: Pane::SearchList,
            };
            let hints = ctx.row_hints(
                RowsKind::Catalog(Kind::Tracks),
                true,
                sub.tracks.get(sub.list.selected()),
            );
            title.draw(frame, area, y, hints.into_iter(), theme, targets);
            y += 1;
            if !sub.tracks.is_empty() {
                table::header(frame, area, y, columns, theme);
                y += 1;
                let range = sub.list.window(sub.tracks.len(), usize::from(area.bottom() - y));
                for (y, i) in (y..).zip(range) {
                    targets.add(Rect { y, height: 1, ..area }, Target::Row(Pane::SearchList, i));
                    ctx.track(frame, y, &sub.tracks[i], ctx.focused && sub.list.selected() == i);
                }
                return;
            }
        }
        let rest = Rect { y, height: area.bottom() - y, ..area };
        match b.sub.as_ref().map_or(&b.root, |sub| &sub.status) {
            Status::Failed(message) => {
                let mut guide = Vec::new();
                if ctx.focused
                    && let Some(retry) = hint(keys, Action::Confirm, strings::RETRY)
                {
                    let key = retry.keys[0];
                    guide.extend([Phrase::Key(key), Phrase::Word(format!(" {}", retry.label))]);
                }
                chrome::empty(frame, rest, message, &guide, theme, targets);
                return;
            }
            Status::Pending | Status::Loading(_) => {
                chrome::empty(frame, rest, strings::LOADING, &[], theme, targets);
                return;
            }
            _ => {}
        }
        if b.sub.is_some() {
            chrome::empty(frame, rest, strings::SOURCE_EMPTY, &[], theme, targets);
            return;
        }
        if b.groups.is_empty() {
            if self.discover {
                chrome::empty(frame, rest, strings::NO_CONTENT, &[], theme, targets);
                return;
            }
            let search_key = keys.keys(Action::Search).first().copied();
            let query = self.input.text().trim();
            let (message, guide) = if b.query.is_empty() {
                let guide = if !self.focused {
                    strings::start_search(search_key)
                } else if self.active != 0 {
                    strings::remote_search(!query.is_empty())
                } else {
                    Vec::new()
                };
                (strings::SEARCH_EMPTY, guide)
            } else {
                let guide = if !self.focused {
                    strings::edit_search(search_key)
                } else if self.active != 0 && !query.is_empty() && b.should_submit(query) {
                    strings::remote_search(true)
                } else {
                    Vec::new()
                };
                (strings::NO_HITS, guide)
            };
            chrome::empty(frame, rest, message, &guide, theme, targets);
            return;
        }
        let full = b.full();
        for i in b.visible(rest.height.into()) {
            let g = &mut b.groups[i];
            let selected = i == b.selected;
            let state = if g.height == 0 {
                strings::FOLDED.to_owned()
            } else if g.len() == 0 {
                String::new()
            } else if !full && let Status::Failed(message) = g.status {
                message.to_owned()
            } else if b.before.is_some() || (full && ctx.focused && g.truncated()) {
                strings::search_position(g.list.selected() + 1, g.total)
            } else if g.truncated() {
                strings::search_shown(g.height.min(g.len()), g.total)
            } else {
                g.total.to_string()
            };
            // From the group's title line down, which takes the pointer as its rows do.
            let chrome = GROUP_CHROME as u16;
            let pane = Rect { y, height: g.height as u16 + chrome, ..area };
            targets.add(pane, Target::Pane(Pane::SearchGroup(i)));
            let title = chrome::Title {
                name: g.section.as_ref().map_or_else(
                    || strings::search_group(g.kind.search()).into(),
                    |s| s.title.clone(),
                ),
                state,
                focused: selected && ctx.focused,
                pane: Pane::SearchGroup(i),
            };
            let item = match &g.rows {
                Items::Tracks(tracks) => tracks.get(g.list.selected()),
                Items::Named(_) => None,
            };
            let hints = ctx.row_hints(g.kind, selected && g.len() > 0, item).into_iter();
            title.draw(frame, area, y, hints, theme, targets);
            y += 1;
            if g.height == 0 {
                continue;
            }
            let headers = g.kind.headers(self.discover || self.active != 0);
            if matches!(g.rows, Items::Tracks(_)) {
                table::header(frame, area, y, columns, theme);
            } else {
                table::group(frame, area, y, columns, headers, table::Band::Header, theme);
            }
            y += 1;
            // The page being fetched, or the one that failed, takes the group's last row.
            let tail = match &g.status {
                Status::Pending | Status::Loading(_) => {
                    Some((Line::styled(strings::LOADING, theme.detail()), None))
                }
                Status::Failed(message) => {
                    let action = if g.len() == 0 { Action::Confirm } else { Action::Down };
                    let retry = hint(keys, action, strings::RETRY).filter(|_| {
                        title.focused && (g.len() == 0 || g.list.selected() + 1 == g.len())
                    });
                    let retry = chrome::fitting(retry.into_iter(), area.width, theme, true);
                    let mut line = Line::styled(*message, theme.detail());
                    let at = (!retry.is_empty()).then(|| chrome::width(&line) + GAP);
                    if at.is_some() {
                        line.push_span(Span::raw(" ".repeat(GAP.into())));
                        line.spans.extend(retry.line().spans);
                    }
                    Some((line, at.map(|at| (retry, at))))
                }
                _ => None,
            }
            .filter(|_| full || g.len() == 0);
            let range = g.list.window(g.len(), g.height - usize::from(tail.is_some()));
            for (y, at) in (y..).zip(range) {
                targets.add(Rect { y, height: 1, ..area }, Target::Row(Pane::SearchGroup(i), at));
                let selected = title.focused && g.list.selected() == at;
                match &g.rows {
                    Items::Tracks(tracks) => ctx.track(frame, y, &tracks[at], selected),
                    Items::Named(items) => {
                        let item = &items[at];
                        let count = item.count.map(|v| v.to_string()).unwrap_or_default();
                        let values = [item.name.as_str(), item.detail.as_str(), count.as_str()];
                        table::group(
                            frame,
                            area,
                            y,
                            columns,
                            &values[..headers.len()],
                            table::Band::Item { selected },
                            theme,
                        );
                    }
                }
            }
            y += g.height as u16;
            if let Some((tail, retry)) = tail {
                let row = Rect { y: y - 1, height: 1, ..area };
                // Where ratatui puts a centered line.
                let x = row.x + row.width.saturating_sub(chrome::width(&tail)) / 2;
                frame.render_widget(tail.centered(), row);
                if let Some((retry, at)) = retry {
                    let pane = Some(Pane::SearchGroup(i));
                    retry.take_pointer(frame, (x + at, row.y), pane, theme, targets);
                }
            }
        }
    }
}

struct Context<'a> {
    area: Rect,
    columns: &'a [(Column, u16)],
    keys: &'a Keymap,
    theme: Theme,
    wanted: &'a mut Vec<TrackRef>,
    rows: &'a Rows,
    current: Option<&'a TrackRef>,
    focused: bool,
}

impl Context<'_> {
    fn row_hints(&self, kind: RowsKind, selected: bool, item: Option<&SearchTrack>) -> Vec<Hint> {
        if !self.focused || !selected {
            return Vec::new();
        }
        if kind != RowsKind::Catalog(Kind::Tracks) {
            return hint(self.keys, Action::Confirm, strings::OPEN).into_iter().collect();
        }
        let Some(item) = item else { return Vec::new() };
        let row = self.rows.get(&item.track);
        let actions = track::hints(row, self.keys, Action::SearchNext, Some(Action::SearchAddTo));
        [hint(self.keys, Action::Confirm, strings::ROW_PLAY)]
            .into_iter()
            .chain(actions)
            .flatten()
            .collect()
    }

    fn track(&mut self, frame: &mut Frame, y: u16, item: &SearchTrack, selected: bool) {
        let snapshot =
            item.info.as_ref().map(|info| TrackRow { info: info.clone(), ..TrackRow::default() });
        let row = snapshot.as_ref().or_else(|| self.rows.get(&item.track));
        if row.is_none() {
            self.wanted.push(item.track.clone());
        }
        let look = table::Look {
            selected,
            failed: !item.playable,
            current: self.current == Some(&item.track),
            ..Default::default()
        };
        table::row(frame, self.area, y, self.columns, row, look, self.theme);
    }
}
