//! Opens a source: container probe, decoder, layout and measured properties.

use std::fs::File;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use provider::{AudioQuality, Codec, Input, Source};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::codecs::audio::well_known::*;
use symphonia::core::codecs::audio::{AudioCodecId, AudioCodecParameters, AudioDecoder};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::TimeBase;
use symphonia_adapter_libopus::OpusDecoder;
use symphonia_common::apple::audio::alac::MagicCookie;

use crate::downmix::Downmix;
use crate::{Error, TrackInfo};

pub struct Track {
    pub format: Box<dyn FormatReader>,
    pub decoder: Box<dyn AudioDecoder>,
    pub id: u32,
    /// Source sample rate.
    pub rate: u32,
    pub time_base: Option<TimeBase>,
    pub info: TrackInfo,
    /// Built from the codec parameters when known, else from the first decoded buffer.
    pub downmix: Option<Downmix>,
}

fn codecs() -> &'static CodecRegistry {
    static REGISTRY: OnceLock<CodecRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut registry);
        registry.register_audio_decoder::<OpusDecoder>();
        registry
    })
}

pub fn open(source: &Source) -> Result<Track, Error> {
    let Input::File(path) = &source.input else {
        return Err(Error::Unsupported("streamed input".into()));
    };
    if source.segment.is_some() {
        return Err(Error::Unsupported("playing part of a file".into()));
    }
    let format = open_format(path)?;
    let audio = AudioTrack::of(format.as_ref())?;
    let decoder = codecs().make_audio_decoder(&audio.params, &AudioDecoderOptions::default())?;
    let downmix = audio.params.channels.as_ref().map(Downmix::new).transpose()?;
    let AudioTrack { id, rate, time_base, info, .. } = audio;
    Ok(Track { id, rate, time_base, info, downmix, format, decoder })
}

/// Reads the container headers; no decoder is created.
pub fn open_format(path: &Path) -> Result<Box<dyn FormatReader>, Error> {
    let mut hint = Hint::new();
    if let Some(ext) = path.extension() {
        hint.with_extension(&ext.to_string_lossy());
    }
    let file = File::open(path).map_err(Error::Open)?;
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    Ok(symphonia::default::get_probe().probe(
        &hint,
        stream,
        FormatOptions::default(),
        MetadataOptions::default(),
    )?)
}

/// The default audio track of a container and what its headers tell.
pub struct AudioTrack {
    pub id: u32,
    pub rate: u32,
    pub time_base: Option<TimeBase>,
    pub params: AudioCodecParameters,
    pub info: TrackInfo,
}

impl AudioTrack {
    pub fn of(format: &dyn FormatReader) -> Result<Self, Error> {
        let track = format
            .default_track(TrackType::Audio)
            .ok_or_else(|| Error::Unsupported("no audio track".into()))?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|params| params.audio())
            .ok_or_else(|| Error::Unsupported("no audio codec parameters".into()))?;
        let rate =
            params.sample_rate.ok_or_else(|| Error::Unsupported("unknown sample rate".into()))?;
        // Matroska states the duration for the whole segment only.
        let media = format.media_info();
        let duration = match (track.time_base, track.duration) {
            (Some(base), Some(duration)) => base.calc_duration(duration),
            _ => media.time_base.zip(media.duration).and_then(|(base, d)| base.calc_duration(d)),
        };
        let duration =
            duration.and_then(|time| u64::try_from(time.as_nanos()).ok()).map(Duration::from_nanos);
        let channels = params.channels.as_ref().map(|layout| layout.count());
        let info = TrackInfo { quality: quality(params, rate), duration, channels };
        Ok(Self { id: track.id, rate, time_base: track.time_base, params: params.clone(), info })
    }
}

const PCM: &[AudioCodecId] = &[
    CODEC_ID_PCM_S32LE,
    CODEC_ID_PCM_S32LE_PLANAR,
    CODEC_ID_PCM_S32BE,
    CODEC_ID_PCM_S32BE_PLANAR,
    CODEC_ID_PCM_S24LE,
    CODEC_ID_PCM_S24LE_PLANAR,
    CODEC_ID_PCM_S24BE,
    CODEC_ID_PCM_S24BE_PLANAR,
    CODEC_ID_PCM_S16LE,
    CODEC_ID_PCM_S16LE_PLANAR,
    CODEC_ID_PCM_S16BE,
    CODEC_ID_PCM_S16BE_PLANAR,
    CODEC_ID_PCM_S8,
    CODEC_ID_PCM_S8_PLANAR,
    CODEC_ID_PCM_U32LE,
    CODEC_ID_PCM_U32LE_PLANAR,
    CODEC_ID_PCM_U32BE,
    CODEC_ID_PCM_U32BE_PLANAR,
    CODEC_ID_PCM_U24LE,
    CODEC_ID_PCM_U24LE_PLANAR,
    CODEC_ID_PCM_U24BE,
    CODEC_ID_PCM_U24BE_PLANAR,
    CODEC_ID_PCM_U16LE,
    CODEC_ID_PCM_U16LE_PLANAR,
    CODEC_ID_PCM_U16BE,
    CODEC_ID_PCM_U16BE_PLANAR,
    CODEC_ID_PCM_U8,
    CODEC_ID_PCM_U8_PLANAR,
    CODEC_ID_PCM_F32LE,
    CODEC_ID_PCM_F32LE_PLANAR,
    CODEC_ID_PCM_F32BE,
    CODEC_ID_PCM_F32BE_PLANAR,
    CODEC_ID_PCM_F64LE,
    CODEC_ID_PCM_F64LE_PLANAR,
    CODEC_ID_PCM_F64BE,
    CODEC_ID_PCM_F64BE_PLANAR,
];

/// Measured quality; `None` for codecs outside `Codec`.
///
/// A lossy bitrate is not measured yet.
fn quality(params: &AudioCodecParameters, rate: u32) -> Option<AudioQuality> {
    let id = params.codec;
    // Containers report 0 bits for compressed audio; ALAC states its depth in the cookie.
    // A depth of 0, from either, means unknown.
    let cookie = || MagicCookie::read(params.extra_data.as_deref()?).ok().map(|c| c.bit_depth);
    let bits = params.bits_per_sample.and_then(|bits| u8::try_from(bits).ok()).filter(|&b| b > 0);
    let bits =
        if id == CODEC_ID_ALAC { bits.or_else(|| cookie().filter(|&b| b > 0)) } else { bits };
    let lossless = |codec| AudioQuality::Lossless { codec, bits, sample_rate: rate };
    let lossy = |codec| AudioQuality::Lossy { codec, bitrate_kbps: None };
    Some(match id {
        CODEC_ID_FLAC => lossless(Codec::Flac),
        CODEC_ID_ALAC => lossless(Codec::Alac),
        _ if PCM.contains(&id) => lossless(Codec::Pcm),
        CODEC_ID_MP1 => lossy(Codec::Mp1),
        CODEC_ID_MP2 => lossy(Codec::Mp2),
        CODEC_ID_MP3 => lossy(Codec::Mp3),
        CODEC_ID_AAC => lossy(Codec::Aac),
        CODEC_ID_VORBIS => lossy(Codec::Vorbis),
        CODEC_ID_OPUS => lossy(Codec::Opus),
        _ => return None,
    })
}
