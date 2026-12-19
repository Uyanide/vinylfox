use std::collections::BTreeMap;
use std::io;

use cookie::{Cookie, time::OffsetDateTime};
use provider::Credentials;
use reqwest::header::{HeaderMap, SET_COOKIE};
use serde::{Deserialize, Serialize};

const DEVICE_BYTES: usize = 26;
const LOGIN: &str = "MUSIC_U";
const KEYS: [&str; 3] = [LOGIN, "__csrf", "NMTID"];

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Identity {
    pub device: String,
    pub cookies: BTreeMap<String, String>,
}

impl Identity {
    fn valid(&self) -> bool {
        self.device.len() == DEVICE_BYTES * 2
            && self.device.bytes().all(|b| b.is_ascii_hexdigit())
            && self.cookies.iter().all(|(k, v)| KEYS.contains(&k.as_str()) && valid_value(v))
    }
}

fn valid_value(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_graphic() && b != b';')
}

pub(super) struct Session {
    pub epoch: u64,
    pub identity: Identity,
    file: Option<Box<dyn Credentials>>,
}

impl Session {
    pub fn open(file: Option<Box<dyn Credentials>>) -> io::Result<Self> {
        let saved = file
            .as_ref()
            .map(|f| f.read())
            .transpose()?
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<Identity>(&bytes).ok())
            .filter(Identity::valid);
        let fresh = saved.is_none();
        let identity = saved.unwrap_or_else(|| {
            let mut bytes = [0; DEVICE_BYTES];
            fastrand::fill(&mut bytes);
            Identity { device: hex::encode_upper(bytes), cookies: BTreeMap::new() }
        });
        let session = Self { epoch: 0, identity, file };
        if fresh {
            session.save()?;
        }
        Ok(session)
    }

    fn save(&self) -> io::Result<()> {
        if let Some(file) = &self.file {
            file.write(&serde_json::to_vec(&self.identity)?)?;
        }
        Ok(())
    }

    pub fn sign_out(&mut self) -> io::Result<()> {
        self.epoch += 1;
        self.identity.cookies.clear();
        self.save()
    }

    pub fn accept(&mut self, headers: &HeaderMap, expired: bool) -> io::Result<bool> {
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
            } else if valid_value(cookie.value()) {
                next.insert(cookie.name().into(), cookie.value().into());
            }
        }
        if expired || (self.identity.cookies.contains_key(LOGIN) && !next.contains_key(LOGIN)) {
            self.sign_out()?;
            return Ok(true);
        }
        if next != self.identity.cookies {
            self.identity.cookies = next;
            self.save()?;
        }
        Ok(false)
    }
}
