use std::collections::HashMap;
use std::time::Duration;

use provider::{Error, SearchTrack, TrackInfo, TrackRef};
use serde::Deserialize;
use serde_json::json;

use crate::{Endpoint, ID, Ncm, Transport};

pub(super) const PRIVATE_RADAR: u64 = 3136952023;
const BATCH: usize = 400;
pub(super) const DETAIL: Endpoint = Endpoint {
    name: "song_detail",
    path: "/api/v3/song/detail",
    transport: Transport::Eapi,
    account: false,
    action: false,
};
const PLAYLIST: Endpoint = Endpoint {
    name: "playlist_detail",
    path: "/api/v6/playlist/detail",
    transport: Transport::Api,
    account: false,
    action: false,
};

#[derive(Deserialize, PartialEq)]
pub(super) struct PlaylistReply {
    pub playlist: Playlist,
}
#[derive(Deserialize, PartialEq)]
pub(super) struct Playlist {
    pub id: u64,
    #[serde(rename = "trackIds")]
    pub ids: Vec<Id>,
}
#[derive(Deserialize, PartialEq)]
pub(super) struct Id {
    pub id: u64,
}
#[derive(Deserialize, PartialEq)]
pub(super) struct Details {
    pub songs: Vec<Song>,
    #[serde(default)]
    privileges: Vec<Privilege>,
}
#[derive(Deserialize, PartialEq)]
pub(super) struct Song {
    pub id: u64,
    pub name: String,
    ar: Vec<Name>,
    al: Name,
    dt: u64,
}
#[derive(Deserialize, PartialEq)]
struct Name {
    name: Option<String>,
}
#[derive(Deserialize, PartialEq)]
struct Privilege {
    id: u64,
    st: i64,
    pl: i64,
    #[serde(rename = "plLevel")]
    level: Option<String>,
}

pub(super) fn quality(level: &str) -> Option<config::NcmQuality> {
    // Enhanced mixes are candidates for the highest ordinary tier. The player
    // response still determines which tier was actually delivered.
    if matches!(level, "jymaster" | "sky" | "jyeffect" | "vivid") {
        return Some(config::NcmQuality::Hires);
    }
    config::NcmQuality::ALL.iter().copied().find(|q| q.as_str() == level)
}

impl Ncm {
    pub(super) async fn ceiling(
        &self,
        epoch: u64,
        id: u64,
    ) -> Result<Option<config::NcmQuality>, Error> {
        #[derive(Deserialize)]
        struct Rights {
            privileges: Option<Vec<Privilege>>,
        }
        let reply: Rights =
            self.request(epoch, DETAIL, json!({"c":json!([{"id":id}]).to_string()})).await?;
        // A cloud upload can be absent from the public catalogue.
        Ok(reply
            .privileges
            .into_iter()
            .flatten()
            .find(|p| p.id == id)
            .and_then(|p| quality(p.level.as_deref()?)))
    }

    pub async fn song_details(&self, ids: &[u64]) -> Result<Vec<SearchTrack>, Error> {
        self.details(self.epoch(), ids).await
    }

    pub async fn playlist(&self, id: u64) -> Result<Vec<SearchTrack>, Error> {
        let personal = id == PRIVATE_RADAR;
        let epoch = if personal {
            // The public ID also serves an anonymous playlist on expired cookies.
            let (epoch, uid) = self.listener()?;
            if self.profile().await?.id != uid {
                return Err(Error::Other("unexpected account".into()));
            }
            epoch
        } else {
            self.epoch()
        };
        // n limits the embedded songs. Only trackIds defines membership and order.
        let reply: PlaylistReply = self
            .request(epoch, Endpoint { account: personal, ..PLAYLIST }, json!({"id":id,"n":1}))
            .await?;
        if reply.playlist.id != id {
            return Err(Error::Other("unexpected playlist".into()));
        }
        let ids: Vec<_> = reply.playlist.ids.iter().map(|t| t.id).collect();
        self.details(epoch, &ids).await
    }

    pub(super) async fn details(&self, epoch: u64, ids: &[u64]) -> Result<Vec<SearchTrack>, Error> {
        let mut tracks = Vec::with_capacity(ids.len());
        for batch in ids.chunks(BATCH) {
            let c: Vec<_> = batch.iter().map(|id| json!({"id":id})).collect();
            let reply: Details =
                self.request(epoch, DETAIL, json!({"c":json!(c).to_string()})).await?;
            let rights: HashMap<_, _> =
                reply.privileges.into_iter().map(|p| (p.id, p.st >= 0 && p.pl > 0)).collect();
            let songs: HashMap<_, _> = reply
                .songs
                .into_iter()
                .map(|s| {
                    (
                        s.id,
                        TrackInfo {
                            title: Some(s.name),
                            artists: s.ar.into_iter().filter_map(|a| a.name).collect(),
                            album: s.al.name,
                            duration: Some(Duration::from_millis(s.dt)),
                        },
                    )
                })
                .collect();
            tracks.extend(batch.iter().map(|id| SearchTrack {
                track: TrackRef { provider: ID.into(), id: id.to_string() },
                playable: songs.contains_key(id) && rights.get(id).copied().unwrap_or(true),
                info: songs.get(id).cloned(),
            }));
        }
        Ok(tracks)
    }
}
