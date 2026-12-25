use crate::NcmQuality;
use provider::{Error, Gain, HttpInput, Input, Playback, ReplayGain, Source};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use crate::{Endpoint, Ncm, Transport, wire};

const PLAYER: Endpoint = Endpoint {
    transport: Transport::Eapi,
    ..Endpoint::web("player_url", "/api/song/enhance/player/url/v1")
};
const UNRATED: &str = "unrated";
pub(super) const CACHE_LEVELS: &[&str] = &[
    NcmQuality::Hires.as_str(),
    NcmQuality::Lossless.as_str(),
    NcmQuality::Exhigh.as_str(),
    "higher",
    NcmQuality::Standard.as_str(),
    UNRATED,
];
const CDN: &str = ".music.126.net";

#[derive(Deserialize)]
struct Reply {
    data: Vec<Item>,
}

#[derive(Deserialize)]
struct Item {
    id: u64,
    code: i64,
    url: Option<String>,
    #[serde(rename = "freeTrialInfo")]
    trial: Option<Value>,
    #[serde(rename = "type")]
    format: Option<String>,
    size: Option<u64>,
    level: Option<String>,
    gain: Option<f32>,
    peak: Option<f32>,
}

impl Ncm {
    pub(super) async fn stream(
        &self,
        epoch: u64,
        id: u64,
        level: NcmQuality,
    ) -> Result<Playback, Error> {
        let encoding = if level >= NcmQuality::Lossless { "flac" } else { "mp3" };
        let reply: Reply = self
            .request(
                epoch,
                PLAYER,
                json!({"ids":format!("[{id}]"),"level":level.as_str(),"encodeType":encoding}),
            )
            .await?;
        reply
            .data
            .into_iter()
            .find(|d| d.id == id)
            .and_then(|item| item.source(self.region.is_some()))
            .map(Playback::Engine)
            .ok_or_else(|| Error::Unplayable("full audio unavailable".into()))
    }
}

impl Item {
    fn source(self, regional: bool) -> Option<Source> {
        if self.code != 200 || self.trial.is_some() {
            return None;
        }
        let format = self.format?.to_ascii_lowercase();
        if !matches!(
            format.as_str(),
            "mp3"
                | "flac"
                | "ogg"
                | "m4a"
                | "mp4"
                | "aac"
                | "wav"
                | "opus"
                | "aiff"
                | "aif"
                | "alac"
        ) {
            return None;
        }
        let url = cdn_url(&self.url?, regional)?;
        let mut headers = vec![
            ("User-Agent".into(), wire::WEB_UA.into()),
            ("Referer".into(), format!("{}/", wire::SITE)),
        ];
        if regional {
            headers.push(("Cache-Control".into(), "no-cache".into()));
        }
        let input = HttpInput {
            url: url.into(),
            headers,
            format: Some(format),
            size: self.size.filter(|n| *n > 0),
            quality_key: self.level.filter(|l| !l.is_empty()).unwrap_or_else(|| UNRATED.into()),
        };
        // Relative to -18 LUFS already.
        let track = self
            .gain
            .filter(|v| v.is_finite())
            .map(|db| Gain { db, peak: self.peak.filter(|v| v.is_finite() && *v > 0.0) });
        Some(Source {
            input: Input::Http(input),
            segment: None,
            gain: ReplayGain { track, album: None },
        })
    }
}

pub(super) fn cdn_url(raw: &str, regional: bool) -> Option<Url> {
    let mut url = Url::parse(raw).ok()?;
    // Desktop replies advertise HTTP even when the same signed path supports TLS.
    if url.scheme() == "http" {
        url.set_scheme("https").ok()?;
    }
    if url.port().is_some()
        || url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let prefix = url.host_str()?.strip_suffix(CDN)?;
    if prefix
        .split('.')
        .any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    {
        return None;
    }
    if regional
        && prefix
            .strip_prefix('m')
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    {
        url.set_host(Some(&format!("{prefix}c{CDN}"))).ok()?;
    }
    Some(url)
}

#[test]
fn cdn_boundary() {
    for raw in [
        "http://m1.music.126.net:8080/a",
        "ftp://m1.music.126.net/a",
        "https://m1.music.126.net.example/a",
        "https://music.126.net/a",
        "https://user@m1.music.126.net/a",
    ] {
        assert!(cdn_url(raw, false).is_none());
    }
    for raw in ["https://m1c.music.126.net/a", "https://p1.music.126.net/a"] {
        assert_eq!(cdn_url(raw, true).unwrap().as_str(), raw);
    }
}
