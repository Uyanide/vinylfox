//! Reads tags and audio properties of one file via `lofty`, else via the engine probe.

use std::io::{Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, FileType, TaggedFile, TaggedFileExt};
use lofty::mp4::{Mp4Codec, Mp4File};
use lofty::mpeg::{Layer, MpegFile};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag};
use provider::{AudioQuality, Codec, Gain, ReplayGain};

use super::scan::PROBED_EXTENSIONS;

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
    let probe = || engine::probe(path).map(from_probe);
    let ext = path.extension().and_then(|ext| ext.to_str()).map(str::to_ascii_lowercase);
    let meta = if ext.is_some_and(|ext| PROBED_EXTENSIONS.contains(&ext.as_str())) {
        probe().map_err(anyhow::Error::from)
    } else {
        read_inner(path).or_else(|lofty| probe().map_err(|err| anyhow!("{lofty:#}; probe: {err}")))
    };
    meta.with_context(|| format!("cannot read tags of {}", path.display()))
}

fn from_probe(probe: engine::Probe) -> TrackMeta {
    let tags = probe.tags;
    TrackMeta {
        title: tags.title,
        artists: tags.artists,
        album: tags.album,
        album_artists: tags.album_artists,
        disc: tags.disc,
        track: tags.track,
        duration: probe.info.duration.unwrap_or_default(),
        quality: probe.info.quality,
        gain: ReplayGain {
            track: r128(tags.r128_track_gain.as_deref())
                .or_else(|| gain(tags.track_gain.as_deref(), tags.track_peak.as_deref())),
            album: r128(tags.r128_album_gain.as_deref())
                .or_else(|| gain(tags.album_gain.as_deref(), tags.album_peak.as_deref())),
        },
    }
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
    let mut duration = properties.duration();
    let quality = codec.and_then(|codec| {
        if is_lossless(codec) {
            let sample_rate = properties.sample_rate()?;
            return Some(AudioQuality::Lossless {
                codec,
                bits: properties.bit_depth(),
                sample_rate,
            });
        }
        // `lofty` gives declared bitrates for some formats and estimated lengths for others.
        let measured = engine::measure(path).ok();
        duration = measured.as_ref().and_then(|info| info.duration).unwrap_or(duration);
        let bitrate_kbps = match measured.and_then(|info| info.quality) {
            Some(AudioQuality::Lossy { bitrate_kbps, .. }) => bitrate_kbps,
            _ => None,
        };
        Some(AudioQuality::Lossy { codec, bitrate_kbps })
    });
    let mut meta = TrackMeta { duration, quality, ..TrackMeta::default() };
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
        FileType::Dff | FileType::Dsf => Some(Codec::Dsd),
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
    let tag_gain = |gain_key, peak_key| gain(tag.get_string(gain_key), tag.get_string(peak_key));
    meta.gain = ReplayGain {
        track: r128(tag.get_string(ItemKey::R128TrackGain))
            .or_else(|| tag_gain(ItemKey::ReplayGainTrackGain, ItemKey::ReplayGainTrackPeak)),
        album: r128(tag.get_string(ItemKey::R128AlbumGain))
            .or_else(|| tag_gain(ItemKey::ReplayGainAlbumGain, ItemKey::ReplayGainAlbumPeak)),
    };
}

/// Opus states loudness as R128 gains (RFC 7845); they win over ReplayGain tags.
/// Q7.8 dB relative to -23 LUFS, without a peak.
fn r128(value: Option<&str>) -> Option<Gain> {
    let q78: i16 = value?.trim().parse().ok()?;
    Some(Gain { db: f32::from(q78) / 256.0 + R128_TO_REPLAYGAIN_DB, peak: None })
}

/// R128 gains target -23 LUFS, ReplayGain 2.0 -18 LUFS.
const R128_TO_REPLAYGAIN_DB: f32 = 5.0;

fn gain(db: Option<&str>, peak: Option<&str>) -> Option<Gain> {
    let db = parse_number(db?)?;
    // A peak must be positive to serve as a limiting divisor.
    let peak = peak.and_then(parse_number).filter(|peak| *peak > 0.0);
    Some(Gain { db, peak })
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

    /// The tags written into `flac16.flac` and `tagged.mka`.
    fn tagged() -> TrackMeta {
        TrackMeta {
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
        }
    }

    #[test]
    fn reads_tags_and_replaygain() {
        assert_eq!(read(&fixture("flac16.flac")).unwrap(), tagged());
    }

    #[test]
    fn reads_r128_gains_as_replaygain() {
        let gain = read(&fixture("opus.opus")).unwrap().gain;
        let expected = ReplayGain {
            track: Some(Gain { db: -5.0, peak: None }),
            album: Some(Gain { db: 7.0, peak: None }),
        };
        assert_eq!(gain, expected);
    }

    #[test]
    fn reads_matroska_through_the_engine_probe() {
        assert_eq!(read(&fixture("tagged.mka")).unwrap(), tagged());
    }

    #[test]
    fn falls_back_to_the_probe_when_lofty_fails() {
        // `lofty` reads it as MP4 by its name and fails; the probe goes by content.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("misnamed.m4a");
        std::fs::copy(fixture("alac.caf"), &path).unwrap();
        assert!(read_inner(&path).is_err());
        let quality = read(&path).unwrap().quality;
        let alac =
            AudioQuality::Lossless { codec: Codec::Alac, bits: Some(16), sample_rate: 44100 };
        assert_eq!(quality, Some(alac));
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
            ("alac.caf", Codec::Alac, 16, 44100),
            ("pcm.wav", Codec::Pcm, 16, 44100),
            ("wavpack.wv", Codec::WavPack, 16, 44100),
        ] {
            let quality = read(&fixture(name)).unwrap().quality;
            assert_eq!(quality, Some(lossless(codec, bits, rate)), "{name}");
        }
        // A lossy file's bitrate and length are the engine's: a played file shows the same.
        for name in ["cbr320.mp3", "aac.m4a", "vorbis.ogg", "opus.opus"] {
            let meta = read(&fixture(name)).unwrap();
            let measured = engine::measure(&fixture(name)).unwrap();
            assert!(
                matches!(measured.quality, Some(AudioQuality::Lossy { bitrate_kbps: Some(_), .. })),
                "{name}: {:?}",
                measured.quality
            );
            assert_eq!((meta.quality, Some(meta.duration)), (measured.quality, measured.duration));
        }
    }
}
