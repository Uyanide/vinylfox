use crate::views::{list::List, strings};
use library::search::Named;
use playback::state::Source;
use provider::{Collection, SearchItems, SearchKind as Kind, SearchPage, SearchTrack};
use store::filter::Value;
use store::playlists::PlaylistId;

pub(super) const MAX_EMPTY_HOPS: usize = 8;
const TRACK_CAP: usize = 10;
const ALBUM_CAP: usize = 5;
const ARTIST_CAP: usize = 4;
const PLAYLIST_CAP: usize = 4;

pub(super) struct Subpage {
    pub(super) collection: Collection,
    pub(super) status: Status,
    pub(super) source: Source,
    pub(super) tracks: Vec<SearchTrack>,
    pub(super) list: List,
}

pub(super) enum Status {
    Ready,
    Pending,
    Loading(u64),
    Failed(&'static str),
}

impl Status {
    pub(super) fn fail(&mut self, err: provider::Error) -> Option<&'static str> {
        let message = strings::search_failure(&err);
        *self = Self::Failed(message);
        Some(message)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RowsKind {
    Catalog(Kind),
    Links,
    Stations,
    Pending,
}

impl RowsKind {
    pub(super) fn search(self) -> Kind {
        let Self::Catalog(kind) = self else { unreachable!("search group") };
        kind
    }
}

pub(super) struct Group {
    pub(super) consumed: std::collections::HashSet<String>,
    pub(super) empty_hops: usize,
    pub(super) next: Option<String>,
    pub(super) status: Status,
    pub(super) kind: RowsKind,
    pub(super) rows: Items,
    pub(super) total: usize,
    pub(super) more: bool,
    pub(super) list: List,
    pub(super) height: usize,
    /// First visible item in the overview, including after a rerank.
    pub(super) first: usize,
}

pub(super) enum Items {
    Tracks(Vec<SearchTrack>),
    Named(Vec<Item>),
}

pub(super) struct Item {
    pub(super) name: String,
    pub(super) detail: String,
    pub(super) count: Option<usize>,
    pub(super) target: Target,
}

#[derive(PartialEq, Eq)]
pub(super) enum Target {
    Filter(i64, Value),
    Playlist(PlaylistId),
    Remote(Collection),
    Station(String),
    Link(String),
}

impl Item {
    pub(super) fn local(row: Named) -> Self {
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
            Target::Station(_) | Target::Link(_) | Target::Remote(_) => None,
        }
    }
}

impl Group {
    pub(super) fn new(kind: Kind, rows: Items) -> Self {
        let total = match &rows {
            Items::Tracks(t) => t.len(),
            Items::Named(n) => n.len(),
        };
        Self {
            consumed: Default::default(),
            empty_hops: 0,
            next: None,
            status: Status::Ready,
            kind: RowsKind::Catalog(kind),
            rows,
            total,
            more: false,
            list: List::default(),
            height: 1,
            first: 0,
        }
    }

    pub(super) fn len(&self) -> usize {
        match &self.rows {
            Items::Tracks(t) => t.len(),
            Items::Named(n) => n.len(),
        }
    }

    pub(super) fn truncated(&self) -> bool {
        self.len() > self.height || self.more
    }

    pub(super) fn cap(&self) -> usize {
        match self.kind.search() {
            Kind::Tracks => TRACK_CAP,
            Kind::Albums => ALBUM_CAP,
            Kind::Artists => ARTIST_CAP,
            Kind::Playlists => PLAYLIST_CAP,
        }
    }

    pub(super) fn local_id(&self, at: usize) -> Option<i64> {
        match &self.rows {
            Items::Tracks(t) => t.get(at)?.track.id.parse().ok(),
            Items::Named(n) => n.get(at)?.id(),
        }
    }

    pub(super) fn append(&mut self, page: SearchPage) {
        let offset = self.len();
        self.extend(page.items);
        self.more = page.more && self.len() > offset;
        self.total = page.total;
    }

    fn extend(&mut self, items: SearchItems) {
        match (&mut self.rows, items) {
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
    }
}

impl Group {
    pub(super) fn append_section(
        &mut self,
        first: &str,
        page: provider::SectionPage,
    ) -> Result<(), provider::Error> {
        use provider::Content;
        let offset = self.len();
        let kind = match &page.items {
            Content::Tracks(_) => RowsKind::Catalog(Kind::Tracks),
            Content::Albums(_) => RowsKind::Catalog(Kind::Albums),
            Content::Playlists(_) => RowsKind::Catalog(Kind::Playlists),
            Content::Links(_) => RowsKind::Links,
            Content::Stations(_) => RowsKind::Stations,
        };
        let token = self.next.as_deref().unwrap_or(first);
        if page.next.as_deref().is_some_and(|next| next == token || self.consumed.contains(next)) {
            return Err(provider::Error::Other("section continuation cycle".into()));
        }
        if self.kind == RowsKind::Pending {
            self.kind = kind;
            if kind != RowsKind::Catalog(Kind::Tracks) {
                self.rows = Items::Named(Vec::new());
            }
        } else if self.kind != kind {
            return Err(provider::Error::Other("section changed kind".into()));
        }
        let stations = kind == RowsKind::Stations;
        let items = match page.items {
            Content::Tracks(t) => Some(SearchItems::Tracks(t)),
            Content::Albums(a) => Some(SearchItems::Albums(a)),
            Content::Playlists(p) => Some(SearchItems::Playlists(p)),
            Content::Stations(links) | Content::Links(links) => {
                let Items::Named(rows) = &mut self.rows else { unreachable!() };
                rows.extend(links.into_iter().map(|l| Item {
                    name: l.name,
                    detail: String::new(),
                    count: None,
                    target: if stations { Target::Station(l.id) } else { Target::Link(l.id) },
                }));
                None
            }
        };
        if let Some(items) = items {
            self.extend(items);
        }
        if self.len() == offset && page.next.is_some() {
            if self.empty_hops >= MAX_EMPTY_HOPS {
                return Err(provider::Error::Other("too many empty section pages".into()));
            }
            self.empty_hops += 1;
            self.status = Status::Pending;
        } else {
            self.empty_hops = 0;
        }
        self.total = page.total.unwrap_or(self.len());
        self.consumed.insert(self.next.take().unwrap_or_else(|| first.to_owned()));
        self.next = page.next;
        self.more = self.next.is_some();
        Ok(())
    }
}
