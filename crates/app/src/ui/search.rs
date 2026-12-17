//! Shared query, with a separate result set and browsing position per source.

mod draw;

use crossterm::event::KeyCode;
use provider::{Collection, Provider, SearchItems, SearchKind as Kind, SearchPage, SearchTrack};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::input::{self, Input};
use super::key::Key;
use super::keys::Action;
use super::layout::{Column, SINGLE_SOURCE_TABLE};
use super::list::List;
use super::local::Done;
use super::mouse;
use super::overlay::{AddTo, Overlay};
use super::{Outcome, strings};
use crate::action::Command;
use crate::consts::LOCAL_PROVIDER;
use crate::library::filter::Value;
use crate::library::search::{Hits, Named, SearchIndex};
use crate::player::Providers;
use crate::playlists::{self, Playlist, PlaylistId};
use crate::refs;
use crate::rows::Rows;
use crate::search::{Job, Reply, Request, Response};
use crate::state::Source;
use crate::text;

const TRACK_CAP: usize = 10;
const ALBUM_CAP: usize = 5;
const ARTIST_CAP: usize = 4;
const PLAYLIST_CAP: usize = 4;
const INPUT_HEIGHT: usize = 3;
const GROUP_CHROME: usize = 2;
/// How long typing rests before a local search runs, coalescing rapid edits and held keys.
const LOCAL_DEBOUNCE: Duration = Duration::from_millis(80);

pub struct Search {
    input: Input,
    focused: bool,
    sources: Vec<Browser>,
    active: usize,
    index: Option<Arc<SearchIndex>>,
    local_seq: u64,
    local_pending: Option<LocalPending>,
    playlists: Vec<Item>,
}

enum LocalPending {
    Now,
    At(Instant),
}

struct Browser {
    provider: Arc<dyn Provider>,
    query: String,
    groups: Vec<Group>,
    selected: usize,
    /// Position to return to on collapse.
    before: Option<usize>,
    sub: Option<Subpage>,
    seq: u64,
    pending: Option<Job>,
    status: Status,
}

struct Subpage {
    source: Source,
    tracks: Vec<SearchTrack>,
    list: List,
}

#[derive(Default)]
enum Status {
    #[default]
    Ready,
    Loading(Job),
    Failed(Job, &'static str),
}

struct Group {
    kind: Kind,
    rows: Items,
    total: usize,
    more: bool,
    list: List,
    height: usize,
    /// First visible item in the overview, including after a rerank.
    first: usize,
}

enum Items {
    Tracks(Vec<SearchTrack>),
    Named(Vec<Item>),
}

struct Item {
    name: String,
    detail: String,
    count: Option<usize>,
    target: Target,
}

enum Target {
    Filter(i64, Value),
    Playlist(PlaylistId),
    Remote(Collection),
}

impl Item {
    fn local(row: Named) -> Self {
        Self {
            name: row.name,
            detail: row.artists.join(strings::ARTIST_JOINER),
            count: Some(row.count),
            target: Target::Filter(row.id, row.filter),
        }
    }

    fn id(&self) -> Option<i64> {
        match &self.target {
            Target::Filter(id, _) => Some(*id),
            Target::Playlist(id) => Some(id.0),
            Target::Remote(_) => None,
        }
    }
}

impl Group {
    fn new(kind: Kind, rows: Items) -> Self {
        let total = match &rows {
            Items::Tracks(t) => t.len(),
            Items::Named(n) => n.len(),
        };
        Self { kind, rows, total, more: false, list: List::default(), height: 1, first: 0 }
    }

    fn remote(page: SearchPage) -> Self {
        let (kind, rows) = match page.items {
            SearchItems::Tracks(t) => (Kind::Tracks, Items::Tracks(t)),
            SearchItems::Albums(a) => (
                Kind::Albums,
                Items::Named(
                    a.into_iter()
                        .map(|a| Item {
                            name: a.name,
                            detail: a.artists.join(strings::ARTIST_JOINER),
                            count: None,
                            target: Target::Remote(Collection::Album(a.id)),
                        })
                        .collect(),
                ),
            ),
            SearchItems::Artists(a) => (
                Kind::Artists,
                Items::Named(
                    a.into_iter()
                        .map(|a| Item {
                            name: a.name,
                            detail: String::new(),
                            count: None,
                            target: Target::Remote(Collection::ArtistHotTracks(a.id)),
                        })
                        .collect(),
                ),
            ),
            SearchItems::Playlists(p) => (
                Kind::Playlists,
                Items::Named(
                    p.into_iter()
                        .map(|p| Item {
                            name: p.name,
                            detail: p.creator,
                            count: Some(p.track_count),
                            target: Target::Remote(Collection::Playlist(p.id)),
                        })
                        .collect(),
                ),
            ),
        };
        Self { total: page.total, more: page.more, ..Self::new(kind, rows) }
    }

    fn len(&self) -> usize {
        match &self.rows {
            Items::Tracks(t) => t.len(),
            Items::Named(n) => n.len(),
        }
    }

    fn truncated(&self) -> bool {
        self.len() > self.height || self.more
    }

    fn cap(&self) -> usize {
        match self.kind {
            Kind::Tracks => TRACK_CAP,
            Kind::Albums => ALBUM_CAP,
            Kind::Artists => ARTIST_CAP,
            Kind::Playlists => PLAYLIST_CAP,
        }
    }

    fn local_id(&self, at: usize) -> Option<i64> {
        match &self.rows {
            Items::Tracks(t) => t.get(at)?.track.id.parse().ok(),
            Items::Named(n) => n.get(at)?.id(),
        }
    }

    fn append(&mut self, next: Self) {
        self.more = next.more && next.len() > 0;
        self.total = next.total;
        match (&mut self.rows, next.rows) {
            (Items::Tracks(t), Items::Tracks(more)) => t.extend(more),
            (Items::Named(n), Items::Named(more)) => n.extend(more),
            _ => unreachable!("a page belongs to its requested kind"),
        }
    }
}

impl Browser {
    fn new(provider: Arc<dyn Provider>) -> Self {
        Self {
            provider,
            query: String::new(),
            groups: Vec::new(),
            selected: 0,
            before: None,
            sub: None,
            seq: 0,
            pending: None,
            status: Status::Ready,
        }
    }

    fn replace(&mut self, mut groups: Vec<Group>) {
        groups.retain(|g| g.len() > 0);
        self.groups = groups;
        self.selected = 0;
        self.before = None;
        self.sub = None;
    }

    fn local(&mut self, query: String, hits: Hits, lists: Vec<Item>) {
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
                        .map(|id| SearchTrack { track: refs::local(id), info: None })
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

    fn request(&mut self, job: Job) {
        self.seq += 1;
        self.pending = Some(job.clone());
        self.status = Status::Loading(job);
    }

    /// Whether submitting `query` starts a new remote search rather than returning to shown hits.
    fn should_submit(&self, query: &str) -> bool {
        if query.is_empty() {
            return !self.query.is_empty() || !matches!(self.status, Status::Ready);
        }
        query != self.query || matches!(self.status, Status::Failed(Job::Submit(_), _))
    }

    fn submit(&mut self, query: String) {
        self.replace(Vec::new());
        self.query = query;
        if self.query.is_empty() {
            self.seq += 1;
            self.pending = None;
            self.status = Status::Ready;
        } else {
            self.request(Job::Submit(self.query.clone()));
        }
    }

    fn received(
        &mut self,
        seq: u64,
        result: Result<Response, provider::Error>,
    ) -> Option<&'static str> {
        if seq != self.seq {
            return None;
        }
        let Status::Loading(job) = std::mem::take(&mut self.status) else { return None };
        match result {
            Ok(Response::Groups(pages)) => self.replace((*pages).map(Group::remote).into()),
            Ok(Response::Page(page)) => {
                let next = Group::remote(page);
                if let Some(group) = self.groups.iter_mut().find(|g| g.kind == next.kind) {
                    group.append(next);
                }
            }
            Ok(Response::Tracks(tracks)) => {
                if let Some(sub) = &mut self.sub {
                    sub.tracks = tracks;
                }
            }
            Err(err) => {
                let message = strings::search_failure(&err);
                self.status = Status::Failed(job, message);
                return Some(message);
            }
        }
        None
    }

    fn collapse(&mut self) -> bool {
        let Some(at) = self.before.take() else { return false };
        self.groups[self.selected].list.select(at);
        if matches!(self.status, Status::Failed(Job::More { .. }, _)) {
            self.status = Status::Ready;
        }
        true
    }

    fn escape(&mut self) -> Outcome {
        // Leaving a sub-page drops its pending reply too: a slow list never holds the user.
        if self.sub.take().is_some() {
            self.seq += 1;
            self.pending = None;
            self.status = Status::Ready;
        } else if !self.collapse() {
            return Outcome::Ignored;
        }
        Outcome::Redraw
    }

    /// Whether the active group occupies the whole list area and scrolls directly.
    fn full(&self) -> bool {
        self.before.is_some() || self.groups.len() == 1
    }

    fn expandable(&self) -> bool {
        self.before.is_none()
            && self.sub.is_none()
            && self.groups.len() > 1
            && matches!(self.status, Status::Ready)
            && self.groups.get(self.selected).is_some_and(Group::truncated)
    }

    fn more(&mut self) {
        if self.full()
            && matches!(self.status, Status::Ready)
            && let Some(g) = self.groups.get(self.selected)
            && g.more
            && g.list.selected() + 1 == g.len()
        {
            self.request(Job::More { query: self.query.clone(), kind: g.kind, offset: g.len() });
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
        flat.window(len, len);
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

    fn key(&mut self, action: Action, rows: &Rows) -> Done {
        let redraw = Done::Page(Outcome::Redraw);
        let ignored = Done::Page(Outcome::Ignored);
        match &self.status {
            // A failed page keeps the rows fetched before it in use: moving on past the last
            // one retries, as reaching it fetched in the first place.
            Status::Failed(job @ Job::More { .. }, _) => {
                let job = job.clone();
                let g = &self.groups[self.selected];
                let onward = matches!(action, Action::Down | Action::PageDown | Action::Last);
                if onward && g.list.selected() + 1 == g.len() {
                    self.request(job);
                    return redraw;
                }
            }
            Status::Failed(job, _) => {
                if action == Action::Confirm {
                    self.request(job.clone());
                    return redraw;
                }
                return ignored;
            }
            _ => {}
        }
        if matches!(self.status, Status::Loading(Job::Submit(_) | Job::Open(_))) {
            return ignored;
        }
        if let Some(sub) = &mut self.sub {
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
        if self.groups.is_empty() {
            return ignored;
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
                track_action(action, tracks, at, Source::Search { name: self.query.clone() }, rows)
            }
            Items::Named(items) if action == Action::Confirm => {
                let item = &items[at];
                match &item.target {
                    Target::Filter(_, value) => Done::Local(value.clone()),
                    Target::Playlist(id) => Done::Playlist(*id),
                    Target::Remote(list) => {
                        let name = item.name.clone();
                        let source = match list {
                            Collection::Album(_) => Source::Album { name },
                            Collection::ArtistHotTracks(_) => Source::ArtistHotTracks { name },
                            Collection::Playlist(_) => Source::RemotePlaylist { name },
                        };
                        self.sub =
                            Some(Subpage { source, tracks: Vec::new(), list: List::default() });
                        self.request(Job::Open(list.clone()));
                        redraw
                    }
                }
            }
            _ => ignored,
        }
    }
}

fn track_action(
    action: Action,
    tracks: &[SearchTrack],
    at: usize,
    source: Source,
    rows: &Rows,
) -> Done {
    let Some(item) = tracks.get(at) else { return Done::Page(Outcome::Ignored) };
    match action {
        Action::Confirm => Done::Page(Outcome::Run(Command::PlaySearch {
            tracks: tracks.to_vec(),
            start: at,
            source,
        })),
        Action::SearchNext => {
            Done::Page(Outcome::Run(Command::PushTrack(item.track.clone(), item.info.clone())))
        }
        Action::SearchAddTo => {
            let title = item
                .info
                .as_ref()
                .or_else(|| rows.get(&item.track).map(|r| &r.info))
                .and_then(|info| info.title.as_deref())
                .unwrap_or(strings::UNKNOWN_TRACK);
            let picker = AddTo::search(strings::adding(Some(title), 1), item.clone());
            Done::Open(Box::new(Overlay::AddTo(picker)))
        }
        _ => Done::Page(Outcome::Ignored),
    }
}

impl Search {
    pub fn new(providers: &Providers) -> Self {
        let mut sources = vec![Browser::new(providers[LOCAL_PROVIDER].clone())];
        let mut remote: Vec<_> = providers
            .values()
            .filter(|p| p.id() != LOCAL_PROVIDER && p.search().is_some())
            .collect();
        remote.sort_by_key(|p| p.id());
        sources.extend(remote.into_iter().cloned().map(Browser::new));
        Self {
            input: Input::default(),
            focused: false,
            sources,
            active: 0,
            index: None,
            local_seq: 0,
            local_pending: None,
            playlists: Vec::new(),
        }
    }

    pub fn columns(&self) -> &'static [Column] {
        if self.active == 0 {
            &SINGLE_SOURCE_TABLE
        } else {
            &[Column::Title, Column::Artist, Column::Album, Column::Duration]
        }
    }

    pub fn show(&mut self) {
        self.focused = false;
        if self.active == 0 {
            self.flush_local();
        }
    }

    pub fn multiple_sources(&self) -> bool {
        self.sources.len() > 1
    }

    fn flush_local(&mut self) {
        if self.local_pending.is_some() {
            self.local_pending = Some(LocalPending::Now);
        }
    }

    fn switch(&mut self) -> Outcome {
        if !self.multiple_sources() {
            return Outcome::Ignored;
        }
        self.active = (self.active + 1) % self.sources.len();
        if self.active == 0 {
            self.flush_local();
        }
        Outcome::Redraw
    }

    pub fn fixed(&mut self, key: Key, now: Instant) -> Option<Outcome> {
        if !self.focused {
            return (key.code() == KeyCode::Esc).then(|| self.sources[self.active].escape());
        }
        if key.code() == KeyCode::Tab && key.is_plain() {
            return Some(self.switch());
        }
        match self.input.key(key) {
            input::Outcome::Changed => {
                self.local_pending = Some(if self.input.text().trim().is_empty() {
                    LocalPending::Now
                } else {
                    LocalPending::At(now + LOCAL_DEBOUNCE)
                });
            }
            input::Outcome::Moved => {}
            input::Outcome::Leave => {
                self.focused = false;
                if self.active == 0 {
                    self.flush_local();
                }
            }
            input::Outcome::Submit => {
                self.focused = false;
                if self.active == 0 {
                    self.flush_local();
                } else {
                    let query = self.input.text().trim();
                    if self.sources[self.active].should_submit(query) {
                        self.sources[self.active].submit(query.to_owned());
                    }
                }
            }
        }
        Some(Outcome::Redraw)
    }

    pub fn paste(&mut self, text: &str) -> bool {
        if self.focused {
            self.input.paste(text);
            self.local_pending = Some(LocalPending::Now);
        }
        self.focused
    }

    /// Leaves the input, as `esc` there would, focuses list `pane` and, given a row, puts
    /// its cursor there.
    pub fn point(&mut self, pane: mouse::Pane, at: Option<usize>) {
        if self.focused {
            self.focused = false;
            if self.active == 0 {
                self.flush_local();
            }
        }
        let b = &mut self.sources[self.active];
        match (pane, at) {
            (mouse::Pane::SearchGroup(i), at) => {
                let Some(group) = b.groups.get_mut(i) else { return };
                b.selected = i;
                if let Some(at) = at {
                    group.list.select(at);
                    b.more();
                }
            }
            (mouse::Pane::SearchList, Some(at)) => {
                if let Some(sub) = &mut b.sub {
                    sub.list.select(at);
                }
            }
            _ => {}
        }
    }

    pub fn key(&mut self, action: Action, rows: &Rows) -> Done {
        match action {
            Action::Search => {
                self.focused = true;
                Done::Page(Outcome::Redraw)
            }
            Action::SwitchSource => Done::Page(self.switch()),
            _ => self.sources[self.active].key(action, rows),
        }
    }

    pub fn set_index(&mut self, index: Arc<SearchIndex>) {
        self.index = Some(index);
        self.local_pending = Some(LocalPending::Now);
    }

    pub fn lists_changed(&mut self) {
        self.local_pending = Some(LocalPending::Now);
    }

    pub fn tick(&self, now: Instant) -> bool {
        self.active == 0 && matches!(self.local_pending, Some(LocalPending::At(due)) if now >= due)
    }

    pub fn requests(
        &mut self,
        lists: &[(Playlist, usize)],
        visible: bool,
        now: Instant,
    ) -> Vec<Request> {
        let mut requests = Vec::new();
        let local_ready = visible
            && self.active == 0
            && match self.local_pending {
                Some(LocalPending::Now) => true,
                Some(LocalPending::At(due)) => now >= due,
                None => false,
            };
        if local_ready {
            self.local_pending = None;
            self.local_seq += 1;
            let query = self.input.text().trim().to_owned();
            self.playlists = matching(lists, &query);
            if !query.is_empty()
                && let Some(index) = &self.index
            {
                requests.push(Request::Local { index: index.clone(), query, seq: self.local_seq });
            } else {
                self.sources[0].local(query, Hits::default(), std::mem::take(&mut self.playlists));
            }
        }
        for source in &mut self.sources {
            if let Some(job) = source.pending.take() {
                requests.push(Request::Remote {
                    provider: source.provider.clone(),
                    seq: source.seq,
                    job,
                });
            }
        }
        requests
    }

    pub fn received(&mut self, reply: Reply) -> Option<&'static str> {
        match reply {
            Reply::Local { seq, hits } if self.local_seq == seq && self.local_pending.is_none() => {
                self.sources[0].local(
                    self.input.text().trim().to_owned(),
                    hits,
                    std::mem::take(&mut self.playlists),
                );
                None
            }
            Reply::Remote { provider, seq, result } => {
                self.sources.iter_mut().find(|s| s.provider.id() == provider)?.received(seq, result)
            }
            _ => None,
        }
    }
}

fn matching(lists: &[(Playlist, usize)], query: &str) -> Vec<Item> {
    let terms = text::terms(query);
    if terms.is_empty() {
        return Vec::new();
    }
    lists
        .iter()
        .filter_map(|(playlist, count)| {
            let name = strings::playlist_name(playlist.name.as_deref());
            let folded = text::joined(name);
            let detail = if matches!(playlist.kind, playlists::Kind::Smart(_)) {
                strings::SMART_GROUP
            } else {
                strings::LOCAL_GROUP
            };
            terms.iter().all(|term| text::contains(&folded, term)).then(|| Item {
                name: name.to_owned(),
                detail: detail.to_owned(),
                count: Some(*count),
                target: Target::Playlist(playlist.id),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
