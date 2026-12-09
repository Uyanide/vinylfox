//! Every string the UI shows; Simplified Chinese.

use crate::player::Notice;
use crate::ui::page::Page;

pub fn page_label(page: Page) -> &'static str {
    match page {
        Page::Play => "播放",
        Page::Queue => "队列",
        Page::Search => "搜索",
        Page::Playlists => "歌单",
        Page::Local => "本地",
    }
}

pub const QUIT: &str = "退出";

pub fn too_small(width: u16, height: u16, min_width: u16, min_height: u16) -> String {
    format!("终端太小: {width}x{height}, 至少需要 {min_width}x{min_height}")
}

pub fn track_count(count: usize) -> String {
    format!("{count} 首")
}

/// What a player notice tells the user; the reasons come from below the UI, untranslated.
pub fn notice(notice: &Notice) -> String {
    match notice {
        Notice::Unplayable { reason, .. } => format!("无法播放: {reason}"),
        Notice::NothingPlayable => "没有可播放的曲目, 已停止".to_owned(),
        Notice::Device(reason) => format!("输出设备: {reason}"),
    }
}
