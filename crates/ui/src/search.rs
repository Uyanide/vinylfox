use library::search::{Hits, SearchIndex};
use provider::{Collection, Error, Provider, SearchKind, SearchPage, SearchTrack};
use std::sync::Arc;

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
