use super::{ARTIST_JOINER, Phrase, SEPARATOR, mark, playback::codec_name, press, quality};
use crate::views::key::Key;
use library::catalog::Name;
use provider::AudioQuality;
use store::filter::{Dimension, Quality};
use store::index::codec_by_name;

/// The state choice of tracks without a mark.
const NORMAL_STATE: &str = "正常";

/// A filter dimension, in the filter line and the filter dialog.
pub fn dimension(dimension: Dimension) -> &'static str {
    match dimension {
        Dimension::Directory => "目录",
        Dimension::Artist => "艺术家",
        Dimension::AlbumArtist => "专辑艺术家",
        Dimension::Album => "专辑",
        Dimension::Format => "格式",
        Dimension::Quality => "音质",
        Dimension::State => "状态",
    }
}

/// A filter choice by what it is called; codecs and qualities as tracks show them.
///
/// An album goes with its album artists, or its folder without any: titles alone repeat.
pub fn choice(name: &Name) -> String {
    match name {
        Name::Plain(name) => name.clone(),
        Name::Album { title, artists, folder } => {
            let by = if artists.is_empty() { folder.clone() } else { artists.join(ARTIST_JOINER) };
            format!("{title}{SEPARATOR}{by}")
        }
        Name::Format(name) => {
            codec_by_name(name).map_or_else(|| name.clone(), |c| codec_name(c).to_owned())
        }
        Name::Quality(quality) => filter_quality(quality),
        Name::State(state) => state.mark().map_or(NORMAL_STATE, self::mark).to_owned(),
    }
}

/// A quality choice, labelled like a track's quality: a snapped step reads `MP3 ~160k`.
fn filter_quality(choice: &Quality) -> String {
    let shown = match choice {
        Quality::Lossy { codec, bitrate_kbps } => codec_by_name(codec)
            .map(|codec| AudioQuality::Lossy { codec, bitrate_kbps: *bitrate_kbps }),
        Quality::Lossless { codec, bits, sample_rate } => codec_by_name(codec)
            .map(|codec| AudioQuality::Lossless { codec, bits: *bits, sample_rate: *sample_rate }),
    };
    match (shown, choice) {
        (Some(shown), _) => quality(&shown),
        (None, Quality::Lossy { codec, .. } | Quality::Lossless { codec, .. }) => codec.clone(),
    }
}

/// Between the chosen values of one dimension in the filter line.
pub const VALUE_JOINER: &str = "、";
/// The filter line without any filter.
pub const ALL_TRACKS: &str = "全部曲目";
/// A dimension's label and its chosen values in the filter line; an exclusion leads the
/// values, drawn as they are, so it stands apart from the faint labels.
pub fn filter_part(dimension: Dimension, excluded: bool, values: &[String]) -> (String, String) {
    let excluded = if excluded { "排除 " } else { "" };
    (
        format!("{}: ", self::dimension(dimension)),
        format!("{excluded}{}", values.join(VALUE_JOINER)),
    )
}

/// Counts of a filtered list: the matches of the library's tracks.
pub fn filtered_count(matched: usize, all: usize) -> String {
    format!("{matched} / {all} 首")
}

pub const NO_MATCHES: &str = "没有符合筛选的曲目";
/// What a filter without matches suggests: changing it.
pub fn change_filter(key: Option<Key>) -> Vec<Phrase> {
    press(key, "修改筛选")
}

pub const FILTER_TITLE: &str = "筛选";
pub const NO_CHOICES: &str = "没有可选的值";
/// A chosen value's mark in the filter dialog, a checkbox.
pub const CHOSEN: &str = "[x] ";
pub const NOT_CHOSEN: &str = "[ ] ";
/// A value chosen in a dimension that excludes its values.
pub const EXCLUDED: &str = "[-] ";
/// Beside a dimension that excludes its values, before their count.
pub const EXCLUDING: &str = "-";
