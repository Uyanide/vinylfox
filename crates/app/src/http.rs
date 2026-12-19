use crate::consts::{APP_NAME, REPOSITORY};
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub fn client() -> reqwest::Result<reqwest::Client> {
    builder().timeout(REQUEST_TIMEOUT).build()
}

pub fn streaming() -> reqwest::Result<reqwest::Client> {
    builder().read_timeout(REQUEST_TIMEOUT).build()
}

fn builder() -> reqwest::ClientBuilder {
    // reqwest is built without a crypto provider and panics on build without a process default.
    // An error means a default is already installed, which serves as well.
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .user_agent(format!("{APP_NAME}/{} ({REPOSITORY})", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .connect_timeout(CONNECT_TIMEOUT)
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
}
