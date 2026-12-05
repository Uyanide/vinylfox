//! Reads tags and audio properties of one file via `lofty`.

use std::io::{Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, FileType, TaggedFile, TaggedFileExt};
use lofty::mp4::{Mp4Codec, Mp4File};
use lofty::mpeg::{Layer, MpegFile};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag};
use provider::{AudioQuality, Codec, Gain, ReplayGain};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackMeta {
    pub title: Option<String>,
    /// Unsplit tag values; splitting happens at index time.
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub album_artists: Vec<String>,
    pub disc: Option<u32>,
    pub track: Option<u32>,
    pub duration: Duration,
    /// `None` when the container does not reveal the codec.
    pub quality: Option<AudioQuality>,
    pub gain: ReplayGain,
}

pub fn read(path: &Path) -> Result<TrackMeta> {
    read_inner(path).with_context(|| format!("cannot read tags of {}", path.display()))
}

fn read_inner(path: &Path) -> Result<TrackMeta> {
    let probe = Probe::open(path)?.guess_file_type()?;
    let file_type = probe.file_type();
    // The generic `TaggedFile` hides codec details that MP4 and MPEG need.
    let (file, codec): (TaggedFile, _) = match file_type {
        Some(FileType::Mp4) => {
            let mut reader = probe.into_inner();
            reader.seek(SeekFrom::Start(0))?;
            let file = Mp4File::read_from(&mut reader, ParseOptions::new())?;
            let codec = file.properties().codec().and_then(|codec| match codec {
                Mp4Codec::AAC => Some(Codec::Aac),
                Mp4Codec::ALAC => Some(Codec::Alac),
                Mp4Codec::MP3 => Some(Codec::Mp3),
                Mp4Codec::FLAC => Some(Codec::Flac),
                _ => None,
            });
            (file.into(), codec)
        }
        Some(FileType::Mpeg) => {
            let mut reader = probe.into_inner();
            reader.seek(SeekFrom::Start(0))?;
            let file = MpegFile::read_from(&mut reader, ParseOptions::new())?;
            let codec = match file.properties().layer() {
                Layer::Layer1 => Codec::Mp1,
                Layer::Layer2 => Codec::Mp2,
                Layer::Layer3 => Codec::Mp3,
            };
            (file.into(), Some(codec))
        }
        other => {
            let codec = other.and_then(codec_of);
            (probe.read()?, codec)
        }
    };
    let properties = file.properties();
    let quality = codec.and_then(|codec| {
        if is_lossless(codec) {
            let sample_rate = properties.sample_rate()?;
            Some(AudioQuality::Lossless { codec, bits: properties.bit_depth(), sample_rate })
        } else {
            Some(AudioQuality::Lossy { codec, bitrate_kbps: properties.audio_bitrate() })
        }
    });
    let mut meta = TrackMeta { duration: properties.duration(), quality, ..TrackMeta::default() };
    if let Some(tag) = file.primary_tag().or_else(|| file.first_tag()) {
        fill_from_tag(&mut meta, tag);
    }
    Ok(meta)
}

fn codec_of(file_type: FileType) -> Option<Codec> {
    match file_type {
        FileType::Aac => Some(Codec::Aac),
        FileType::Aiff | FileType::Wav => Some(Codec::Pcm),
        FileType::Ape => Some(Codec::Ape),
        FileType::Flac => Some(Codec::Flac),
        FileType::Mpc => Some(Codec::Musepack),
        FileType::Opus => Some(Codec::Opus),
        FileType::Vorbis => Some(Codec::Vorbis),
        FileType::WavPack => Some(Codec::WavPack),
        _ => None,
    }
}

fn is_lossless(codec: Codec) -> bool {
    matches!(
        codec,
        Codec::Flac
            | Codec::Alac
            | Codec::Pcm
            | Codec::Ape
            | Codec::WavPack
            | Codec::Tta
            | Codec::Dsd
    )
}

fn fill_from_tag(meta: &mut TrackMeta, tag: &Tag) {
    let text = |value: Option<std::borrow::Cow<'_, str>>| {
        value.map(|value| value.trim().to_owned()).filter(|value| !value.is_empty())
    };
    let list = |key: ItemKey| -> Vec<String> {
        tag.get_strings(key).map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned).collect()
    };
    meta.title = text(tag.title());
    meta.album = text(tag.album());
    // An explicit artist list wins over the display string.
    meta.artists = list(ItemKey::TrackArtists);
    if meta.artists.is_empty() {
        meta.artists = list(ItemKey::TrackArtist);
    }
    meta.album_artists = list(ItemKey::AlbumArtist);
    meta.disc = tag.disk();
    meta.track = tag.track();
    let gain = |gain_key, peak_key| {
        let db = parse_number(tag.get_string(gain_key)?)?;
        // A peak must be positive to serve as a limiting divisor.
        let peak = tag.get_string(peak_key).and_then(parse_number).filter(|peak| *peak > 0.0);
        Some(Gain { db, peak })
    };
    meta.gain = ReplayGain {
        track: gain(ItemKey::ReplayGainTrackGain, ItemKey::ReplayGainTrackPeak),
        album: gain(ItemKey::ReplayGainAlbumGain, ItemKey::ReplayGainAlbumPeak),
    };
}

/// Parses ReplayGain values such as `-6.54 dB` or `0.988`.
pub(super) fn parse_number(value: &str) -> Option<f32> {
    let value = value.trim();
    let number = match value.len().checked_sub(2).and_then(|at| value.split_at_checked(at)) {
        Some((number, unit)) if unit.eq_ignore_ascii_case("db") => number,
        _ => value,
    };
    number.trim().parse().ok().filter(|n: &f32| n.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::fixture;

    #[test]
    fn reads_tags_and_replaygain() {
        let meta = read(&fixture("flac16.flac")).unwrap();
        let expected = TrackMeta {
            title: Some("Title".into()),
            artists: vec!["A / B".into()],
            album: Some("Album".into()),
            album_artists: vec!["AA".into()],
            disc: Some(1),
            track: Some(2),
            duration: Duration::from_millis(200),
            quality: Some(AudioQuality::Lossless {
                codec: Codec::Flac,
                bits: Some(16),
                sample_rate: 44100,
            }),
            gain: ReplayGain {
                track: Some(Gain { db: -6.5, peak: Some(0.9) }),
                album: Some(Gain { db: -7.0, peak: None }),
            },
        };
        assert_eq!(meta, expected);
    }

    #[test]
    fn quality_per_container() {
        let lossless = |codec, bits, sample_rate| AudioQuality::Lossless {
            codec,
            bits: Some(bits),
            sample_rate,
        };
        for (name, codec, bits, rate) in [
            ("flac24.flac", Codec::Flac, 24, 96000),
            ("alac.m4a", Codec::Alac, 16, 44100),
            ("pcm.wav", Codec::Pcm, 16, 44100),
            ("wavpack.wv", Codec::WavPack, 16, 44100),
        ] {
            let quality = read(&fixture(name)).unwrap().quality;
            assert_eq!(quality, Some(lossless(codec, bits, rate)), "{name}");
        }
        // Bitrates of 0.2 s silence say nothing about real files; check the codec only.
        for (name, codec) in [
            ("cbr320.mp3", Codec::Mp3),
            ("aac.m4a", Codec::Aac),
            ("vorbis.ogg", Codec::Vorbis),
            ("opus.opus", Codec::Opus),
        ] {
            let quality = read(&fixture(name)).unwrap().quality;
            assert!(
                matches!(quality, Some(AudioQuality::Lossy { codec: c, .. }) if c == codec),
                "{name}: {quality:?}"
            );
        }
    }
}
