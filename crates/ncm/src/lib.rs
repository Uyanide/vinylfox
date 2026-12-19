//! NetEase Cloud Music provider.

mod auth;
mod catalog;
mod content;
mod media;
mod session;
mod stream;
mod strings;
mod wire;

#[cfg(test)]
mod live;
#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use provider::{BoxFuture, Error, Playback, Provider};
use serde::de::DeserializeOwned;
use serde_json::Value;
use session::{Session, Update};
use wire::Transport;

pub const ID: &str = "ncm";
const TIMEOUT: Duration = Duration::from_secs(12);
const RETRY_DELAY: Duration = Duration::from_secs(1);

#[cfg(test)]
type Observation = (&'static str, Value, Value);

#[cfg(test)]
type Capture = fn(&str, &Value, &Value);

#[derive(Clone)]
pub struct Ncm {
    #[cfg(test)]
    capture: Option<Capture>,
    http: reqwest::Client,
    quality: config::NcmQuality,
    region: Option<std::net::Ipv4Addr>,
    session: Arc<Mutex<Session>>,
    #[cfg(test)]
    observed: Arc<Mutex<Vec<Observation>>>,
    #[cfg(test)]
    server: Option<reqwest::Url>,
}

impl Provider for Ncm {
    fn id(&self) -> &'static str {
        ID
    }
    fn name(&self) -> &'static str {
        strings::NAME
    }
    fn search(&self) -> Option<&dyn provider::Search> {
        Some(self)
    }
    fn library(&self) -> Option<&dyn provider::Library> {
        Some(self)
    }
    fn browse(&self) -> Option<&dyn provider::Browse> {
        Some(self)
    }
    fn stations(&self) -> Option<&dyn provider::Stations> {
        Some(self)
    }
    fn lyrics(&self) -> Option<&dyn provider::Lyrics> {
        Some(self)
    }
    fn lyrics_search(&self) -> Option<&dyn provider::LyricsSearch> {
        Some(self)
    }
    fn artwork(&self) -> Option<&dyn provider::Artwork> {
        Some(self)
    }
    fn auth(&self) -> Option<&dyn provider::Auth> {
        Some(self)
    }
    fn cached_qualities(&self, _: &str) -> Vec<String> {
        stream::CACHE_LEVELS.iter().map(|s| (*s).into()).collect()
    }
    fn resolve<'a>(&'a self, track: &'a str) -> BoxFuture<'a, Result<Playback, Error>> {
        Box::pin(async move {
            let id = content::song_id(track)?;
            let epoch = self.epoch();
            let level =
                self.ceiling(epoch, id).await?.map_or(self.quality, |cap| cap.min(self.quality));
            self.stream(epoch, id, level).await
        })
    }
}

#[derive(Clone, Copy)]
struct Endpoint<'a> {
    name: &'static str,
    path: &'a str,
    transport: Transport,
    account: bool,
    action: bool,
}

impl<'a> Endpoint<'a> {
    const fn web(name: &'static str, path: &'a str) -> Self {
        Self { name, path, transport: Transport::Api, account: false, action: false }
    }
    const fn personal(name: &'static str, path: &'a str) -> Self {
        Self { account: true, ..Self::web(name, path) }
    }
}

#[derive(Default)]
struct Response {
    status: Option<u16>,
    code: Option<i64>,
}

#[derive(Debug, PartialEq)]
enum Failure {
    Transport,
    Timeout,
    Http,
    Decode(String),
    Service,
    SignIn,
    Denied,
    Stale,
    Storage,
}

impl Response {
    fn error(&self, failure: Failure) -> Error {
        match failure {
            Failure::SignIn => Error::SignInRequired,
            Failure::Denied => Error::Unplayable("content unavailable".into()),
            Failure::Transport | Failure::Timeout => {
                Error::Transient("network request failed".into())
            }
            Failure::Service | Failure::Http
                if matches!(self.code, Some(-460 | 460 | 405 | 429 | 500..=599))
                    || matches!(self.status, Some(405 | 408 | 429 | 500..=599)) =>
            {
                Error::Transient("service temporarily unavailable".into())
            }
            Failure::Storage => Error::Other("credential update failed".into()),
            Failure::Stale => Error::Other("account changed".into()),
            _ => Error::Other("unexpected service response".into()),
        }
    }

    fn log(&self, endpoint: Endpoint<'_>, attempt: u8, start: Instant, failure: Option<&Failure>) {
        let transport = match endpoint.transport {
            Transport::Api => "api",
            Transport::Eapi => "eapi",
        };
        let category = failure.map(|f| match f {
            Failure::Transport => "transport",
            Failure::Timeout => "timeout",
            Failure::Http => "http",
            Failure::Decode(_) => "decode",
            Failure::Service => "service",
            Failure::SignIn => "sign_in",
            Failure::Denied => "denied",
            Failure::Stale => "stale",
            Failure::Storage => "storage",
        });
        let field = match failure {
            Some(Failure::Decode(path)) => Some(path.as_str()),
            _ => None,
        };
        macro_rules! record {
            ($level:ident) => {
                tracing::$level!(
                    endpoint = endpoint.name,
                    transport,
                    attempt,
                    elapsed_ms = start.elapsed().as_millis() as u64,
                    status = self.status,
                    code = self.code,
                    failure = category,
                    field,
                    "NCM request"
                )
            };
        }
        match failure {
            None | Some(Failure::SignIn | Failure::Denied | Failure::Stale) => record!(debug),
            _ => record!(warn),
        }
    }
}

fn network(err: reqwest::Error) -> Failure {
    if err.is_timeout() { Failure::Timeout } else { Failure::Transport }
}

fn nullable_list<'de, T: serde::Deserialize<'de>, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Vec<T>, D::Error> {
    use serde::Deserialize;
    Ok(Option::<Vec<T>>::deserialize(de)?.unwrap_or_default())
}

fn decode<T: DeserializeOwned>(value: &Value) -> Result<T, Failure> {
    // Only fixed-field structs and arrays are decoded. The serde error itself can quote input.
    serde_path_to_error::deserialize(value).map_err(|e| Failure::Decode(e.path().to_string()))
}

impl Ncm {
    pub fn new() -> std::io::Result<Self> {
        Self::configured(config::NcmConfig::default())
    }

    pub fn configured(settings: config::NcmConfig) -> std::io::Result<Self> {
        let region =
            settings.region_unblock.then(|| settings.real_ip.unwrap_or_else(wire::region_ip));
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .https_only(true)
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| std::io::Error::other("cannot build provider"))?;
        Ok(Self {
            http,
            quality: settings.quality,
            region,
            session: Arc::new(Mutex::new(Session::fresh())),
            #[cfg(test)]
            capture: None,
            #[cfg(test)]
            observed: Arc::default(),
            #[cfg(test)]
            server: None,
        })
    }

    fn epoch(&self) -> u64 {
        self.session.lock().unwrap().epoch
    }

    async fn request<T: DeserializeOwned>(
        &self,
        epoch: u64,
        endpoint: Endpoint<'_>,
        params: Value,
    ) -> Result<T, Error> {
        let mut attempt = 1;
        loop {
            let start = Instant::now();
            let mut response = Response::default();
            let result = self.send(epoch, endpoint, &params, &mut response).await;
            response.log(endpoint, attempt, start, result.as_ref().err());
            match result {
                Err(Failure::Service)
                    if matches!(response.code, Some(-460 | 460))
                        && !endpoint.action
                        && attempt == 1 =>
                {
                    tokio::time::sleep(RETRY_DELAY).await;
                    attempt += 1;
                }
                other => return other.map_err(|failure| response.error(failure)),
            }
        }
    }

    async fn send<T: DeserializeOwned>(
        &self,
        epoch: u64,
        endpoint: Endpoint<'_>,
        params: &Value,
        meta: &mut Response,
    ) -> Result<T, Failure> {
        let identity = {
            let session = self.session.lock().unwrap();
            if session.epoch != epoch {
                return Err(Failure::Stale);
            }
            session.identity.clone()
        };
        let request = wire::build(
            &self.http,
            endpoint.transport,
            endpoint.path,
            params,
            &identity,
            self.region,
        )
        .map_err(network)?;
        #[cfg(test)]
        let request = {
            let mut req = request;
            if let Some(server) = &self.server {
                *req.url_mut() = server.clone();
            }
            req
        };
        let response = self.http.execute(request).await.map_err(network)?;
        let status = response.status();
        meta.status = Some(status.as_u16());
        let headers = response.headers().clone();
        let body = response.bytes().await.map_err(network).and_then(|bytes| {
            serde_json::from_slice::<Value>(&bytes).map_err(|_| Failure::Decode(".".into()))
        });
        meta.code = body.as_ref().ok().and_then(|v| v.get("code")?.as_i64());
        let expired = matches!(meta.code, Some(301 | 302))
            && identity.cookies.contains_key(session::LOGIN)
            || endpoint.account && (meta.code == Some(401) || status.as_u16() == 401);
        let update = {
            let mut session = self.session.lock().unwrap();
            if session.epoch != epoch {
                return Err(Failure::Stale);
            }
            session.accept(
                &headers,
                expired,
                endpoint.path == auth::POLL.path && meta.code == Some(803) && status.is_success(),
            )
        };
        if update != Update::Unchanged {
            self.persist(None).await.map_err(|_| Failure::Storage)?;
            if update == Update::Expired {
                return Err(Failure::SignIn);
            }
            if self.epoch() != epoch {
                return Err(Failure::Stale);
            }
        }
        if !status.is_success() && matches!(meta.code, Some(-460 | 460)) {
            return Err(Failure::Service);
        }
        if !status.is_success() {
            return Err(Failure::Http);
        }
        let body = body?;
        if endpoint.path == auth::POLL.path {
            return match meta.code {
                Some(800..=803) => decode(&body),
                _ => Err(Failure::Service),
            };
        }
        #[cfg(test)]
        if !endpoint.action && !endpoint.account {
            if let Some(capture) = self.capture
                && identity.profile.is_none()
                && meta.code == Some(200)
            {
                capture(endpoint.name, params, &body);
            }
            self.observed.lock().unwrap().push((endpoint.name, params.clone(), body.clone()));
        }
        match meta.code {
            Some(200) => decode(&body),
            Some(301 | 302) => Err(Failure::SignIn),
            Some(401 | 403) => Err(Failure::Denied),
            Some(_) => Err(Failure::Service),
            None => Err(Failure::Decode("code".into())),
        }
    }
}
