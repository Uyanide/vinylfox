pub(super) mod browse;
mod library;
mod stations;

use provider::{
    Album, Artist, BoxFuture, Collection, Error, Playlist, Search, SearchItems, SearchKind,
    SearchPage, SearchTrack,
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    Endpoint, Ncm,
    catalog::{Id, Name},
};

const CLOUD: &str = "cloud";
// An upload can carry embedded lyrics even when its song ID also has a catalogue entry.
pub(super) const CLOUD_PREFIX: &str = "cloud:";
pub(super) const SEARCH: Endpoint = Endpoint::web("search", "/api/cloudsearch/pc");
const ARTIST: Endpoint = Endpoint::web("artist", "/api/artist/top/song");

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
struct AlbumSummary {
    id: u64,
    name: String,
    artists: Option<Vec<Name>>,
    artist: Option<Name>,
}
impl From<AlbumSummary> for Album {
    fn from(r: AlbumSummary) -> Self {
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
struct SearchArtist {
    id: u64,
    name: String,
}
#[derive(Deserialize, PartialEq)]
struct Creator {
    nickname: Option<String>,
}
#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct PlaylistSummary {
    id: u64,
    name: String,
    creator: Option<Creator>,
    #[serde(alias = "trackcount")]
    track_count: Option<usize>,
}
impl From<PlaylistSummary> for Playlist {
    fn from(l: PlaylistSummary) -> Self {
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
    albums: Option<Vec<AlbumSummary>>,
    album_count: Option<usize>,
    artists: Option<Vec<SearchArtist>>,
    artist_count: Option<usize>,
    playlists: Option<Vec<PlaylistSummary>>,
    playlist_count: Option<usize>,
}
#[derive(Deserialize, PartialEq)]
pub(super) struct CollectionSongs {
    #[serde(deserialize_with = "crate::nullable_list")]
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
        let reply: CollectionSongs = match list {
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
