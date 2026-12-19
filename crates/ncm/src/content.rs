use std::time::Duration;

use provider::{
    Album, Artist, BoxFuture, Browse, Collection, Content, Error, Library, Link, Playlist,
    SavedCollection, Search, SearchItems, SearchKind, SearchPage, SearchTrack, Section,
    SectionPage, Stations, TrackInfo, TrackRef,
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    Endpoint, ID, Ncm, Transport,
    catalog::{Id, Name, PRIVATE_RADAR},
    strings,
};

const PAGE: usize = 200;
const NEW_ALBUMS: usize = 30;
const RECOMMENDATIONS: usize = 24;
const RADIO_BATCH: usize = 3;
const LIKED: i64 = 5;
const DISABLED: u8 = 2;
const CLOUD: &str = "cloud";
// An upload can carry embedded lyrics even when its song ID also has a catalogue entry.
pub(super) const CLOUD_PREFIX: &str = "cloud:";
pub(super) const SEARCH: Endpoint = Endpoint::web("search", "/api/cloudsearch/pc");
const ARTIST: Endpoint = Endpoint::web("artist", "/api/artist/top/song");
const LISTS: Endpoint = Endpoint::personal("playlists", "/api/user/playlist");
const SAVED: Endpoint = Endpoint::personal("saved_albums", "/api/album/sublist");
const DRIVE: Endpoint = Endpoint::personal("cloud", "/api/v1/cloud/get");
const DAILY: Endpoint = Endpoint::personal("daily", "/api/v3/discovery/recommend/songs");
const PERSONAL: Endpoint = Endpoint::personal("personal", "/api/v1/discovery/recommend/resource");
const RECOMMENDED: Endpoint = Endpoint::web("recommended", "/api/personalized/playlist");
const CHARTS: Endpoint = Endpoint::web("charts", "/api/toplist/detail");
const SONGS: Endpoint = Endpoint::web("new_songs", "/api/v1/discovery/new/songs");
const ALBUMS: Endpoint = Endpoint::web("new_albums", "/api/album/new");
const RADIO: Endpoint =
    Endpoint { transport: Transport::Eapi, ..Endpoint::personal("radio", "/api/v1/radio/get") };
const SETTINGS: Endpoint = Endpoint::personal("settings", "/api/user/setting");

fn invalid() -> Error {
    Error::Other("unexpected collection response".into())
}

fn number(value: &str) -> Result<u64, Error> {
    value.parse().map_err(|_| Error::Unplayable("invalid id".into()))
}

pub(super) fn song_id(track: &str) -> Result<u64, Error> {
    number(track.strip_prefix(CLOUD_PREFIX).unwrap_or(track))
}

#[derive(Deserialize, PartialEq)]
struct Record {
    id: u64,
    name: String,
    artists: Option<Vec<Name>>,
    artist: Option<Name>,
    size: Option<usize>,
}
impl From<Record> for Album {
    fn from(r: Record) -> Self {
        let artists =
            r.artists.filter(|a| !a.is_empty()).unwrap_or_else(|| r.artist.into_iter().collect());
        Self {
            id: r.id.to_string(),
            name: r.name,
            artists: artists.into_iter().filter_map(Name::text).collect(),
        }
    }
}
#[derive(Deserialize, PartialEq)]
struct Creator {
    nickname: Option<String>,
    #[serde(rename = "userId")]
    id: Option<u64>,
}
#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct List {
    id: u64,
    name: String,
    creator: Option<Creator>,
    #[serde(alias = "trackcount")]
    track_count: Option<usize>,
    special_type: Option<i64>,
}
impl From<List> for Playlist {
    fn from(l: List) -> Self {
        Self {
            id: l.id.to_string(),
            name: l.name,
            creator: l.creator.and_then(|c| c.nickname).unwrap_or_default(),
            track_count: l.track_count.unwrap_or_default(),
        }
    }
}
#[derive(Deserialize, PartialEq)]
pub(super) struct Results<T = Id> {
    pub result: Hits<T>,
}
#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Hits<T> {
    pub songs: Option<Vec<T>>,
    song_count: Option<usize>,
    albums: Option<Vec<Record>>,
    album_count: Option<usize>,
    artists: Option<Vec<Record>>,
    artist_count: Option<usize>,
    playlists: Option<Vec<List>>,
    playlist_count: Option<usize>,
}
#[derive(Deserialize, PartialEq)]
pub(super) struct Songs {
    #[serde(alias = "data", alias = "dailySongs", deserialize_with = "crate::nullable_list")]
    songs: Vec<Id>,
}

impl Ncm {
    pub(super) fn listener(&self) -> Result<(u64, u64), Error> {
        let s = self.session.lock().unwrap();
        Ok((s.epoch, s.identity.profile.as_ref().ok_or(Error::SignInRequired)?.id))
    }

    async fn listed(&self, epoch: u64, songs: Vec<Id>) -> Result<Vec<SearchTrack>, Error> {
        self.details(epoch, &songs.into_iter().map(|s| s.id).collect::<Vec<_>>()).await
    }

    async fn open(&self, list: &Collection) -> Result<Vec<SearchTrack>, Error> {
        let epoch = self.epoch();
        let reply: Songs = match list {
            Collection::Playlist(id) => return self.playlist(number(id)?).await,
            Collection::Album(id) => {
                let path = format!("/api/v1/album/{}", number(id)?);
                self.request(epoch, Endpoint::web("album", &path), json!({})).await?
            }
            Collection::ArtistHotTracks(id) => {
                self.request(epoch, ARTIST, json!({"id":number(id)?})).await?
            }
            Collection::Custom(id) if id == CLOUD => return self.cloud().await,
            _ => return Err(invalid()),
        };
        self.listed(epoch, reply.songs).await
    }
}

impl Search for Ncm {
    fn kinds(&self) -> &[SearchKind] {
        &[SearchKind::Tracks, SearchKind::Albums, SearchKind::Artists, SearchKind::Playlists]
    }
    fn page<'a>(
        &'a self,
        query: &'a str,
        kind: SearchKind,
        offset: usize,
        limit: usize,
    ) -> BoxFuture<'a, Result<SearchPage, Error>> {
        Box::pin(async move {
            let epoch = self.epoch();
            let ty = match kind {
                SearchKind::Tracks => 1,
                SearchKind::Albums => 10,
                SearchKind::Artists => 100,
                SearchKind::Playlists => 1000,
            };
            let reply: Results = self
                .request(
                    epoch,
                    SEARCH,
                    json!({"s":query.trim(),"type":ty,"offset":offset,"limit":limit,"total":true}),
                )
                .await?;
            let h = reply.result;
            let (items, total, len) = match kind {
                SearchKind::Tracks => {
                    let songs = h.songs.unwrap_or_default();
                    let len = songs.len();
                    (SearchItems::Tracks(self.listed(epoch, songs).await?), h.song_count, len)
                }
                SearchKind::Albums => {
                    let rows = h.albums.unwrap_or_default();
                    let len = rows.len();
                    (
                        SearchItems::Albums(rows.into_iter().map(Into::into).collect()),
                        h.album_count,
                        len,
                    )
                }
                SearchKind::Artists => {
                    let rows = h.artists.unwrap_or_default();
                    let len = rows.len();
                    (
                        SearchItems::Artists(
                            rows.into_iter()
                                .map(|a| Artist { id: a.id.to_string(), name: a.name })
                                .collect(),
                        ),
                        h.artist_count,
                        len,
                    )
                }
                SearchKind::Playlists => {
                    let rows = h.playlists.unwrap_or_default();
                    let len = rows.len();
                    (
                        SearchItems::Playlists(rows.into_iter().map(Into::into).collect()),
                        h.playlist_count,
                        len,
                    )
                }
            };
            let total = total.unwrap_or(offset + len);
            Ok(SearchPage { items, total, more: len > 0 && offset + len < total })
        })
    }
    fn tracks<'a>(
        &'a self,
        list: &'a Collection,
    ) -> BoxFuture<'a, Result<Vec<SearchTrack>, Error>> {
        Box::pin(self.open(list))
    }
}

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
struct Lists {
    #[serde(deserialize_with = "crate::nullable_list")]
    playlist: Vec<List>,
    more: bool,
}
#[derive(Deserialize)]
struct Albums {
    #[serde(deserialize_with = "crate::nullable_list")]
    data: Vec<Record>,
    #[serde(alias = "hasMore")]
    more: Option<bool>,
    count: Option<usize>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Drive {
    #[serde(deserialize_with = "crate::nullable_list")]
    data: Vec<Upload>,
    has_more: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Upload {
    song_id: u64,
    song_name: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    simple_song: Option<Simple>,
}
#[derive(Deserialize, Default)]
struct Simple {
    name: Option<String>,
    ar: Option<Vec<Name>>,
    al: Option<Name>,
    dt: Option<u64>,
    privilege: Option<Rights>,
}
#[derive(Deserialize)]
struct Rights {
    st: i64,
    pl: i64,
}

impl From<Upload> for SearchTrack {
    fn from(u: Upload) -> Self {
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
    async fn cloud(&self) -> Result<Vec<SearchTrack>, Error> {
        let (epoch, _) = self.listener()?;
        let mut tracks = Vec::new();
        let mut pages = Pages::default();
        loop {
            let page: Drive =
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
                let page: Lists = self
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
                let page: Albums = self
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

#[derive(Deserialize)]
struct Daily {
    data: Songs,
}
#[derive(Deserialize, PartialEq)]
pub(super) struct Recommendations {
    #[serde(alias = "list", alias = "recommend", deserialize_with = "crate::nullable_list")]
    result: Vec<List>,
}
#[derive(Deserialize, PartialEq)]
pub(super) struct NewAlbums {
    #[serde(deserialize_with = "crate::nullable_list")]
    albums: Vec<Record>,
    total: usize,
}

impl Browse for Ncm {
    fn sections<'a>(&'a self, page: Option<&'a str>) -> BoxFuture<'a, Result<Vec<Section>, Error>> {
        Box::pin(async move {
            if page.is_some() {
                return Err(invalid());
            }
            Ok(strings::SECTIONS
                .iter()
                .map(|&(id, title)| Section { title: title.into(), page: id.into() })
                .collect())
        })
    }

    fn section<'a>(&'a self, page: &'a str) -> BoxFuture<'a, Result<SectionPage, Error>> {
        Box::pin(async move {
            let epoch = self.epoch();
            let items = match page {
                "stations" => Content::Stations(
                    strings::MODES
                        .iter()
                        .map(|&(id, name)| Link { name: name.into(), id: id.into() })
                        .collect(),
                ),
                "radar" => Content::Tracks(self.playlist(PRIVATE_RADAR).await?),
                "daily" => {
                    let (epoch, _) = self.listener()?;
                    let daily: Daily = self.request(epoch, DAILY, json!({})).await?;
                    Content::Tracks(self.listed(epoch, daily.data.songs).await?)
                }
                "songs" => {
                    let songs: Songs =
                        self.request(epoch, SONGS, json!({"areaId":0,"total":true})).await?;
                    Content::Tracks(self.listed(epoch, songs.songs).await?)
                }
                "personal" | "recommended" | "charts" => {
                    let (ep, params) = match page {
                        "personal" => {
                            self.listener()?;
                            (PERSONAL, json!({}))
                        }
                        "recommended" => (RECOMMENDED, json!({"limit":RECOMMENDATIONS})),
                        _ => (CHARTS, json!({})),
                    };
                    let r: Recommendations = self.request(epoch, ep, params).await?;
                    Content::Playlists(r.result.into_iter().map(Into::into).collect())
                }
                "albums" => return self.new_albums(epoch, 0).await,
                _ => {
                    let offset = page
                        .strip_prefix("albums:")
                        .ok_or_else(invalid)?
                        .parse()
                        .map_err(|_| invalid())?;
                    return self.new_albums(epoch, offset).await;
                }
            };
            Ok(SectionPage { items, next: None, total: None })
        })
    }
    fn tracks<'a>(
        &'a self,
        list: &'a Collection,
    ) -> BoxFuture<'a, Result<Vec<SearchTrack>, Error>> {
        Box::pin(self.open(list))
    }
}
impl Ncm {
    async fn new_albums(&self, epoch: u64, offset: usize) -> Result<SectionPage, Error> {
        let r: NewAlbums = self
            .request(
                epoch,
                ALBUMS,
                json!({"limit":NEW_ALBUMS,"offset":offset,"area":"ALL","total":true}),
            )
            .await?;
        let end = offset + r.albums.len();
        let next = (end > offset && end < r.total).then(|| format!("albums:{end}"));
        Ok(SectionPage {
            items: Content::Albums(r.albums.into_iter().map(Into::into).collect()),
            next,
            total: Some(r.total),
        })
    }
}
#[derive(Deserialize)]
struct Preferences {
    setting: Setting,
}
#[derive(Deserialize)]
struct Setting {
    #[serde(rename = "personalServiceSetting")]
    personalization: Option<u8>,
}

impl Stations for Ncm {
    fn batch<'a>(
        &'a self,
        id: &'a str,
        _: Option<&'a TrackRef>,
    ) -> BoxFuture<'a, Result<Vec<SearchTrack>, Error>> {
        Box::pin(async move {
            if !strings::MODES.iter().any(|m| m.0 == id) {
                return Err(invalid());
            }
            let (epoch, _) = self.listener()?;
            let reply: Songs =
                self.request(epoch, RADIO, json!({"mode":id,"limit":RADIO_BATCH})).await?;
            if reply.songs.is_empty() {
                match self.request::<Preferences>(epoch, SETTINGS, json!({})).await {
                    Ok(p) if p.setting.personalization == Some(DISABLED) => {
                        return Err(Error::PersonalizationDisabled);
                    }
                    Err(Error::SignInRequired) => return Err(Error::SignInRequired),
                    _ => {}
                }
            }
            self.listed(epoch, reply.songs).await
        })
    }
}
