use provider::{Error, SearchKind};
use tokio::runtime::Handle;
pub use ui::search::Reply;
use ui::search::{Job, Request, Response};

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
