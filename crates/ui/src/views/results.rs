//! What the rest of the application hands the pages, and what the pages ask of it.

use super::*;

impl Ui {
    pub fn set_index(&mut self, index: std::sync::Arc<library::search::SearchIndex>) {
        self.search.set_index(index);
    }

    pub(super) fn search_requests(&mut self, now: Instant) -> Vec<crate::search::Request> {
        self.accounts_changed();
        let mut requests =
            self.search.requests(self.playlists.summaries(), self.page == Page::Search, now);
        if self.page == Page::Playlists {
            self.playlists.remote_requests(&self.providers, &mut requests);
        }
        if self.page == Page::Discover {
            self.discover.requests(now, &mut requests);
        }
        requests
    }

    pub fn searched(&mut self, reply: crate::search::Reply, now: Instant) {
        use crate::search::{Destination, Reply};
        let scope = match &reply {
            Reply::Remote { provider, epoch, result, .. } => {
                Some((provider, provider::response_epoch(*epoch, result)))
            }
            Reply::Auth { provider, epoch, result, .. } => {
                Some((provider, provider::response_epoch(*epoch, result)))
            }
            Reply::Local { .. } => None,
        };
        self.accounts_changed();
        if let Some((id, epoch)) = scope
            && self.providers[id].account_epoch() != epoch
        {
            return;
        }
        if matches!(reply, Reply::Remote { result: Err(provider::Error::Expired(_)), .. }) {
            self.notify(strings::SIGN_IN_REQUIRED.into(), Tone::Attention, now);
            return;
        }
        let error = match reply {
            Reply::Remote { destination: Destination::Browse, .. } => self.discover.received(reply),
            Reply::Remote { destination: Destination::Library, provider, seq, result, .. } => {
                self.playlists.received(provider, seq, result)
            }
            Reply::Auth { provider, seq, result, .. } => {
                if self.accounts[provider].auth_seq != seq {
                    return;
                }
                result.err().map(|_| strings::AUTH_FAILED)
            }
            _ => self.search.received(reply),
        };
        if let Some(message) = error {
            self.notify(message.into(), Tone::Attention, now);
        }
    }

    pub fn set_catalog(&mut self, catalog: std::sync::Arc<Catalog>) {
        self.local.set_catalog(catalog);
    }

    /// The filter run the Local page asks for, once per change.
    pub(super) fn take_filter_request(&mut self) -> Option<FilterRequest> {
        self.local.take_request()
    }

    pub fn filtered(&mut self, seq: u64, filtered: Filtered) {
        self.local.filtered(seq, filtered);
    }

    pub fn edit_started(&mut self, id: PlaylistId) {
        self.playlists.edit_started(id);
    }

    pub fn edit_finished(&mut self, id: PlaylistId) {
        self.playlists.edit_finished(id);
    }

    /// The playlist reads the Playlists page asks for, once per change.
    pub(super) fn take_playlists_requests(&mut self) -> Vec<PlaylistsRequest> {
        self.playlists.take_requests(self.page == Page::Playlists)
    }

    /// Something may have changed the playlists: a command ran, or the library changed.
    pub fn playlists_changed(&mut self) {
        self.playlists.changed();
    }

    /// Takes the playlists read by request `seq`; an open picker chooses from them.
    pub fn playlists_listed(
        &mut self,
        seq: u64,
        summaries: Option<Vec<(Playlist, usize)>>,
        now: Instant,
    ) {
        if !self.playlists.listed(seq, summaries, now) {
            return;
        }
        self.search.lists_changed();
        if let Some(Overlay::AddTo(picker)) = &mut self.overlay
            && let Some(targets) = self.playlists.targets(picker.except())
        {
            picker.targets(targets);
        }
    }

    pub fn entries_read(&mut self, seq: u64, id: PlaylistId, read: EntriesRead, now: Instant) {
        self.playlists.entries_read(seq, id, read, now);
    }

    /// The lost track whose relink candidates to look up, once.
    pub(super) fn take_candidates_request(&mut self) -> Option<CandidateRequest> {
        let Some(Overlay::Relink(dialog)) = &mut self.overlay else {
            return None;
        };
        dialog.take_request()
    }

    /// Hands found relink candidates to the dialog waiting for them.
    pub fn candidates(&mut self, request: CandidateRequest, found: Option<Vec<Candidate>>) {
        if let Some(Overlay::Relink(relink)) = &mut self.overlay {
            relink.receive(request, found);
        }
    }

    /// Takes in how a sync ended, and tells it: a failure always, work the user asked for
    /// with what it did, unreadable entries when there are more than the last sync found.
    pub fn synced(&mut self, report: &SyncReport, now: Instant) {
        let stats = match &report.outcome {
            Ok(stats) => stats.as_ref(),
            Err(failure) => {
                self.local.set_roots(report.roots, None);
                self.notify(strings::sync_failed(*failure).to_owned(), Tone::Attention, now);
                return;
            }
        };
        self.local.set_roots(report.roots, stats.map(|stats| stats.offline_roots));
        if report.manual && report.regrouped {
            self.notify(strings::REGROUPED.to_owned(), Tone::Plain, now);
        }
        let Some(stats) = stats else { return };
        if report.manual {
            self.notify(strings::scan_done(stats), Tone::Plain, now);
        }
        // Every file change syncs again; an offline root is told once, not at each.
        if stats.unreachable > 0 && (report.manual || stats.unreachable > self.unreachable) {
            self.notify(strings::unreachable(stats.unreachable), Tone::Attention, now);
        }
        self.unreachable = stats.unreachable;
    }

    /// Takes over how the library's last sync ended without telling it again. `stats` are of the
    /// last scan that finished.
    pub fn synced_before(&mut self, roots: usize, stats: Option<&library::SyncStats>) {
        self.local.set_roots(roots, stats.map(|stats| stats.offline_roots));
        self.unreachable = stats.map_or(0, |stats| stats.unreachable);
    }

    /// Tells the user what a command did.
    pub fn feedback(&mut self, feedback: Feedback, now: Instant) {
        let (text, tone) = match feedback {
            Feedback::SmartSaved(name) => {
                self.overlay = None;
                (strings::smart_saved(&name), Tone::Plain)
            }
            Feedback::Created { id, name } => {
                self.overlay = None;
                self.playlists.select(id);
                (strings::created(&name), Tone::Plain)
            }
            Feedback::Renamed(name) => {
                self.overlay = None;
                (strings::renamed(&name), Tone::Plain)
            }
            Feedback::Deleted(name) => (strings::deleted(&name), Tone::Plain),
            Feedback::HistoryCleared => (strings::HISTORY_CLEARED.to_owned(), Tone::Plain),
            Feedback::StartGone => (strings::START_GONE.to_owned(), Tone::Attention),
            Feedback::Added { name, added } => {
                let text = strings::added(&name, added.added, added.present, added.gone);
                let tone = if added.added == 0 { Tone::Attention } else { Tone::Plain };
                (text, tone)
            }
            Feedback::Refused(Refusal::NameTaken) => {
                (strings::NAME_TAKEN.to_owned(), Tone::Attention)
            }
            Feedback::Refused(Refusal::EmptyName) => {
                (strings::NAME_EMPTY.to_owned(), Tone::Attention)
            }
            Feedback::Refused(_) => (strings::COMMAND_FAILED.to_owned(), Tone::Attention),
            Feedback::Relinked => (strings::RELINKED.to_owned(), Tone::Plain),
            Feedback::RelinkRefused => (strings::RELINK_REFUSED.to_owned(), Tone::Attention),
        };
        self.notify(text, tone, now);
    }

    /// Tracks the last frame listed without a known row, to look up.
    pub(super) fn take_wanted(&mut self) -> Vec<TrackRef> {
        std::mem::take(&mut self.wanted)
    }

    pub fn playback_notice(&mut self, notice: &playback::player::Notice, now: Instant) {
        self.notify(strings::notice(notice, &self.providers), Tone::of(notice), now);
    }

    pub fn notify(&mut self, text: String, tone: Tone, now: Instant) {
        self.notices.push(text, tone, now);
    }

    fn accounts_changed(&mut self) -> bool {
        let mut changed = false;
        for (&id, state) in &mut self.accounts {
            let current = self.providers[id].account_epoch();
            if state.epoch != current {
                state.epoch = current;
                self.search.invalidate(id);
                self.discover.invalidate(id);
                self.playlists.invalidate(id);
                changed = true;
            }
        }
        changed
    }

    /// True when something changed on its own, e.g. a notice expired or a search settled.
    pub(super) fn tick(&mut self, now: Instant) -> bool {
        let changed = self.accounts_changed();
        let account = if let Some(Overlay::Settings(s)) = &mut self.overlay {
            s.account_changed()
        } else {
            false
        };
        let expired = self.notices.expire(now);
        let settled = self.page == Page::Search && self.search.tick(now);
        (self.page == Page::Discover && self.discover.due(now))
            || self.playlists.retry_due(now)
            || expired
            || settled
            || changed
            || account
    }

    /// A command the UI runs on its own, before what the next key or click returns: the
    /// write of entry moves once their keys rest, or immediately on shutdown (`None`).
    pub(super) fn take_command(&mut self, now: Option<Instant>) -> Option<Command> {
        self.queued.take().or_else(|| self.playlists.settle(now))
    }
}

#[cfg(test)]
mod tests;
