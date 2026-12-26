//! Search, discovery, saved collections and account operations.

use provider::Error;
use tokio::runtime::Handle;
use ui::search::{Destination, Reply, Request};

pub(super) fn run(
    request: Request,
    providers: &provider::Providers,
    runtime: &Handle,
    send: impl FnOnce(Reply) + Send + 'static,
) {
    match request {
        Request::Auth { provider, action, seq } => {
            let auth = providers[provider].auth().expect("registered account");
            let future = auth.act(action);
            let epoch = auth.epoch();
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
        Request::Remote { provider, epoch, seq, job } => {
            let destination = Destination::of(&job);
            let source = providers[provider].clone();
            runtime.spawn(async move {
                let result = job.fetch(source.as_ref()).await;
                if let Err(err) = &result {
                    tracing::warn!(provider, "content request failed: {err}");
                }
                send(Reply::Remote { provider, destination, epoch, seq, result });
            });
        }
    }
}
