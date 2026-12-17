use crate::views::{list::List, strings};
use library::search::Named;
use playback::state::Source;
use provider::{Collection, SearchItems, SearchKind as Kind, SearchPage, SearchTrack};
use store::filter::Value;
use store::playlists::PlaylistId;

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

pub(super) struct Group {
    pub(super) status: Status,
    pub(super) kind: Kind,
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

pub(super) enum Target {
    Filter(i64, Value),
    Playlist(PlaylistId),
    Remote(Collection),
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
            Target::Remote(_) => None,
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
        match self.kind {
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
