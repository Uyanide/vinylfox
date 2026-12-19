//! Two adjacent levels of a provider's directory. Each row owns its child
//! so a reply can populate a background branch without moving either cursor.

use super::browser::{collection_source, track_action};
use super::model::{Group, Item, Items, RowsKind, Status, Target};
use super::*;
use crate::action::Command;
use crate::search::{Job, Response};
use crate::views::mouse::Pane;
use playback::Source;
use provider::{Provider, SearchKind};
use std::collections::{HashMap, VecDeque};

const PREVIEW_DELAY: Duration = Duration::from_millis(150);
const KEPT_COLLECTIONS: usize = 8;

pub struct Discover {
    pub(super) sources: Vec<Tree>,
    pub(super) active: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    Directory,
    Preview,
    /// Enter was pressed before the response revealed whether this is another directory.
    Entering,
}

pub(super) struct Tree {
    pub(super) nodes: Vec<Node>,
    pub(super) left: usize,
    focus: Focus,
    provider: Arc<dyn Provider>,
    seq: u64,
    preview: Option<(usize, Instant)>,
    collections: VecDeque<usize>,
}

pub(super) struct Node {
    pub(super) name: String,
    pub(super) parent: Option<usize>,
    pub(super) group: Group,
    children: HashMap<usize, usize>,
    job: Job,
}

impl Node {
    fn new(name: String, parent: Option<usize>, job: Job) -> Self {
        let group = Group {
            kind: RowsKind::Pending,
            status: Status::Pending,
            ..Group::new(SearchKind::Tracks, Items::Tracks(Vec::new()))
        };
        Self { name, parent, group, children: HashMap::new(), job }
    }

    fn item(&self) -> Option<&Item> {
        let Items::Named(items) = &self.group.rows else { return None };
        items.get(self.group.list.selected())
    }

    fn child(&self, parent: usize) -> Option<Self> {
        let item = self.item()?;
        let job = match &item.target {
            Target::Remote(list) => Job::BrowseTracks(list.clone()),
            Target::Link(page) if matches!(self.job, Job::Sections(_)) => {
                Job::Section(page.clone())
            }
            Target::Link(page) => Job::Sections(Some(page.clone())),
            _ => return None,
        };
        Some(Self::new(item.name.clone(), Some(parent), job))
    }

    fn received(&mut self, response: Response) -> Result<(), provider::Error> {
        let g = &mut self.group;
        g.status = Status::Ready;
        match response {
            Response::Sections(mut sections) => {
                if sections.len() == 1 && self.parent.is_some() {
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
            Response::Section(page) => g.append_section(page)?,
            Response::Tracks(tracks) => {
                g.kind = RowsKind::Catalog(SearchKind::Tracks);
                g.total = tracks.len();
                g.rows = Items::Tracks(tracks);
                g.list.settle(g.len(), |_| true);
            }
            _ => unreachable!("browse response"),
        }
        Ok(())
    }

    fn more(&mut self) {
        let g = &mut self.group;
        if g.more && g.list.selected() + 1 == g.len() && !matches!(g.status, Status::Loading(_)) {
            g.status = Status::Pending;
        }
    }
}

impl Tree {
    fn new(provider: Arc<dyn Provider>) -> Self {
        let root = Node::new(provider.name().into(), None, Job::Sections(None));
        Self {
            nodes: vec![root],
            left: 0,
            focus: Focus::Directory,
            provider,
            seq: 0,
            preview: None,
            collections: VecDeque::new(),
        }
    }

    pub(super) fn child(&self) -> Option<usize> {
        let left = &self.nodes[self.left];
        left.children.get(&left.group.list.selected()).copied()
    }

    fn ensure_child(&mut self) -> Option<usize> {
        if let Some(id) = self.child() {
            return Some(id);
        }
        let node = self.nodes[self.left].child(self.left)?;
        let id = self.nodes.len();
        let left = &mut self.nodes[self.left];
        left.children.insert(left.group.list.selected(), id);
        self.nodes.push(node);
        Some(id)
    }

    pub(super) fn right(&self) -> bool {
        self.focus != Focus::Directory
    }

    fn focused_node(&self) -> usize {
        if self.right() { self.child().unwrap_or(self.left) } else { self.left }
    }

    fn back(&mut self) -> bool {
        if self.right() {
            self.focus = Focus::Directory;
        } else if let Some(parent) = self.nodes[self.left].parent {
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
        let node = &mut self.nodes[id];
        if node.group.len() == 0 && matches!(node.group.status, Status::Failed(_)) {
            node.group.status = Status::Pending;
        }
        self.focus =
            if node.group.kind == RowsKind::Pending { Focus::Entering } else { Focus::Preview };
        if node
            .item()
            .is_some_and(|item| matches!(item.target, Target::Link(_) | Target::Remote(_)))
        {
            self.left = id;
            self.focus = Focus::Directory;
            self.ensure_child();
        }
    }

    fn key(&mut self, action: Action, rows: &Rows) -> Done {
        let redraw = Done::Page(Outcome::Redraw);
        let ignored = Done::Page(Outcome::Ignored);
        if action == Action::DiscoverSwitch {
            if self.ensure_child().is_none() {
                return ignored;
            }
            self.focus = if self.right() { Focus::Directory } else { Focus::Preview };
            return redraw;
        }
        let id = self.focused_node();
        let node = &mut self.nodes[id];
        let g = &mut node.group;
        if g.list.act(action, g.len(), |_| true) {
            node.more();
            return redraw;
        }
        if action == Action::Confirm && g.len() == 0 && matches!(g.status, Status::Failed(_)) {
            g.status = Status::Pending;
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

    fn send(&mut self, id: usize, out: &mut Vec<Request>) {
        let node = &mut self.nodes[id];
        if !matches!(node.group.status, Status::Pending) {
            return;
        }
        let job = node
            .group
            .next
            .as_ref()
            .map_or_else(|| node.job.clone(), |page| Job::Section(page.clone()));
        self.seq += 1;
        node.group.status = Status::Loading(self.seq);
        out.push(Request::Remote { provider: self.provider.clone(), seq: self.seq, job });
    }

    fn requests(&mut self, now: Instant, out: &mut Vec<Request>) {
        self.send(self.left, out);
        let delay = self.preview.take();
        let Some(id) = self.ensure_child() else { return };
        if matches!(self.nodes[id].job, Job::BrowseTracks(_)) {
            if !self.right() && matches!(self.nodes[id].group.status, Status::Pending) {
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
                let g = &mut self.nodes[old].group;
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
        let id = tree
            .nodes
            .iter()
            .position(|node| matches!(node.group.status, Status::Loading(n) if n == seq))?;
        let node = &mut tree.nodes[id];
        if let Err(err) = result.and_then(|r| node.received(r)) {
            node.group.status = Status::Failed(strings::content_failure(&err));
            if tree.child() == Some(id) && tree.focus == Focus::Entering {
                tree.focus = Focus::Preview;
            }
        } else if tree.focus == Focus::Entering && tree.child() == Some(id) {
            tree.enter();
        }
        None
    }

    pub fn back(&mut self) -> bool {
        self.sources.get_mut(self.active).is_some_and(Tree::back)
    }

    pub fn key(&mut self, action: Action, rows: &Rows) -> Done {
        if action == Action::DiscoverSource && self.multiple_sources() {
            self.active = (self.active + 1) % self.sources.len();
            return Done::Page(Outcome::Redraw);
        }
        let Some(tree) = self.sources.get_mut(self.active) else {
            return Done::Page(Outcome::Ignored);
        };
        tree.key(action, rows)
    }

    pub fn point(&mut self, pane: Pane, at: Option<usize>) {
        let Some(tree) = self.sources.get_mut(self.active) else { return };
        tree.focus = if pane == Pane::Preview && tree.child().is_some() {
            Focus::Preview
        } else {
            Focus::Directory
        };
        let id = tree.focused_node();
        if let Some(at) = at {
            let node = &mut tree.nodes[id];
            if at < node.group.len() {
                node.group.list.select(at);
                node.more();
            }
        }
    }
}
