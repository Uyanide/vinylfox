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
const MIN_TRANSLATION_PERCENT: usize = 50;
const CLOUD_LYRIC_SAMPLES: usize = 5;
const PROBE_TITLES: &[&str] = &["Cloud LRC Probe", "cloud-lrc-probe", "cloud-lrc-probe.flac"];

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

// Only allowlisted public fields and synthetic lyric text can reach disk.
fn project(input: &Value, schema: &Value) -> Value {
    match (input, schema) {
        (Value::Null, _)
        | (Value::Number(_), Value::Number(_))
        | (Value::Bool(_), Value::Bool(_)) => input.clone(),
        (Value::String(s), Value::String(_))
            if !s.contains("//")
                && !s.contains(['?', '=', ';', '\\'])
                && !s.contains(char::is_control) =>
        {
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
        observed.iter().filter(|(ep, _, body)| *ep == "song_detail" && body["code"] == 200);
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
        api.capture = Some(|name, _, body| {
            if name != "song_detail" {
                return;
            }
            capture::<Details>(
                "song_detail.json",
                body,
                json!({
                    "code":0,"songs":[{"id":0,"name":"","ar":[{"name":""}],"al":{"name":""},"dt":0}],
                    "privileges":[{"id":0,"st":0,"pl":0,"plLevel":""}]
                }),
            );
        });
        let ids = [347230, 186016];
        let tracks = api.song_details(&ids).await.unwrap();
        verify_batches(&api, &ids, &tracks);
        // These catalogue samples have complete metadata even without playback rights.
        for track in tracks {
            let id = track.track.id;
            let info = track.info.expect("UNVERIFIED: sample song missing from catalogue");
            let present = |s: &str| !s.trim().is_empty();
            assert!(info.title.as_deref().is_some_and(present), "{id}: missing title");
            assert!(info.artists.iter().any(|a| present(a)), "{id}: missing artist");
            assert!(info.album.as_deref().is_some_and(present), "{id}: missing album");
            assert!(info.duration.is_some_and(|d| !d.is_zero()), "{id}: missing duration");
        }
    }

    #[tokio::test]
    #[ignore]
    async fn playlist() {
        let mut api = Ncm::new().unwrap();
        api.capture = Some(|name, _, body| {
            if name != "playlist_detail" {
                return;
            }
            capture::<PlaylistReply>(
                "playlist.json",
                body,
                json!({"code":0,"playlist":{"id":0,"trackIds":[{"id":0}]}}),
            );
        });
        let tracks = api.playlist(3778678).await.unwrap();
        let ids: Vec<_> = {
            let observed = api.observed.lock().unwrap();
            let (_, _, body) = observed
                .iter()
                .find(|(ep, _, v)| *ep == "playlist_detail" && v["code"] == 200)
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
    let stdout = std::io::stdout();
    if !std::env::args_os().any(|a| a == "--nocapture" || a == "--no-capture")
        || !stdout.is_terminal()
        || !std::io::stdin().is_terminal()
    {
        panic!("UNVERIFIED: interactive terminal with --nocapture required");
    }
    let file = TestFile::reserve(path.clone()).unwrap_or_else(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            panic!("UNVERIFIED: test credential path already exists, choose a new path");
        }
        panic!("cannot create test credential file");
    });
    let api = Ncm::new().unwrap();
    api.restore(Box::new(file)).unwrap();
    let mut login = api.act(AuthAction::Start);
    let mut shown = false;
    let mut notified = false;
    loop {
        tokio::select! {
            result = &mut login => {
                result.unwrap();
                break;
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(100)), if !notified => {
                if let Account::SigningIn(Prompt::Qr { modules, scanned, .. }) = api.account() {
                    if scanned {
                        writeln!(stdout.lock(), "Scanned. Confirm in the mobile app.").unwrap();
                        notified = true;
                    }
                    if shown {
                        continue;
                    }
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

async fn signed_in() -> Ncm {
    use provider::{Auth, Error};
    let path = std::env::var_os(variable("CREDENTIALS"))
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .expect("UNVERIFIED: existing test session required");
    let api = Ncm::new().unwrap();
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
    api
}

mod playback {
    use super::*;
    use crate::NcmQuality;
    use provider::{Error, HttpInput, Input, Playback, Provider, Source};
    use std::io::Write;
    use std::process::{Command, Stdio};

    const SONGS: [u64; 3] = [1973665667, 1842728629, 2163210456];
    const DENIED: u64 = 186016;
    const PREFIX: usize = 4096;
    const TARGET_LUFS: f32 = -18.0;
    const TOLERANCE_DB: f32 = 0.5;
    const MEDIA_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

    pub(super) fn audio(play: Playback) -> (HttpInput, Option<provider::Gain>) {
        let Playback::Engine(Source { input: Input::Http(input), gain, .. }) = play else {
            panic!("expected audio")
        };
        (input, gain.track)
    }

    pub(super) async fn read(input: &HttpInput, full: bool) -> Vec<u8> {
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
                || (bytes.starts_with(b"RIFF") && bytes[8..12] == *b"WAVE")
                || (bytes.starts_with(b"FORM") && matches!(&bytes[8..12], b"AIFF" | b"AIFC"))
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
        let mut api = signed_in().await;
        api.playlist(3778678).await.unwrap();
        let candidates: Vec<_> = api
            .observed
            .lock()
            .unwrap()
            .iter()
            .filter(|(ep, _, _)| *ep == "song_detail")
            .flat_map(|(_, _, body)| body["privileges"].as_array().into_iter().flatten())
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
        let id = std::env::var(variable("REGIONAL_SONG"))
            .map(|s| s.parse::<u64>().expect("expected a numeric regional song ID"))
            .unwrap_or(SONGS[0]);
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
        let api = Ncm::configured(crate::NcmConfig { region_unblock: true, ..Default::default() })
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
        let api = Ncm::configured(crate::NcmConfig {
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
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(&bytes).unwrap();
            std::io::Seek::rewind(&mut file).unwrap();
            let out = Command::new("ffmpeg")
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
                .stdin(Stdio::from(file))
                .output()
                .expect("ffmpeg required");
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

async fn translations(api: &Ncm) {
    use provider::{LyricAnswer, Lyrics};
    use std::io::Write;
    let mut samples = Vec::new();
    let mut word_timed = false;
    let desktop = api.listener().is_ok();
    for id in ["16435049", "16435051", "36841427", "35847388"] {
        let docs = match Lyrics::get(api, id).await.unwrap() {
            LyricAnswer::Documents(docs) => docs,
            LyricAnswer::Instrumental => Vec::new(),
        };
        if desktop {
            let observed = api.observed.lock().unwrap();
            let (_, _, body) = observed
                .iter()
                .find(|(name, params, body)| {
                    *name == "desktop_lyrics"
                        && params["id"] == id.parse::<u64>().unwrap()
                        && body["code"] == 200
                })
                .expect("desktop lyrics request failed");
            if let Some(yrc) = body["yrc"]["lyric"].as_str().filter(|s| !s.trim().is_empty()) {
                let enhanced = crate::media::enhanced_lrc(yrc).expect("invalid word timing");
                let doc = docs.iter().find(|d| d.original == enhanced).expect("word timing unused");
                let timeline = lrc::timeline(doc).unwrap();
                if let Some(translation) =
                    body["ytlrc"]["lyric"].as_str().filter(|s| lrc::parse(s, None).is_some())
                {
                    assert!(doc.translation.as_deref() == Some(translation));
                    assert!(timeline.groups().iter().any(|g| !g.translation.is_empty()));
                    word_timed |= timeline.groups().iter().any(|g| {
                        if g.translation.is_empty() {
                            return false;
                        }
                        let at = std::time::Duration::from_millis(g.at as u64);
                        let cursor = timeline.cursor(Some(at), 0).unwrap();
                        g.lines
                            .iter()
                            .enumerate()
                            .any(|(i, line)| (1..line.len()).contains(&g.highlighted(i, cursor)))
                    });
                }
            }
        }
        let mut lines = 0;
        let mut aligned = 0;
        for doc in docs {
            let Some(translated) = doc.translation.as_deref().and_then(|s| lrc::parse(s, None))
            else {
                continue;
            };
            let original = lrc::timeline(&doc).unwrap();
            lines += translated.groups().iter().filter(|g| !g.lines.is_empty()).count();
            aligned += original.groups().iter().filter(|g| !g.translation.is_empty()).count();
        }
        writeln!(std::io::stderr(), "{id}: {aligned}/{lines} translation groups displayed")
            .unwrap();
        if lines > 0 {
            samples.push((id, aligned, lines));
        }
    }
    for (id, aligned, _) in &samples {
        assert!(*aligned > 0, "{id}: translation did not align");
    }
    if desktop && !word_timed {
        panic!("UNVERIFIED: need word timing with a synchronized desktop translation");
    }
    if samples.is_empty() {
        panic!("UNVERIFIED: translated sample required")
    }
    if samples.iter().any(|(_, aligned, lines)| aligned * 100 < lines * MIN_TRANSLATION_PERCENT) {
        panic!("UNVERIFIED: most translation groups missing from a sample")
    }
}

mod content {
    use super::*;
    use provider::{Browse, Collection, Content, Search, SearchItems, SearchKind};

    const QUERY: &str = "Adele";
    const PAGE_SIZE: usize = 30;

    fn search_sample(name: &str, params: &Value, body: &Value) {
        use crate::content::{CollectionSongs, Results};
        match name {
            "search" if params["type"] == 1 && params["offset"] == 0 => {
                capture::<Results<crate::catalog::Song>>(
                    "search.json",
                    body,
                    json!({
                        "code":0, "result":{"songCount":0, "songs":[
                            {"id":0,"name":"","ar":[{"name":""}],"al":{"name":""},"dt":0}
                        ]}
                    }),
                );
            }
            "album" | "artist" => capture::<CollectionSongs>(
                &format!("{name}.json"),
                body,
                json!({"code":0,"songs":[{"id":0}]}),
            ),
            _ => {}
        }
    }

    fn browse_sample(name: &str, params: &Value, body: &Value) {
        use crate::content::browse::{Charts, NewAlbums, NewSongs, Recommendations};
        let file = format!("{name}.json");
        match name {
            "new_songs" => capture::<NewSongs>(&file, body, json!({"code":0,"data":[{"id":0}]})),
            "new_albums" if params["offset"] == 0 => capture::<NewAlbums>(
                &file,
                body,
                json!({
                    "code":0,"total":0,"albums":[{"id":0,"name":"","size":0,
                        "artist":{"name":""},"artists":[{"name":""}]}]
                }),
            ),
            "recommended" | "charts" => {
                let key = if name == "charts" { "list" } else { "result" };
                let mut public = body.clone();
                if let Some(lists) = public[key].as_array_mut() {
                    for list in lists {
                        if let Some(fields) = list.as_object_mut() {
                            fields.remove("creator");
                        }
                    }
                }
                let schema = json!({"code":0,key:[
                    {"id":0,"name":"","trackCount":0,"trackcount":0}
                ]});
                if name == "charts" {
                    capture::<Charts>(&file, &public, schema);
                } else {
                    capture::<Recommendations>(&file, &public, schema);
                }
            }
            _ => {}
        }
    }

    fn lyric_sample(name: &str, params: &Value, body: &Value) {
        if name != "lyrics" || params["id"] != 16435049 {
            return;
        }
        let mut sample = body.clone();
        let mut schema = json!({"code":0,"nolyric":false});
        for key in ["lrc", "yrc", "ytlrc", "tlyric"] {
            schema[key] = json!({"lyric":""});
            if sample[key]["lyric"].is_string() {
                sample[key]["lyric"] = json!("[00:01]sample");
            }
        }
        capture::<crate::media::Reply>("lyrics.json", &sample, schema);
    }

    #[tokio::test]
    #[ignore]
    async fn lyrics() {
        use provider::{LyricAnswer, LyricsSearch, TrackInfo};
        let mut api = Ncm::new().unwrap();
        api.capture = Some(lyric_sample);
        translations(&api).await;
        let info = TrackInfo {
            title: Some("Hello".into()),
            artists: vec!["Adele".into()],
            ..Default::default()
        };
        let hits = api.lookup(&info).await.unwrap();
        let hit = hits.first().expect("UNVERIFIED: sample lyric candidate required");
        let answer = api.fetch(&hit.id).await.unwrap();
        assert!(matches!(answer, LyricAnswer::Documents(v)
            if v.iter().any(|d| lrc::timeline(d).is_some())));
    }

    #[tokio::test]
    #[ignore]
    async fn artwork() {
        use provider::{Artwork, ArtworkSource};
        let api = Ncm::new().unwrap();
        let Some(ArtworkSource::Url(url)) = Artwork::get(&api, "16435049", 320).await.unwrap()
        else {
            panic!("UNVERIFIED: public artwork required")
        };
        assert!(url.contains("param=320y320"));
        let response =
            api.http.get(url).send().await.unwrap_or_else(|_| panic!("picture download failed"));
        assert!(response.status().is_success());
        assert!(response.headers()["content-type"].to_str().unwrap().starts_with("image/"));
        let bytes = response.bytes().await.unwrap_or_else(|_| panic!("incomplete picture"));
        let image = image::load_from_memory(&bytes).unwrap();
        assert_eq!((image.width(), image.height()), (320, 320));
    }

    async fn opens(api: &Ncm, collection: Collection) {
        let tracks = Search::tracks(api, &collection).await.unwrap();
        assert!(tracks.iter().any(|t| t.info.is_some()), "collection has no metadata");
    }

    fn result_ids(items: &SearchItems) -> Vec<&str> {
        match items {
            SearchItems::Tracks(v) => v.iter().map(|t| t.track.id.as_str()).collect(),
            SearchItems::Albums(v) => v.iter().map(|a| a.id.as_str()).collect(),
            SearchItems::Artists(v) => v.iter().map(|a| a.id.as_str()).collect(),
            SearchItems::Playlists(v) => v.iter().map(|p| p.id.as_str()).collect(),
        }
    }

    #[tokio::test]
    #[ignore]
    async fn search() {
        let mut api = Ncm::new().unwrap();
        api.capture = Some(search_sample);
        let artist = |name: &String| name.trim().eq_ignore_ascii_case(QUERY);
        let query = QUERY.to_ascii_lowercase();
        for kind in
            [SearchKind::Tracks, SearchKind::Albums, SearchKind::Artists, SearchKind::Playlists]
        {
            assert!(api.kinds().contains(&kind), "missing search kind: {kind:?}");
            let page = api.page(QUERY, kind, 0, PAGE_SIZE).await.unwrap();
            assert_eq!(page.items.kind(), kind);
            let ids = result_ids(&page.items);
            assert!(!ids.is_empty(), "UNVERIFIED: no {kind:?} for {QUERY}");
            let relevant = match &page.items {
                SearchItems::Tracks(v) => v
                    .iter()
                    .filter_map(|t| t.info.as_ref())
                    .any(|info| info.artists.iter().any(artist)),
                SearchItems::Albums(v) => v.iter().any(|a| a.artists.iter().any(artist)),
                SearchItems::Artists(v) => v.iter().any(|a| artist(&a.name)),
                SearchItems::Playlists(v) => {
                    v.iter().any(|p| p.name.to_ascii_lowercase().contains(&query))
                }
            };
            assert!(relevant, "{kind:?}: no relevant result for {QUERY}");
            assert!(page.total >= ids.len(), "{kind:?}: total smaller than first page");
            // Probe even when a missing count makes the first page look complete.
            let next = api.page(QUERY, kind, ids.len(), PAGE_SIZE).await.unwrap();
            assert_eq!(next.items.kind(), kind);
            let more = result_ids(&next.items);
            if page.more {
                assert!(
                    more.iter().any(|id| !ids.contains(id)),
                    "{kind:?}: continuation returned no new IDs"
                );
            } else {
                assert!(more.is_empty(), "{kind:?}: results beyond reported total");
            }
            let list = match page.items {
                SearchItems::Tracks(v) => {
                    assert!(v[0].info.is_some());
                    continue;
                }
                SearchItems::Albums(v) => Collection::Album(v[0].id.clone()),
                SearchItems::Artists(v) => Collection::ArtistHotTracks(v[0].id.clone()),
                SearchItems::Playlists(v) => Collection::Playlist(v[0].id.clone()),
            };
            opens(&api, list).await;
        }
    }

    #[tokio::test]
    #[ignore]
    async fn browse() {
        let mut api = Ncm::new().unwrap();
        api.capture = Some(browse_sample);
        for id in ["recommended", "charts", "songs", "albums"] {
            let page = api.section(id).await.unwrap();
            let missing = "UNVERIFIED: public collection required";
            match page.items {
                Content::Tracks(t) => assert!(t.iter().any(|t| t.info.is_some())),
                Content::Playlists(v) => {
                    opens(&api, Collection::Playlist(v.first().expect(missing).id.clone())).await
                }
                Content::Albums(v) => {
                    opens(&api, Collection::Album(v.first().expect(missing).id.clone())).await;
                    if let Some(next) = page.next {
                        assert!(
                            matches!(api.section(&next).await.unwrap().items, Content::Albums(a)
                                if !a.is_empty() && a[0].id != v[0].id)
                        );
                    }
                }
                _ => panic!("unexpected section kind"),
            }
        }
    }
}

async fn uploads(api: &Ncm) -> Vec<SearchTrack> {
    use provider::{Collection, Library};
    let lists = api.collections().await.unwrap();
    let drive = lists.iter().find(|l| matches!(l.collection, Collection::Custom(_))).unwrap();
    let songs = Library::tracks(api, &drive.collection).await.unwrap();
    assert!(!songs.is_empty(), "UNVERIFIED: test upload required");
    songs
}

fn probe_positions<'a>(titles: impl Iterator<Item = Option<&'a str>>) -> Vec<usize> {
    titles
        .enumerate()
        .filter_map(|(i, title)| {
            let title = title?.trim();
            PROBE_TITLES.iter().any(|name| title.eq_ignore_ascii_case(name)).then_some(i + 1)
        })
        .collect()
}

#[test]
fn cloud_probe_keeps_positions_across_untitled_uploads() {
    let titles = [None, Some("other"), Some("Cloud LRC Probe"), Some("cloud-lrc-probe.flac")];
    assert_eq!(probe_positions(titles.into_iter()), [3, 4]);
}

#[tokio::test]
#[ignore]
async fn cloud_lyrics() {
    use std::io::Write;
    let api = signed_in().await;
    let songs = uploads(&api).await;
    let position_key = variable("CLOUD_POSITION");
    let samples = match std::env::var_os(&position_key) {
        Some(value) if value == "probe" => {
            let positions =
                probe_positions(songs.iter().map(|song| song.info.as_ref()?.title.as_deref()));
            match positions.as_slice() {
                [] => panic!("UNVERIFIED: Cloud LRC Probe not found in the cloud list"),
                &[position] => {
                    writeln!(std::io::stderr(), "Cloud LRC Probe: position {position}").unwrap();
                    &songs[position - 1..position]
                }
                _ => panic!(
                    "UNVERIFIED: multiple probe uploads at positions {positions:?}, choose one with {position_key}"
                ),
            }
        }
        Some(value) => {
            let index = value
                .to_str()
                .and_then(|s| s.parse::<usize>().ok())
                .and_then(|n| n.checked_sub(1))
                .filter(|&i| i < songs.len())
                .expect("UNVERIFIED: choose a one-based position in the cloud list");
            &songs[index..=index]
        }
        None => &songs[..songs.len().min(CLOUD_LYRIC_SAMPLES)],
    };
    verify_cloud_lyrics(&api, samples.iter().map(|song| song.track.id.as_str())).await;
}

pub(super) async fn verify_cloud_lyrics<'a>(api: &Ncm, tracks: impl Iterator<Item = &'a str>) {
    use provider::{LyricAnswer, Lyrics};
    let (epoch, uid) = api.listener().unwrap();
    let mut empty = 0;
    let mut unusable = 0;
    for track in tracks {
        let id = crate::content::song_id(track).unwrap();
        let raw = api.embedded_lrc(epoch, uid, id).await.unwrap();
        let Some(embedded) = raw.filter(|s| !s.trim().is_empty()) else {
            empty += 1;
            continue;
        };
        if lrc::parse(&embedded, None).is_none() {
            unusable += 1;
            continue;
        }
        let answer = Lyrics::get(api, track).await.unwrap();
        assert!(
            matches!(answer, LyricAnswer::Documents(v)
            if v.iter().any(|doc| doc.original == embedded && lrc::timeline(doc).is_some())),
            "player did not return the synchronized cloud lyrics"
        );
        return;
    }
    panic!(
        "UNVERIFIED: no synchronized cloud lyrics ({empty} missing or blank, {unusable} without a usable timeline)"
    );
}

mod authenticated {
    use super::*;
    use provider::{Browse, Collection, Content, Library, Provider};

    #[tokio::test]
    #[ignore]
    async fn library() {
        let api = signed_in().await;
        let lists = api.collections().await.unwrap();
        let liked = lists.iter().find(|l| l.liked).expect("missing liked playlist");
        assert!(matches!(liked.collection, Collection::Playlist(_)));
        Library::tracks(&api, &liked.collection).await.unwrap();
        for list in [
            lists.iter().find(|l| !l.liked && matches!(l.collection, Collection::Playlist(_))),
            lists.iter().find(|l| matches!(l.collection, Collection::Album(_))),
        ] {
            let list = list.expect("UNVERIFIED: account needs a playlist and a saved album");
            let songs = Library::tracks(&api, &list.collection).await.unwrap();
            assert!(list.count.unwrap_or_default() == 0 || !songs.is_empty());
        }
    }

    #[tokio::test]
    #[ignore]
    async fn cloud() {
        let api = signed_in().await;
        let songs = uploads(&api).await;
        let (input, _) = playback::audio(api.resolve(&songs[0].track.id).await.unwrap());
        playback::read(&input, false).await;
    }

    #[tokio::test]
    #[ignore]
    async fn browse() {
        let api = signed_in().await;
        for id in ["daily", "personal"] {
            match api.section(id).await.unwrap().items {
                Content::Tracks(v) if !v.is_empty() => assert!(v.iter().any(|t| t.info.is_some())),
                Content::Playlists(v) if !v.is_empty() => {
                    Browse::tracks(&api, &Collection::Playlist(v[0].id.clone())).await.unwrap();
                }
                Content::Tracks(_) | Content::Playlists(_) => {
                    panic!("UNVERIFIED: recommendations required")
                }
                _ => panic!("unexpected personal section"),
            }
        }
    }

    #[tokio::test]
    #[ignore]
    async fn lyrics() {
        let api = signed_in().await;
        translations(&api).await;
    }
}

#[tokio::test]
#[ignore]
async fn stations() {
    use provider::{Error, Stations};
    let api = signed_in().await;
    for &(id, _) in crate::strings::MODES {
        let mut first = Vec::new();
        for _ in 0..2 {
            let songs = match api.batch(id, first.last()).await {
                Err(Error::PersonalizationDisabled) => panic!("UNVERIFIED: enable personalization"),
                other => other.unwrap(),
            };
            if songs.is_empty() {
                panic!("UNVERIFIED: station recommendations required")
            }
            assert!(
                songs.iter().any(|s| s.info.is_some() && !first.contains(&s.track)),
                "no fresh station tracks"
            );
            first.extend(songs.into_iter().map(|s| s.track));
        }
    }
}

#[tokio::test]
#[ignore]
async fn stations_heart_continuation() {
    use crate::{Endpoint, Transport};
    use provider::{Collection, Library};
    const HEART: Endpoint = Endpoint {
        transport: Transport::Eapi,
        ..Endpoint::personal("heart", "/api/playmode/intelligence/list")
    };
    let api = signed_in().await;
    let (epoch, _) = api.listener().unwrap();
    let lists = api.collections().await.unwrap();
    let liked = lists.iter().find(|l| l.liked).expect("missing liked playlist");
    let Collection::Playlist(playlist) = &liked.collection else { panic!("expected playlist") };
    let tracks = Library::tracks(&api, &liked.collection).await.unwrap();
    let seed = &tracks.first().expect("UNVERIFIED: liked song required").track.id;
    let seed = seed.parse::<u64>().unwrap();
    let playlist = playlist.parse::<u64>().unwrap();
    let mut cursor = seed;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..2 {
        let params = json!({
            "songId":cursor,"startMusicId":seed,
            "playlistId":playlist,"type":"fromPlayOne","count":1
        });
        let reply: Value = api.request(epoch, HEART, params).await.unwrap();
        let data = reply["data"].as_array().expect("expected heart recommendations");
        let mut fresh = Vec::new();
        for row in data {
            if !row["songInfo"].is_null() {
                cursor = row["songInfo"]["id"].as_u64().expect("missing heart song ID");
                if seen.insert(cursor) {
                    fresh.push(cursor)
                }
            }
        }
        if data.is_empty() {
            panic!("UNVERIFIED: heart recommendations required")
        }
        assert!(!fresh.is_empty(), "heart cursor returned no new songs");
        assert!(api.details(epoch, &fresh).await.unwrap().iter().any(|s| s.info.is_some()));
    }
}
