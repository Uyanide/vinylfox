use std::collections::BTreeMap;
use std::io;
use std::sync::{Arc, Mutex};

use cookie::{Cookie, time::OffsetDateTime};
use provider::{Credentials, Prompt};
use reqwest::header::{HeaderMap, SET_COOKIE};
use serde::{Deserialize, Serialize};

const DEVICE_BYTES: usize = 26;
pub(super) const LOGIN: &str = "MUSIC_U";
const KEYS: [&str; 3] = [LOGIN, "__csrf", "NMTID"];

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Profile {
    #[serde(rename = "userId")]
    pub id: u64,
    pub nickname: String,
}

impl Profile {
    pub fn valid(&self) -> bool {
        self.id != 0
            && !self.nickname.trim().is_empty()
            && !self.nickname.contains(char::is_control)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Identity {
    pub profile: Option<Profile>,
    pub device: String,
    pub cookies: BTreeMap<String, String>,
}

impl Identity {
    pub(super) fn valid(&self) -> bool {
        self.profile.as_ref().is_none_or(Profile::valid)
            && self.profile.is_some() == self.cookies.contains_key(LOGIN)
            && self.device.len() == DEVICE_BYTES * 2
            && self.device.bytes().all(|b| b.is_ascii_hexdigit())
            && self.cookies.iter().all(|(k, v)| KEYS.contains(&k.as_str()) && valid_value(v))
    }
}

pub(super) fn valid_value(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic() && b != b';')
}

pub(super) struct Session {
    pub attempt: u64,
    pub prompt: Option<Prompt>,
    pub epoch: u64,
    pub identity: Identity,
    file: Option<Arc<Mutex<Box<dyn Credentials>>>>,
}

impl Session {
    pub fn fresh() -> Self {
        let mut bytes = [0; DEVICE_BYTES];
        fastrand::fill(&mut bytes);
        Self::anonymous(hex::encode_upper(bytes))
    }

    pub fn anonymous(device: String) -> Self {
        let identity = Identity { profile: None, device, cookies: BTreeMap::new() };
        Self { attempt: 0, prompt: None, epoch: 0, identity, file: None }
    }

    pub fn open(file: Box<dyn Credentials>) -> io::Result<Self> {
        let saved = file
            .read()?
            .and_then(|bytes| serde_json::from_slice::<Identity>(&bytes).ok())
            .filter(Identity::valid);
        let fresh = saved.is_none();
        let mut session = match saved {
            Some(identity) => Self { attempt: 0, prompt: None, epoch: 0, identity, file: None },
            None => Self::fresh(),
        };
        if fresh {
            file.write(&serde_json::to_vec(&session.identity)?)?;
        }
        session.file = Some(Arc::new(Mutex::new(file)));
        Ok(session)
    }

    pub fn clear(&mut self) {
        self.epoch += 1;
        self.attempt += 1;
        self.prompt = None;
        self.identity.profile = None;
        self.identity.cookies.clear();
    }

    pub fn accept(&mut self, headers: &HeaderMap, expired: bool, login: bool) -> Update {
        let mut next = self.identity.cookies.clone();
        for line in headers.get_all(SET_COOKIE) {
            let Some(cookie) = line.to_str().ok().and_then(|line| Cookie::parse(line).ok()) else {
                continue;
            };
            if !KEYS.contains(&cookie.name()) {
                continue;
            }
            let removed =
                cookie.max_age().map(|age| age.is_zero() || age.is_negative()).unwrap_or_else(
                    || cookie.expires_datetime().is_some_and(|t| t <= OffsetDateTime::now_utc()),
                );
            if removed || cookie.value().is_empty() {
                next.remove(cookie.name());
            } else if valid_value(cookie.value())
                && (cookie.name() != LOGIN || login || self.identity.cookies.contains_key(LOGIN))
            {
                next.insert(cookie.name().into(), cookie.value().into());
            }
        }
        if expired || (self.identity.cookies.contains_key(LOGIN) && !next.contains_key(LOGIN)) {
            self.clear();
            return Update::Expired(self.epoch);
        }
        if next != self.identity.cookies {
            self.identity.cookies = next;
            return Update::Changed;
        }
        Update::Unchanged
    }
}

#[derive(PartialEq)]
pub(super) enum Update {
    Unchanged,
    Changed,
    Expired(u64),
}

impl super::Ncm {
    pub(super) async fn persist(&self, login: Option<(u64, Identity)>) -> io::Result<()> {
        let session = self.session.clone();
        let file = session.lock().unwrap().file.clone();
        if file.is_none() && login.is_none() {
            return Ok(());
        }
        tokio::task::spawn_blocking(move || {
            // Serialize writers before taking the snapshot. A queued cookie write
            // can otherwise restore credentials after a concurrent logout.
            let file = file.as_ref().map(|f| f.lock().unwrap());
            let save = |identity: &Identity| -> io::Result<()> {
                if let Some(file) = &file {
                    file.write(&serde_json::to_vec(identity)?)?;
                }
                Ok(())
            };
            let current = || session.lock().unwrap().identity.clone();
            let Some((attempt, identity)) = login else {
                return save(&current());
            };
            if session.lock().unwrap().attempt != attempt {
                return Ok(());
            }
            save(&identity)?;
            let mut state = session.lock().unwrap();
            if state.attempt != attempt {
                // A cancellation during I/O keeps the original account.
                let original = state.identity.clone();
                drop(state);
                return save(&original);
            }
            state.identity = identity;
            state.epoch += 1;
            state.prompt = None;
            Ok(())
        })
        .await
        .map_err(io::Error::other)?
    }
}
