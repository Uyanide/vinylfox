//! What the UI shows about the current track and listed tracks, read from the store off the
//! main thread.

mod search;

use crate::event::AppEvent;
use crate::worker::Worker;
use library::catalog::Catalog;
use provider::TrackRef;
use provider::{ProviderNames, Providers};
use rusqlite::Connection;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, mpsc};
use store::filter::FilterSet;
use store::playlists::{self, PlaylistId};
pub use store::read::{Candidate, Details};
use store::read::{candidates, details, entries};
use tokio::runtime::Handle;
pub use ui::EntriesRead;

#[derive(Default)]
struct Latest {
    details: AtomicU64,
    next_details: AtomicU64,
    entries: AtomicU64,
    candidates: AtomicU64,
    lists: AtomicU64,
    rows: AtomicU64,
    stopped: AtomicBool,
}

enum Read {
    Details(u64, Option<TrackRef>),
    NextDetails(u64, TrackRef),
    Rows(u64, Vec<TrackRef>),
    Candidates(ui::CandidateRequest),
    Playlists(u64),
    Entries(u64, PlaylistId),
    #[cfg(test)]
    Barrier(mpsc::Receiver<()>),
}

pub struct Lookup {
    jobs: Sender<Read>,
    providers: Providers,
    latest: Arc<Latest>,
    runtime: Handle,
    tx: Sender<AppEvent>,
}

impl Drop for Lookup {
    fn drop(&mut self) {
        self.latest.stopped.store(true, Ordering::Relaxed);
    }
}

impl Lookup {
    pub fn spawn(
        conn: Connection,
        providers: Providers,
        runtime: Handle,
        tx: Sender<AppEvent>,
    ) -> std::io::Result<(Self, Worker)> {
        let (jobs, rx) = mpsc::channel();
        let latest = Arc::new(Latest::default());
        let names = provider::provider_names(&providers);
        let lookup = Self { providers, jobs, latest: latest.clone(), runtime, tx: tx.clone() };
        let worker = Worker::spawn("reader", move || {
            for job in rx {
                if latest.stopped.load(Ordering::Relaxed) {
                    break;
                }
                if let Some(event) = job.run(&conn, &names, &latest)
                    && tx.send(event).is_err()
                {
                    break;
                }
            }
        })?;
        Ok((lookup, worker))
    }

    // Claim the generation before waiting for a write barrier. All row batches for
    // the same generation are live together.
    fn defer(&self, read: Read) -> impl FnOnce() + Send + 'static {
        if let Some((latest, seq)) = read.version(&self.latest) {
            latest.store(seq, Ordering::Relaxed);
        }
        let jobs = self.jobs.clone();
        move || {
            let _ = jobs.send(read);
        }
    }

    pub fn details(&self, seq: u64, track: Option<TrackRef>) -> impl FnOnce() + Send + 'static {
        self.defer(Read::Details(seq, track))
    }

    pub fn next_details(&self, seq: u64, track: TrackRef) -> impl FnOnce() + Send + 'static {
        self.defer(Read::NextDetails(seq, track))
    }

    pub fn rows(&self, generation: u64, tracks: Vec<TrackRef>) -> impl FnOnce() + Send + 'static {
        self.defer(Read::Rows(generation, tracks))
    }

    pub fn request(&self, query: ui::Query) {
        use ui::{PlaylistsRequest, Query};
        match query {
            Query::Lyrics(request) => {
                self.runtime.spawn(request.run());
            }
            Query::Search(search) => self.search(search),
            Query::Filter(filter) => self.filter(filter.catalog, filter.filter, filter.seq),
            Query::Candidates(request) => self.candidates(request),
            Query::Playlists(PlaylistsRequest::List { seq }) => self.playlists(seq),
            Query::Playlists(PlaylistsRequest::Entries { seq, id }) => self.entries(seq, id),
        }
    }

    fn candidates(&self, request: ui::CandidateRequest) {
        self.defer(Read::Candidates(request))();
    }
    fn playlists(&self, seq: u64) {
        self.defer(Read::Playlists(seq))();
    }
    fn entries(&self, seq: u64, id: PlaylistId) {
        self.defer(Read::Entries(seq, id))();
    }

    pub fn devices(&self, seq: u64) {
        let tx = self.tx.clone();
        self.runtime.spawn_blocking(move || {
            let devices = engine::devices(None)
                .inspect_err(|err| tracing::warn!("cannot list devices: {err}"))
                .ok();
            let _ = tx.send(AppEvent::Devices(seq, devices));
        });
    }

    fn search(&self, request: ui::search::Request) {
        let tx = self.tx.clone();
        search::run(request, &self.providers, &self.runtime, move |r| {
            let _ = tx.send(AppEvent::Searched(r));
        });
    }

    /// Runs `filter` over `catalog` and sends `AppEvent::Filtered` tagged `seq`.
    fn filter(&self, catalog: Arc<Catalog>, filter: FilterSet, seq: u64) {
        let tx = self.tx.clone();
        self.runtime.spawn_blocking(move || {
            let _ = tx.send(AppEvent::Filtered { seq, filtered: catalog.run(filter) });
        });
    }
}

fn read_details(conn: &Connection, track: &TrackRef) -> Option<Details> {
    details(conn, track)
        .inspect_err(|err| tracing::warn!("cannot read details of {track:?}: {err:#}"))
        .ok()
}

impl Read {
    fn version<'a>(&self, latest: &'a Latest) -> Option<(&'a AtomicU64, u64)> {
        Some(match self {
            Self::Details(seq, _) => (&latest.details, *seq),
            Self::NextDetails(seq, _) => (&latest.next_details, *seq),
            Self::Rows(seq, _) => (&latest.rows, *seq),
            Self::Candidates(request) => (&latest.candidates, request.seq),
            Self::Playlists(seq) => (&latest.lists, *seq),
            Self::Entries(seq, _) => (&latest.entries, *seq),
            #[cfg(test)]
            Self::Barrier(_) => return None,
        })
    }

    fn run(self, conn: &Connection, names: &ProviderNames, latest: &Latest) -> Option<AppEvent> {
        if let Some((slot, seq)) = self.version(latest)
            && slot.load(Ordering::Relaxed) != seq
        {
            return None;
        }
        Some(match self {
            Self::Details(seq, track) => {
                let track = track?;
                let details = read_details(conn, &track);
                AppEvent::Details { seq, track, details }
            }
            Self::NextDetails(seq, track) => {
                let details = read_details(conn, &track);
                AppEvent::NextDetails { seq, track, details }
            }
            Self::Rows(generation, tracks) => {
                let mut failed = Vec::new();
                let found = tracks
                    .into_iter()
                    .filter_map(|track| match store::read::track_row(conn, &track) {
                        Ok(mut row) => {
                            row.source = names.get(track.provider.as_str()).copied();
                            Some((track, row))
                        }
                        Err(err) => {
                            tracing::warn!("cannot read the row of {track:?}: {err:#}");
                            failed.push(track);
                            None
                        }
                    })
                    .collect();
                AppEvent::Rows { generation, found, failed }
            }
            Self::Candidates(request) => {
                let lost = request.lost;
                let found = candidates(conn, lost)
                    .inspect_err(|err| {
                        tracing::warn!("cannot find relink candidates of {lost}: {err:#}");
                    })
                    .ok();
                AppEvent::Candidates { request, found }
            }
            Self::Playlists(seq) => {
                let summaries = playlists::summaries(conn)
                    .inspect_err(|err| tracing::warn!("cannot read the playlists: {err:#}"))
                    .ok();
                AppEvent::Playlists { seq, summaries }
            }
            Self::Entries(seq, id) => {
                let read = match entries(conn, id) {
                    Ok((entries, total)) => EntriesRead::Found(entries, total),
                    Err(err) if err.downcast_ref() == Some(&playlists::Refusal::NoSuchPlaylist) => {
                        EntriesRead::Gone
                    }
                    Err(err) => {
                        tracing::warn!("cannot read the entries of {id:?}: {err:#}");
                        EntriesRead::Failed
                    }
                };
                AppEvent::Entries { seq, id, read }
            }
            #[cfg(test)]
            Self::Barrier(rx) => {
                let _ = rx.recv();
                return None;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use ui::rows::{ROW_RETRY_DELAY, Rows};

    #[test]
    fn failed_row_waits_before_retry() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        // An empty database has no tracks table.
        let (lookup, reader) = Lookup::spawn(
            Connection::open_in_memory().unwrap(),
            Providers::default(),
            runtime.handle().clone(),
            tx,
        )
        .unwrap();
        let mut rows = Rows::default();
        let tracks = vec![store::refs::local(1)];
        lookup.rows(rows.generation(), rows.ask(tracks.clone()))();
        let AppEvent::Rows { generation, found, failed } = rx.recv().unwrap() else { panic!() };
        assert_eq!(failed, tracks);
        let now = Instant::now();
        rows.insert(generation, found, failed, now);
        assert!(!rows.retry_due(now));
        assert!(rows.ask(tracks.clone()).is_empty());
        assert!(rows.retry_due(now + ROW_RETRY_DELAY));
        assert_eq!(rows.ask(tracks.clone()), tracks);
        drop(lookup);
        reader.finish(Instant::now() + crate::consts::THREAD_JOIN_TIMEOUT);
    }

    #[test]
    fn queued_reads_skip_obsolete_requests_and_keep_order() -> anyhow::Result<()> {
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let (tx, rx) = mpsc::channel();
        let mut conn = Connection::open_in_memory()?;
        store::migrate(&mut conn, store::MIGRATIONS)?;
        let id = playlists::favorites(&conn)?;
        let (lookup, reader) =
            Lookup::spawn(conn, Providers::default(), runtime.handle().clone(), tx)?;
        let (release, gate) = mpsc::channel();
        lookup.jobs.send(Read::Barrier(gate)).unwrap();
        lookup.entries(1, id);
        lookup.details(1, Some(store::refs::local(1)))();
        lookup.playlists(1);
        lookup.details(2, Some(store::refs::local(2)))();
        lookup.entries(2, id);
        release.send(())?;
        let next = || rx.recv_timeout(std::time::Duration::from_secs(5));
        assert!(matches!(next()?, AppEvent::Playlists { seq: 1, .. }));
        assert!(matches!(next()?, AppEvent::Details { seq: 2, .. }));
        assert!(matches!(next()?, AppEvent::Entries { seq: 2, .. }));
        drop(lookup);
        reader.finish(Instant::now() + crate::consts::THREAD_JOIN_TIMEOUT);
        Ok(())
    }
}
