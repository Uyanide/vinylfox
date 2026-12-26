//! Every string the UI shows; Simplified Chinese.
//!
//! Controls are words, not icons: terminal fonts draw media symbols and emoji unevenly, and a
//! Nerd Font cannot be required.

mod catalog;
mod dialog;
mod discover;
mod filter;
mod frame;
mod keys;
mod local;
pub mod lyrics;
mod playback;
mod playlists;
mod queue;
mod relink;
mod search;
pub mod settings;
mod table;

use crate::views::key::Key;
pub use catalog::*;
pub use dialog::*;
pub use discover::*;
pub use filter::*;
pub use frame::*;
pub use keys::*;
pub use local::*;
pub use playback::*;
pub use playlists::*;
pub use queue::*;
pub use relink::*;
pub use search::*;
use store::refs::Total;
pub use table::*;

pub fn track_count(count: usize) -> String {
    format!("{count} 首")
}

/// A list's counts, the queue's source or a playlist: its length in tracks and in time; a
/// time missing some durations is a lower bound.
pub fn list_counts(tracks: usize, total: Option<Total>) -> String {
    let mut parts = vec![track_count(tracks)];
    match total {
        Some(total) if total.known == tracks && tracks > 0 => parts.push(clock(total.duration)),
        Some(total) if total.known > 0 => parts.push(format!("至少 {}", clock(total.duration))),
        _ => {}
    }
    parts.join(SEPARATOR)
}

/// Between status items on one line.
pub const SEPARATOR: &str = " · ";
/// Between the artists of one track.
pub const ARTIST_JOINER: &str = " / ";
/// Ends text cut to fit.
pub const ELLIPSIS: &str = "…";
/// Joins the keys of two actions hinted as one, such as moving down and up.
pub const KEY_JOINER: &str = "/";
/// A piece of a sentence that names keys, styled by what it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phrase {
    Word(String),
    /// A key that acts where the sentence is shown: a click on it presses it.
    Key(Key),
    /// A key the sentence tells to press elsewhere, on another page; here it is only text.
    Elsewhere(Key),
}

/// Tells to press `key` for `what`; an unbound key leaves nothing to tell.
fn press(key: Option<Key>, what: &str) -> Vec<Phrase> {
    let Some(key) = key else { return Vec::new() };
    vec![Phrase::Word("按 ".to_owned()), Phrase::Key(key), Phrase::Word(format!(" {what}"))]
}

pub const QUEUE_UNREAD: &str = "无法读取播放队列, 更换来源前保留原队列且不保存新改动";
pub const QUEUE_SAVE_FAILED: &str = "播放状态保存失败, 原因见日志";
pub const CANNOT_DETACH: &str = "这里无法转入后台";
pub const CONFIG_APPLIED: &str = "已应用配置文件的改动";
pub const CONFIG_INVALID: &str = "配置文件有误, 改动未生效, 原因见日志";
pub const SAVE_FAILED: &str = "设置保存失败, 原因见日志";

pub fn provider_unavailable(name: &str) -> String {
    format!("{name} 初始化失败，本次运行不可用")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::page::Page;
    use library::SyncStats;
    use provider::{AudioQuality, Codec};
    use std::time::Duration;

    #[test]
    fn choose_tracks_joins_pages_into_one_sentence() {
        let pages = [(Some("3".parse().unwrap()), Page::Search), (None, Page::Playlists)];
        let sentence: String = choose_tracks(&pages)
            .into_iter()
            .map(|phrase| match phrase {
                Phrase::Word(text) => text,
                Phrase::Key(key) | Phrase::Elsewhere(key) => key.to_string(),
            })
            .collect();
        assert_eq!(
            sentence,
            format!(
                "从 3 {} 或 {} 选择曲目播放",
                page_label(Page::Search),
                page_label(Page::Playlists)
            )
        );
    }

    #[test]
    fn scan_done_names_only_what_changed() {
        assert_eq!(
            scan_done(&SyncStats { unchanged: 5, ..SyncStats::default() }),
            "扫描完成, 曲库没有变化"
        );
        let stats = SyncStats { read: 2, lost: 1, ..SyncStats::default() };
        assert_eq!(scan_done(&stats), "扫描完成: 读取 2 · 缺失 1");
    }

    #[test]
    fn quality_and_clock() {
        let flac =
            AudioQuality::Lossless { codec: Codec::Flac, bits: Some(16), sample_rate: 44_100 };
        assert_eq!(quality(&flac), "FLAC 16/44.1");
        let hires =
            AudioQuality::Lossless { codec: Codec::Flac, bits: Some(24), sample_rate: 96_000 };
        assert_eq!(quality(&hires), "FLAC 24/96");
        let mp3 = AudioQuality::Lossy { codec: Codec::Mp3, bitrate_kbps: Some(152) };
        assert_eq!(quality(&mp3), "MP3 ~152k");
        assert_eq!(clock(Duration::from_secs(187)), "3:07");
        assert_eq!(clock(Duration::from_secs(3723)), "1:02:03");
    }
}
