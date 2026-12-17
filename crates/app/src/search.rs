//! Work sent off the main thread by the Search page.

use crate::event::AppEvent;
use crate::library::search::{Hits, SearchIndex};
use provider::{Collection, Error, Provider, SearchKind, SearchPage, SearchTrack};
use std::sync::{Arc, mpsc::Sender};
use tokio::runtime::Handle;

const PAGE_SIZE: usize = 30;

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

impl Request {
    pub fn run(self, runtime: &Handle, tx: Sender<AppEvent>) {
        match self {
            Self::Local { index, query, seq } => {
                runtime.spawn_blocking(move || {
                    let hits = index.search(&query);
                    let _ = tx.send(AppEvent::Searched(Reply::Local { seq, hits }));
                });
            }
            Self::Remote { provider, seq, job } => {
                runtime.spawn(async move {
                    let result = match provider.search() {
                        Some(search) => job.fetch(search).await,
                        None => Err(Error::Other("search unavailable".into())),
                    };
                    if let Err(err) = &result {
                        tracing::warn!(provider = provider.id(), "search failed: {err}");
                    }
                    let _ = tx.send(AppEvent::Searched(Reply::Remote {
                        provider: provider.id(),
                        seq,
                        result,
                    }));
                });
            }
        }
    }
}

impl Job {
    async fn fetch(self, search: &dyn provider::Search) -> Result<Response, Error> {
        use SearchKind::*;
        match self {
            Self::Submit(query) => {
                let page = |kind| search.page(&query, kind, 0, PAGE_SIZE);
                let (tracks, albums, artists, playlists) =
                    tokio::join!(page(Tracks), page(Albums), page(Artists), page(Playlists));
                Ok(Response::Groups(Box::new([tracks?, albums?, artists?, playlists?])))
            }
            Self::More { query, kind, offset } => {
                search.page(&query, kind, offset, PAGE_SIZE).await.map(Response::Page)
            }
            Self::Open(list) => search.tracks(&list).await.map(Response::Tracks),
        }
    }
}
