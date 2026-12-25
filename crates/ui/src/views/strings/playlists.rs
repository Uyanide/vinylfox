use super::Phrase;
use crate::views::key::Key;
use crate::views::page::Page;
use store::playlists::{Kind, Playlist};

pub const FILTER_UNAVAILABLE: &str = "无法读取这张歌单的筛选条件";

/// Favorites, stored without a name.
pub const FAVORITES: &str = "我的收藏";
/// The play history, stored without a name.
pub const HISTORY: &str = "最近播放";
/// A playlist by its name; the built-in ones are stored without one.
pub fn playlist_name(playlist: &Playlist) -> &str {
    match playlist.kind {
        Kind::History => HISTORY,
        _ => playlist.name.as_deref().unwrap_or(FAVORITES),
    }
}

pub const HISTORY_EMPTY: &str = "还没有播放记录";
pub const CONFIRM_CLEAR_HISTORY: &str = "清空播放记录? 曲目仍留在曲库中";
pub const HISTORY_CLEARED: &str = "已清空播放记录";
/// Refuses to play a track of the history that left the library.
pub const TRACK_GONE: &str = "这首曲目已不在曲库中";
pub const START_GONE: &str = "所选曲目已无法播放";

/// Group labels in the Playlists page's list: the app's lists, and its smart playlists.
pub const REGULAR_GROUP: &str = "普通";
pub const SMART_GROUP: &str = "智能";
pub const PLAYLIST_EMPTY: &str = "歌单为空";
/// What an empty playlist suggests: adding tracks on `pages`, each with the key it goes to
/// and the key it adds with; one adding key shared by all is said once.
pub fn add_tracks_on(pages: &[(Option<Key>, Page, Key)]) -> Vec<Phrase> {
    let Some(&(_, _, first)) = pages.first() else { return Vec::new() };
    let shared = pages.iter().all(|&(_, _, key)| key == first);
    let press = |phrases: &mut Vec<Phrase>, key: Key| {
        phrases.push(Phrase::Word(" 按 ".to_owned()));
        phrases.push(Phrase::Elsewhere(key));
    };
    let mut phrases = vec![Phrase::Word("在 ".to_owned())];
    for (at, (page_key, page, key)) in pages.iter().enumerate() {
        if at > 0 {
            phrases.push(Phrase::Word(" 或 ".to_owned()));
        }
        if let Some(page_key) = page_key {
            phrases.push(Phrase::Key(*page_key));
            phrases.push(Phrase::Word(" ".to_owned()));
        }
        phrases.push(Phrase::Word(page.label().to_owned()));
        if !shared {
            press(&mut phrases, *key);
        }
    }
    if shared {
        press(&mut phrases, first);
    }
    phrases.push(Phrase::Word(" 加入曲目".to_owned()));
    phrases
}

pub const SAVE_SMART_TITLE: &str = "存为智能歌单";
pub const PLAYLIST_NAME_PROMPT: &str = "名称: ";
pub fn smart_saved(name: &str) -> String {
    format!("已保存智能歌单「{name}」")
}

pub const NAME_TAKEN: &str = "已有同名歌单";
pub const NAME_EMPTY: &str = "名称不能为空";

pub const NEW_PLAYLIST_TITLE: &str = "新建歌单";
pub const RENAME_PLAYLIST_TITLE: &str = "重命名歌单";
pub const CREATE: &str = "新建";
pub const RENAME: &str = "重命名";
pub fn created(name: &str) -> String {
    format!("已新建歌单「{name}」")
}

pub fn renamed(name: &str) -> String {
    format!("已重命名为「{name}」")
}

pub fn deleted(name: &str) -> String {
    format!("已删除歌单「{name}」")
}

/// Asks before a playlist goes; its tracks stay in the library.
pub fn confirm_delete(name: &str) -> String {
    format!("删除歌单「{name}」? 曲目仍留在曲库中")
}

pub const ADD_TO_PLAYLIST: &str = "加入歌单";
pub const ADD: &str = "加入";
pub const NO_OTHER_PLAYLISTS: &str = "没有其他可加入的歌单";
/// The picker's line on what it adds: a track by its title, several by their count.
pub fn adding(title: Option<&str>, count: usize) -> String {
    match title {
        Some(title) => format!("将「{title}」加入:"),
        None => format!("将 {count} 首曲目加入:"),
    }
}

/// What adding tracks to the playlist `name` did: those added, those already in it, those
/// gone from the library meanwhile.
pub fn added(name: &str, added: usize, present: usize, gone: usize) -> String {
    let mut parts = Vec::new();
    match (added, present + gone) {
        (0, _) => {}
        (1, 0) => parts.push(format!("已加入「{name}」")),
        (added, _) => parts.push(format!("已将 {added} 首加入「{name}」")),
    }
    match (added, present, gone) {
        (0, 1, 0) => parts.push(format!("已在「{name}」中, 已跳过")),
        (_, 0, _) => {}
        (_, present, _) => parts.push(format!("{present} 首已在歌单中, 已跳过")),
    }
    if gone > 0 {
        parts.push(format!("{gone} 首已不在曲库中"));
    }
    parts.join(", ")
}
