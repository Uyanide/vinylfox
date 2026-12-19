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

fn capture<T: DeserializeOwned + PartialEq>(name: &str, body: &Value, schema: Value) {
    let prefix = env!("CARGO_PKG_NAME").replace('-', "_").to_ascii_uppercase();
    let Some(dir) = std::env::var_os(format!("{prefix}_CAPTURE")).filter(|p| !p.is_empty()) else {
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
        let mut api = Ncm::new(None).unwrap();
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
        let mut api = Ncm::new(None).unwrap();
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
