//! Search requests of the Search page and how they run: a submit asks every kind for its
//! first page at once, as the page shows one group per kind.

use library::search::{Hits, SearchIndex};
use provider::{Collection, Error, Provider, SearchKind, SearchPage, SearchTrack};
use std::sync::Arc;
use tokio::runtime::Handle;

pub enum Request {
    Local { index: Arc<SearchIndex>, query: String, seq: u64 },
    Remote { provider: Arc<dyn Provider>, seq: u64, job: Job },
}

#[derive(Clone, Debug)]
pub enum Job {
    Submit(String),
    More { query: String, kind: SearchKind, offset: usize },
    Open(Collection),
}

#[derive(Debug)]
pub enum Reply {
    Local { seq: u64, hits: Hits },
    Remote { provider: &'static str, seq: u64, result: Result<Response, Error> },
}

#[derive(Debug)]
pub enum Response {
    Groups(Box<[SearchPage; 4]>),
    Page(SearchPage),
    Tracks(Vec<SearchTrack>),
}

const PAGE_SIZE: usize = 30;

pub fn run(request: Request, runtime: &Handle, send: impl FnOnce(Reply) + Send + 'static) {
    match request {
        Request::Local { index, query, seq } => {
            runtime.spawn_blocking(move || {
                let hits = index.search(&query);
                send(Reply::Local { seq, hits });
            });
        }
        Request::Remote { provider, seq, job } => {
            runtime.spawn(async move {
                let result = match provider.search() {
                    Some(search) => fetch(job, search).await,
                    None => Err(Error::Other("search unavailable".into())),
                };
                if let Err(err) = &result {
                    tracing::warn!(provider = provider.id(), "search failed: {err}");
                }
                send(Reply::Remote { provider: provider.id(), seq, result });
            });
        }
    }
}
async fn fetch(job: Job, search: &dyn provider::Search) -> Result<Response, Error> {
    use SearchKind::*;
    match job {
        Job::Submit(query) => {
            let page = |kind| search.page(&query, kind, 0, PAGE_SIZE);
            let (tracks, albums, artists, playlists) =
                tokio::join!(page(Tracks), page(Albums), page(Artists), page(Playlists));
            Ok(Response::Groups(Box::new([tracks?, albums?, artists?, playlists?])))
        }
        Job::More { query, kind, offset } => {
            search.page(&query, kind, offset, PAGE_SIZE).await.map(Response::Page)
        }
        Job::Open(list) => search.tracks(&list).await.map(Response::Tracks),
    }
}
