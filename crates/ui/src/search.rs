//! Background requests for search, discovery, account collections and sign-in.

use library::search::{Hits, SearchIndex};
use provider::{Collection, Error, Provider, SearchKind, SearchPage, SearchTrack};
use std::sync::Arc;
use tokio::runtime::Handle;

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
        seq: u64,
        job: Job,
    },
}

#[derive(Debug, Clone)]
pub enum Job {
    Page { query: String, kind: SearchKind, offset: usize },
    Open(Collection),
    Sections(Option<String>),
    Section(String),
    BrowseTracks(Collection),
    Library,
    SavedTracks(Collection),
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

#[derive(Debug)]
pub enum Response {
    Sections(Vec<provider::Section>),
    Section(provider::SectionPage),
    Library(Vec<provider::SavedCollection>),
    Page(SearchPage),
    Tracks(Vec<SearchTrack>),
}

const PAGE_SIZE: usize = 30;

pub fn run(request: Request, runtime: &Handle, send: impl FnOnce(Reply) + Send + 'static) {
    match request {
        Request::Auth { provider, epoch, seq, future } => {
            runtime.spawn(async move {
                let result = future.await;
                if let Err(err) = &result {
                    // Provider error payloads can echo credentials.
                    let reason = match err {
                        Error::PersonalizationDisabled => "personalization disabled",
                        Error::SignInRequired | Error::Expired(_) => "sign in required",
                        Error::Transient(_) => "transient",
                        Error::Unplayable(_) => "unplayable",
                        Error::Other(_) => "other",
                    };
                    tracing::warn!(provider, seq, reason, "account operation failed");
                }
                send(Reply::Auth { provider, epoch, seq, result });
            });
        }
        Request::Local { index, query, seq } => {
            runtime.spawn_blocking(move || {
                let hits = index.search(&query);
                send(Reply::Local { seq, hits });
            });
        }
        Request::Remote { provider, seq, job } => {
            let epoch = provider.account_epoch();
            let destination = match &job {
                Job::Page { .. } | Job::Open(_) => Destination::Search,
                Job::Library | Job::SavedTracks(_) => Destination::Library,
                _ => Destination::Browse,
            };
            runtime.spawn(async move {
                let result = fetch(job, provider.as_ref()).await;
                if let Err(err) = &result {
                    tracing::warn!(provider = provider.id(), "content request failed: {err}");
                }
                send(Reply::Remote { provider: provider.id(), destination, epoch, seq, result });
            });
        }
    }
}

async fn fetch(job: Job, provider: &dyn Provider) -> Result<Response, Error> {
    let missing = || Error::Other("missing capability".into());
    let browse = || provider.browse().ok_or_else(missing);
    let library = || provider.library().ok_or_else(missing);
    let search = || provider.search().ok_or_else(missing);
    match job {
        Job::Sections(page) => browse()?.sections(page.as_deref()).await.map(Response::Sections),
        Job::Section(page) => browse()?.section(&page).await.map(Response::Section),
        Job::BrowseTracks(list) => browse()?.tracks(&list).await.map(Response::Tracks),
        Job::Library => library()?.collections().await.map(Response::Library),
        Job::SavedTracks(list) => library()?.tracks(&list).await.map(Response::Tracks),
        Job::Page { query, kind, offset } => {
            let page = search()?.page(&query, kind, offset, PAGE_SIZE).await?;
            let actual = page.items.kind();
            if actual != kind {
                return Err(Error::Other(
                    format!("requested {kind:?} at offset {offset}, received {actual:?}").into(),
                ));
            }
            Ok(Response::Page(page))
        }
        Job::Open(list) => search()?.tracks(&list).await.map(Response::Tracks),
    }
}
