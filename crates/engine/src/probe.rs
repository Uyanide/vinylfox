//! Reads what a file's container headers tell, without decoding any audio.

use std::path::Path;
use std::time::Duration;

use provider::AudioQuality;
use symphonia::core::formats::well_known::FORMAT_ID_MKV;
use symphonia::core::meta::{StandardTag, Tag};

use crate::source::{self, AudioTrack};
use crate::{Error, TrackInfo, matroska};

/// Header facts of one file.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    /// A lossy bitrate is estimated as size * 8 / duration; covers and other attachments
    /// inflate it.
    pub info: TrackInfo,
    pub tags: Tags,
}

/// Tag values as written, trimmed; empty where the container has none.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tags {
    pub title: Option<String>,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub album_artists: Vec<String>,
    pub disc: Option<u32>,
    pub track: Option<u32>,
    /// ReplayGain values unparsed, such as `-6.50 dB` or `0.988`.
    pub track_gain: Option<String>,
    pub track_peak: Option<String>,
    pub album_gain: Option<String>,
    pub album_peak: Option<String>,
}

pub fn probe(path: &Path) -> Result<Probe, Error> {
    let mut format = source::open_format(path)?;
    let mut info = AudioTrack::of(format.as_ref())?.info;
    if let (Some(AudioQuality::Lossy { bitrate_kbps: bitrate @ None, .. }), Some(duration)) =
        (&mut info.quality, info.duration)
    {
        let size = std::fs::metadata(path).map_err(Error::Open)?.len();
        *bitrate = estimate_kbps(size, duration);
    }
    let matroska = format.format_info().format == FORMAT_ID_MKV;
    // Tags aimed at a track name it by an id the reader does not map to its tracks.
    let single = format.tracks().len() == 1;
    let tags: Vec<Tag> = match format.metadata().skip_to_latest() {
        Some(revision) => {
            let per_track = revision.per_track.iter().filter(|_| single);
            let per_track = per_track.flat_map(|track| &track.metadata.tags);
            revision.media.tags.iter().chain(per_track).cloned().collect()
        }
        None => Vec::new(),
    };
    let tags = if matroska { matroska::tags(path, &tags) } else { standard(&tags) };
    Ok(Probe { info, tags })
}

fn estimate_kbps(size: u64, duration: Duration) -> Option<u32> {
    let seconds = duration.as_secs_f64();
    let kbps = (size as f64 * 8.0 / 1000.0 / seconds).round();
    (seconds > 0.0 && kbps.is_finite()).then_some(kbps as u32)
}

/// Tags the format reader mapped to standard ones.
fn standard(tags: &[Tag]) -> Tags {
    let mut out = Tags::default();
    for std in tags.iter().filter_map(|tag| tag.std.as_ref()) {
        match std {
            StandardTag::TrackTitle(value) => first(&mut out.title, value),
            StandardTag::Artist(value) => push(&mut out.artists, value),
            StandardTag::Album(value) => first(&mut out.album, value),
            StandardTag::AlbumArtist(value) => push(&mut out.album_artists, value),
            StandardTag::DiscNumber(n) => out.disc = out.disc.or(u32::try_from(*n).ok()),
            StandardTag::TrackNumber(n) => out.track = out.track.or(u32::try_from(*n).ok()),
            StandardTag::ReplayGainTrackGain(value) => first(&mut out.track_gain, value),
            StandardTag::ReplayGainTrackPeak(value) => first(&mut out.track_peak, value),
            StandardTag::ReplayGainAlbumGain(value) => first(&mut out.album_gain, value),
            StandardTag::ReplayGainAlbumPeak(value) => first(&mut out.album_peak, value),
            _ => {}
        }
    }
    out
}

/// The trimmed value, `None` when blank.
pub(crate) fn text(value: &str) -> Option<String> {
    Some(value.trim()).filter(|value| !value.is_empty()).map(str::to_owned)
}

fn first(slot: &mut Option<String>, value: &str) {
    if slot.is_none() {
        *slot = text(value);
    }
}

fn push(list: &mut Vec<String>, value: &str) {
    list.extend(text(value));
}
