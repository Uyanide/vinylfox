//! Two adjacent levels of a provider's directory. Each row owns its child
//! so a reply can populate a background branch without moving either cursor.

mod draw;
mod model;
#[cfg(test)]
mod tests;

use super::{
    Done, Outcome,
    catalog::{self, Items, Status, collection_source, track_action},
    keys::Action,
    mouse::Pane,
    strings,
};
use crate::{
    action::Command,
    rows::Rows,
    search::{Job, Reply, Request, Response},
};
use model::{RowsKind, Section};
use playback::Source;
use provider::{Collection, Provider, Providers, SearchKind};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};
use store::LOCAL_PROVIDER;

/// How long the cursor rests on a list before its tracks load beside it: one playlist can take
/// several requests.
const PREVIEW_DELAY: Duration = Duration::from_millis(150);
const KEPT_COLLECTIONS: usize = 8;

type Item = catalog::Item<Target>;

#[derive(PartialEq, Eq)]
enum Target {
    Remote(Collection),
    Station(String),
    Link(String),
}

pub struct Discover {
    sources: Vec<Tree>,
    active: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    Directory,
    Preview,
    /// Enter was pressed before the response revealed whether this is another directory.
    Entering,
}

struct Tree {
    nodes: HashMap<usize, Node>,
    next_id: usize,
    left: usize,
    focus: Focus,
    provider: Arc<dyn Provider>,
    seq: u64,
    preview: Option<(usize, Instant)>,
    collections: VecDeque<usize>,
}

struct Node {
    name: String,
    parent: Option<usize>,
    section: Section,
    children: HashMap<usize, usize>,
    refresh: Option<Box<Refresh>>,
    job: Job,
}

// Keep the visible section empty until every replacement page is ready.
struct Refresh {
    previous: Section,
    fresh: Section,
}

impl Node {
    fn new(name: String, parent: Option<usize>, job: Job) -> Self {
        Self { name, parent, section: Section::new(), children: HashMap::new(), job, refresh: None }
    }

    fn loading(&self) -> &Section {
        self.refresh.as_ref().map_or(&self.section, |r| &r.fresh)
    }

    fn pause_continuation(&mut self) {
        let g = self.refresh.as_mut().map_or(&mut self.section, |r| &mut r.fresh);
        if g.next.is_some() && matches!(g.status, Status::Loading(_)) {
            g.status = Status::Pending;
        }
    }

    fn refresh(&mut self) {
        // A refresh supersedes a continuation but shares an in-flight first page.
        if self.refresh.is_some()
            || (self.section.next.is_none()
                && self.section.len() == 0
                && matches!(self.section.status, Status::Loading(_)))
        {
            return;
        }
        if self.section.len() == 0 && !matches!(self.section.status, Status::Ready) {
            self.section = Section::new();
        } else {
            self.section.status = Status::Ready;
            let previous = std::mem::replace(&mut self.section, Section::new());
            self.refresh = Some(Box::new(Refresh { previous, fresh: Section::new() }));
        }
    }

    fn item(&self) -> Option<&Item> {
        let Items::Named(items) = &self.section.rows else { return None };
        items.get(self.section.list.selected())
    }

    fn child(&self, parent: usize) -> Option<Self> {
        let item = self.item()?;
        let job = match &item.target {
            Target::Remote(list) => Job::BrowseTracks(list.clone()),
            Target::Link(page) if matches!(self.job, Job::Sections(_)) => {
                Job::Section(page.clone())
            }
            Target::Link(page) => Job::Sections(Some(page.clone())),
            Target::Station(_) => return None,
        };
        Some(Self::new(item.name.clone(), Some(parent), job))
    }

    fn received(&mut self, response: Response) -> Result<(), provider::Error> {
        let initial = self.refresh.is_none();
        let g = self.refresh.as_mut().map_or(&mut self.section, |r| &mut r.fresh);
        g.status = Status::Ready;
        match response {
            Response::Sections(mut sections) => {
                if initial && sections.len() == 1 && self.parent.is_some() {
                    let section = sections.pop().unwrap();
                    self.name = section.title;
                    self.job = Job::Section(section.page);
                    g.status = Status::Pending;
                    return Ok(());
                }
                g.kind = RowsKind::Links;
                g.total = sections.len();
                g.rows = Items::Named(
                    sections
                        .into_iter()
                        .map(|s| Item {
                            name: s.title,
                            target: Target::Link(s.page),
                            detail: String::new(),
                            count: None,
                        })
                        .collect(),
                );
            }
            Response::Section(page) => {
                let Job::Section(first) = &self.job else { unreachable!() };
                g.append(first, page)?;
            }
            Response::Tracks(tracks) => {
                g.kind = RowsKind::Catalog(SearchKind::Tracks);
                g.total = tracks.len();
                g.rows = Items::Tracks(tracks);
                g.list.settle(g.len(), |_| true);
            }
            _ => unreachable!("browse response"),
        }
        if let Some(Refresh { previous, fresh }) = self.refresh.as_deref_mut()
            && fresh.next.is_some()
            && fresh.len() < previous.len()
        {
            fresh.status = Status::Pending;
        }
        Ok(())
    }

    fn more(&mut self) {
        let g = &mut self.section;
        if g.next.is_some()
            && g.list.selected() + 1 == g.len()
            && !matches!(g.status, Status::Loading(_))
        {
            g.status = Status::Pending;
        }
    }
}

impl Tree {
    fn new(provider: Arc<dyn Provider>) -> Self {
        let root = Node::new(provider.name().into(), None, Job::Sections(None));
        Self {
            nodes: HashMap::from([(0, root)]),
            next_id: 1,
            left: 0,
            focus: Focus::Directory,
            provider,
            seq: 0,
            preview: None,
            collections: VecDeque::new(),
        }
    }

    fn child(&self) -> Option<usize> {
        let left = &self.nodes[&self.left];
        left.children.get(&left.section.list.selected()).copied()
    }

    fn ensure_child(&mut self) -> Option<usize> {
        if let Some(id) = self.child() {
            return Some(id);
        }
        let node = self.nodes[&self.left].child(self.left)?;
        let id = self.next_id;
        self.next_id += 1;
        let left = self.nodes.get_mut(&self.left).unwrap();
        left.children.insert(left.section.list.selected(), id);
        self.nodes.insert(id, node);
        Some(id)
    }

    fn right(&self) -> bool {
        self.focus != Focus::Directory
    }

    fn focused_node(&self) -> usize {
        if self.right() { self.child().unwrap_or(self.left) } else { self.left }
    }

    fn back(&mut self) -> bool {
        if self.right() {
            self.focus = Focus::Directory;
        } else if let Some(parent) = self.nodes[&self.left].parent {
            self.left = parent;
        } else {
            return false;
        }
        true
    }

    // Entering a directory promotes it to the left. With a track or station
    // list on the right, the same key simply moves focus into the list.
    fn enter(&mut self) {
        let Some(id) = self.ensure_child() else { return };
        let node = self.nodes.get_mut(&id).unwrap();
        if node.section.len() == 0 && matches!(node.section.status, Status::Failed(_)) {
            node.section = Section::new();
        }
        self.focus = if node.section.kind == RowsKind::Pending
            || (node.section.len() == 0 && node.section.next.is_some())
        {
            Focus::Entering
        } else {
            Focus::Preview
        };
        if node
            .item()
            .is_some_and(|item| matches!(item.target, Target::Link(_) | Target::Remote(_)))
        {
            self.left = id;
            self.focus = Focus::Directory;
            self.ensure_child();
        }
    }

    fn key(&mut self, action: Action, rows: &Rows, now: Instant) -> Done {
        let redraw = Done::Page(Outcome::Redraw);
        let ignored = Done::Page(Outcome::Ignored);
        if action == Action::DiscoverRefresh {
            let id = self.ensure_child().unwrap_or(self.left);
            self.preview = Some((id, now));
            self.nodes.get_mut(&id).unwrap().refresh();
            return redraw;
        }
        if action == Action::DiscoverSwitch {
            if self.ensure_child().is_none() {
                return ignored;
            }
            self.focus = if self.right() { Focus::Directory } else { Focus::Preview };
            return redraw;
        }
        let id = self.focused_node();
        let node = self.nodes.get_mut(&id).unwrap();
        let g = &mut node.section;
        if g.list.act(action, g.len(), |_| true) {
            node.more();
            return redraw;
        }
        if action == Action::Confirm && g.len() == 0 && matches!(g.status, Status::Failed(_)) {
            *g = Section::new();
            return redraw;
        }
        if self.focus == Focus::Directory {
            if action != Action::Confirm || g.len() == 0 {
                return ignored;
            }
            self.enter();
            return redraw;
        }
        if let Items::Tracks(tracks) = &g.rows {
            let name = node.name.clone();
            let source = match &node.job {
                Job::BrowseTracks(list) => collection_source(list, name),
                _ => Source::Collection { name },
            };
            return track_action(action, tracks, g.list.selected(), source, rows);
        }
        if action != Action::Confirm {
            return ignored;
        }
        let Some(item) = node.item() else { return ignored };
        if let Target::Station(station) = &item.target {
            return Done::Page(Outcome::Run(Command::Station {
                provider: self.provider.id().into(),
                id: station.clone(),
                name: item.name.clone(),
            }));
        }
        self.left = id;
        self.enter();
        redraw
    }

    fn publish(&mut self, id: usize) {
        let mut node = self.nodes.remove(&id).unwrap();
        let Refresh { previous, mut fresh } = *node.refresh.take().unwrap();
        let mut cursor = previous.list;
        let selected = cursor.selected();
        let locate = |at: usize| match (&previous.rows, &fresh.rows) {
            (Items::Tracks(old), Items::Tracks(new)) => {
                let track = &old.get(at)?.track;
                new.iter().position(|row| row.track == *track)
            }
            (Items::Named(old), Items::Named(new)) => {
                let target = &old.get(at)?.target;
                new.iter().position(|row| row.target == *target)
            }
            _ => None,
        };
        cursor.select(locate(selected).unwrap_or(selected).min(fresh.len().saturating_sub(1)));
        fresh.list = cursor;
        let mut removed = Vec::new();
        for (row, child) in std::mem::take(&mut node.children) {
            if let Some(at) = locate(row)
                && let Items::Named(items) = &fresh.rows
                && let std::collections::hash_map::Entry::Vacant(slot) = node.children.entry(at)
            {
                slot.insert(child);
                self.nodes.get_mut(&child).unwrap().name.clone_from(&items[at].name);
            } else {
                removed.push(child);
            }
        }
        node.section = fresh;
        self.nodes.insert(id, node);
        if self.left == id && self.child().is_none() {
            self.focus = Focus::Directory;
        }

        while let Some(child) = removed.pop() {
            let detached = self.nodes.remove(&child).unwrap();
            removed.extend(detached.children.into_values());
            self.collections.retain(|&at| at != child);
            if self.left == child {
                self.left = id;
                self.focus = Focus::Directory;
            }
        }
        if self.left == id && self.nodes[&id].item().is_none() {
            if let Some(parent) = self.nodes[&id].parent {
                self.left = parent;
                self.focus = Focus::Preview;
            } else {
                self.focus = Focus::Directory;
            }
        }
    }

    fn send(&mut self, id: usize, out: &mut Vec<Request>) {
        let node = self.nodes.get_mut(&id).unwrap();
        let loading = node.refresh.as_mut().map_or(&mut node.section, |r| &mut r.fresh);
        if !matches!(loading.status, Status::Pending) {
            return;
        }
        let job = loading
            .next
            .as_ref()
            .map_or_else(|| node.job.clone(), |page| Job::Section(page.clone()));
        self.seq += 1;
        loading.status = Status::Loading(self.seq);
        out.push(Request::Remote { provider: self.provider.clone(), seq: self.seq, job });
    }

    fn requests(&mut self, now: Instant, out: &mut Vec<Request>) {
        self.send(self.left, out);
        let delay = self.preview.take();
        let Some(id) = self.ensure_child() else { return };
        if matches!(self.nodes[&id].job, Job::BrowseTracks(_)) {
            if !self.right() && matches!(self.nodes[&id].section.status, Status::Pending) {
                let due =
                    delay.filter(|(at, _)| *at == id).map_or(now + PREVIEW_DELAY, |(_, due)| due);
                if now < due {
                    self.preview = Some((id, due));
                    return;
                }
            }
            // Keep cursors for all visited rows, but cap the number of full track lists.
            self.collections.retain(|&at| at != id);
            self.collections.push_back(id);
            if self.collections.len() > KEPT_COLLECTIONS {
                let old = self.collections.pop_front().unwrap();
                let evicted = self.nodes.get_mut(&old).unwrap();
                if let Some(refresh) = evicted.refresh.take() {
                    evicted.section = refresh.previous;
                }
                let g = &mut evicted.section;
                g.rows = Items::Tracks(Vec::new());
                g.status = Status::Pending;
            }
        }
        self.send(id, out);
    }
}

impl Discover {
    pub fn new(providers: &Providers) -> Self {
        let mut sources: Vec<_> =
            providers.values().filter(|p| p.browse().is_some()).cloned().map(Tree::new).collect();
        sources.sort_by_key(|s| (s.provider.id() != LOCAL_PROVIDER, s.provider.id()));
        Self { sources, active: 0 }
    }

    pub fn available(&self) -> bool {
        !self.sources.is_empty()
    }
    pub fn multiple_sources(&self) -> bool {
        self.sources.len() > 1
    }

    pub fn invalidate(&mut self, provider: &str) {
        if let Some(tree) = self.sources.iter_mut().find(|t| t.provider.id() == provider) {
            let seq = tree.seq;
            *tree = Tree::new(tree.provider.clone());
            tree.seq = seq;
        }
    }

    pub fn due(&self, now: Instant) -> bool {
        self.sources.get(self.active).and_then(|t| t.preview).is_some_and(|(_, due)| now >= due)
    }

    pub fn requests(&mut self, now: Instant, out: &mut Vec<Request>) {
        if let Some(tree) = self.sources.get_mut(self.active) {
            tree.requests(now, out);
        }
    }

    pub fn received(&mut self, reply: Reply) -> Option<&'static str> {
        let Reply::Remote { provider, seq, result, .. } = reply else { return None };
        let tree = self.sources.iter_mut().find(|t| t.provider.id() == provider)?;
        let id = tree.nodes.iter().find_map(|(&id, node)| {
            matches!(node.loading().status, Status::Loading(n) if n == seq).then_some(id)
        })?;
        let node = tree.nodes.get_mut(&id).unwrap();
        if let Err(err) = result.and_then(|r| node.received(r)) {
            let failure = strings::content_failure(&err);
            let notice = if let Some(refresh) = node.refresh.take() {
                node.section = refresh.previous;
                Some(failure)
            } else {
                node.section.status = Status::Failed(failure);
                None
            };
            if tree.child() == Some(id) && tree.focus == Focus::Entering {
                tree.focus = Focus::Preview;
            }
            notice
        } else {
            if node.refresh.is_some() && matches!(node.loading().status, Status::Ready) {
                tree.publish(id);
            }
            if tree.focus == Focus::Entering && tree.child() == Some(id) {
                tree.enter();
            }
            None
        }
    }

    fn navigate<T>(&mut self, action: impl FnOnce(&mut Tree) -> T) -> Option<T> {
        let tree = self.sources.get_mut(self.active)?;
        let before = [Some(tree.left), tree.child()];
        let result = action(tree);
        for id in before.into_iter().flatten() {
            if tree.left != id && tree.child() != Some(id) {
                tree.nodes.get_mut(&id).unwrap().pause_continuation();
            }
        }
        Some(result)
    }

    pub fn pause(&mut self) {
        if let Some(tree) = self.sources.get_mut(self.active) {
            for id in [Some(tree.left), tree.child()].into_iter().flatten() {
                tree.nodes.get_mut(&id).unwrap().pause_continuation();
            }
        }
    }

    pub fn back(&mut self) -> bool {
        self.navigate(Tree::back).unwrap_or(false)
    }

    pub fn key(&mut self, action: Action, rows: &Rows, now: Instant) -> Done {
        if action == Action::DiscoverSource && self.multiple_sources() {
            self.pause();
            self.active = (self.active + 1) % self.sources.len();
            return Done::Page(Outcome::Redraw);
        }
        self.navigate(|tree| tree.key(action, rows, now)).unwrap_or(Done::Page(Outcome::Ignored))
    }

    pub fn point(&mut self, pane: Pane, at: Option<usize>) {
        self.navigate(|tree| {
            tree.focus = if pane == Pane::Preview && tree.child().is_some() {
                Focus::Preview
            } else {
                Focus::Directory
            };
            let id = tree.focused_node();
            if let Some(at) = at {
                let node = tree.nodes.get_mut(&id).unwrap();
                if at < node.section.len() {
                    node.section.list.select(at);
                    node.more();
                }
            }
        });
    }
}
