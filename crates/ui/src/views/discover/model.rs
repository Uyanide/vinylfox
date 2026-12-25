use super::{Item, Target};
use crate::views::{
    catalog::{Items, Status},
    list::List,
};
use provider::SearchKind as Kind;

/// Empty pages followed in a row: a broken endpoint can keep handing out fresh tokens.
pub(super) const MAX_EMPTY_HOPS: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RowsKind {
    Catalog(Kind),
    Links,
    Stations,
    Pending,
}

pub(super) struct Section {
    consumed: std::collections::HashSet<String>,
    empty_hops: usize,
    pub(super) next: Option<String>,
    pub(super) status: Status,
    pub(super) kind: RowsKind,
    pub(super) rows: Items<Target>,
    pub(super) total: usize,
    pub(super) list: List,
}

impl Section {
    pub(super) fn new() -> Self {
        Self {
            consumed: Default::default(),
            empty_hops: 0,
            next: None,
            status: Status::Pending,
            kind: RowsKind::Pending,
            rows: Items::Tracks(Vec::new()),
            total: 0,
            list: List::default(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn append(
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
        match (&mut self.rows, page.items) {
            (Items::Tracks(rows), Content::Tracks(t)) => rows.extend(t),
            (Items::Named(rows), Content::Albums(a)) => {
                rows.extend(a.into_iter().map(|a| Item::album(a, Target::Remote)))
            }
            (Items::Named(rows), Content::Playlists(p)) => {
                rows.extend(p.into_iter().map(|p| Item::playlist(p, Target::Remote)))
            }
            (Items::Named(rows), Content::Stations(links) | Content::Links(links)) => {
                rows.extend(links.into_iter().map(|l| Item {
                    name: l.name,
                    detail: String::new(),
                    count: None,
                    target: if stations { Target::Station(l.id) } else { Target::Link(l.id) },
                }));
            }
            _ => unreachable!("section kind determines its rows"),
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

        Ok(())
    }
}
