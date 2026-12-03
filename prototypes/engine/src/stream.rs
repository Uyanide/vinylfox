//! Provider-neutral URL resolution for online sources.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::Arc;

pub type ResolveFuture = Pin<Box<dyn Future<Output = io::Result<String>> + Send>>;

/// Produces a playable URL; called again whenever the current one is rejected.
pub type Resolver = Arc<dyn Fn() -> ResolveFuture + Send + Sync>;
