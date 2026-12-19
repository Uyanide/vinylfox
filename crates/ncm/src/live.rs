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
                    "privileges":[{"id":0,"st":0,"pl":0}]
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
