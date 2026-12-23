use super::{FAVORITES, HISTORY, Phrase};
use crate::views::key::Key;
use crate::views::page::Page;
use ::queue::Repeat;
use playback::state::Source;

/// Titles the Queue page's pane of what plays next, in order.
pub const NEXT_UP: &str = "待播";
/// Beside that title while repeat is on; under repeat-one the pane lists what a manual
/// next plays.
pub fn repeat_state(repeat: Repeat) -> Option<&'static str> {
    match repeat {
        Repeat::Off => None,
        Repeat::All => Some("列表循环"),
        Repeat::One => Some("单曲循环"),
    }
}

pub const QUEUE_EMPTY: &str = "队列为空";

/// What the empty queue suggests: choosing tracks on `pages`, each by its key when bound.
pub fn choose_tracks(pages: &[(Option<Key>, Page)]) -> Vec<Phrase> {
    let mut phrases = vec![Phrase::Word("从 ".to_owned())];
    for (at, (key, page)) in pages.iter().enumerate() {
        let joiner = match at {
            0 => "",
            _ if at + 1 == pages.len() => " 或 ",
            _ => "、",
        };
        phrases.push(Phrase::Word(joiner.to_owned()));
        if let Some(key) = key {
            phrases.push(Phrase::Key(*key));
            phrases.push(Phrase::Word(" ".to_owned()));
        }
        phrases.push(Phrase::Word(page.label().to_owned()));
    }
    phrases.push(Phrase::Word(" 选择曲目播放".to_owned()));
    phrases
}

/// The queue pane over a source with no entries, while 待播 still lists something.
pub const SOURCE_EMPTY: &str = "没有曲目";
/// State of the queue's source beside its name.
pub const BOUND: &str = "已绑定";
pub const DELETED: &str = "已删除";

/// The source the queue plays, as its header names it.
pub fn source(source: Option<&Source>) -> String {
    match source {
        Some(Source::Station { name, .. }) if name.is_empty() => "电台".into(),
        Some(Source::Station { name, .. }) => format!("电台「{name}」"),
        Some(Source::Collection { name }) => name.clone(),
        Some(Source::Playlist { name, .. }) => {
            format!("歌单「{}」", name.as_deref().unwrap_or(FAVORITES))
        }
        Some(Source::Smart { name, .. }) => format!("智能歌单「{name}」"),
        Some(Source::History) => HISTORY.to_owned(),
        Some(Source::Deleted { name }) => format!("歌单「{name}」"),
        Some(Source::Filter { name }) => format!("本地「{name}」"),
        Some(Source::Search { name }) => format!("搜索「{name}」"),
        Some(Source::Album { name }) => format!("专辑「{name}」"),
        Some(Source::ArtistHotTracks { name }) => format!("艺术家「{name}」热门曲目"),
        Some(Source::RemotePlaylist { name }) => format!("歌单「{name}」"),
        Some(Source::Unknown(_)) | None => "队列".to_owned(),
    }
}

/// Asks before the queue is emptied: playback stops and the source goes with it.
pub const CONFIRM_CLEAR_QUEUE: &str = "清空队列并停止播放? ";
