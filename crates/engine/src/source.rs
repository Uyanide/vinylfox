//! Opens a source: container probe, decoder, layout and measured properties.

use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use provider::{AudioQuality, Codec, Input, Source};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::codecs::audio::well_known::*;
use symphonia::core::codecs::audio::{AudioCodecId, AudioCodecParameters, AudioDecoder};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use symphonia::core::units::{Time, TimeBase, Timestamp};
use symphonia_adapter_libopus::OpusDecoder;
use symphonia_common::apple::audio::alac::MagicCookie;

use crate::downmix::Downmix;
use crate::gain;
use crate::{Error, TrackInfo, measure};

// Decoded before a seek target and dropped, for codecs whose frames overlap earlier ones.
/// MPEG audio: two frames; one is measured enough.
const MPEG_PREROLL_FRAMES: u64 = 2 * 1152;
/// AAC: two frames; one is measured enough.
const AAC_PREROLL_FRAMES: u64 = 2 * 1024;
/// Opus: the preroll RFC 7845 recommends; the output converges, never matching exactly.
const OPUS_PREROLL: Duration = Duration::from_millis(80);

pub struct Track {
    pub monitor: Option<crate::download::Monitor>,
    pub format: Box<dyn FormatReader>,
    pub decoder: Box<dyn AudioDecoder>,
    pub id: u32,
    /// Source sample rate.
    pub rate: u32,
    pub info: TrackInfo,
    /// Built from the codec parameters when known, else from the first decoded buffer.
    pub downmix: Option<Downmix>,
    pub window: Window,
    /// Linear gain the stream's own header asks for, e.g. the Opus output gain.
    pub header_gain: f32,
}

/// The source frames to play, counted from the stream's time zero at the source rate.
pub struct Window {
    time_base: Option<TimeBase>,
    /// Timestamp of time zero; Ogg Opus timestamps count the pre-skip before it.
    shift: u64,
    rate: u32,
    /// Frames before this one are dropped.
    from: u64,
    /// Where the played part starts; positions and seeks count from here.
    start: u64,
    /// Where the played part ends; `None` plays to the end of the stream.
    end: Option<u64>,
    /// Frames decoded and dropped before a seek target.
    preroll: u64,
}

/// What these play wrong or not at all: `symphonia` 0.6.1 leaves AAC's encoder padding in (about
/// 80 ms a track), WebM Opus's end padding too, and rejects HE-AAC; `symphonia-adapter-libopus`
/// 0.3 rejects more than two channels.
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
    open_path(source, path, path.extension().and_then(|ext| ext.to_str()))
}

pub fn cached(source: &Source, extension: Option<&str>) -> Result<Track, Error> {
    let Input::File(path) = &source.input else {
        return Err(Error::Unsupported("cached input".into()));
    };
    open_path(source, path, extension)
}

fn open_path(source: &Source, path: &Path, extension: Option<&str>) -> Result<Track, Error> {
    let mut file = File::open(path).map_err(Error::Open)?;
    let format = open_file(file.try_clone().map_err(Error::Open)?, extension)?;
    let mut audio = AudioTrack::of(format.as_ref())?;
    if matches!(audio.info.quality, Some(AudioQuality::Lossy { .. })) {
        // Cloned handles share a cursor. Restore the demuxer's physical read-ahead position
        // after measurement, before any segment seek or decoding.
        let position = file.stream_position().map_err(Error::Open)?;
        file.rewind().map_err(Error::Open)?;
        measure::lossy_file(
            &mut audio.info,
            format.as_ref(),
            audio.id,
            file.try_clone().map_err(Error::Open)?,
            extension,
        );
        file.seek(SeekFrom::Start(position)).map_err(Error::Open)?;
    }
    build(source, format, audio)
}

pub fn stream(source: &Source, download: crate::download::Download) -> Result<Track, Error> {
    let Input::Http(input) = &source.input else {
        return Err(Error::Unsupported("stream input".into()));
    };
    let stream = MediaSourceStream::new(Box::new(download), Default::default());
    let format = probe(input.format.as_deref(), stream)?;
    let audio = AudioTrack::of(format.as_ref())?;
    build(source, format, audio)
}

fn build(
    source: &Source,
    format: Box<dyn FormatReader>,
    audio: AudioTrack,
) -> Result<Track, Error> {
    let mut params = audio.params.clone();
    let mut shift = 0;
    let mut header_gain = 1.0;
    if params.codec == CODEC_ID_OPUS {
        // Neither symphonia nor the adapter applies it, though RFC 7845 requires it.
        header_gain = params.extra_data.as_deref().and_then(opus_output_gain).unwrap_or(1.0);
        // The adapter drops the pre-skip from the first packet it decodes, wherever a seek put
        // it [code: `symphonia-adapter-libopus-0.3.0/src/lib.rs:156-162`]; the window drops it.
        params.extra_data = None;
        // Ogg timestamps count the pre-skip, stated as the delay; Matroska's leave it out.
        shift = audio.delay.map_or(0, u64::from);
    }
    let decoder = codecs().make_audio_decoder(&params, &AudioDecoderOptions::default())?;
    // Decoders amend the container's parameters from codec headers, e.g. AAC's ASC for rates
    // above MP4's 16-bit AudioSampleEntry limit.
    let decoded = decoder.codec_params();
    let rate = decoded
        .sample_rate
        .filter(|&r| r > 0)
        .or(Some(audio.rate).filter(|&r| r > 0))
        .ok_or_else(|| Error::Unsupported("unknown sample rate".into()))?;
    let channels = decoded.channels.as_ref().or(audio.params.channels.as_ref());
    let downmix = channels.map(Downmix::new).transpose()?;
    let preroll = preroll(audio.params.codec, rate);
    let AudioTrack { id, time_base, mut info, .. } = audio;
    info.channels = channels.map(|layout| layout.count());
    if let Some(AudioQuality::Lossless { sample_rate, bits, .. }) = &mut info.quality {
        *sample_rate = rate;
        if bits.is_none() {
            *bits = decoded.bits_per_sample.and_then(|b| u8::try_from(b).ok()).filter(|&b| b > 0);
        }
    }
    let window = Window { time_base, shift, rate, from: 0, start: 0, end: None, preroll };
    let mut track =
        Track { monitor: None, id, rate, info, downmix, format, decoder, window, header_gain };
    if let Some(segment) = source.segment {
        if time_base.is_none() {
            return Err(Error::Unsupported("part of a stream without timestamps".into()));
        }
        let (start, end) = (frames(segment.start, rate), segment.end.map(|end| frames(end, rate)));
        if end.is_some_and(|end| end <= start) {
            return Err(Error::Unsupported("empty segment".into()));
        }
        (track.window.start, track.window.end) = (start, end);
        let end = segment.end.or(track.info.duration);
        track.info.duration = end.map(|end| end.saturating_sub(segment.start));
        if start > 0 {
            // A preroll seek lands inside the stream even when the start lies past its end.
            if preroll > 0 {
                track.format.seek(SeekMode::Accurate, track.window.seek_point(start, id)?)?;
            }
            track.seek(Duration::ZERO)?;
        }
    }
    Ok(track)
}

impl Track {
    /// Seeks to `to` after the start of the played part, decoding a preroll before it.
    pub fn seek(&mut self, to: Duration) -> Result<(), Error> {
        let window = &mut self.window;
        let target = window.start.saturating_add(frames(to, window.rate));
        if window.end.is_some_and(|end| target >= end) {
            return Err(Error::Decode("seek past the end".into()));
        }
        let to = window.seek_point(target.saturating_sub(window.preroll), self.id)?;
        self.format.seek(SeekMode::Accurate, to)?;
        self.decoder.reset();
        window.from = target;
        Ok(())
    }
}

impl Window {
    /// Where to seek so that every frame from `frame` on is decoded: rounded down.
    fn seek_point(&self, frame: u64, track_id: u32) -> Result<SeekTo, Error> {
        Ok(match self.time_base {
            Some(base) => {
                let ts = u128::from(frame) * u128::from(base.denom.get())
                    / (u128::from(base.numer.get()) * u128::from(self.rate))
                    + u128::from(self.shift);
                let ts = Timestamp::new(i64::try_from(ts).unwrap_or(i64::MAX));
                SeekTo::Timestamp { ts, track_id }
            }
            None => {
                let nanos = u128::from(frame) * 1_000_000_000 / u128::from(self.rate);
                let time = Time::try_from_nanos_u128(nanos)
                    .ok_or_else(|| Error::Decode("seek target out of range".into()))?;
                SeekTo::Time { time, track_id: Some(track_id) }
            }
        })
    }

    /// The frames to play of `frames` decoded from `packet`, and whether the track ends there.
    ///
    /// Decoded frames start at the packet's timestamp plus its trim; streams without a time
    /// base play whole. Counting from where the seek landed would be a block late for Vorbis,
    /// which decodes nothing from the first packet after a reset.
    pub fn keep(&self, packet: &Packet, frames: usize) -> (Range<usize>, bool) {
        let first =
            self.time_base.zip(packet.pts.checked_add(packet.trim_start)).map(|(base, ts)| {
                let ts = i128::from(ts.get()) - i128::from(self.shift);
                let scaled = ts * i128::from(base.numer.get()) * i128::from(self.rate);
                let denom = i128::from(base.denom.get());
                (scaled + denom / 2).div_euclid(denom)
            });
        let Some(first) = first else { return (0..frames, false) };
        let count = frames as i128;
        let offset = |frame: u64| (i128::from(frame) - first).clamp(0, count) as usize;
        let start = offset(self.from);
        match self.end {
            Some(end) => (start..offset(end).max(start), first + count >= i128::from(end)),
            None => (start..frames, false),
        }
    }
}

/// Linear output gain of an `OpusHead`: Q7.8 dB at bytes 16-17, little endian.
fn opus_output_gain(head: &[u8]) -> Option<f32> {
    let bytes = head.strip_prefix(b"OpusHead")?.get(8..10)?;
    Some(gain::linear(f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 256.0))
}

/// Source frames in `time` at `rate`, rounded to the nearest.
fn frames(time: Duration, rate: u32) -> u64 {
    let frames = (time.as_nanos() * u128::from(rate) + 500_000_000) / 1_000_000_000;
    u64::try_from(frames).unwrap_or(u64::MAX)
}

/// Source frames to decode and drop before a seek target.
fn preroll(codec: AudioCodecId, rate: u32) -> u64 {
    match codec {
        CODEC_ID_MP1 | CODEC_ID_MP2 | CODEC_ID_MP3 => MPEG_PREROLL_FRAMES,
        CODEC_ID_AAC => AAC_PREROLL_FRAMES,
        CODEC_ID_OPUS => frames(OPUS_PREROLL, rate),
        _ => 0,
    }
}

/// `None` for a negative time or one beyond `u64` nanoseconds.
pub(crate) fn std_duration(time: Time) -> Option<Duration> {
    u64::try_from(time.as_nanos()).ok().map(Duration::from_nanos)
}

/// Reads the container headers; no decoder is created.
pub fn open_format(path: &Path) -> Result<Box<dyn FormatReader>, Error> {
    let file = File::open(path).map_err(Error::Open)?;
    open_file(file, path.extension().and_then(|ext| ext.to_str()))
}

pub fn open_file(file: File, extension: Option<&str>) -> Result<Box<dyn FormatReader>, Error> {
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    probe(extension, stream)
}

fn probe(
    extension: Option<&str>,
    stream: MediaSourceStream<'static>,
) -> Result<Box<dyn FormatReader>, Error> {
    let mut hint = Hint::new();
    if let Some(ext) = extension {
        hint.with_extension(ext);
    }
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
    /// Leading frames the container states as encoder delay, in timestamp units.
    pub delay: Option<u32>,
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
        let duration = duration.and_then(std_duration);
        let channels = params.channels.as_ref().map(|layout| layout.count());
        let info = TrackInfo { quality: quality(params, rate), duration, channels };
        let (id, time_base, delay) = (track.id, track.time_base, track.delay);
        Ok(Self { id, rate, time_base, params: params.clone(), delay, info })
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
/// A lossy bitrate is left to `measure`: the headers do not state it.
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
