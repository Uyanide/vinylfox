use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use provider::{Account, Auth, AuthAction, BoxFuture, Credentials, Error, Prompt};
use qrcode::{Color, QrCode};
use serde::Deserialize;
use serde_json::json;

use crate::session::{Identity, LOGIN, Profile, Session, valid_value};
use crate::{Endpoint, Ncm, Operation, Transport};

const INTERVAL: Duration = Duration::from_millis(1500);
const LIFETIME: Duration = Duration::from_secs(180);
const QUIET_ZONE: usize = 4;
const QR_TYPE: u8 = 3;
const KEY: Endpoint = Endpoint {
    name: "qr_key",
    path: "/api/login/qrcode/unikey",
    transport: Transport::Eapi,
    account: false,
    operation: Operation::Action,
};
const POLL: Endpoint = Endpoint {
    name: "qr_login",
    path: "/api/login/qrcode/client/login",
    operation: Operation::LoginPoll,
    ..KEY
};
const PROFILE: Endpoint = Endpoint::personal("account", "/api/nuser/account/get");

#[derive(Deserialize)]
struct Key {
    unikey: String,
}

#[derive(Deserialize)]
struct Poll {
    code: u16,
}

#[derive(Deserialize)]
struct AccountReply {
    profile: Option<Profile>,
}

fn modules(key: &str) -> Result<Vec<Vec<bool>>, Error> {
    let encoded: String = url::form_urlencoded::byte_serialize(key.as_bytes()).collect();
    let code = QrCode::new(format!("https://music.163.com/login?codekey={encoded}"))
        .map_err(|_| Error::Other("invalid login code".into()))?;
    let side = code.width() + 2 * QUIET_ZONE;
    let mut rows = vec![vec![false; side]; side];
    for y in 0..code.width() {
        for x in 0..code.width() {
            rows[y + QUIET_ZONE][x + QUIET_ZONE] = code[(x, y)] == Color::Dark;
        }
    }
    Ok(rows)
}

impl Auth for Ncm {
    fn restore(&self, file: Box<dyn Credentials>) -> io::Result<()> {
        *self.session.lock().unwrap() = Session::open(file)?;
        Ok(())
    }

    fn account(&self) -> Account {
        let session = self.session.lock().unwrap();
        if let Some(prompt) = &session.prompt {
            Account::SigningIn(prompt.clone())
        } else if let Some(profile) = &session.identity.profile {
            Account::SignedIn(profile.nickname.clone())
        } else {
            Account::SignedOut
        }
    }

    fn epoch(&self) -> u64 {
        self.epoch()
    }

    fn act(&self, action: AuthAction) -> BoxFuture<'static, Result<(), Error>> {
        let mut session = self.session.lock().unwrap();
        let api = self.clone();
        let token = match action {
            AuthAction::Cancel => {
                session.attempt += 1;
                session.prompt = None;
                return Box::pin(async { Ok(()) });
            }
            AuthAction::SignOut => {
                session.clear();
                return Box::pin(async move { api.persist(None).await.map_err(storage) });
            }
            AuthAction::Start => None,
            AuthAction::Paste(value) => Some(value),
        };
        session.attempt += 1;
        let attempt = session.attempt;
        session.prompt = Some(Prompt::Waiting);
        // Keep all Set-Cookie updates local to this attempt until profile verification.
        let pending = Session::anonymous(session.identity.device.clone());
        let pending = Self { session: Arc::new(Mutex::new(pending)), ..self.clone() };
        Box::pin(async move {
            let result = match pending.login(&api, attempt, token).await {
                Ok(identity) => api.persist(Some((attempt, identity))).await.map_err(storage),
                Err(Error::Expired(_)) => Err(Error::SignInRequired),
                Err(err) => Err(err),
            };
            let mut session = api.session.lock().unwrap();
            if session.attempt != attempt {
                return Ok(());
            }
            if !matches!(session.prompt, Some(Prompt::Paste)) {
                session.prompt = None;
            }
            result
        })
    }
}

fn storage(_: io::Error) -> Error {
    Error::Other("credential update failed".into())
}

impl Ncm {
    fn prompt(&self, attempt: u64, prompt: Prompt) -> Result<(), Error> {
        let mut session = self.session.lock().unwrap();
        if session.attempt != attempt {
            return Err(Error::Other("login canceled".into()));
        }
        session.prompt = Some(prompt);
        Ok(())
    }

    pub(super) async fn profile(&self) -> Result<Profile, Error> {
        let epoch = self.epoch();
        let reply: AccountReply = self.request(epoch, PROFILE, json!({})).await?;
        let resulting = {
            let mut session = self.session.lock().unwrap();
            if session.epoch != epoch || !session.identity.cookies.contains_key(LOGIN) {
                return Err(Error::SignInRequired);
            }
            if reply.profile.is_none() {
                session.clear();
            }
            session.epoch
        };
        let Some(profile) = reply.profile else {
            self.persist(None).await.map_err(storage)?;
            return Err(Error::Expired(resulting));
        };
        if !profile.valid() {
            return Err(Error::Other("invalid profile".into()));
        }
        Ok(profile)
    }

    async fn login(
        &self,
        api: &Ncm,
        attempt: u64,
        token: Option<String>,
    ) -> Result<Identity, Error> {
        if let Some(value) = token {
            if !valid_value(&value) || value.starts_with("MUSIC_U=") {
                return Err(Error::SignInRequired);
            }
            self.session.lock().unwrap().identity.cookies.insert(LOGIN.into(), value);
        } else {
            let key = self.request::<Key>(0, KEY, json!({"type": QR_TYPE})).await;
            let (key, modules) = match key.and_then(|key| {
                if key.unikey.is_empty() {
                    return Err(Error::Other("missing login key".into()));
                }
                let matrix = modules(&key.unikey)?;
                Ok((key.unikey, matrix))
            }) {
                Ok(pair) => pair,
                Err(err) => {
                    api.prompt(attempt, Prompt::Paste)?;
                    return Err(err);
                }
            };
            api.prompt(attempt, Prompt::Qr { modules, scanned: false, paste: true })?;
            tokio::time::timeout(LIFETIME, self.poll_login(api, attempt, key))
                .await
                .map_err(|_| Error::SignInRequired)??;
        }
        api.prompt(attempt, Prompt::Waiting)?;
        let profile = self.profile().await?;
        let mut identity = self.session.lock().unwrap().identity.clone();
        identity.profile = Some(profile);
        Ok(identity)
    }

    async fn poll_login(&self, api: &Ncm, attempt: u64, key: String) -> Result<(), Error> {
        loop {
            tokio::time::sleep(INTERVAL).await;
            if api.session.lock().unwrap().attempt != attempt {
                return Err(Error::Other("login canceled".into()));
            }
            let poll: Poll = self.request(0, POLL, json!({"type": QR_TYPE, "key": key})).await?;
            match poll.code {
                801 => {}
                802 => {
                    let mut session = api.session.lock().unwrap();
                    if session.attempt == attempt
                        && let Some(Prompt::Qr { scanned, .. }) = &mut session.prompt
                    {
                        *scanned = true;
                    }
                }
                803 if self.session.lock().unwrap().identity.cookies.contains_key(LOGIN) => {
                    return Ok(());
                }
                _ => return Err(Error::SignInRequired),
            }
        }
    }
}
