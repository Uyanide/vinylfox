//! Background requests for search, discovery, account collections and sign-in.

use library::search::{Hits, SearchIndex};
pub use provider::catalog::{Job, Response};
use provider::{Error, Provider};
use std::sync::Arc;

pub enum Request {
    Auth {
        provider: &'static str,
        epoch: u64,
        seq: u64,
        future: provider::BoxFuture<'static, Result<(), Error>>,
    },
    Local {
        index: Arc<SearchIndex>,
        query: String,
        seq: u64,
    },
    Remote {
        provider: Arc<dyn Provider>,
        epoch: u64,
        seq: u64,
        job: Job,
    },
}

#[derive(Debug)]
pub enum Reply {
    Auth {
        provider: &'static str,
        epoch: u64,
        seq: u64,
        result: Result<(), Error>,
    },
    Local {
        seq: u64,
        hits: Hits,
    },
    Remote {
        provider: &'static str,
        destination: Destination,
        epoch: u64,
        seq: u64,
        result: Result<Response, Error>,
    },
}

#[derive(Debug)]
pub enum Destination {
    Search,
    Browse,
    Library,
}

impl Destination {
    pub fn of(job: &Job) -> Self {
        match job {
            Job::Page { .. } | Job::Open(_) => Destination::Search,
            Job::Library | Job::SavedTracks(_) => Destination::Library,
            Job::Sections(_) | Job::Section(_) | Job::BrowseTracks(_) => Destination::Browse,
        }
    }
}
