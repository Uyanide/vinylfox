use provider::{
    BoxFuture, Browse, Collection, Content, Error, Link, SearchTrack, Section, SectionPage,
};
use serde::Deserialize;
use serde_json::json;

use super::{AlbumSummary, PlaylistSummary, invalid};
use crate::{
    Endpoint, Ncm,
    catalog::{Id, PRIVATE_RADAR},
    strings,
};

const NEW_ALBUMS: usize = 30;
const RECOMMENDATIONS: usize = 24;
const DAILY: Endpoint = Endpoint::personal("daily", "/api/v3/discovery/recommend/songs");
const PERSONAL: Endpoint = Endpoint::personal("personal", "/api/v1/discovery/recommend/resource");
const RECOMMENDED: Endpoint = Endpoint::web("recommended", "/api/personalized/playlist");
const CHARTS: Endpoint = Endpoint::web("charts", "/api/toplist/detail");
const SONGS: Endpoint = Endpoint::web("new_songs", "/api/v1/discovery/new/songs");
const ALBUMS: Endpoint = Endpoint::web("new_albums", "/api/album/new");

#[derive(Deserialize)]
struct Daily {
    data: DailySongs,
}
#[derive(Deserialize)]
struct DailySongs {
    #[serde(rename = "dailySongs", deserialize_with = "crate::nullable_list")]
    songs: Vec<Id>,
}
#[derive(Deserialize, PartialEq)]
pub(crate) struct NewSongs {
    #[serde(deserialize_with = "crate::nullable_list")]
    data: Vec<Id>,
}
#[derive(Deserialize)]
struct PersonalPlaylists {
    #[serde(deserialize_with = "crate::nullable_list")]
    recommend: Vec<PlaylistSummary>,
}
#[derive(Deserialize, PartialEq)]
pub(crate) struct Recommendations {
    #[serde(deserialize_with = "crate::nullable_list")]
    result: Vec<PlaylistSummary>,
}
#[derive(Deserialize, PartialEq)]
pub(crate) struct Charts {
    #[serde(deserialize_with = "crate::nullable_list")]
    list: Vec<PlaylistSummary>,
}
#[derive(Deserialize, PartialEq)]
pub(crate) struct NewAlbums {
    #[serde(deserialize_with = "crate::nullable_list")]
    albums: Vec<AlbumSummary>,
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
                    let songs: NewSongs =
                        self.request(epoch, SONGS, json!({"areaId":0,"total":true})).await?;
                    Content::Tracks(self.listed(epoch, songs.data).await?)
                }
                "personal" | "recommended" | "charts" => {
                    let lists = match page {
                        "personal" => {
                            let (epoch, _) = self.listener()?;
                            self.request::<PersonalPlaylists>(epoch, PERSONAL, json!({}))
                                .await?
                                .recommend
                        }
                        "recommended" => {
                            self.request::<Recommendations>(
                                epoch,
                                RECOMMENDED,
                                json!({"limit":RECOMMENDATIONS}),
                            )
                            .await?
                            .result
                        }
                        _ => self.request::<Charts>(epoch, CHARTS, json!({})).await?.list,
                    };
                    Content::Playlists(lists.into_iter().map(Into::into).collect())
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
