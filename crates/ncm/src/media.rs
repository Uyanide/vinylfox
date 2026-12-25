use std::fmt::Write;

use provider::{
    Artwork, ArtworkSource, BoxFuture, Error, LyricAnswer, LyricCandidate, LyricDocument, Lyrics,
    LyricsSearch, MAX_LYRIC_DOCUMENT, TrackInfo,
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    Endpoint, Ncm, Transport,
    catalog::{DETAIL, Song},
    content::{CLOUD_PREFIX, Results, SEARCH, song_id},
    stream::cdn_url,
};

const CANDIDATES: usize = 20;
const WEB: Endpoint = Endpoint::web("lyrics", "/api/song/lyric");
const DESKTOP: Endpoint = Endpoint {
    transport: Transport::Eapi,
    ..Endpoint::web("desktop_lyrics", "/api/song/lyric/v1")
};
const CLOUD: Endpoint = Endpoint {
    transport: Transport::Eapi,
    ..Endpoint::personal("cloud_lyrics", "/api/cloud/lyric/get")
};

#[derive(Deserialize)]
struct Pictures {
    #[serde(deserialize_with = "crate::nullable_list")]
    songs: Vec<PictureSong>,
}
#[derive(Deserialize)]
struct PictureSong {
    id: u64,
    al: Option<Picture>,
}
#[derive(Deserialize)]
struct Picture {
    #[serde(rename = "picUrl")]
    url: Option<String>,
}

impl Artwork for Ncm {
    fn disk_reuse(&self, _: &str) -> bool {
        true
    }
    fn public(&self, _: &str) -> bool {
        true
    }
    fn get<'a>(
        &'a self,
        track: &'a str,
        pixels: u32,
    ) -> BoxFuture<'a, Result<Option<ArtworkSource>, Error>> {
        Box::pin(async move {
            let id = song_id(track)?;
            let reply: Pictures = self
                .request(self.epoch(), DETAIL, json!({"c":json!([{"id":id}]).to_string()}))
                .await?;
            let Some(raw) = reply.songs.into_iter().find(|s| s.id == id).and_then(|s| s.al?.url)
            else {
                return Ok(None);
            };
            let mut url =
                cdn_url(&raw, false).ok_or_else(|| Error::Other("invalid picture URL".into()))?;
            url.query_pairs_mut().append_pair("param", &format!("{pixels}y{pixels}"));
            Ok(Some(ArtworkSource::Url(url.into())))
        })
    }
}

#[derive(Deserialize, PartialEq)]
struct Text {
    lyric: Option<String>,
}
#[derive(Deserialize, PartialEq)]
pub(super) struct Reply {
    lrc: Option<Text>,
    yrc: Option<Text>,
    ytlrc: Option<Text>,
    tlyric: Option<Text>,
    nolyric: Option<bool>,
}
#[derive(Deserialize)]
struct Cloud {
    lrc: Option<String>,
}

fn usable(text: &str) -> bool {
    lrc::parse(text, None).is_some()
}
fn text(field: Option<Text>) -> Option<String> {
    field?.lyric.filter(|s| usable(s))
}

pub(super) fn enhanced_lrc(yrc: &str) -> Option<String> {
    let mut out = convert_yrc(yrc, true);
    if out.len() > MAX_LYRIC_DOCUMENT {
        out = convert_yrc(yrc, false);
    }
    Some(out).filter(|s| usable(s))
}

/// Word starts are absolute; durations can be zero, so only the starts count.
fn convert_yrc(yrc: &str, include_words: bool) -> String {
    let mut out = String::new();
    for row in yrc.lines() {
        let Some((header, words)) = row.strip_prefix('[').and_then(|r| r.split_once(']')) else {
            continue;
        };
        let Some((start, len)) = header.split_once(',') else { continue };
        let (Ok(ms), Ok(_)) = (start.parse::<u64>(), len.parse::<u64>()) else { continue };
        if i64::try_from(ms).is_err() {
            continue;
        }
        let mut line = String::new();
        let mut timed = false;
        let mut has_text = false;
        for part in words.split('(').skip(1) {
            if let Some((mark, word)) = part.split_once(')')
                && let mut fields = mark.splitn(3, ',')
                && let Some(at) = fields.next().and_then(|s| s.parse::<u64>().ok())
                && fields.next().is_some_and(|s| s.parse::<u64>().is_ok())
                && fields.next().is_some_and(|s| s.parse::<u64>().is_ok())
            {
                timed = true;
                if include_words && i64::try_from(at).is_ok() {
                    write!(line, "<{:02}:{:02}.{:03}>", at / 60000, at / 1000 % 60, at % 1000)
                        .unwrap();
                }
                has_text |= !word.trim().is_empty();
                line.push_str(word);
            } else if timed {
                has_text = true;
                line.push('(');
                line.push_str(part);
            }
        }
        if has_text {
            writeln!(out, "[{:02}:{:02}.{:03}]{}", ms / 60000, ms / 1000 % 60, ms % 1000, line)
                .unwrap();
        }
    }
    out
}

fn document(id: &str, original: String, translation: Option<String>) -> LyricAnswer {
    LyricAnswer::Documents(vec![LyricDocument {
        id: id.into(),
        original,
        translation,
        ..Default::default()
    }])
}

impl Reply {
    fn answer(self, id: &str) -> Option<LyricAnswer> {
        let translation = text(self.tlyric);
        if let Some(original) = self
            .yrc
            .and_then(|t| t.lyric)
            .filter(|s| s.len() <= MAX_LYRIC_DOCUMENT)
            .and_then(|s| enhanced_lrc(&s))
        {
            return Some(document(id, original, text(self.ytlrc).or(translation)));
        }
        if let Some(original) = text(self.lrc) {
            return Some(document(id, original, translation));
        }
        self.nolyric.unwrap_or(false).then_some(LyricAnswer::Instrumental)
    }
}

impl Ncm {
    pub(super) async fn embedded_lrc(
        &self,
        epoch: u64,
        uid: u64,
        id: u64,
    ) -> Result<Option<String>, Error> {
        let params = json!({"userId":uid,"songId":id,"lv":-1,"kv":-1});
        let reply: Cloud = self.request(epoch, CLOUD, params).await?;
        Ok(reply.lrc)
    }
}

impl Lyrics for Ncm {
    fn access(&self) -> provider::LyricAccess {
        provider::LyricAccess { network: true, cache: true }
    }

    fn get<'a>(&'a self, track: &'a str) -> BoxFuture<'a, Result<LyricAnswer, Error>> {
        Box::pin(async move {
            let id = song_id(track)?;
            let epoch = self.epoch();
            if track.starts_with(CLOUD_PREFIX) {
                let (_, uid) = self.listener()?;
                match self.embedded_lrc(epoch, uid, id).await {
                    Ok(Some(original)) if usable(&original) => {
                        return Ok(document(track, original, None));
                    }
                    Err(e @ (Error::SignInRequired | Error::Expired(_))) => return Err(e),
                    _ => {}
                }
            }
            if self.listener().is_ok() {
                let params =
                    json!({"id":id,"cp":false,"lv":0,"tv":0,"rv":0,"kv":0,"yv":0,"ytv":0,"yrv":0});
                match self.request::<Reply>(epoch, DESKTOP, params).await {
                    Ok(reply) => {
                        if let Some(answer) = reply.answer(track) {
                            return Ok(answer);
                        }
                    }
                    Err(e @ (Error::SignInRequired | Error::Expired(_))) => return Err(e),
                    _ => {}
                }
            }
            let reply: Reply = self.request(epoch, WEB, json!({"id":id,"lv":-1,"tv":-1})).await?;
            Ok(reply.answer(track).unwrap_or_else(|| LyricAnswer::Documents(Vec::new())))
        })
    }
}

impl Ncm {
    async fn candidates(&self, query: &str) -> Result<Vec<LyricCandidate>, Error> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        let reply: Results<Song> = self
            .request(
                self.epoch(),
                SEARCH,
                json!({"s":query.trim(),"type":1,"offset":0,"limit":CANDIDATES,"total":true}),
            )
            .await?;
        Ok(reply
            .result
            .songs
            .unwrap_or_default()
            .into_iter()
            .map(|s| LyricCandidate {
                id: s.id.to_string(),
                info: s.into(),
                matched: false,
                inline: None,
            })
            .collect())
    }
}
impl LyricsSearch for Ncm {
    fn access(&self) -> provider::LyricAccess {
        provider::LyricAccess { network: true, cache: true }
    }

    fn lookup<'a>(
        &'a self,
        info: &'a TrackInfo,
    ) -> BoxFuture<'a, Result<Vec<LyricCandidate>, Error>> {
        Box::pin(async move {
            let Some(title) = &info.title else { return Ok(Vec::new()) };
            self.candidates(&format!("{} {}", title, info.artists.join(" "))).await
        })
    }
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<LyricCandidate>, Error>> {
        Box::pin(self.candidates(query))
    }
    fn fetch<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<LyricAnswer, Error>> {
        Lyrics::get(self, id)
    }
}
