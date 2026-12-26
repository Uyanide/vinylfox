//! What the UI shows about the current track and listed tracks, read from the store off the
//! main thread.

mod search;

use crate::event::{AppEvent, FrontEvent, FrontId};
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

/// The newest request of each kind by one asker; what it asked before is not read.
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
    Front(FrontId, FrontRead),
    #[cfg(test)]
    Barrier(mpsc::Receiver<()>),
}

enum FrontRead {
    Candidates(ui::CandidateRequest),
    Playlists(u64),
    Entries(u64, PlaylistId),
}

/// The reader thread's queue, as one asker sees it.
struct Reads {
    jobs: Sender<(Read, Arc<Latest>)>,
    latest: Arc<Latest>,
}

impl Drop for Reads {
    fn drop(&mut self) {
        self.latest.stopped.store(true, Ordering::Relaxed);
    }
}

/// Reads what every terminal shows, and starts the queries of each.
pub struct Lookup {
    reads: Reads,
    providers: Providers,
    runtime: Handle,
    tx: Sender<AppEvent>,
}

/// What one terminal asks for; dropping it gives up what is not read yet.
pub struct Queries {
    front: FrontId,
    reads: Reads,
    providers: Providers,
    runtime: Handle,
    tx: Sender<AppEvent>,
}

impl Lookup {
    pub fn spawn(
        conn: Connection,
        providers: Providers,
        runtime: Handle,
        tx: Sender<AppEvent>,
    ) -> std::io::Result<(Self, Worker)> {
        let (jobs, rx) = mpsc::channel::<(Read, Arc<Latest>)>();
        let names = provider::provider_names(&providers);
        let reads = Reads { jobs, latest: Arc::default() };
        let lookup = Self { reads, providers, runtime, tx: tx.clone() };
        let worker = Worker::spawn("reader", move || {
            for (job, latest) in rx {
                if !latest.stopped.load(Ordering::Relaxed)
                    && let Some(event) = job.run(&conn, &names, &latest)
                    && tx.send(event).is_err()
                {
                    break;
                }
            }
        })?;
        Ok((lookup, worker))
    }

    pub fn queries(&self, front: FrontId) -> Queries {
        Queries {
            front,
            reads: Reads { jobs: self.reads.jobs.clone(), latest: Arc::default() },
            providers: self.providers.clone(),
            runtime: self.runtime.clone(),
            tx: self.tx.clone(),
        }
    }

    pub fn details(&self, seq: u64, track: Option<TrackRef>) -> impl FnOnce() + Send + 'static {
        self.reads.defer(Read::Details(seq, track))
    }

    pub fn next_details(&self, seq: u64, track: TrackRef) -> impl FnOnce() + Send + 'static {
        self.reads.defer(Read::NextDetails(seq, track))
    }

    pub fn rows(&self, generation: u64, tracks: Vec<TrackRef>) -> impl FnOnce() + Send + 'static {
        self.reads.defer(Read::Rows(generation, tracks))
    }
}

impl Reads {
    // Claim the generation before waiting for a write barrier. All row batches for
    // the same generation are live together.
    fn defer(&self, read: Read) -> impl FnOnce() + Send + 'static {
        if let Some((latest, seq)) = read.version(&self.latest) {
            latest.store(seq, Ordering::Relaxed);
        }
        let (jobs, latest) = (self.jobs.clone(), self.latest.clone());
        move || {
            let _ = jobs.send((read, latest));
        }
    }
}

impl Queries {
    pub fn request(&self, query: ui::Query) {
        use ui::{PlaylistsRequest, Query};
        match query {
            Query::Lyrics(request) => {
                self.runtime.spawn(request.run());
            }
            Query::Search(search) => self.search(search),
            Query::Filter(filter) => self.filter(filter.catalog, filter.filter, filter.seq),
            Query::Candidates(request) => self.read(FrontRead::Candidates(request)),
            Query::Playlists(PlaylistsRequest::List { seq }) => {
                self.read(FrontRead::Playlists(seq))
            }
            Query::Playlists(PlaylistsRequest::Entries { seq, id }) => {
                self.read(FrontRead::Entries(seq, id))
            }
        }
    }

    fn read(&self, read: FrontRead) {
        self.reads.defer(Read::Front(self.front, read))();
    }

    /// Hands replies back as this terminal's.
    fn sender(&self) -> impl Fn(FrontEvent) + Send + 'static {
        let (front, tx) = (self.front, self.tx.clone());
        move |event| {
            let _ = tx.send(AppEvent::Front(front, event));
        }
    }

    pub fn devices(&self, seq: u64) {
        let send = self.sender();
        self.runtime.spawn_blocking(move || {
            let devices = engine::devices(None)
                .inspect_err(|err| tracing::warn!("cannot list devices: {err}"))
                .ok();
            send(FrontEvent::Devices(seq, devices));
        });
    }

    fn search(&self, request: ui::search::Request) {
        let send = self.sender();
        search::run(request, &self.providers, &self.runtime, move |r| {
            send(FrontEvent::Searched(r));
        });
    }

    /// Runs `filter` over `catalog` and sends `FrontEvent::Filtered` tagged `seq`.
    fn filter(&self, catalog: Arc<Catalog>, filter: FilterSet, seq: u64) {
        let send = self.sender();
        self.runtime.spawn_blocking(move || {
            send(FrontEvent::Filtered { seq, filtered: catalog.run(filter) });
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
            Self::Front(_, FrontRead::Candidates(request)) => (&latest.candidates, request.seq),
            Self::Front(_, FrontRead::Playlists(seq)) => (&latest.lists, *seq),
            Self::Front(_, FrontRead::Entries(seq, _)) => (&latest.entries, *seq),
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
            Self::Front(front, read) => AppEvent::Front(front, read.run(conn)),
            #[cfg(test)]
            Self::Barrier(rx) => {
                let _ = rx.recv();
                return None;
            }
        })
    }
}

impl FrontRead {
    fn run(self, conn: &Connection) -> FrontEvent {
        match self {
            Self::Candidates(request) => {
                let lost = request.lost;
                let found = candidates(conn, lost)
                    .inspect_err(|err| {
                        tracing::warn!("cannot find relink candidates of {lost}: {err:#}");
                    })
                    .ok();
                FrontEvent::Candidates { request, found }
            }
            Self::Playlists(seq) => {
                let summaries = playlists::summaries(conn)
                    .inspect_err(|err| tracing::warn!("cannot read the playlists: {err:#}"))
                    .ok();
                FrontEvent::Playlists { seq, summaries }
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
                FrontEvent::Entries { seq, id, read }
            }
        }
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
        let (front, other) = (FrontId::next(), FrontId::next());
        let (queries, others) = (lookup.queries(front), lookup.queries(other));
        let (release, gate) = mpsc::channel();
        lookup.reads.defer(Read::Barrier(gate))();
        queries.read(FrontRead::Entries(1, id));
        others.read(FrontRead::Entries(1, id));
        lookup.details(1, Some(store::refs::local(1)))();
        queries.read(FrontRead::Playlists(1));
        lookup.details(2, Some(store::refs::local(2)))();
        queries.read(FrontRead::Entries(2, id));
        let gone = lookup.queries(FrontId::next());
        gone.read(FrontRead::Playlists(1));
        drop(gone);
        release.send(())?;
        let next = || rx.recv_timeout(std::time::Duration::from_secs(5));
        let is = |front, event| matches!(event, AppEvent::Front(id, _) if id == front);
        assert!(is(other, next()?), "another terminal's request supersedes nothing");
        assert!(matches!(next()?, AppEvent::Front(_, FrontEvent::Playlists { seq: 1, .. })));
        assert!(matches!(next()?, AppEvent::Details { seq: 2, .. }));
        assert!(matches!(next()?, AppEvent::Front(_, FrontEvent::Entries { seq: 2, .. })));
        drop((queries, others));
        drop(lookup);
        reader.finish(Instant::now() + crate::consts::THREAD_JOIN_TIMEOUT);
        assert!(rx.recv().is_err());
        Ok(())
    }
}
