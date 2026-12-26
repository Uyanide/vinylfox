use super::{
    Done, Outcome,
    chrome::{self, Hint},
    keys::{Action, Keymap},
    layout::Column,
    mouse::{Pane, Targets},
    overlay::AddTo,
    strings, table,
    theme::{GAP, Theme},
    track,
};
use crate::{
    action::Command,
    rows::{Rows, TrackRow},
};
use playback::Source;
use provider::{Collection, SearchTrack, TrackRef};
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
};

#[derive(Debug)]
pub(super) enum Status {
    Ready,
    Pending,
    Loading(u64),
    Failed(&'static str),
}

pub(super) enum Items<T> {
    Tracks(Vec<SearchTrack>),
    Named(Vec<Item<T>>),
}

pub(super) struct Item<T> {
    pub(super) name: String,
    pub(super) detail: String,
    pub(super) count: Option<usize>,
    pub(super) target: T,
}

impl<T> Items<T> {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Tracks(t) => t.len(),
            Self::Named(n) => n.len(),
        }
    }
}

impl<T> Item<T> {
    pub(super) fn album(a: provider::Album, remote: fn(Collection) -> T) -> Self {
        Self {
            name: a.name,
            detail: a.artists.join(strings::ARTIST_JOINER),
            count: None,
            target: remote(Collection::Album(a.id)),
        }
    }

    pub(super) fn playlist(p: provider::Playlist, remote: fn(Collection) -> T) -> Self {
        Self {
            name: p.name,
            detail: p.creator,
            count: Some(p.track_count),
            target: remote(Collection::Playlist(p.id)),
        }
    }
}

pub(super) fn collection_source(list: &Collection, name: String) -> Source {
    match list {
        Collection::Album(_) => Source::Album { name },
        Collection::ArtistHotTracks(_) => Source::ArtistHotTracks { name },
        Collection::Custom(_) => Source::Collection { name },
        Collection::Playlist(_) => Source::RemotePlaylist { name },
    }
}

pub(super) fn track_action(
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
        Action::SearchNext | Action::DiscoverNext | Action::PushEntry => {
            track::push(rows.get(&item.track), item.track.clone(), item.info.clone())
        }
        Action::SearchAddTo | Action::DiscoverAddTo | Action::EntryAddTo => {
            let title = item
                .info
                .as_ref()
                .or_else(|| rows.get(&item.track).map(|r| &r.info))
                .and_then(|info| info.title.as_deref())
                .unwrap_or(strings::UNKNOWN_TRACK);
            let head = strings::adding(Some(title), 1);
            let picker = AddTo::one(head, item.track.clone(), item.info.clone(), None);
            track::add(picker)
        }
        _ => Done::Page(Outcome::Ignored),
    }
}

impl Status {
    pub(super) fn send(
        &mut self,
        seq: &mut u64,
        provider: &std::sync::Arc<dyn provider::Provider>,
        job: impl FnOnce() -> crate::search::Job,
        out: &mut Vec<crate::search::Request>,
    ) {
        if !matches!(self, Self::Pending) {
            return;
        }
        *seq += 1;
        *self = Self::Loading(*seq);
        out.push(crate::search::Request::Remote {
            epoch: provider.account_epoch(),
            provider: provider.clone(),
            seq: *seq,
            job: job(),
        });
    }

    /// Consume the request once. A replacement page cannot inherit a late reply.
    pub(super) fn accept(&mut self, seq: u64) -> bool {
        if !matches!(self, Self::Loading(id) if *id == seq) {
            return false;
        }
        *self = Self::Ready;
        true
    }

    pub(super) fn fail(&mut self, message: &'static str) -> Option<&'static str> {
        *self = Self::Failed(message);
        Some(message)
    }

    pub(super) fn message(&self) -> &'static str {
        match self {
            Self::Ready => strings::NO_CONTENT,
            Self::Failed(message) => message,
            _ => strings::LOADING,
        }
    }

    pub(super) fn more(&mut self, more: bool, at: usize, len: usize) {
        if matches!(self, Self::Ready) && more && at + 1 == len {
            *self = Self::Pending;
        }
    }

    pub(super) fn retry_on(&mut self, action: Action, at: usize, len: usize) -> bool {
        let action = match action {
            Action::PageDown | Action::Last => Action::Down,
            other => other,
        };
        if self.retry(true, at, len) != Some(action) {
            return false;
        }
        *self = Self::Pending;
        true
    }

    pub(super) fn retry(&self, focused: bool, at: usize, len: usize) -> Option<Action> {
        if !focused || !matches!(self, Self::Failed(_)) {
            return None;
        }
        if len == 0 {
            Some(Action::Confirm)
        } else if at + 1 == len {
            Some(Action::Down)
        } else {
            None
        }
    }
}

pub(super) struct Context<'a> {
    pub(super) area: Rect,
    pub(super) columns: &'a [(Column, u16)],
    pub(super) keys: &'a Keymap,
    pub(super) theme: Theme,
    pub(super) wanted: &'a mut Vec<TrackRef>,
    pub(super) rows: &'a Rows,
    pub(super) current: Option<&'a TrackRef>,
    pub(super) focused: bool,
}

impl Context<'_> {
    pub(super) fn page_status(
        &self,
        frame: &mut Frame,
        y: u16,
        status: &Status,
        pane: Pane,
        retry: Option<Action>,
        targets: &mut Targets,
    ) {
        let row = Rect { y, height: 1, ..self.area };
        let mut line = Line::styled(
            match status {
                Status::Failed(message) => message,
                _ => strings::LOADING,
            },
            self.theme.detail(),
        );
        let at = chrome::width(&line) + GAP;
        let retry = chrome::fitting(
            retry.and_then(|action| Hint::of(self.keys, action, strings::RETRY)).into_iter(),
            row.width.saturating_sub(at),
            self.theme,
            true,
        );
        if !retry.is_empty() {
            line.push_span(Span::raw(" ".repeat(GAP.into())));
            line.spans.extend(retry.line().spans);
        }
        let x = row.x + row.width.saturating_sub(chrome::width(&line)) / 2;
        frame.render_widget(line.centered(), row);
        if !retry.is_empty() {
            retry.take_pointer(frame, (x + at, y), Some(pane), self.theme, targets);
        }
    }

    pub(super) fn track(&mut self, frame: &mut Frame, y: u16, item: &SearchTrack, selected: bool) {
        let snapshot =
            item.info.as_ref().map(|info| TrackRow { info: info.clone(), ..TrackRow::default() });
        let row = snapshot.as_ref().or_else(|| self.rows.get(&item.track));
        if row.is_none() {
            self.wanted.push(item.track.clone());
        }
        let look = table::Look {
            selected,
            failed: !item.playable,
            current: self.current == Some(&item.track),
            ..Default::default()
        };
        table::row(frame, self.area, y, self.columns, row, look, self.theme);
    }
}
