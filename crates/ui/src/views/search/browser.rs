use super::model::{Group, Item, Items, Status, Subpage, Target};
use crate::action::Command;
use crate::rows::Rows;
use crate::search::{Job, Request, Response};
use crate::views::{
    Done, Outcome, keys::Action, list::List, mouse, overlay::AddTo, strings, track,
};
use library::search::Hits;
use playback::state::Source;
use provider::{Collection, Provider, SearchKind as Kind, SearchTrack};
use std::sync::Arc;
use store::refs;

pub(super) const GROUP_ORDER: [Kind; 4] =
    [Kind::Tracks, Kind::Albums, Kind::Artists, Kind::Playlists];

pub(super) struct Browser {
    pub(super) provider: Arc<dyn Provider>,
    pub(super) query: String,
    pub(super) groups: Vec<Group>,
    pub(super) selected: usize,
    pub(super) overview_rows: usize,
    /// Position to return to on collapse.
    pub(super) before: Option<usize>,
    pub(super) sub: Option<Subpage>,
    seq: u64,
    pub(super) root: Status,
    pub(super) parent: Option<Box<Browser>>,
    page: Option<String>,
    pub(super) discover: bool,
}

impl Browser {
    pub(super) fn new(provider: Arc<dyn Provider>) -> Self {
        Self {
            provider,
            query: String::new(),
            groups: Vec::new(),
            selected: 0,
            overview_rows: 0,
            before: None,
            sub: None,
            seq: 0,
            root: Status::Ready,
            parent: None,
            page: None,
            discover: false,
        }
    }

    pub(super) fn reset(&mut self) {
        self.replace(Vec::new());
        self.parent = None;
        self.page = None;
        self.query.clear();
        if self.discover {
            self.root = Status::Pending;
        }
    }

    fn replace(&mut self, mut groups: Vec<Group>) {
        groups.retain(|g| g.len() > 0);
        self.groups = groups;
        self.selected = 0;
        self.before = None;
        self.sub = None;
    }

    pub(super) fn local(&mut self, query: String, hits: Hits, lists: Vec<Item>) {
        let anchor = self.groups.get(self.selected).map(|g| {
            (g.kind, g.local_id(g.list.selected()), self.before.and_then(|at| g.local_id(at)))
        });
        self.query = query;
        self.replace(vec![
            Group::new(
                Kind::Tracks,
                Items::Tracks(
                    hits.tracks
                        .into_iter()
                        .map(|id| SearchTrack {
                            playable: true,
                            track: refs::local(id),
                            info: None,
                        })
                        .collect(),
                ),
            ),
            Group::new(
                Kind::Albums,
                Items::Named(hits.albums.into_iter().map(Item::local).collect()),
            ),
            Group::new(
                Kind::Artists,
                Items::Named(hits.artists.into_iter().map(Item::local).collect()),
            ),
            Group::new(Kind::Playlists, Items::Named(lists)),
        ]);
        if let Some((kind, Some(id), before)) = anchor
            && let Some((i, g)) = self.groups.iter_mut().enumerate().find(|(_, g)| g.kind == kind)
        {
            let find = |id| (0..g.len()).position(|at| g.local_id(at) == Some(id));
            self.before = before.and_then(find);
            if let Some(at) = find(id) {
                self.selected = i;
                g.list.select(at);
            } else {
                self.before = None;
            }
        }
    }

    pub(super) fn should_submit(&self, query: &str) -> bool {
        query != self.query
    }

    pub(super) fn submit(&mut self, query: String) {
        self.replace(Vec::new());
        self.query = query;
        if self.query.is_empty() {
            return;
        }
        let Some(search) = self.provider.search() else { return };
        for kind in GROUP_ORDER {
            if search.kinds().contains(&kind) {
                let rows = match kind {
                    Kind::Tracks => Items::Tracks(Vec::new()),
                    _ => Items::Named(Vec::new()),
                };
                self.groups.push(Group { status: Status::Pending, ..Group::new(kind, rows) });
            }
        }
    }

    pub(super) fn requests(&mut self, requests: &mut Vec<Request>) {
        let mut send = |status: &mut Status, job| {
            self.seq += 1;
            *status = Status::Loading(self.seq);
            requests.push(Request::Remote { provider: self.provider.clone(), seq: self.seq, job });
        };
        if matches!(self.root, Status::Pending) {
            send(&mut self.root, Job::Sections(self.page.clone()));
        }
        for g in &mut self.groups {
            if matches!(g.status, Status::Pending) {
                let job = match &g.section {
                    Some(section) => Job::Section(section.page.clone()),
                    None => Job::Page {
                        query: self.query.clone(),
                        kind: g.kind.search(),
                        offset: g.len(),
                    },
                };
                send(&mut g.status, job);
            }
        }
        if let Some(sub) = &mut self.sub
            && matches!(sub.status, Status::Pending)
        {
            send(
                &mut sub.status,
                if self.discover {
                    Job::BrowseTracks(sub.collection.clone())
                } else {
                    Job::Open(sub.collection.clone())
                },
            );
        }
    }

    pub(super) fn received(
        &mut self,
        seq: u64,
        result: Result<Response, provider::Error>,
    ) -> Option<&'static str> {
        // Only a live request owns its sequence, even across resubmits and closed lists.
        let owns = |status: &Status| matches!(status, Status::Loading(id) if *id == seq);
        if owns(&self.root) {
            match result {
                Ok(Response::Sections(sections)) => {
                    self.root = Status::Ready;
                    self.groups = sections
                        .into_iter()
                        .map(|section| Group {
                            kind: super::model::RowsKind::Pending,
                            section: Some(section),
                            status: Status::Pending,
                            ..Group::new(Kind::Tracks, Items::Tracks(Vec::new()))
                        })
                        .collect();
                }
                Err(err) => return self.root.fail(err, self.discover),
                _ => unreachable!(),
            }
            return None;
        }
        if let Some(sub) = self.sub.as_mut().filter(|s| owns(&s.status)) {
            match result {
                Ok(Response::Tracks(tracks)) => {
                    sub.tracks = tracks;
                    sub.status = Status::Ready;
                }
                Err(err) => return sub.status.fail(err, self.discover),
                _ => unreachable!(),
            }
            return None;
        }
        let Some(i) = self.groups.iter().position(|g| owns(&g.status)) else {
            return self.parent.as_mut()?.received(seq, result);
        };
        let g = &mut self.groups[i];
        match result {
            Ok(response) => {
                g.status = Status::Ready;
                match response {
                    Response::Page(page) => g.append(page),
                    Response::Section(page) => {
                        if let Err(err) = g.append_section(page) {
                            return g.status.fail(err, self.discover);
                        }
                    }
                    _ => unreachable!(),
                }
                if g.len() == 0 {
                    self.groups.remove(i);
                    if i < self.selected || self.selected == self.groups.len() {
                        self.selected = self.selected.saturating_sub(1);
                    }
                    if self.groups.len() == 1 {
                        self.before = None;
                    }
                }
            }
            Err(err) => return g.status.fail(err, self.discover),
        }
        None
    }

    fn collapse(&mut self) -> bool {
        let Some(at) = self.before.take() else { return false };
        self.groups[self.selected].list.select(at);
        true
    }

    pub(super) fn escape(&mut self) -> Outcome {
        if self.sub.take().is_some() || self.collapse() {
            Outcome::Redraw
        } else if let Some(mut parent) = self.parent.take() {
            parent.seq = self.seq;
            *self = *parent;
            Outcome::Redraw
        } else {
            Outcome::Ignored
        }
    }

    /// Whether the active group occupies the whole list area and scrolls directly.
    pub(super) fn full(&self) -> bool {
        self.before.is_some() || self.groups.len() == 1
    }

    pub(super) fn expandable(&self) -> bool {
        self.before.is_none()
            && self.sub.is_none()
            && self.groups.len() > 1
            && self.groups.get(self.selected).is_some_and(Group::truncated)
    }

    fn more(&mut self) {
        if self.full()
            && let Some(g) = self.groups.get_mut(self.selected)
            && matches!(g.status, Status::Ready)
            && g.more
            && g.list.selected() + 1 == g.len()
        {
            g.status = Status::Pending;
        }
    }

    fn navigate(&mut self, action: Action) -> bool {
        if self.full() {
            let g = &mut self.groups[self.selected];
            return g.list.act(action, g.len(), |_| true);
        }
        // Only visible items participate in overview navigation.
        let mut flat = List::default();
        let len = self.groups.iter().map(|g| g.height).sum();
        flat.window(len, self.overview_rows);
        flat.select(
            self.groups[..self.selected].iter().map(|g| g.height).sum::<usize>()
                + self.groups[self.selected]
                    .list
                    .selected()
                    .saturating_sub(self.groups[self.selected].first),
        );
        if !flat.act(action, len, |_| true) {
            return false;
        }
        let mut at = flat.selected();
        for (i, g) in self.groups.iter_mut().enumerate() {
            if at < g.height {
                self.selected = i;
                g.list.select(g.first + at);
                break;
            }
            at -= g.height;
        }
        true
    }

    pub(super) fn key(&mut self, action: Action, rows: &Rows) -> Done {
        let redraw = Done::Page(Outcome::Redraw);
        let ignored = Done::Page(Outcome::Ignored);
        if let Some(sub) = &mut self.sub {
            if action == Action::Confirm && matches!(sub.status, Status::Failed(_)) {
                sub.status = Status::Pending;
                return redraw;
            }
            if sub.list.act(action, sub.tracks.len(), |_| true) {
                return redraw;
            }
            return track_action(
                action,
                &sub.tracks,
                sub.list.selected(),
                sub.source.clone(),
                rows,
            );
        }
        if action == Action::Confirm && matches!(self.root, Status::Failed(_)) {
            self.root = Status::Pending;
            return redraw;
        }
        if self.groups.is_empty() {
            return ignored;
        }
        let full = self.full();
        let g = &mut self.groups[self.selected];
        if matches!(g.status, Status::Failed(_)) {
            let retry = if g.len() == 0 {
                action == Action::Confirm
            } else {
                full && g.list.selected() + 1 == g.len()
                    && matches!(action, Action::Down | Action::PageDown | Action::Last)
            };
            if retry {
                g.status = Status::Pending;
                return redraw;
            }
        }
        if action == Action::Expand {
            if self.collapse() {
                return redraw;
            }
            if self.expandable() {
                self.before = Some(self.groups[self.selected].list.selected());
                self.more();
                return redraw;
            }
        }
        if self.navigate(action) {
            self.more();
            return redraw;
        }
        let g = &self.groups[self.selected];
        let at = g.list.selected();
        match &g.rows {
            Items::Tracks(tracks) => {
                let source = match &g.section {
                    Some(s) => Source::Collection { name: s.title.clone() },
                    None => Source::Search { name: self.query.clone() },
                };
                track_action(action, tracks, at, source, rows)
            }
            Items::Named(items) if action == Action::Confirm => {
                let Some(item) = items.get(at) else { return ignored };
                match &item.target {
                    Target::Filter(_, value) => Done::Local(value.clone()),
                    Target::Playlist(id) => Done::Playlist(*id),
                    Target::Station(id) => Done::Page(Outcome::Run(Command::Station {
                        provider: self.provider.id().into(),
                        id: id.clone(),
                        name: item.name.clone(),
                    })),
                    Target::Link(id) => {
                        let mut child = Browser::new(self.provider.clone());
                        child.discover = true;
                        child.page = Some(id.clone());
                        child.query = item.name.clone();
                        child.root = Status::Pending;
                        child.seq = self.seq;
                        let parent = std::mem::replace(self, child);
                        self.parent = Some(Box::new(parent));
                        redraw
                    }
                    Target::Remote(list) => {
                        let name = item.name.clone();
                        let source = match list {
                            Collection::Album(_) => Source::Album { name },
                            Collection::ArtistHotTracks(_) => Source::ArtistHotTracks { name },
                            Collection::Custom(_) => Source::Collection { name },
                            Collection::Playlist(_) => Source::RemotePlaylist { name },
                        };
                        self.sub = Some(Subpage {
                            collection: list.clone(),
                            status: Status::Pending,
                            source,
                            tracks: Vec::new(),
                            list: List::default(),
                        });
                        redraw
                    }
                }
            }
            _ => ignored,
        }
    }

    pub(super) fn point(&mut self, pane: mouse::Pane, at: Option<usize>) {
        match (pane, at) {
            (mouse::Pane::SearchGroup(i), at) => {
                let Some(group) = self.groups.get_mut(i) else { return };
                self.selected = i;
                if let Some(at) = at {
                    group.list.select(at);
                    self.more();
                }
            }
            (mouse::Pane::SearchList, Some(at)) => {
                if let Some(sub) = &mut self.sub {
                    sub.list.select(at);
                }
            }
            _ => {}
        }
    }
}

pub(in crate::views) fn track_action(
    action: Action,
    tracks: &[SearchTrack],
    at: usize,
    source: Source,
    rows: &Rows,
) -> Done {
    let Some(item) = tracks.get(at) else { return Done::Page(Outcome::Ignored) };
    match action {
        Action::Confirm => Done::Page(Outcome::Run(Command::PlaySearch {
            tracks: crate::action::Tracks(tracks.to_vec()),
            start: at,
            source,
        })),
        Action::SearchNext => {
            track::push(rows.get(&item.track), item.track.clone(), item.info.clone())
        }
        Action::SearchAddTo => {
            let title = item
                .info
                .as_ref()
                .or_else(|| rows.get(&item.track).map(|r| &r.info))
                .and_then(|info| info.title.as_deref())
                .unwrap_or(strings::UNKNOWN_TRACK);
            let picker = AddTo::search(strings::adding(Some(title), 1), item.clone());
            track::add(picker)
        }
        _ => Done::Page(Outcome::Ignored),
    }
}
