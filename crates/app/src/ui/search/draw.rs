use provider::TrackRef;
use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Block;

use super::*;
use crate::rows::TrackRow;
use crate::ui::keys::Keymap;
use crate::ui::mouse::{Pane, Target, Targets};
use crate::ui::strings::Phrase;
use crate::ui::theme::{CONTENT_INSET, GAP, LABEL_INSET, Theme};
use crate::ui::{NO_ROWS, View, chrome, table};

type Hint = (String, &'static str);

fn hint(keys: &Keymap, action: Action, label: &'static str) -> Option<Hint> {
    keys.keys(action).first().map(|key| (key.to_string(), label))
}

impl Browser {
    fn shared_border(&self, room: usize) -> bool {
        self.before.is_none() && self.sub.is_none() && self.groups.len() * (GROUP_CHROME + 1) > room
    }

    fn layout(&mut self, room: usize) {
        let n = self.groups.len();
        let room = room + usize::from(self.shared_border(room));
        if self.before.is_some() {
            for (i, g) in self.groups.iter_mut().enumerate() {
                g.height = if i == self.selected { room - n - 1 } else { 0 };
            }
        } else if n == 1 {
            self.groups[0].height = room - GROUP_CHROME;
        } else {
            let mut left = room - n * (GROUP_CHROME + 1);
            for g in &mut self.groups {
                g.height = 1;
            }
            while left > 0 {
                let start = left;
                for g in &mut self.groups {
                    if left > 0 && g.height < g.cap().min(g.len()) {
                        g.height += 1;
                        left -= 1;
                    }
                }
                if left == start {
                    break;
                }
            }
            for g in &mut self.groups {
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
                    hints.push((input::SUBMIT_KEY.into(), strings::SUBMIT_SEARCH));
                } else if !b.should_submit(query)
                    && !b.groups.is_empty()
                    && matches!(b.status, Status::Ready)
                {
                    hints.push((input::SUBMIT_KEY.into(), strings::BROWSE));
                }
            } else if !b.groups.is_empty() && matches!(b.status, Status::Ready) {
                hints.push((input::SUBMIT_KEY.into(), strings::BROWSE));
            }
            hints.push((input::LEAVE_KEY.into(), strings::END_INPUT));
        } else {
            if b.sub.is_some() {
                hints.push((input::LEAVE_KEY.into(), strings::BACK));
            } else if b.before.is_some() && keys.keys(Action::Expand).is_empty() {
                hints.push((input::LEAVE_KEY.into(), strings::COLLAPSE));
            }
            for action in [Action::Search, Action::Expand].into_iter().chain(chrome::GLOBAL_HINTS) {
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
        let b = &mut self.sources[self.active];
        if b.sub.is_none() {
            b.layout(usize::from(height) - INPUT_HEIGHT);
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
        let input = Rect { height: INPUT_HEIGHT as u16, ..area };
        targets.add(input, Target::Action(Action::Search));
        let border = if self.focused { theme.focused_border() } else { theme.border() };
        let block = Block::bordered().border_style(border);
        let inner = block.inner(input).inner(Margin::new(CONTENT_INSET, 0));
        frame.render_widget(block, input);
        frame.render_widget(
            self.input.line(strings::QUERY_PROMPT, self.focused, inner.width, theme),
            inner,
        );
        let multiple = self.multiple_sources();
        let b = &mut self.sources[self.active];
        if multiple {
            let key = if self.focused {
                Some(input::SOURCE_KEY.to_owned())
            } else {
                keys.keys(Action::SwitchSource).first().map(ToString::to_string)
            };
            let mut spans = vec![Span::styled(b.provider.name(), theme.heading())];
            if let Some(key) = key {
                spans.push(Span::raw(" ".repeat(GAP.into())));
                spans.extend(chrome::fitting(
                    std::iter::once((key, strings::action(Action::SwitchSource))),
                    area.width,
                    theme,
                    true,
                ));
            }
            let line = chrome::padded(spans);
            let right = area.right() - LABEL_INSET;
            let x = right
                .saturating_sub(u16::try_from(line.width()).unwrap_or(u16::MAX))
                .max(area.x + LABEL_INSET);
            chrome::put(frame, line, x, area.y, right);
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
            let title = chrome::Title {
                name: strings::source(Some(&sub.source)),
                state: String::new(),
                focused: ctx.focused,
            };
            let hints = ctx.row_hints(Kind::Tracks, !sub.tracks.is_empty());
            title.draw(frame, area, y, hints.into_iter(), theme);
            let pane = Rect { y, height: area.bottom() - y, ..area };
            targets.add(pane, Target::Pane(Pane::SearchList));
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
        match &b.status {
            Status::Failed(Job::Submit(_) | Job::Open(_), message) => {
                let mut guide = Vec::new();
                if ctx.focused
                    && let Some((key, label)) = hint(keys, Action::Confirm, strings::RETRY)
                {
                    guide.extend([Phrase::Key(key), Phrase::Word(label.into())]);
                }
                chrome::empty(frame, rest, message, &guide, theme);
                return;
            }
            Status::Loading(Job::Open(_) | Job::Submit(_)) => {
                chrome::empty(frame, rest, strings::LOADING, &[], theme);
                return;
            }
            _ => {}
        }
        if b.sub.is_some() {
            chrome::empty(frame, rest, strings::SOURCE_EMPTY, &[], theme);
            return;
        }
        if b.groups.is_empty() {
            let search_key = keys.keys(Action::Search).first().map(ToString::to_string);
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
            chrome::empty(frame, rest, message, &guide, theme);
            return;
        }
        let full = b.full();
        for (i, g) in b.groups.iter_mut().enumerate() {
            let selected = i == b.selected;
            let state = if g.height == 0 {
                strings::FOLDED.to_owned()
            } else if b.before.is_some() || (full && ctx.focused && g.truncated()) {
                strings::search_position(g.list.selected() + 1, g.total)
            } else if g.truncated() {
                strings::search_shown(g.height.min(g.len()), g.total)
            } else {
                g.total.to_string()
            };
            let title = chrome::Title {
                name: strings::search_group(g.kind).into(),
                state,
                focused: selected && ctx.focused,
            };
            title.draw(frame, area, y, ctx.row_hints(g.kind, selected).into_iter(), theme);
            y += 1;
            if g.height == 0 {
                continue;
            }
            let headers = strings::search_columns(g.kind, self.active != 0);
            if g.kind == Kind::Tracks {
                table::header(frame, area, y, columns, theme);
            } else {
                table::group(frame, area, y, columns, headers, table::Band::Header, theme);
            }
            y += 1;
            // The page being fetched, or the one that failed, takes the group's last row.
            let tail = match &b.status {
                Status::Loading(Job::More { kind, .. }) if *kind == g.kind => {
                    Some(Line::styled(strings::LOADING, theme.detail()))
                }
                Status::Failed(Job::More { kind, .. }, message) if *kind == g.kind => {
                    let mut spans = vec![Span::styled(*message, theme.detail())];
                    if ctx.focused
                        && let Some((key, label)) = hint(keys, Action::Down, strings::RETRY)
                    {
                        spans.push(Span::raw(" ".repeat(GAP.into())));
                        spans.push(Span::styled(key, theme.key()));
                        spans.push(Span::styled(label, theme.detail()));
                    }
                    Some(Line::from(spans))
                }
                _ => None,
            }
            .filter(|_| full);
            let range = g.list.window(g.len(), g.height - usize::from(tail.is_some()));
            // From the group's title line down, which takes the pointer as its rows do.
            let chrome = GROUP_CHROME as u16;
            let pane = Rect { y: y - chrome, height: g.height as u16 + chrome, ..area };
            targets.add(pane, Target::Pane(Pane::SearchGroup(i)));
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
            if let Some(tail) = tail {
                frame.render_widget(tail.centered(), Rect { y: y - 1, height: 1, ..area });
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
    fn row_hints(&self, kind: Kind, selected: bool) -> Vec<Hint> {
        if !self.focused || !selected {
            return Vec::new();
        }
        if kind != Kind::Tracks {
            return hint(self.keys, Action::Confirm, strings::OPEN).into_iter().collect();
        }
        [
            hint(self.keys, Action::Confirm, strings::ROW_PLAY),
            hint(self.keys, Action::SearchNext, strings::action(Action::SearchNext)),
            hint(self.keys, Action::SearchAddTo, strings::ADD_TO_PLAYLIST),
        ]
        .into_iter()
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
            current: self.current == Some(&item.track),
            ..Default::default()
        };
        table::row(frame, self.area, y, self.columns, row, look, self.theme);
    }
}
