use super::*;
use crate::rows::ROW_RETRY_DELAY;

/// A read the page asks for.
pub enum Request {
    List { seq: u64 },
    Entries { seq: u64, id: PlaylistId },
}

/// How a [`Request::Entries`] read ended: a playlist deleted meanwhile is `Gone`.
#[derive(Debug)]
pub enum EntriesRead {
    Found(Vec<Entry>, Total),
    Gone,
    Failed,
}

impl PlaylistsPage {
    /// Something may have changed the playlists or their tracks: read both again.
    pub fn changed(&mut self) {
        self.list_stale = true;
        self.entries_stale = true;
    }

    pub fn retry_due(&mut self, now: Instant) -> bool {
        let list = self.list_retry.take_if(|at| *at <= now).is_some();
        let entries = self.entries_retry.take_if(|at| *at <= now).is_some();
        self.list_stale |= list;
        self.entries_stale |= entries;
        list || entries
    }

    /// The reads to run, once per change; the entries only while `shown`, the list always,
    /// as the playlist picker lists from it.
    pub fn take_requests(&mut self, shown: bool) -> Vec<Request> {
        let mut requests = Vec::new();
        if std::mem::take(&mut self.list_stale) {
            self.list_retry = None;
            self.list_seq += 1;
            requests.push(Request::List { seq: self.list_seq });
        }
        if !shown || self.pending.is_some() {
            return requests;
        }
        let selected = self
            .selected()
            .filter(|(list, _)| list.kind != Kind::Unavailable)
            .map(|(playlist, _)| playlist.id);
        // A read now would undo the moves shown and not yet written.
        if let Some(id) = selected
            && !self.edits.contains(&id)
            && (self.entries_stale || self.asked != Some(id))
        {
            self.entries_retry = None;
            self.entries_stale = false;
            self.asked = Some(id);
            self.entries_seq += 1;
            requests.push(Request::Entries { seq: self.entries_seq, id });
        }
        requests
    }

    /// Takes the playlists read by request `seq` when it is the latest.
    pub fn listed(
        &mut self,
        seq: u64,
        summaries: Option<Vec<(Playlist, usize)>>,
        now: Instant,
    ) -> bool {
        if seq != self.list_seq {
            return false;
        }
        let Some(summaries) = summaries else {
            self.list_retry = Some(now + ROW_RETRY_DELAY);
            return false;
        };
        let remote = self.remote_row();
        self.summaries = Some(summaries);
        let rows = self.rows();
        let at = self.anchor.and_then(|id| {
            rows.iter().position(|row| matches!(row, Row::Playlist(i) if self.id(*i) == Some(id)))
        });
        if let Some(at) = at.or_else(|| {
            remote.and_then(|(g, i)| rows.iter().position(|row| *row == Row::Remote(g, i)))
        }) {
            self.list.select(at);
        }
        self.list.settle(rows.len(), |at| rows[at].selectable());
        self.anchor = self.selected().map(|(playlist, _)| playlist.id);
        // A deleted playlist leaves the entries pane with nothing to show.
        if self.anchor.is_none() && self.remote_row().is_none() {
            self.focus = Pane::List;
        }
        true
    }

    /// Takes the entries read by request `seq` when it is the latest.
    pub fn entries_read(&mut self, seq: u64, id: PlaylistId, read: EntriesRead, now: Instant) {
        if seq != self.entries_seq || self.pending.is_some() || self.edits.contains(&id) {
            return;
        }
        let (entries, total) = match read {
            EntriesRead::Found(entries, total) => (entries, total),
            EntriesRead::Failed => {
                self.entries_retry = Some(now + ROW_RETRY_DELAY);
                return;
            }
            EntriesRead::Gone => return,
        };
        if self.shown.as_ref().is_some_and(|shown| shown.id == id) {
            let anchor = self.entry_anchor;
            if let Some(at) = anchor.and_then(|anchor| entries.iter().position(|e| e.id == anchor))
            {
                self.entries.select(at);
            }
        } else {
            // The anchor is another playlist's entry; a smart playlist's may share its id.
            self.entries.center(0);
        }
        self.removed = false;
        self.entries.settle(entries.len(), |_| true);
        self.entry_anchor = entries.get(self.entries.selected()).map(|entry| entry.id);
        self.shown = Some(Shown { id, entries, total });
    }
}
