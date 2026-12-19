use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use provider::SearchTrack;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::{
    Ncm,
    catalog::{Details, Id, PlaylistReply},
    decode,
};

const BATCH: usize = 400;

fn variable(suffix: &str) -> String {
    let prefix = env!("CARGO_PKG_NAME").replace('-', "_").to_ascii_uppercase();
    format!("{prefix}_{suffix}")
}

fn capture<T: DeserializeOwned + PartialEq>(name: &str, body: &Value, schema: Value) {
    let Some(dir) = std::env::var_os(variable("CAPTURE")).filter(|p| !p.is_empty()) else {
        return;
    };
    let dir = PathBuf::from(dir);
    assert!(dir.is_absolute());
    fs::create_dir_all(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
    assert!(
        !dir.starts_with(workspace.canonicalize().unwrap()),
        "use a temporary directory outside the workspace"
    );
    let candidate = project(body, &schema);
    let bytes = serde_json::to_vec_pretty(&candidate).unwrap();
    let replay: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(decode::<T>(body) == decode::<T>(&replay), "sample changes decoding");
    use std::io::Write;
    fs::File::create_new(dir.join(name)).unwrap().write_all(&bytes).unwrap();
}

// Only public catalogue names and numbers are eligible. Reject unexpected types.
fn project(input: &Value, schema: &Value) -> Value {
    match (input, schema) {
        (Value::Null, _) | (Value::Number(_), Value::Number(_)) => input.clone(),
        (Value::String(s), Value::String(_)) if !s.contains([':', '/', '?', '=', '&', ';']) => {
            input.clone()
        }
        (Value::Object(fields), Value::Object(keys)) => Value::Object(
            keys.iter()
                .filter_map(|(k, v)| Some((k.clone(), project(fields.get(k)?, v))))
                .collect(),
        ),
        (Value::Array(items), Value::Array(shape)) => {
            Value::Array(items.iter().map(|item| project(item, &shape[0])).collect())
        }
        _ => panic!("cannot safely retain field"),
    }
}

pub(super) fn verify_batches(api: &Ncm, ids: &[u64], tracks: &[SearchTrack]) {
    assert_eq!(ids.len(), tracks.len());
    let observed = api.observed.lock().unwrap();
    let mut replies =
        observed.iter().filter(|(ep, _, body)| ep.name == "song_detail" && body["code"] == 200);
    for (batch, slots) in ids.chunks(BATCH).zip(tracks.chunks(BATCH)) {
        let (_, params, body) = replies.next().unwrap();
        let requested: Vec<Id> = serde_json::from_str(params["c"].as_str().unwrap()).unwrap();
        assert!(requested.iter().map(|item| item.id).eq(batch.iter().copied()));
        let details: Details = decode(body).unwrap();
        let returned: HashMap<_, _> =
            details.songs.iter().map(|s| (s.id, s.name.as_str())).collect();
        assert!(returned.keys().all(|id| batch.contains(id)));
        for (id, slot) in batch.iter().zip(slots) {
            assert!(slot.track.id == id.to_string());
            assert_eq!(slot.info.is_some(), returned.contains_key(id));
            assert!(
                slot.info.as_ref().and_then(|i| i.title.as_deref()) == returned.get(id).copied()
            );
            assert!(slot.info.is_some() || !slot.playable);
        }
    }
    assert!(replies.next().is_none());
}

mod anonymous {
    use super::*;

    #[tokio::test]
    #[ignore]
    async fn song_detail() {
        let mut api = Ncm::new().unwrap();
        api.capture = Some(("song_detail", |body| {
            capture::<Details>(
                "song_detail.json",
                body,
                json!({
                    "code":0,"songs":[{"id":0,"name":"","ar":[{"name":""}],"al":{"name":""},"dt":0}],
                    "privileges":[{"id":0,"st":0,"pl":0,"plLevel":""}]
                }),
            );
        }));
        let ids = [347230, 186016];
        let tracks = api.song_details(&ids).await.unwrap();
        verify_batches(&api, &ids, &tracks);
        if tracks.iter().any(|t| t.info.is_none()) {
            panic!("UNVERIFIED: sample song missing from catalogue")
        }
    }

    #[tokio::test]
    #[ignore]
    async fn playlist() {
        let mut api = Ncm::new().unwrap();
        api.capture = Some(("playlist_detail", |body| {
            capture::<PlaylistReply>(
                "playlist.json",
                body,
                json!({"code":0,"playlist":{"id":0,"trackIds":[{"id":0}]}}),
            );
        }));
        let tracks = api.playlist(3778678).await.unwrap();
        let ids: Vec<_> = {
            let observed = api.observed.lock().unwrap();
            let (_, _, body) = observed
                .iter()
                .find(|(ep, _, v)| ep.name == "playlist_detail" && v["code"] == 200)
                .unwrap();
            let playlist = decode::<PlaylistReply>(body).unwrap().playlist;
            assert_eq!(body["playlist"]["trackCount"].as_u64(), Some(playlist.ids.len() as u64));
            playlist.ids.into_iter().map(|t| t.id).collect()
        };
        if ids.is_empty() {
            panic!("UNVERIFIED: public chart empty")
        }
        verify_batches(&api, &ids, &tracks);
        assert!(tracks.iter().any(|t| t.info.is_some()));
        // Exercise the batch boundary even on a short chart.
        if ids.len() <= BATCH {
            api.observed.lock().unwrap().clear();
            let repeated: Vec<_> = ids.iter().copied().cycle().take(BATCH + 1).collect();
            let tracks = api.song_details(&repeated).await.unwrap();
            verify_batches(&api, &repeated, &tracks);
        }
    }
}

struct TestFile(PathBuf);

impl TestFile {
    fn reserve(path: PathBuf) -> std::io::Result<Self> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path)?;
        private(&file)?;
        Ok(Self(path))
    }
}

fn private(_file: &fs::File) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        _file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

impl provider::Credentials for TestFile {
    fn read(&self) -> std::io::Result<Option<Vec<u8>>> {
        match fs::read(&self.0) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn write(&self, bytes: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        let mut temp = tempfile::NamedTempFile::new_in(self.0.parent().unwrap())?;
        private(temp.as_file())?;
        temp.write_all(bytes)?;
        temp.persist(&self.0)?;
        Ok(())
    }
}

#[test]
fn exclusive_private_session() {
    use provider::Credentials;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session");
    let file = TestFile::reserve(path.clone()).unwrap();
    for bytes in ["", "first", "replacement"] {
        if !bytes.is_empty() {
            file.write(bytes.as_bytes()).unwrap();
        }
        assert!(
            matches!(TestFile::reserve(path.clone()), Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists)
        );
        assert!(file.read().unwrap().unwrap() == bytes.as_bytes());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}

#[tokio::test]
#[ignore]
async fn login() {
    use provider::{Account, Auth, AuthAction, Prompt};
    use std::io::{IsTerminal, Write};

    let path = std::env::var_os(variable("CREDENTIALS"))
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .expect("UNVERIFIED: set an unused test credential path");
    let file = TestFile::reserve(path.clone()).unwrap_or_else(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            panic!("UNVERIFIED: test credential path already exists, choose a new path");
        }
        panic!("cannot create test credential file");
    });
    let stdout = std::io::stdout();
    if !stdout.is_terminal() || !std::io::stdin().is_terminal() {
        panic!("UNVERIFIED: interactive terminal required");
    }
    let api = Ncm::new().unwrap();
    api.restore(Box::new(file)).unwrap();
    let mut login = api.act(AuthAction::Start);
    let mut shown = false;
    loop {
        tokio::select! {
            result = &mut login => {
                result.unwrap();
                break;
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(100)), if !shown => {
                if let Account::SigningIn(Prompt::Qr { modules, .. }) = api.account() {
                    let mut out = stdout.lock();
                    for pair in modules.chunks(2) {
                        let line: String = (0..modules.len()).map(|x| {
                            match (pair[0][x], pair.get(1).is_some_and(|r| r[x])) {
                                (true, true) => '█',
                                (true, false) => '▀',
                                (false, true) => '▄',
                                _ => ' ',
                            }
                        }).collect();
                        writeln!(out, "\x1b[30;107m{line}\x1b[0m").unwrap();
                    }
                    shown = true;
                }
            }
        }
    }
    let id = api.session.lock().unwrap().identity.profile.as_ref().unwrap().id;
    let restored = Ncm::new().unwrap();
    restored.restore(Box::new(TestFile(path))).unwrap();
    assert!(matches!(restored.account(), Account::SignedIn(_)));
    assert!(restored.session.lock().unwrap().identity.profile.as_ref().unwrap().id == id);
    assert!(restored.profile().await.unwrap().id == id);
}

mod playback {
    use super::*;
    use config::NcmQuality;
    use provider::{Auth, Error, HttpInput, Input, Playback, Provider, Source};
    use std::io::Write;
    use std::process::{Command, Stdio};

    const SONGS: [u64; 3] = [1973665667, 1842728629, 2163210456];
    const DENIED: u64 = 186016;
    const PREFIX: usize = 4096;
    const TARGET_LUFS: f32 = -18.0;
    const TOLERANCE_DB: f32 = 0.5;
    const MEDIA_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

    fn audio(play: Playback) -> (HttpInput, Option<provider::Gain>) {
        let Playback::Engine(Source { input: Input::Http(input), gain, .. }) = play else {
            panic!("expected audio")
        };
        (input, gain.track)
    }

    async fn read(input: &HttpInput, full: bool) -> Vec<u8> {
        let client = reqwest::Client::builder()
            .https_only(true)
            .referer(false)
            .timeout(MEDIA_TIMEOUT)
            .build()
            .unwrap();
        let mut req = client.get(&input.url);
        for (k, v) in &input.headers {
            req = req.header(k, v);
        }
        if !full {
            req = req.header("Range", format!("bytes=0-{}", PREFIX - 1));
        }
        let response = req.send().await.map_err(|_| "CDN request failed").unwrap();
        assert!(response.status().is_success(), "CDN status {}", response.status());
        let bytes = response.bytes().await.map_err(|_| "audio read failed").unwrap();
        assert!(bytes.len() >= PREFIX);
        assert!(
            bytes.starts_with(b"ID3")
                || bytes.starts_with(b"fLaC")
                || bytes.starts_with(b"OggS")
                || bytes[4..8] == *b"ftyp"
                || (bytes[0] == 0xff && bytes[1] & 0xe0 == 0xe0),
            "expected audio header"
        );
        if full && let Some(size) = input.size {
            assert_eq!(bytes.len() as u64, size);
        }
        bytes.to_vec()
    }

    #[tokio::test]
    #[ignore]
    async fn public_tiers() {
        let mut api = Ncm::new().unwrap();
        let id = SONGS[0];
        let cap = api
            .ceiling(api.epoch(), id)
            .await
            .unwrap()
            .expect("UNVERIFIED: sample has no playable tier");
        for &level in NcmQuality::ALL.iter().filter(|q| **q <= cap) {
            verify_tier(&mut api, id, level).await;
        }
    }

    async fn verify_tier(api: &mut Ncm, id: u64, level: NcmQuality) {
        api.quality = level;
        let (input, _) = audio(api.resolve(&id.to_string()).await.unwrap());
        assert!(input.quality_key == level.as_str(), "unexpected delivered tier");
        read(&input, false).await;
        writeln!(std::io::stderr(), "{} audio verified", level.as_str()).unwrap();
    }

    #[tokio::test]
    #[ignore]
    async fn denied() {
        let api = Ncm::new().unwrap();
        let tracks = api.song_details(&[DENIED]).await.unwrap();
        if tracks[0].playable || tracks[0].info.is_none() {
            panic!("UNVERIFIED: need a listed song without playback rights");
        }
        assert!(matches!(api.resolve(&DENIED.to_string()).await, Err(Error::Unplayable(_))));
    }

    #[tokio::test]
    #[ignore]
    async fn account_tiers() {
        let path = std::env::var_os(variable("CREDENTIALS"))
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .expect("UNVERIFIED: existing test session required");
        let mut api = Ncm::new().unwrap();
        let file = TestFile(path);
        let bytes = fs::read(&file.0).unwrap();
        assert!(
            serde_json::from_slice::<crate::session::Identity>(&bytes)
                .is_ok_and(|i| i.valid() && i.profile.is_some()),
            "UNVERIFIED: signed-in test session required"
        );
        api.restore(Box::new(file)).unwrap();
        match api.profile().await {
            Err(Error::SignInRequired) => panic!("UNVERIFIED: test session expired"),
            result => {
                result.unwrap();
            }
        }
        api.playlist(3778678).await.unwrap();
        let candidates: Vec<_> = api
            .observed
            .lock()
            .unwrap()
            .iter()
            .filter(|(ep, _, _)| ep.name == "song_detail")
            .flat_map(|(_, _, body)| body["privileges"].as_array().unwrap())
            .filter_map(|p| {
                Some((p["id"].as_u64()?, crate::catalog::quality(p["plLevel"].as_str()?)?))
            })
            .collect();
        for &level in NcmQuality::ALL {
            let &(id, _) = candidates
                .iter()
                .find(|(_, cap)| *cap >= level)
                .expect("UNVERIFIED: need an eligible account and chart track");
            verify_tier(&mut api, id, level).await;
        }
    }

    #[tokio::test]
    #[ignore]
    async fn regional_api() {
        let api = Ncm::new().unwrap();
        let mut regional = api.clone();
        regional.region = Some(crate::wire::region_ip());
        let id = SONGS[0];
        let tier = NcmQuality::Standard;
        let baseline = api.stream(api.epoch(), id, tier).await;
        let restricted = match baseline {
            Ok(_) => false,
            Err(Error::Unplayable(_)) => {
                let observed = api.observed.lock().unwrap();
                let item = &observed.last().unwrap().2["data"][0];
                assert!(
                    item["url"].is_null()
                        || item["code"] != 200
                        || !item["freeTrialInfo"].is_null()
                );
                true
            }
            Err(err) => panic!("baseline request failed: {err}"),
        };
        regional.stream(api.epoch(), id, tier).await.unwrap();
        if !restricted {
            panic!("UNVERIFIED: public track already available without region headers");
        }
    }

    #[tokio::test]
    #[ignore]
    async fn regional_cdn() {
        let api = Ncm::configured(config::NcmConfig { region_unblock: true, ..Default::default() })
            .unwrap();
        let (input, _) =
            audio(api.stream(api.epoch(), SONGS[0], NcmQuality::Standard).await.unwrap());
        let observed = api.observed.lock().unwrap().last().unwrap().2.clone();
        let original = observed["data"][0]["url"].as_str().unwrap();
        let host = |raw: &str| url::Url::parse(raw).ok().unwrap().host_str().unwrap().to_owned();
        if host(original) == host(&input.url) {
            panic!("UNVERIFIED: no numbered CDN host to rewrite");
        }
        read(&input, false).await;
    }

    #[tokio::test]
    #[ignore]
    async fn gain() {
        let api = Ncm::configured(config::NcmConfig {
            quality: NcmQuality::Standard,
            ..Default::default()
        })
        .unwrap();
        for id in SONGS {
            if api.ceiling(api.epoch(), id).await.unwrap().is_none() {
                panic!("UNVERIFIED: gain sample unavailable");
            }
            let (input, gain) = audio(api.resolve(&id.to_string()).await.unwrap());
            let bytes = read(&input, true).await;
            let mut ff = Command::new("ffmpeg")
                .args([
                    "-hide_banner",
                    "-nostats",
                    "-i",
                    "pipe:0",
                    "-af",
                    "ebur128=framelog=verbose",
                    "-f",
                    "null",
                    "-",
                ])
                .stdin(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("ffmpeg required");
            ff.stdin.take().unwrap().write_all(&bytes).unwrap();
            let out = ff.wait_with_output().unwrap();
            assert!(out.status.success());
            let log = String::from_utf8_lossy(&out.stderr);
            let integrated: f32 = log
                .lines()
                .find_map(|l| l.trim().strip_prefix("I:"))
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse()
                .unwrap();
            let db = gain.unwrap().db;
            writeln!(std::io::stderr(), "{id}: {integrated} LUFS, {db} dB").unwrap();
            assert!((integrated + db - TARGET_LUFS).abs() < TOLERANCE_DB);
        }
    }
}
