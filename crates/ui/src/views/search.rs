//! Shared query, with a separate result set and browsing position per source.

mod draw;

use crossterm::event::KeyCode;
use provider::{Collection, Provider, SearchItems, SearchKind as Kind, SearchPage, SearchTrack};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::Done;
use super::input::{self, Input};
use super::key::Key;
use super::keys::Action;
use super::layout::{Column, SINGLE_SOURCE_TABLE};
use super::list::List;
use super::mouse;
use super::overlay::AddTo;
use super::track;
use super::{Outcome, strings};
use crate::action::Command;
use crate::rows::Rows;
use crate::search::{Job, Reply, Request, Response};
use library::search::{Hits, Named, SearchIndex};
use playback::player::Providers;
use playback::state::Source;
use store::LOCAL_PROVIDER;
use store::filter::Value;
use store::playlists::{self, Playlist, PlaylistId};
use store::refs;

const GROUP_ORDER: [Kind; 4] = [Kind::Tracks, Kind::Albums, Kind::Artists, Kind::Playlists];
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
}

struct Subpage {
    collection: Collection,
    status: Status,
    source: Source,
    tracks: Vec<SearchTrack>,
    list: List,
}

enum Status {
    Ready,
    Pending,
    Loading(u64),
    Failed(&'static str),
}

impl Status {
    fn fail(&mut self, err: provider::Error) -> Option<&'static str> {
        let message = strings::search_failure(&err);
        *self = Self::Failed(message);
        Some(message)
    }
}

struct Group {
    status: Status,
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
        Self {
            status: Status::Ready,
            kind,
            rows,
            total,
            more: false,
            list: List::default(),
            height: 1,
            first: 0,
        }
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

    fn append(&mut self, page: SearchPage) {
        let offset = self.len();
        match (&mut self.rows, page.items) {
            (Items::Tracks(rows), SearchItems::Tracks(t)) => rows.extend(t),
            (Items::Named(rows), SearchItems::Albums(a)) => {
                rows.extend(a.into_iter().map(|a| Item {
                    name: a.name,
                    detail: a.artists.join(strings::ARTIST_JOINER),
                    count: None,
                    target: Target::Remote(Collection::Album(a.id)),
                }))
            }
            (Items::Named(rows), SearchItems::Artists(a)) => {
                rows.extend(a.into_iter().map(|a| Item {
                    name: a.name,
                    detail: String::new(),
                    count: None,
                    target: Target::Remote(Collection::ArtistHotTracks(a.id)),
                }))
            }
            (Items::Named(rows), SearchItems::Playlists(p)) => {
                rows.extend(p.into_iter().map(|p| Item {
                    name: p.name,
                    detail: p.creator,
                    count: Some(p.track_count),
                    target: Target::Remote(Collection::Playlist(p.id)),
                }))
            }
            _ => unreachable!("the worker checks the requested kind"),
        }
        self.more = page.more && self.len() > offset;
        self.total = page.total;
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

    fn should_submit(&self, query: &str) -> bool {
        query != self.query
    }

    fn submit(&mut self, query: String) {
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

    fn requests(&mut self, requests: &mut Vec<Request>) {
        let mut send = |status: &mut Status, job| {
            self.seq += 1;
            *status = Status::Loading(self.seq);
            requests.push(Request::Remote { provider: self.provider.clone(), seq: self.seq, job });
        };
        for g in &mut self.groups {
            if matches!(g.status, Status::Pending) {
                let job = Job::Page { query: self.query.clone(), kind: g.kind, offset: g.len() };
                send(&mut g.status, job);
            }
        }
        if let Some(sub) = &mut self.sub
            && matches!(sub.status, Status::Pending)
        {
            send(&mut sub.status, Job::Open(sub.collection.clone()));
        }
    }

    fn received(
        &mut self,
        seq: u64,
        result: Result<Response, provider::Error>,
    ) -> Option<&'static str> {
        // Only a live request owns its sequence, even across resubmits and closed lists.
        let owns = |status: &Status| matches!(status, Status::Loading(id) if *id == seq);
        if let Some(sub) = self.sub.as_mut().filter(|s| owns(&s.status)) {
            match result {
                Ok(Response::Tracks(tracks)) => {
                    sub.tracks = tracks;
                    sub.status = Status::Ready;
                }
                Err(err) => return sub.status.fail(err),
                _ => unreachable!(),
            }
            return None;
        }
        let i = self.groups.iter().position(|g| owns(&g.status))?;
        let g = &mut self.groups[i];
        match result {
            Ok(Response::Page(page)) => {
                g.status = Status::Ready;
                g.append(page);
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
            Err(err) => return g.status.fail(err),
            _ => unreachable!(),
        }
        None
    }

    fn collapse(&mut self) -> bool {
        let Some(at) = self.before.take() else { return false };
        self.groups[self.selected].list.select(at);
        true
    }

    fn escape(&mut self) -> Outcome {
        if self.sub.take().is_some() || self.collapse() {
            Outcome::Redraw
        } else {
            Outcome::Ignored
        }
    }

    /// Whether the active group occupies the whole list area and scrolls directly.
    fn full(&self) -> bool {
        self.before.is_some() || self.groups.len() == 1
    }

    fn expandable(&self) -> bool {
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
                track_action(action, tracks, at, Source::Search { name: self.query.clone() }, rows)
            }
            Items::Named(items) if action == Action::Confirm => {
                let Some(item) = items.get(at) else { return ignored };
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

impl Search {
    pub fn new(providers: &Providers) -> Self {
        let mut sources = vec![Browser::new(providers[LOCAL_PROVIDER].clone())];
        let mut remote: Vec<_> = providers
            .values()
            .filter(|p| {
                p.id() != LOCAL_PROVIDER && p.search().is_some_and(|s| !s.kinds().is_empty())
            })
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
            source.requests(&mut requests);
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
