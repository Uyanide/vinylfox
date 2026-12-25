use crate::consts::{APP_NAME, REPOSITORY};
use std::time::Duration;

const MEDIA_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub fn client() -> reqwest::Result<reqwest::Client> {
    builder().redirect(reqwest::redirect::Policy::none()).timeout(REQUEST_TIMEOUT).build()
}

pub fn streaming() -> reqwest::Result<reqwest::Client> {
    media_builder().build()
}

fn media_builder() -> reqwest::ClientBuilder {
    // A redirect must not expose the original signed query in Referer.
    builder()
        .redirect(reqwest::redirect::Policy::limited(MEDIA_REDIRECTS))
        .referer(false)
        // A limit on the whole request would cut off a long download.
        .read_timeout(REQUEST_TIMEOUT)
}

fn builder() -> reqwest::ClientBuilder {
    // reqwest is built without a crypto provider and panics on build without a process default.
    // An error means a default is already installed, which serves as well.
    #[expect(deprecated, reason = "ring keeps release binaries independent of system AWS-LC")]
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .user_agent(format!("{APP_NAME}/{} ({REPOSITORY})", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .connect_timeout(CONNECT_TIMEOUT)
        .retry(reqwest::retry::never())
}

#[cfg(test)]
pub(crate) mod fixture {
    use provider::{Artwork, ArtworkSource, BoxFuture, Provider};
    use std::{
        io::{BufRead, BufReader},
        net::{TcpListener, TcpStream},
        sync::Arc,
        time::{Duration, Instant},
    };
    const WAIT: Duration = Duration::from_secs(3);
    struct Remote(String);
    impl Provider for Remote {
        fn id(&self) -> &'static str {
            "remote"
        }
        fn name(&self) -> &'static str {
            "测试"
        }
        fn artwork(&self) -> Option<&dyn Artwork> {
            Some(self)
        }
        fn resolve<'a>(
            &'a self,
            _: &'a str,
        ) -> provider::BoxFuture<'a, Result<provider::Playback, provider::Error>> {
            Box::pin(async move {
                Ok(provider::Playback::Engine(provider::Source {
                    input: provider::Input::Http(provider::HttpInput {
                        url: self.0.clone(),
                        headers: vec![],
                        format: Some("flac".into()),
                        size: None,
                        quality_key: "q".into(),
                    }),
                    gain: Default::default(),
                    segment: None,
                }))
            })
        }
    }
    impl Artwork for Remote {
        fn get<'a>(
            &'a self,
            _: &'a str,
            _: u32,
        ) -> BoxFuture<'a, Result<Option<ArtworkSource>, provider::Error>> {
            Box::pin(async { Ok(Some(ArtworkSource::Url(self.0.clone()))) })
        }
    }

    pub struct Server(TcpListener);
    impl Server {
        pub fn start() -> anyhow::Result<(Self, Arc<dyn Provider>)> {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            listener.set_nonblocking(true)?;
            let remote = Remote(format!("http://{}/?signed", listener.local_addr()?));
            Ok((Self(listener), Arc::new(remote)))
        }
        pub fn accept(&self) -> anyhow::Result<TcpStream> {
            let at = Instant::now();
            let mut socket = loop {
                match self.0.accept() {
                    Ok((socket, _)) => break socket,
                    Err(err)
                        if err.kind() == std::io::ErrorKind::WouldBlock && at.elapsed() < WAIT =>
                    {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(err) => return Err(err.into()),
                }
            };
            socket.set_nonblocking(false)?;
            socket.set_read_timeout(Some(WAIT))?;
            for line in BufReader::new(&mut socket).lines() {
                let line = line?;
                if line.is_empty() {
                    break;
                }
                assert!(!line.to_ascii_lowercase().starts_with("referer:"));
            }
            Ok(socket)
        }
    }
    pub fn client() -> reqwest::Result<reqwest::Client> {
        super::media_builder().https_only(false).no_proxy().build()
    }
}
