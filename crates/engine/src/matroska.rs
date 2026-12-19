//! Matroska tags as written in practice (by the spec, and by ffmpeg), and what symphonia
//! parses but does not expose, read by hand.
//!
//! ffmpeg puts the title into the segment info and the other tags at album level under its own
//! names (`ALBUM`, `ALBUM_ARTIST`, `DISC`, `REPLAYGAIN_TRACK_GAIN`); spec values win.

use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::path::Path;

use symphonia::core::meta::{RawValue, Tag};

use crate::probe::{Tags, text};

/// Longest Matroska segment title read; anything longer is not a title.
const MATROSKA_TITLE_MAX_BYTES: u64 = 64 * 1024;

const ID_EBML: u32 = 0x1A45_DFA3;
const ID_SEGMENT: u32 = 0x1853_8067;
const ID_INFO: u32 = 0x1549_A966;
const ID_TITLE: u32 = 0x7BA9;
const ID_CLUSTER: u32 = 0x1F43_B675;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    Track,
    /// A disc, in music.
    Part,
    Album,
    Other,
}

/// One simple tag: target level, upper-case name, value.
struct Item<'a> {
    level: Level,
    name: String,
    value: &'a str,
}

pub fn tags(path: &Path, tags: &[Tag]) -> Tags {
    let items: Vec<Item> = tags.iter().filter_map(item).collect();
    let all = |level: Option<Level>, name: &str| -> Vec<String> {
        let matching = items.iter().filter(|item| level.is_none_or(|level| item.level == level));
        matching.filter(|item| item.name == name).filter_map(|item| text(item.value)).collect()
    };
    let one = |level, name| all(level, name).into_iter().next();
    let number = |level, name| all(level, name).iter().find_map(|value| parse_number(value));
    let or = |list: Vec<String>, other: Vec<String>| if list.is_empty() { other } else { list };
    // ffmpeg writes no track level; without one, album-level part numbers count tracks.
    let has_track_level = items.iter().any(|item| item.level == Level::Track);
    let track = Some(Level::Track);
    let album = Some(Level::Album);
    let album_part = if has_track_level { None } else { number(album, "PART_NUMBER") };
    Tags {
        title: one(track, "TITLE").or_else(|| segment_title(path)),
        // Higher levels apply to lower ones lacking their own value.
        artists: or(all(track, "ARTIST"), all(album, "ARTIST")),
        album: one(album, "TITLE").or_else(|| one(None, "ALBUM")),
        // Only ffmpeg writes `ALBUM_ARTIST`; its album-level `ARTIST` is the track artist then.
        album_artists: or(all(None, "ALBUM_ARTIST"), all(album, "ARTIST")),
        disc: number(Some(Level::Part), "PART_NUMBER").or_else(|| number(None, "DISC")),
        track: number(track, "PART_NUMBER").or(album_part),
        track_gain: one(track, "REPLAYGAIN_GAIN").or_else(|| one(None, "REPLAYGAIN_TRACK_GAIN")),
        track_peak: one(track, "REPLAYGAIN_PEAK").or_else(|| one(None, "REPLAYGAIN_TRACK_PEAK")),
        album_gain: one(album, "REPLAYGAIN_GAIN").or_else(|| one(None, "REPLAYGAIN_ALBUM_GAIN")),
        album_peak: one(album, "REPLAYGAIN_PEAK").or_else(|| one(None, "REPLAYGAIN_ALBUM_PEAK")),
        r128_track_gain: one(None, "R128_TRACK_GAIN"),
        r128_album_gain: one(None, "R128_ALBUM_GAIN"),
    }
}

/// Splits symphonia's raw key `TARGET@NAME`; nested tags (`NAME/SUB`) are skipped.
fn item(tag: &Tag) -> Option<Item<'_>> {
    let RawValue::String(value) = &tag.raw.value else { return None };
    let (target, name) = tag.raw.key.split_once('@').unwrap_or(("", &tag.raw.key));
    if name.contains('/') {
        return None;
    }
    // Names per target value from the spec; symphonia picks the video ones when any track
    // is video, such as a cover. A missing target means the default, 50.
    let level = match target.to_ascii_uppercase().as_str() {
        "" | "ALBUM" | "OPERA" | "CONCERT" | "MOVIE" | "EPISODE" => Level::Album,
        "PART" | "SESSION" => Level::Part,
        "TRACK" | "SONG" | "CHAPTER" => Level::Track,
        _ => Level::Other,
    };
    Some(Item { level, name: name.to_ascii_uppercase(), value })
}

/// `3` or `3/12`.
fn parse_number(value: &str) -> Option<u32> {
    value.split('/').next()?.trim().parse().ok()
}

/// Bytes the clusters take, their block headers included; `None` when one has no size.
pub(crate) fn cluster_bytes(file: &File) -> Option<u64> {
    let (mut reader, size) = segment(file)?;
    let len = reader.get_ref().metadata().ok()?.len();
    let start = reader.stream_position().ok()?;
    let end = size.map_or(len, |size| start.saturating_add(size).min(len));
    let mut total = 0;
    while reader.stream_position().ok()? < end {
        let (id, size) = header(&mut reader)?;
        let size = size?;
        if id == ID_CLUSTER {
            total += size;
        }
        reader.seek_relative(i64::try_from(size).ok()?).ok()?;
    }
    Some(total)
}

/// A reader at the start of the segment's children, and the segment's size when known.
fn segment(file: &File) -> Option<(BufReader<&File>, Option<u64>)> {
    let mut reader = BufReader::new(file);
    let (id, size) = header(&mut reader)?;
    if id != ID_EBML {
        return None;
    }
    reader.seek_relative(i64::try_from(size?).ok()?).ok()?;
    let (id, size) = header(&mut reader)?;
    (id == ID_SEGMENT).then_some((reader, size))
}

/// The segment title: symphonia parses it but does not expose it.
fn segment_title(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let (mut reader, _) = segment(&file)?;
    // Info comes before the first cluster; an element of unknown size cannot be skipped.
    let info_end = loop {
        let (id, size) = header(&mut reader)?;
        match id {
            ID_INFO => break reader.stream_position().ok()?.checked_add(size?)?,
            ID_CLUSTER => return None,
            _ => reader.seek_relative(i64::try_from(size?).ok()?).ok()?,
        }
    };
    while reader.stream_position().ok()? < info_end {
        let (id, size) = header(&mut reader)?;
        let size = size?;
        if id == ID_TITLE {
            if size > MATROSKA_TITLE_MAX_BYTES {
                return None;
            }
            let mut bytes = vec![0; usize::try_from(size).ok()?];
            reader.read_exact(&mut bytes).ok()?;
            // Strings may be padded with zero bytes.
            let title = String::from_utf8_lossy(&bytes);
            return text(title.trim_end_matches('\0'));
        }
        reader.seek_relative(i64::try_from(size).ok()?).ok()?;
    }
    None
}

/// Element id and size; the size is `None` when unknown.
fn header(reader: &mut impl Read) -> Option<(u32, Option<u64>)> {
    let first = byte(reader)?;
    let len = first.leading_zeros() as usize + 1;
    if len > 4 {
        return None;
    }
    let mut id = u32::from(first);
    for _ in 1..len {
        id = id << 8 | u32::from(byte(reader)?);
    }
    let first = byte(reader)?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return None;
    }
    let mask = 0xFF_u8.checked_shr(len as u32).unwrap_or(0);
    let mut size = u64::from(first & mask);
    let mut unknown = first & mask == mask;
    for _ in 1..len {
        let next = byte(reader)?;
        unknown &= next == 0xFF;
        size = size << 8 | u64::from(next);
    }
    Some((id, (!unknown).then_some(size)))
}

fn byte(reader: &mut impl Read) -> Option<u8> {
    let mut byte = [0];
    reader.read_exact(&mut byte).ok()?;
    Some(byte[0])
}
