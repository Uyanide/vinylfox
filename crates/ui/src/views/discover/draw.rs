use super::*;
use crate::views::layout::{Plan, pane_table};
use crate::views::text;
use crate::views::{
    NO_ROWS, View,
    catalog::Context,
    chrome::{self, Hint},
    input,
    keys::Keymap,
    layout::Column,
    mouse::{self, Targets},
    table,
    theme::{GAP, Theme},
    track,
};
use provider::{SearchKind as Kind, TrackRef};
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
};

impl Discover {
    pub fn hints(&self, keys: &Keymap) -> Vec<Hint> {
        let mut hints = Vec::new();
        if let Some(tree) = self.sources.get(self.active) {
            if tree.right() || tree.nodes[&tree.left].parent.is_some() {
                hints.push(Hint::new(input::fixed_key(input::LEAVE_KEY), strings::BACK));
            }
            if tree.child().is_some() {
                hints.extend(Hint::of(
                    keys,
                    Action::DiscoverSwitch,
                    strings::action(Action::DiscoverSwitch),
                ));
            }
            let refresh = Action::DiscoverRefresh;
            hints.extend(Hint::of(keys, refresh, strings::action(refresh)));
            if self.multiple_sources() {
                hints.extend(Hint::of(
                    keys,
                    Action::DiscoverSource,
                    strings::action(Action::DiscoverSource),
                ));
            }
        }
        hints.extend(
            chrome::GLOBAL_HINTS.into_iter().filter_map(|a| Hint::of(keys, a, strings::action(a))),
        );
        hints
    }

    #[expect(clippy::too_many_arguments, reason = "one draw call, one place it is made from")]
    pub fn draw(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        plan: &Plan,
        view: &View,
        theme: Theme,
        wanted: &mut Vec<TrackRef>,
        targets: &mut Targets,
    ) {
        let Some(tree) = self.sources.get_mut(self.active) else {
            chrome::empty(frame, area, strings::NO_BROWSE, &[], theme, targets);
            return;
        };
        let (left, right) = chrome::panes(frame, area, plan.list_pane, tree.right(), theme);
        let mut ctx = Context {
            area,
            columns: &plan.columns,
            keys: &view.config.keymap,
            theme,
            wanted,
            rows: view.rows.unwrap_or(&NO_ROWS),
            current: view.session.and_then(|s| s.player().queue().current()).map(|p| &p.track),
            focused: !tree.right(),
        };
        if let Some(area) = left {
            ctx.area = area;
            let name = tree.path(tree.left);
            ctx.browse(
                frame,
                tree.nodes.get_mut(&tree.left).unwrap(),
                &name,
                Pane::Directory,
                targets,
            );
        }
        if let Some(area) = right
            && let Some(id) = tree.child()
        {
            ctx.area = area;
            ctx.focused = tree.right();
            let name = if plan.list_pane { tree.nodes[&id].name.clone() } else { tree.path(id) };
            ctx.browse(frame, tree.nodes.get_mut(&id).unwrap(), &name, Pane::Preview, targets);
        }
    }
}

impl Tree {
    fn path(&self, mut id: usize) -> String {
        let mut path = vec![self.nodes[&id].name.as_str()];
        while let Some(parent) = self.nodes[&id].parent {
            path.push(&self.nodes[&parent].name);
            id = parent;
        }
        path.reverse();
        path.join(strings::BROWSE_SEPARATOR)
    }
}

impl Context<'_> {
    fn browse_title(
        &self,
        frame: &mut Frame,
        g: &Section,
        name: &str,
        pane: Pane,
        capacity: usize,
        targets: &mut Targets,
    ) {
        let (area, theme) = (self.area, self.theme);
        let (len, at, left) = (g.len(), g.list.selected(), pane == Pane::Directory);
        let top = Rect { height: 1, ..area };
        let mut hints = Vec::new();
        if !left && len > 0 {
            let play = matches!(g.kind, RowsKind::Stations | RowsKind::Catalog(Kind::Tracks));
            hints.extend(Hint::of(
                self.keys,
                Action::Confirm,
                if play { strings::ROW_PLAY } else { strings::OPEN },
            ));
            if let Items::Tracks(tracks) = &g.rows {
                let row = self.rows.get(&tracks[at].track);
                hints.extend(
                    track::hints(row, self.keys, Action::DiscoverNext, Some(Action::DiscoverAddTo))
                        .into_iter()
                        .flatten(),
                );
            }
        }
        let hints = chrome::fitting(hints.into_iter(), area.width / 2, theme, self.focused);
        let width =
            area.width.saturating_sub(hints.width() + if hints.is_empty() { 0 } else { GAP });
        let state = if len > 0 && !left {
            if self.focused && (g.next.is_some() || len > capacity) {
                strings::list_position(at + 1, g.total)
            } else if g.next.is_some() && g.total <= len {
                strings::browse_partial_count(len)
            } else {
                g.total.to_string()
            }
        } else {
            String::new()
        };
        let room = width.saturating_sub(if state.is_empty() {
            0
        } else {
            text::width(&state) as u16 + GAP
        });
        let title = Line::from(vec![
            Span::styled(
                text::fit_middle(name, room),
                if self.focused { theme.heading() } else { theme.text() },
            ),
            Span::raw(" ".repeat(GAP.into())),
            Span::styled(state, theme.detail()),
        ]);
        frame.render_widget(title, Rect { width, ..top });
        let x = area.right() - hints.width();
        frame.render_widget(hints.line(), Rect { x, width: hints.width(), ..top });
        hints.take_pointer(frame, (x, area.y), Some(pane), theme, targets);
    }

    fn browse(
        &mut self,
        frame: &mut Frame,
        node: &mut Node,
        name: &str,
        pane: Pane,
        targets: &mut Targets,
    ) {
        let area = self.area;
        let theme = self.theme;
        let g = &mut node.section;
        let left = pane == Pane::Directory;
        let len = g.len();
        targets.add(area, mouse::Target::Pane(pane));
        let body = Rect { y: area.y + 2, height: area.height - 2, ..area };
        let at = g.list.selected();
        let header = match g.kind {
            RowsKind::Catalog(kind) if !left => Some(kind),
            _ => None,
        };
        let capacity = usize::from(body.height)
            - usize::from(header.is_some())
            - usize::from(!matches!(g.status, Status::Ready));
        self.browse_title(frame, g, name, pane, capacity, targets);
        if len == 0 {
            let (message, guide) = match &g.status {
                Status::Failed(message) => (*message, chrome::retry_guide(self.keys, true)),
                Status::Ready => (strings::NO_CONTENT, Vec::new()),
                _ => (strings::LOADING, Vec::new()),
            };
            chrome::empty(frame, body, message, &guide, theme, targets);
            return;
        }
        let mut body = body;
        if !matches!(g.status, Status::Ready) {
            body.height -= 1;
            self.page_status(
                frame,
                body.bottom(),
                &g.status,
                pane,
                g.status.retry(self.focused, at, len),
                targets,
            );
        }
        let show_detail = matches!(&g.rows, Items::Named(items) if header.is_some() && items.iter().any(|i| !i.detail.is_empty()));
        if let Some(kind) = header {
            if matches!(g.rows, Items::Tracks(_)) {
                self.area = pane_table(area);
                table::header(frame, self.area, body.y, self.columns, theme);
            } else {
                let headers = strings::catalog_columns(kind, true);
                self.named(
                    frame,
                    body.y,
                    headers[0],
                    show_detail.then(|| headers[1]),
                    (kind == Kind::Playlists).then(|| headers[2]),
                    table::Band::Header,
                );
            }
            body.y += 1;
            body.height -= 1;
        }
        for (y, i) in (body.y..).zip(g.list.window(len, body.height.into())) {
            targets.add(Rect { y, height: 1, ..self.area }, mouse::Target::Row(pane, i));
            let selected = self.focused && at == i;
            match &g.rows {
                Items::Tracks(tracks) => self.track(frame, y, &tracks[i], selected),
                Items::Named(items) => {
                    let item = &items[i];
                    if left {
                        chrome::directory_row(
                            frame,
                            Rect { y, height: 1, ..area },
                            &item.name,
                            item.count,
                            at == i,
                            self.focused,
                            theme,
                        );
                        continue;
                    }
                    let number = item.count.map(|n| n.to_string());
                    self.named(
                        frame,
                        y,
                        &item.name,
                        show_detail.then_some(item.detail.as_str()),
                        number.as_deref(),
                        table::Band::Item { selected },
                    );
                }
            }
        }
    }

    fn named(
        &self,
        frame: &mut Frame,
        y: u16,
        name: &str,
        detail: Option<&str>,
        count: Option<&str>,
        band: table::Band,
    ) {
        let area = Rect { y, height: 1, ..self.area };
        let (style, number, _) = band.styles(self.theme);
        frame.buffer_mut().set_style(area, style);
        let count_width = if count.is_some() {
            self.columns.iter().find(|(col, _)| *col == Column::Duration).map_or(0, |(_, w)| *w)
        } else {
            0
        };
        let width = area.width.saturating_sub(count_width + if count_width > 0 { GAP } else { 0 });
        let title_width = if detail.is_some() { width / 2 } else { width };
        frame.render_widget(
            Line::styled(text::fit(name, title_width), style),
            Rect { width: title_width, ..area },
        );
        if let Some(detail) = detail {
            let w = width.saturating_sub(title_width + GAP);
            frame.render_widget(
                Line::styled(text::fit(detail, w), style),
                Rect { x: area.x + title_width + GAP, width: w, ..area },
            );
        }
        if let Some(count) = count.filter(|_| count_width > 0) {
            frame.render_widget(
                Line::styled(text::fit(count, count_width), number).right_aligned(),
                Rect { x: area.right() - count_width, width: count_width, ..area },
            );
        }
    }
}
