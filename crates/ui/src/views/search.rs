//! Shared query, with a separate result set and browsing position per source.

mod browser;
pub(super) use browser::track_action;
mod draw;
mod model;

use browser::Browser;
use crossterm::event::KeyCode;
use model::{Item, Target};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::Done;
use super::input::{self, Input};
use super::key::Key;
use super::keys::Action;
use super::layout::{Column, SINGLE_SOURCE_TABLE};
use super::mouse;
use super::{Outcome, strings};
use crate::rows::Rows;
use crate::search::{Reply, Request};
use library::search::{Hits, SearchIndex};
use playback::player::Providers;
use store::LOCAL_PROVIDER;
use store::playlists::{self, Playlist};

/// How long typing rests before a local search runs, coalescing rapid edits and held keys.
const LOCAL_DEBOUNCE: Duration = Duration::from_millis(80);

pub struct Search {
    discover: bool,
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
        Self::with_sources(sources, false)
    }

    fn with_sources(sources: Vec<Browser>, discover: bool) -> Self {
        Self {
            discover,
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

    pub fn discover(providers: &Providers) -> Self {
        let mut sources: Vec<_> = providers
            .values()
            .filter(|p| p.browse().is_some())
            .cloned()
            .map(|provider| {
                let mut b = Browser::new(provider);
                b.discover = true;
                b.root = model::Status::Pending;
                b
            })
            .collect();
        sources.sort_by_key(|s| (s.provider.id() != LOCAL_PROVIDER, s.provider.id()));
        Self::with_sources(sources, true)
    }

    pub fn invalidate(&mut self, provider: &str) {
        for b in &mut self.sources {
            if b.provider.id() == provider {
                b.reset();
            }
        }
    }

    pub fn columns(&self) -> &'static [Column] {
        if self.sources.get(self.active).is_some_and(|b| b.provider.id() == LOCAL_PROVIDER) {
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
        if self.sources.is_empty() {
            return None;
        }
        if !self.focused {
            return (key.code() == KeyCode::Esc).then(|| self.sources[self.active].escape());
        }
        if key == input::fixed_key(config::keys::SOURCE_KEY) {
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
        if let Some(b) = self.sources.get_mut(self.active) {
            b.point(pane, at);
        }
    }

    pub fn key(&mut self, action: Action, rows: &Rows) -> Done {
        if self.sources.is_empty() || (self.discover && action == Action::Search) {
            return Done::Page(Outcome::Ignored);
        }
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
        if self.discover {
            if visible && let Some(b) = self.sources.get_mut(self.active) {
                b.requests(&mut requests);
            }
            return requests;
        }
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
            Reply::Remote { provider, seq, result, .. } => {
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
                strings::REGULAR_GROUP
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
