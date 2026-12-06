//! Reads what a file's container headers tell, without decoding any audio.

use std::path::Path;
use std::time::Duration;

use provider::AudioQuality;
use symphonia::core::formats::well_known::FORMAT_ID_MKV;
use symphonia::core::meta::{Metadata, MetadataRevision, StandardTag, Tag};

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
    /// R128 gains unparsed: Q7.8 dB relative to -23 LUFS, such as `-2560`.
    pub r128_track_gain: Option<String>,
    pub r128_album_gain: Option<String>,
}

impl Tags {
    /// Fills the fields this lacks from `other`.
    fn or(self, other: Tags) -> Tags {
        let list = |list: Vec<String>, other| if list.is_empty() { other } else { list };
        Tags {
            title: self.title.or(other.title),
            artists: list(self.artists, other.artists),
            album: self.album.or(other.album),
            album_artists: list(self.album_artists, other.album_artists),
            disc: self.disc.or(other.disc),
            track: self.track.or(other.track),
            track_gain: self.track_gain.or(other.track_gain),
            track_peak: self.track_peak.or(other.track_peak),
            album_gain: self.album_gain.or(other.album_gain),
            album_peak: self.album_peak.or(other.album_peak),
            r128_track_gain: self.r128_track_gain.or(other.r128_track_gain),
            r128_album_gain: self.r128_album_gain.or(other.r128_album_gain),
        }
    }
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
    let tags_of = |revision: &MetadataRevision| -> Vec<Tag> {
        let per_track = revision.per_track.iter().filter(|_| single);
        let per_track = per_track.flat_map(|track| &track.metadata.tags);
        revision.media.tags.iter().chain(per_track).cloned().collect()
    };
    let revisions = newest_first(format.metadata());
    let tags = if matroska {
        // The Tags elements of one segment stand side by side.
        matroska::tags(path, &revisions.iter().flat_map(tags_of).collect::<Vec<_>>())
    } else {
        // Blocks around the container (ID3v1 next to ID3v2, say) only fill gaps.
        let each = revisions.iter().map(|revision| standard(&tags_of(revision)));
        each.fold(Tags::default(), Tags::or)
    };
    Ok(Probe { info, tags })
}

/// Every revision, the newest first; a reader pushes the container's own tags last.
fn newest_first(mut log: Metadata<'_>) -> Vec<MetadataRevision> {
    let mut revisions = Vec::new();
    while let Some(older) = log.pop() {
        revisions.push(older);
    }
    revisions.extend(log.current().cloned());
    revisions.reverse();
    revisions
}

/// `None` when degenerate headers give no plausible rate (0, or beyond `u32`).
fn estimate_kbps(size: u64, duration: Duration) -> Option<u32> {
    let kbps = (size as f64 * 8.0 / 1000.0 / duration.as_secs_f64()).round();
    (1.0..=f64::from(u32::MAX)).contains(&kbps).then_some(kbps as u32)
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
