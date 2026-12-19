use std::time::Duration;

use provider::{
    BoxFuture, Collection, Error, Library, SavedCollection, SearchTrack, TrackInfo, TrackRef,
};
use serde::Deserialize;
use serde_json::json;

use super::{CLOUD, CLOUD_PREFIX, invalid};
use crate::{Endpoint, ID, Ncm, catalog::Name, strings};

const PAGE: usize = 200;
const LIKED: i64 = 5;
const LISTS: Endpoint = Endpoint::personal("playlists", "/api/user/playlist");
const SAVED: Endpoint = Endpoint::personal("saved_albums", "/api/album/sublist");
const DRIVE: Endpoint = Endpoint::personal("cloud", "/api/v1/cloud/get");

// These endpoints may return a short page with a continuation. Stop if the
// server ignores the offset rather than appending the same page indefinitely.
#[derive(Default)]
struct Pages {
    offset: usize,
    starts: std::collections::HashSet<u64>,
}

impl Pages {
    fn advance(&mut self, first: Option<u64>, len: usize, more: bool) -> Result<(), Error> {
        if let Some(id) = first {
            if !self.starts.insert(id) {
                return Err(invalid());
            }
        } else if more {
            return Err(invalid());
        }
        self.offset += len;
        Ok(())
    }
}

#[derive(Deserialize)]
struct SavedPlaylist {
    id: u64,
    name: String,
    creator: Option<Owner>,
    #[serde(rename = "trackCount", alias = "trackcount")]
    track_count: Option<usize>,
    #[serde(rename = "specialType")]
    special_type: Option<i64>,
}
#[derive(Deserialize)]
struct Owner {
    #[serde(rename = "userId")]
    id: Option<u64>,
}
#[derive(Deserialize)]
struct SavedAlbum {
    id: u64,
    name: String,
    size: Option<usize>,
}
#[derive(Deserialize)]
struct UserPlaylists {
    #[serde(deserialize_with = "crate::nullable_list")]
    playlist: Vec<SavedPlaylist>,
    more: bool,
}
#[derive(Deserialize)]
struct SavedAlbums {
    #[serde(deserialize_with = "crate::nullable_list")]
    data: Vec<SavedAlbum>,
    #[serde(alias = "hasMore")]
    more: Option<bool>,
    count: Option<usize>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloudPage {
    #[serde(deserialize_with = "crate::nullable_list")]
    data: Vec<CloudUpload>,
    has_more: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloudUpload {
    song_id: u64,
    song_name: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    simple_song: Option<CloudSong>,
}
#[derive(Deserialize, Default)]
struct CloudSong {
    name: Option<String>,
    ar: Option<Vec<Name>>,
    al: Option<Name>,
    dt: Option<u64>,
    privilege: Option<CloudRights>,
}
#[derive(Deserialize)]
struct CloudRights {
    st: i64,
    pl: i64,
}

impl From<CloudUpload> for SearchTrack {
    fn from(u: CloudUpload) -> Self {
        let s = u.simple_song.unwrap_or_default();
        let artists =
            s.ar.unwrap_or_default().into_iter().filter_map(Name::text).collect::<Vec<_>>();
        Self {
            track: TrackRef { provider: ID.into(), id: format!("{CLOUD_PREFIX}{}", u.song_id) },
            playable: s.privilege.is_none_or(|p| p.st >= 0 && p.pl > 0),
            info: Some(TrackInfo {
                title: u
                    .song_name
                    .filter(|s| !s.trim().is_empty())
                    .or(s.name.filter(|s| !s.trim().is_empty())),
                artists: if artists.is_empty() {
                    u.artist.filter(|a| !a.trim().is_empty()).into_iter().collect()
                } else {
                    artists
                },
                album: s
                    .al
                    .and_then(Name::text)
                    .or_else(|| u.album.filter(|a| !a.trim().is_empty())),
                duration: s.dt.map(Duration::from_millis),
            }),
        }
    }
}

impl Ncm {
    pub(super) async fn cloud(&self) -> Result<Vec<SearchTrack>, Error> {
        let (epoch, _) = self.listener()?;
        let mut tracks = Vec::new();
        let mut pages = Pages::default();
        loop {
            let page: CloudPage =
                self.request(epoch, DRIVE, json!({"offset":pages.offset,"limit":PAGE})).await?;
            pages.advance(page.data.first().map(|u| u.song_id), page.data.len(), page.has_more)?;
            tracks.extend(page.data.into_iter().map(SearchTrack::from));
            if !page.has_more {
                return Ok(tracks);
            }
        }
    }
}

impl Library for Ncm {
    fn collections(&self) -> BoxFuture<'_, Result<Vec<SavedCollection>, Error>> {
        Box::pin(async move {
            let (epoch, uid) = self.listener()?;
            let mut lists = Vec::new();
            let mut pages = Pages::default();
            loop {
                let page: UserPlaylists = self
                    .request(epoch, LISTS, json!({"uid":uid,"limit":PAGE,"offset":pages.offset}))
                    .await?;
                pages.advance(
                    page.playlist.first().map(|p| p.id),
                    page.playlist.len(),
                    page.more,
                )?;
                lists.extend(page.playlist.into_iter().map(|p| SavedCollection {
                    collection: Collection::Playlist(p.id.to_string()),
                    name: p.name,
                    count: p.track_count,
                    liked: p.special_type == Some(LIKED)
                        && p.creator.and_then(|c| c.id).is_none_or(|id| id == uid),
                }));
                if !page.more {
                    break;
                }
            }
            lists.push(SavedCollection {
                collection: Collection::Custom(CLOUD.into()),
                name: strings::CLOUD.into(),
                count: None,
                liked: false,
            });
            let mut pages = Pages::default();
            loop {
                let page: SavedAlbums = self
                    .request(epoch, SAVED, json!({"limit":PAGE,"offset":pages.offset,"total":true}))
                    .await?;
                let len = page.data.len();
                let more = page
                    .more
                    .unwrap_or_else(|| page.count.is_some_and(|count| pages.offset + len < count));
                pages.advance(page.data.first().map(|a| a.id), len, more)?;
                lists.extend(page.data.into_iter().map(|a| SavedCollection {
                    collection: Collection::Album(a.id.to_string()),
                    name: a.name,
                    count: a.size,
                    liked: false,
                }));
                if !more {
                    break;
                }
            }
            Ok(lists)
        })
    }
    fn tracks<'a>(
        &'a self,
        list: &'a Collection,
    ) -> BoxFuture<'a, Result<Vec<SearchTrack>, Error>> {
        Box::pin(async move {
            self.listener()?;
            self.open(list).await
        })
    }
}
