//! Interactive lookups bypass the automatic lookup cache. Each result belongs to one open query.

use crate::lookup::{self, Source, Step};
use provider::{BoxFuture, Error, LyricAnswer, LyricCandidate, LyricDocument, TrackInfo};
use store::lyrics::Pin;
use tokio::sync::oneshot::{self, error::TryRecvError};

pub enum Matches {
    Own(Vec<LyricDocument>),
    Candidates(Vec<LyricCandidate>),
}

pub struct Request(BoxFuture<'static, ()>);

impl Request {
    pub async fn run(self) {
        self.0.await;
    }
}

pub struct Pending<T> {
    request: Option<Request>,
    reply: oneshot::Receiver<Result<T, Error>>,
}

impl<T: Send + 'static> Pending<T> {
    fn new(work: impl Future<Output = Result<T, Error>> + Send + 'static) -> Self {
        let (mut tx, reply) = oneshot::channel();
        let request = Request(Box::pin(async move {
            tokio::select! {
                biased;
                _ = tx.closed() => {}
                result = work => { let _ = tx.send(result); }
            }
        }));
        Self { request: Some(request), reply }
    }

    pub fn take_request(&mut self) -> Option<Request> {
        self.request.take()
    }

    pub fn poll(&mut self) -> Option<Result<T, Error>> {
        match self.reply.try_recv() {
            Ok(result) => Some(
                result.inspect_err(|err| tracing::warn!(%err, "interactive lyric request failed")),
            ),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Closed) => Some(Err(Error::Other("lyric worker stopped".into()))),
        }
    }
}

fn candidates(mut list: Vec<LyricCandidate>) -> Matches {
    list.retain(|candidate| match &candidate.inline {
        Some(LyricAnswer::Instrumental) => false,
        Some(LyricAnswer::Documents(docs)) => docs.iter().any(|doc| crate::timeline(doc).is_some()),
        None => true,
    });
    Matches::Candidates(list)
}

pub fn automatic(step: Step<'_>, id: &str, info: &TrackInfo) -> Pending<Matches> {
    let source = step.source.clone();
    if step.own {
        let id = id.to_owned();
        return Pending::new(async move {
            let mut docs = match source.own(&id).await? {
                LyricAnswer::Documents(docs) => docs,
                LyricAnswer::Instrumental => Vec::new(),
            };
            docs.retain(|doc| crate::timeline(doc).is_some());
            Ok(Matches::Own(docs))
        });
    }
    let info = info.clone();
    Pending::new(async move {
        let Some(search) = source.search() else { return Ok(Matches::Candidates(Vec::new())) };
        source.for_account(search.lookup(&info)).await.map(candidates)
    })
}

pub fn search(source: Source, query: String) -> Pending<Matches> {
    Pending::new(async move {
        let search = source.search().ok_or_else(|| Error::Other("missing lyric source".into()))?;
        source.for_account(search.search(&query)).await.map(candidates)
    })
}

pub fn fetch(source: Source, candidate: LyricCandidate, label: String) -> Pending<Option<Pin>> {
    Pending::new(async move {
        let answer = lookup::resolve(&source, &candidate).await?;
        Ok(lookup::pin(source.id(), &candidate.id, label, answer).filter(|p| p.text.is_some()))
    })
}
