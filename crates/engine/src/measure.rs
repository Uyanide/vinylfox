//! The payload average of a lossy stream: the bytes of its audio over its duration.
//!
//! The file's size would count covers, tags and attachments too.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use provider::{AudioQuality, Codec};
use symphonia::core::formats::FormatReader;
use symphonia::core::formats::well_known::{
    FORMAT_ID_ADTS, FORMAT_ID_ISOMP4, FORMAT_ID_MKV, FORMAT_ID_MP1, FORMAT_ID_MP2, FORMAT_ID_MP3,
    FORMAT_ID_OGG,
};

use crate::source::{self, AudioTrack};
use crate::{Error, TrackInfo, matroska};

/// Bytes searched past the ID3v2 tags for the first MPEG frame.
const MPEG_SYNC_SEARCH_BYTES: u64 = 64 * 1024;
/// Header packets before the first audio page, which starts a fresh page (Vorbis I 4.2.1,
/// RFC 7845 3).
const VORBIS_HEADER_PACKETS: usize = 3;
const OPUS_HEADER_PACKETS: usize = 2;
/// Layer III bitrates by header index; 0 is free format.
const MPEG1_LAYER3_KBPS: [u16; 15] =
    [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
const MPEG2_LAYER3_KBPS: [u16; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
const MPEG1_RATES: [u32; 3] = [44_100, 48_000, 32_000];

/// What the default audio track of the file at `path` is, lossy bitrate measured.
pub fn measure(path: &Path) -> Result<TrackInfo, Error> {
    let format = source::open_format(path)?;
    let mut audio = AudioTrack::of(format.as_ref())?;
    lossy(&mut audio.info, format.as_ref(), audio.id, path);
    Ok(audio.info)
}

/// Sets a lossy track's bitrate; a stream whose length the headers only estimate takes the
/// length its packets add up to.
pub(crate) fn lossy(info: &mut TrackInfo, format: &dyn FormatReader, track: u32, path: &Path) {
    if matches!(info.quality, Some(AudioQuality::Lossy { .. }))
        && let Ok(file) = File::open(path)
    {
        lossy_file(info, format, track, file, path.extension().and_then(|ext| ext.to_str()));
    }
}

pub(crate) fn lossy_file(
    info: &mut TrackInfo,
    format: &dyn FormatReader,
    track: u32,
    file: File,
    extension: Option<&str>,
) {
    let Some(AudioQuality::Lossy { codec, bitrate_kbps }) = &mut info.quality else {
        return;
    };
    // Other tracks share the container's byte counts.
    let single = format.tracks().len() == 1;
    let stated = if single { stated(format, *codec, &file) } else { Stated::Length };
    let (bytes, duration) = match stated {
        Stated::Bytes(bytes) => (bytes, info.duration),
        Stated::Length => match walk(file, extension, track) {
            Some(walked) => (walked.bytes, info.duration),
            None => return,
        },
        Stated::Nothing => match walk(file, extension, track) {
            Some(walked) => {
                info.duration = walked.duration.or(info.duration);
                (walked.bytes, info.duration)
            }
            None => return,
        },
    };
    *bitrate_kbps = duration.and_then(|duration| kbps(bytes, duration));
}

/// What the container's headers state about the audio stream.
enum Stated {
    /// Its byte count; the length is stated as well.
    Bytes(u64),
    /// Its length only.
    Length,
    /// Neither: symphonia estimates the length from the first frames.
    Nothing,
}

fn stated(format: &dyn FormatReader, codec: Codec, file: &File) -> Stated {
    let bytes = |bytes: Option<u64>| bytes.map_or(Stated::Length, Stated::Bytes);
    match format.format_info().format {
        FORMAT_ID_MP1 | FORMAT_ID_MP2 | FORMAT_ID_MP3 => mpeg(file).unwrap_or(Stated::Nothing),
        FORMAT_ID_ADTS => Stated::Nothing,
        FORMAT_ID_ISOMP4 => bytes(mdat_bytes(file)),
        FORMAT_ID_OGG => match codec {
            Codec::Vorbis => bytes(ogg_audio_bytes(file, VORBIS_HEADER_PACKETS)),
            Codec::Opus => bytes(ogg_audio_bytes(file, OPUS_HEADER_PACKETS)),
            _ => Stated::Length,
        },
        FORMAT_ID_MKV => bytes(matroska::cluster_bytes(file)),
        _ => Stated::Length,
    }
}

/// The counts of a Xing/Info or VBRI tag in the first frame; `None` without a tag.
///
/// symphonia reads the tag for the frame count but keeps the byte count to itself.
fn mpeg(file: &File) -> Option<Stated> {
    let mut file = BufReader::new(file);
    let mut start = 0;
    // ID3v2 tags may stand one after another.
    loop {
        let mut head = [0; 10];
        file.seek(SeekFrom::Start(start)).ok()?;
        file.read_exact(&mut head).ok()?;
        if &head[..3] != b"ID3" {
            break;
        }
        let size = head[6..].iter().fold(0, |size, &byte| size << 7 | u64::from(byte & 0x7F));
        let footer = if head[5] & 0x10 != 0 { 10 } else { 0 };
        start += 10 + size + footer;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.take(MPEG_SYNC_SEARCH_BYTES).read_to_end(&mut buf).ok()?;
    let at = buf.windows(4).position(is_frame_header)?;
    let frame = &buf[at..];
    let u32_at = |at: usize| Some(u32::from_be_bytes(frame.get(at..at + 4)?.try_into().ok()?));
    // Layer III only; the side information before the tag depends on version and channels.
    if (frame[1] >> 1) & 3 != 1 {
        return None;
    }
    let mpeg1 = (frame[1] >> 3) & 3 == 3;
    let mono = frame[3] >> 6 == 3;
    let xing = 4 + match (mpeg1, mono) {
        (true, false) => 32,
        (true, true) | (false, false) => 17,
        (false, true) => 9,
    };
    if matches!(frame.get(xing..xing + 4), Some(b"Xing" | b"Info")) {
        let flags = u32_at(xing + 4)?;
        let mut field = xing + 8;
        let mut next = |present: bool| {
            let value = present.then(|| u32_at(field)).flatten();
            field += if present { 4 } else { 0 };
            value
        };
        let frames = next(flags & 1 != 0);
        let bytes = next(flags & 2 != 0);
        // The count includes the frame holding the tag, which carries no audio.
        let audio = |bytes: u32| u64::from(bytes).checked_sub(frame_len(frame)?);
        return Some(match (frames, bytes.and_then(audio)) {
            (Some(_), Some(bytes)) => Stated::Bytes(bytes),
            (Some(_), None) => Stated::Length,
            (None, _) => Stated::Nothing,
        });
    }
    // VBRI sits 32 bytes past the header: version, delay and quality, then bytes and frames.
    const VBRI: usize = 36;
    if frame.get(VBRI..VBRI + 4) == Some(b"VBRI") {
        let bytes = u64::from(u32_at(VBRI + 10)?).checked_sub(frame_len(frame)?)?;
        return Some(Stated::Bytes(bytes));
    }
    None
}

/// Bytes of a Layer III frame, header included (ISO/IEC 11172-3, 13818-3).
fn frame_len(header: &[u8]) -> Option<u64> {
    let mpeg1 = (header[1] >> 3) & 3 == 3;
    let kbps = if mpeg1 { MPEG1_LAYER3_KBPS } else { MPEG2_LAYER3_KBPS };
    let kbps = u64::from(*kbps.get(usize::from(header[2] >> 4))?);
    let rate = u64::from(*MPEG1_RATES.get(usize::from((header[2] >> 2) & 3))?);
    // MPEG-2 halves the rate and the samples per frame; MPEG-2.5 halves the rate again.
    let (rate, samples) = match (header[1] >> 3) & 3 {
        3 => (rate, 1152),
        2 => (rate / 2, 576),
        _ => (rate / 4, 576),
    };
    let padding = u64::from((header[2] >> 1) & 1);
    (kbps > 0).then(|| samples / 8 * kbps * 1000 / rate + padding)
}

fn is_frame_header(bytes: &[u8]) -> bool {
    let sync = bytes[0] == 0xFF && bytes[1] & 0xE0 == 0xE0;
    let version = (bytes[1] >> 3) & 3 != 1;
    let layer = (bytes[1] >> 1) & 3 != 0;
    let bitrate = bytes[2] >> 4 != 15;
    let rate = (bytes[2] >> 2) & 3 != 3;
    sync && version && layer && bitrate && rate
}

/// The payload of every top-level `mdat` box.
fn mdat_bytes(file: &File) -> Option<u64> {
    let mut file = BufReader::new(file);
    let len = file.get_ref().metadata().ok()?.len();
    let (mut at, mut total, mut found) = (0, 0, false);
    while at + 8 <= len {
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0; 8];
        file.read_exact(&mut head).ok()?;
        let (size, header) = match u32::from_be_bytes(head[..4].try_into().ok()?) {
            // To the end of the file.
            0 => (len - at, 8),
            1 => {
                let mut large = [0; 8];
                file.read_exact(&mut large).ok()?;
                (u64::from_be_bytes(large), 16)
            }
            size => (u64::from(size), 8),
        };
        if size < header {
            return None;
        }
        if &head[4..] == b"mdat" {
            total += size - header;
            found = true;
        }
        at = at.checked_add(size)?;
    }
    found.then_some(total)
}

/// Everything from the first audio page on, page headers included.
fn ogg_audio_bytes(file: &File, header_packets: usize) -> Option<u64> {
    let mut file = BufReader::new(file);
    let len = file.get_ref().metadata().ok()?.len();
    let (mut at, mut packets) = (0, 0);
    while packets < header_packets {
        let mut head = [0; 27];
        file.read_exact(&mut head).ok()?;
        if &head[..4] != b"OggS" {
            return None;
        }
        let mut lacing = vec![0; usize::from(head[26])];
        file.read_exact(&mut lacing).ok()?;
        // A lacing value below 255 ends a packet.
        packets += lacing.iter().filter(|&&value| value < u8::MAX).count();
        let body: u64 = lacing.iter().map(|&value| u64::from(value)).sum();
        at += 27 + lacing.len() as u64 + body;
        file.seek(SeekFrom::Start(at)).ok()?;
    }
    len.checked_sub(at)
}

struct Walked {
    bytes: u64,
    duration: Option<Duration>,
}

/// Reads every packet of `track`; reads the whole file.
fn walk(mut file: File, extension: Option<&str>, track: u32) -> Option<Walked> {
    file.rewind().ok()?;
    let mut format = source::open_file(file, extension).ok()?;
    let time_base = format.tracks().iter().find(|each| each.id == track)?.time_base;
    let (mut bytes, mut units) = (0, 0);
    // A read error ends the stream, as it ends playback.
    while let Ok(Some(packet)) = format.next_packet() {
        if packet.track_id == track {
            bytes += packet.data.len() as u64;
            units += packet.dur.get();
        }
    }
    let duration = time_base.and_then(|base| base.calc_duration(units.into()));
    Some(Walked { bytes, duration: duration.and_then(source::std_duration) })
}

/// `None` when degenerate headers give no plausible rate (0, or beyond `u32`).
fn kbps(bytes: u64, duration: Duration) -> Option<u32> {
    let kbps = (bytes as f64 * 8.0 / 1000.0 / duration.as_secs_f64()).round();
    (1.0..=f64::from(u32::MAX)).contains(&kbps).then_some(kbps as u32)
}
