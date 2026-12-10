//! Every string the UI shows; Simplified Chinese.

use crate::player::Notice;
use crate::ui::input::Edit;
use crate::ui::keys::{Action, Scope};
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

/// What a player notice tells the user; a lower layer's reason goes only to the log.
pub fn notice(notice: &Notice) -> String {
    match notice {
        Notice::Unplayable { .. } => "有曲目无法播放, 原因见日志".to_owned(),
        Notice::NothingPlayable => "没有可播放的曲目, 已停止".to_owned(),
        Notice::DeviceMissing { requested } => format!("找不到输出设备 {requested}, 改用默认设备"),
        Notice::DeviceLost { .. } => "输出设备已断开, 播放暂停".to_owned(),
    }
}

/// What an action does, in the help and in key hints.
pub fn action(action: Action) -> &'static str {
    match action {
        Action::PagePlay => "播放页",
        Action::PageQueue => "队列页",
        Action::PageSearch => "搜索页",
        Action::PagePlaylists => "歌单页",
        Action::PageLocal => "本地页",
        Action::Quit => QUIT,
        Action::Help => "帮助",
        Action::PlayPause => "播放/暂停",
        Action::Next => "下一首",
        Action::Previous => "上一首",
        Action::SeekBackward => "快退",
        Action::SeekForward => "快进",
        Action::VolumeDown => "音量减小",
        Action::VolumeUp => "音量增大",
        Action::Shuffle => "随机播放开关",
        Action::Repeat => "切换循环模式",
        Action::Up => "上移",
        Action::Down => "下移",
        Action::First => "第一项",
        Action::Last => "最后一项",
        Action::PageUp => "上翻页",
        Action::PageDown => "下翻页",
        Action::Confirm => "确认",
        Action::Rescan => "重新扫描曲库",
        Action::HelpSearch => "搜索按键",
        Action::HelpClose => "关闭帮助",
    }
}

/// Section titles in the help.
pub fn scope(scope: Scope) -> &'static str {
    match scope {
        Scope::Global => "全局",
        Scope::List => "列表",
        Scope::Local => page_label(Page::Local),
        Scope::HelpOverlay => "帮助窗口",
    }
}

pub fn edit(edit: Edit) -> &'static str {
    match edit {
        Edit::Left => "光标左移",
        Edit::Right => "光标右移",
        Edit::Home => "光标移到开头",
        Edit::End => "光标移到末尾",
        Edit::Backspace => "删除前一个字",
        Edit::Delete => "删除后一个字",
        Edit::DeleteWord => "删除前一个词",
        Edit::DeleteToStart => "删除光标前全部",
        Edit::Submit => "确认并离开输入框",
        Edit::Leave => "离开输入框",
    }
}

pub const HELP_TITLE: &str = "按键";
/// Leads the help's query line.
pub const QUERY_PROMPT: &str = "/ ";
pub const INPUT_SECTION: &str = "输入框";
pub const CLOSE: &str = "关闭";
pub const NO_MATCHING_KEYS: &str = "没有匹配的按键";
pub const RESCAN_STARTED: &str = "开始重新扫描曲库";

pub fn config_file(path: &str) -> String {
    format!("配置文件: {path}")
}
