use crate::views::page::Page;

pub fn page_label(page: Page) -> &'static str {
    match page {
        Page::Play => "播放",
        Page::Queue => "队列",
        Page::Discover => "发现",
        Page::Search => "搜索",
        Page::Playlists => "歌单",
        Page::Local => "本地",
    }
}

pub const QUIT: &str = "退出";

pub fn too_small(width: u16, height: u16, min_width: u16, min_height: u16) -> String {
    format!("终端太小: {width}x{height}, 至少需要 {min_width}x{min_height}")
}

/// Something the user asked for failed; the reason went to the log.
pub const COMMAND_FAILED: &str = "操作失败, 原因见日志";

pub const HELP_TITLE: &str = "按键";
/// Leads the help's query line.
pub const QUERY_PROMPT: &str = "/ ";
pub const INPUT_SECTION: &str = "输入框";
pub const CLOSE: &str = "关闭";
pub const NO_MATCHING_KEYS: &str = "没有匹配的按键";
pub fn config_file(path: &str) -> String {
    format!("配置文件: {path}")
}
