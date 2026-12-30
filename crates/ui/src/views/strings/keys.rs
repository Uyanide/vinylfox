use super::{ADD_TO_PLAYLIST, QUIT, page_label};
use crate::views::input::Edit;
use crate::views::keys::{Action, Scope};
use crate::views::page::Page;

pub const BACK_TO_LIST: &str = "返回歌单列表";
pub const BACK_OR_CLOSE: &str = "返回上一级或关闭";

/// What an action does, in the help and in key hints.
pub fn action(action: Action) -> &'static str {
    match action {
        Action::PagePlay => "播放页",
        Action::PageQueue => "队列页",
        Action::PageSearch => "搜索页",
        Action::PagePlaylists => "歌单页",
        Action::PageDiscover => "发现页",
        Action::LeaveStation => "离开电台",
        Action::DiscoverRefresh => "刷新",
        Action::RefreshLibrary => "刷新",
        Action::PageLocal => "本地页",
        Action::Quit => QUIT,
        Action::Detach => "后台",
        Action::Redraw => "重绘",
        Action::Help => "帮助",
        Action::Settings => "设置",
        Action::SettingsSwitch => "切换窗格",
        Action::Decrease => "上一个选项或减小数值",
        Action::Increase => "下一个选项或增大数值",
        Action::SettingsClose => "关闭设置",
        Action::SettingsAdd => "添加",
        Action::SettingsDelete => "删除",
        Action::ReloadAudio => "重新获取并播放当前曲目",
        Action::PlayPause => "播放/暂停",
        Action::Next => "下曲",
        Action::Previous => "上曲",
        Action::SeekBackward => "快退",
        Action::SeekForward => "快进",
        Action::VolumeDown => "音量减小",
        Action::VolumeUp => "音量增大",
        Action::Shuffle => "随机播放开关",
        Action::Repeat => "切换循环模式",
        Action::Lyrics => "歌词",
        Action::LyricsPrevious => "跳至上一句歌词",
        Action::LyricsNext => "跳至下一句歌词",
        Action::LyricsEarlier => "歌词提前",
        Action::LyricsLater => "歌词延后",
        Action::LyricsSearch => "搜索歌词",
        Action::LyricsSource => "切换来源",
        Action::LyricsReload => "清缓存并重取",
        Action::LyricsClose => "关闭窗口",
        Action::ResetLyrics => "重置歌词设置",
        Action::Like => "收藏/取消收藏",
        Action::Up => "上一项",
        Action::Down => "下一项",
        Action::First => "第一项",
        Action::Last => "最后一项",
        Action::PageUp => "上翻页",
        Action::PageDown => "下翻页",
        Action::Select => "选中/取消选中",
        Action::Confirm => "确认",
        Action::Search => "编辑",
        Action::SwitchSource | Action::DiscoverSource => "切换来源",
        Action::Expand => "展开/收起分组",
        Action::SearchAddTo | Action::DiscoverAddTo => ADD_TO_PLAYLIST,
        Action::SearchNext | Action::DiscoverNext | Action::AddNext => "插播",
        Action::RemoveNext => "移出插播，或本轮跳过",
        Action::SwitchPane | Action::DiscoverSwitch => "切换窗格",
        Action::Locate => "定位",
        Action::ClearQueue => "清空",
        Action::Filter => "筛选",
        Action::SaveSmart => "存为智能歌单",
        Action::PushTrack => "插播",
        Action::QueueAddTo | Action::LocalAddTo | Action::EntryAddTo => ADD_TO_PLAYLIST,
        Action::PlaylistsSwitch => "切换窗格",
        Action::CreatePlaylist => "新建",
        Action::RenamePlaylist => "重命名歌单",
        Action::Delete => "删除歌单，清空播放记录，或从歌单移出曲目",
        Action::MoveDown => "曲目下移",
        Action::MoveUp => "曲目上移",
        Action::PushEntry => "插播",
        Action::Relink => "重新关联缺失的曲目",
        Action::Rescan => "重新扫描",
        Action::HelpSearch => "搜索按键",
        Action::HelpClose => "关闭帮助",
        Action::FilterSwitch => "切换窗格",
        Action::FilterSearch => "搜索取值",
        Action::FilterExclude => "排除/包含当前维度的取值",
        Action::FilterClear => "清空当前维度",
        Action::FilterClearAll => "清空全部维度",
        Action::FilterClose => "关闭筛选",
    }
}

/// An action in the filter dialog's footer: short, as the help gives it in full.
///
/// `excluded` is the current dimension's mode; the exclude key reads as what it does next.
pub fn filter_hint(action: Action, excluded: bool) -> &'static str {
    match action {
        Action::Select => "选中",
        Action::FilterExclude if excluded => "包含",
        Action::FilterExclude => "排除",
        Action::FilterSearch => "搜索",
        Action::FilterClear => "清空",
        Action::FilterClearAll => "全部清空",
        Action::FilterSwitch => "切换",
        other => self::action(other),
    }
}

/// Section titles in the help.
pub fn scope(scope: Scope) -> &'static str {
    match scope {
        Scope::Global => "全局",
        Scope::List => "列表",
        Scope::Search => page_label(Page::Search),
        Scope::Discover => page_label(Page::Discover),
        Scope::Queue => page_label(Page::Queue),
        Scope::Playlists => page_label(Page::Playlists),
        Scope::Local => page_label(Page::Local),
        Scope::LyricsOverlay => "歌词窗口",
        Scope::HelpOverlay => "帮助窗口",
        Scope::SettingsOverlay => "设置窗口",
        Scope::FilterOverlay => "筛选窗口",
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
