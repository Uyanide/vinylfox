use super::*;
use crate::search::{Job, Request, Response};
use provider::Profiles;
use provider::{Collection, SavedCollection, SearchTrack};

#[derive(Debug)]
pub(super) struct Group {
    pub id: &'static str,
    pub name: &'static str,
    pub lists: Vec<Saved>,
    pub status: Load,
}

#[derive(Debug)]
pub(super) struct Saved {
    pub list: SavedCollection,
    pub tracks: Vec<SearchTrack>,
    pub status: Load,
    pub cursor: List,
}

pub(super) use crate::views::catalog::Status as Load;

impl PlaylistsPage {
    pub fn with_providers(providers: &Profiles) -> Self {
        let mut page = Self::new();
        page.remote = providers
            .values()
            .filter(|p| p.has_library())
            .map(|p| Group { id: p.id(), name: p.name(), lists: vec![], status: Load::Pending })
            .collect();
        page.remote.sort_by_key(|g| g.id);
        page.sources = providers.values().map(|p| (p.id(), p.name())).collect();
        page
    }

    pub fn has_remote(&self) -> bool {
        !self.remote.is_empty()
    }

    pub fn refresh(&mut self) {
        for group in &mut self.remote {
            group.status = Load::Pending;
        }
    }

    pub fn invalidate(&mut self, id: &str) {
        let anchor = self.remote_anchor();
        if let Some(group) = self.remote.iter_mut().find(|g| g.id == id) {
            group.lists.clear();
            group.status = Load::Pending;
            self.settle_list(anchor);
        }
    }

    pub(super) fn remote_row(&self) -> Option<(usize, usize)> {
        match self.rows().get(self.list.selected())? {
            Row::Remote(g, i) => Some((*g, *i)),
            _ => None,
        }
    }

    pub(super) fn saved(&self) -> Option<&Saved> {
        let (g, i) = self.remote_row()?;
        self.remote[g].lists.get(i)
    }

    fn remote_anchor(&self) -> Option<(usize, Collection)> {
        self.remote_row().map(|(g, i)| (g, self.remote[g].lists[i].list.collection.clone()))
    }

    fn settle_list(&mut self, anchor: Option<(usize, Collection)>) {
        let rows = self.rows();
        if let Some((g, key)) = anchor {
            if let Some(at) = rows.iter().position(|row| {
                matches!(*row, Row::Remote(group, i)
                if group == g && self.remote[g].lists[i].list.collection == key)
            }) {
                self.list.select(at);
            } else {
                self.focus = Pane::List;
            }
        }
        self.list.settle(rows.len(), |at| rows[at].selectable());
        self.anchor = self.selected().map(|(p, _)| p.id);
    }

    pub fn remote_requests(&mut self, providers: &Profiles, out: &mut Vec<Request>) {
        let selected = self.remote_row();
        for (index, g) in self.remote.iter_mut().enumerate() {
            g.status.send(&mut self.remote_seq, &providers[g.id], || Job::Library, out);
            if let Some((at, i)) = selected
                && at == index
                && matches!(g.status, Load::Ready | Load::Failed(_))
                && let Some(s) = g.lists.get_mut(i)
            {
                s.status.send(
                    &mut self.remote_seq,
                    &providers[g.id],
                    || Job::SavedTracks(s.list.collection.clone()),
                    out,
                );
            }
        }
    }

    pub fn received(
        &mut self,
        id: &str,
        seq: u64,
        result: Result<Response, provider::Error>,
    ) -> Option<&'static str> {
        let anchor = self.remote_anchor();
        let group = self.remote.iter_mut().find(|g| g.id == id)?;
        if group.status.accept(seq) {
            match result {
                Ok(Response::Library(mut lists)) => {
                    lists.sort_by_key(|l| !l.liked);
                    group.lists = lists
                        .into_iter()
                        .map(|list| Saved {
                            list,
                            tracks: Vec::new(),
                            cursor: List::default(),
                            status: Load::Pending,
                        })
                        .collect();

                    self.settle_list(anchor);
                }
                Err(provider::Error::SignInRequired) => {
                    group.status = Load::Failed(strings::SIGN_IN_REQUIRED)
                }
                Err(err) => return group.status.fail(strings::content_failure(&err)),
                _ => unreachable!(),
            }
        } else if let Some(s) =
            group.lists.iter_mut().find_map(|s| s.status.accept(seq).then_some(s))
        {
            match result {
                Ok(Response::Tracks(tracks)) => {
                    s.tracks = tracks;
                }
                Err(err) => return s.status.fail(strings::content_failure(&err)),
                _ => unreachable!(),
            }
        }
        None
    }

    pub(super) fn remote_key(&mut self, g: usize, i: usize, action: Action, rows: &Rows) -> Done {
        let saved = &mut self.remote[g].lists[i];
        if saved.status.retry_on(action, 0, 0) {
            return Done::Page(Outcome::Redraw);
        }
        if saved.cursor.act(action, saved.tracks.len(), |_| true) {
            return Done::Page(Outcome::Redraw);
        }
        let name = saved.list.name.clone();
        let source = match saved.list.collection {
            Collection::Album(_) => playback::Source::Album { name },
            Collection::Playlist(_) => playback::Source::RemotePlaylist { name },
            _ => playback::Source::Collection { name },
        };
        crate::views::catalog::track_action(
            action,
            &saved.tracks,
            saved.cursor.selected(),
            source,
            rows,
        )
    }
}
