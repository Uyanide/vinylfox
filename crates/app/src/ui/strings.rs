//! Every string the UI shows; Simplified Chinese.

use std::time::Duration;

use provider::{AudioQuality, Codec};

use crate::library::catalog::Name;
use crate::library::filter::{Dimension, Quality};
use crate::library::index::Mark;
use crate::library::index::codec_by_name;
use crate::library::{SyncFailure, SyncStats};
use crate::player::Notice;
use crate::queue::Repeat;
use crate::refs::Total;
use crate::state::Source;
use crate::ui::input::Edit;
use crate::ui::keys::{Action, Scope};
use crate::ui::layout::Column;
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
        Action::Settings => "设置",
        Action::SettingsSwitch => "切换窗格",
        Action::Decrease => "上一个选项或减小数值",
        Action::Increase => "下一个选项或增大数值",
        Action::SettingsClose => "关闭设置",
        Action::SettingsAdd => "添加",
        Action::SettingsDelete => "删除",
        Action::PlayPause => "播放/暂停",
        Action::Next => "下曲",
        Action::Previous => "上曲",
        Action::SeekBackward => "快退",
        Action::SeekForward => "快进",
        Action::VolumeDown => "音量减小",
        Action::VolumeUp => "音量增大",
        Action::Shuffle => "随机播放开关",
        Action::Repeat => "切换循环模式",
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
        Action::SwitchSource => "切换来源",
        Action::Expand => "展开/收起分组",
        Action::SearchAddTo => ADD_TO_PLAYLIST,
        Action::SearchNext | Action::AddNext => "插播",
        Action::RemoveNext => "移出插播, 或本轮跳过",
        Action::SwitchPane => "切换窗格",
        Action::Locate => "定位",
        Action::ClearQueue => "清空",
        Action::Filter => "筛选",
        Action::SaveSmart => "存为智能歌单",
        Action::PushTrack => "插播",
        Action::QueueAddTo | Action::LocalAddTo | Action::EntryAddTo => ADD_TO_PLAYLIST,
        Action::PlaylistsSwitch => "切换窗格",
        Action::CreatePlaylist => "新建",
        Action::RenamePlaylist => "重命名歌单",
        Action::Delete => "删除歌单, 或从歌单移出曲目",
        Action::MoveDown => "曲目下移",
        Action::MoveUp => "曲目上移",
        Action::PushEntry => "插播",
        Action::Relink => "重新关联缺失的曲目",
        Action::Rescan => "重新扫描曲库",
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
        Scope::Queue => page_label(Page::Queue),
        Scope::Playlists => page_label(Page::Playlists),
        Scope::Local => page_label(Page::Local),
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

/// Between status items on one line.
pub const SEPARATOR: &str = " · ";
/// Between the artists of one track.
pub const ARTIST_JOINER: &str = " / ";
/// Ends text cut to fit.
pub const ELLIPSIS: &str = "…";
pub const NOT_PLAYING: &str = "未在播放";
/// A current track the store no longer knows.
pub const UNKNOWN_TRACK: &str = "未知曲目";
/// Stands where quality is shown, until the chosen track is heard.
pub const LOADING: &str = "加载中";
pub const VOLUME: &str = "音量";
/// Something the user asked for failed; the reason went to the log.
pub const COMMAND_FAILED: &str = "操作失败, 原因见日志";

/// Labels of the playback controls; each names its control, whatever state it is in.
pub const PREVIOUS: &str = "上曲";
pub const NEXT: &str = "下曲";
pub const PLAY: &str = "播放";
pub const SHUFFLE: &str = "随机";
pub const FAVORITE: &str = "收藏";

/// The repeat control's label; all of one width, so the controls never shift.
pub fn repeat(repeat: Repeat) -> &'static str {
    match repeat {
        Repeat::Off | Repeat::All => "循环",
        Repeat::One => "单曲",
    }
}

/// Where a track comes from: its provider's name, `None` for a provider this build does not
/// have.
pub fn provider(name: Option<&'static str>) -> &'static str {
    name.unwrap_or("未知来源")
}

/// A volume (`0.0..=1.0`) as a percent, right-aligned in three cells so the bar keeps its
/// width.
pub fn volume_level(volume: f32) -> String {
    format!("{:>3}", (volume * 100.0).round() as u32)
}

/// `3:07`, or `1:02:03` from an hour on.
pub fn clock(time: Duration) -> String {
    let secs = time.as_secs();
    let (hours, minutes, seconds) = (secs / 3600, secs / 60 % 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// `FLAC 16/44.1`, `MP3 ~152k`: what the stream is, whatever part of it plays; a lossy bitrate
/// is the whole stream's average, never a fixed rate.
pub fn quality(quality: &AudioQuality) -> String {
    match *quality {
        AudioQuality::Lossy { codec, bitrate_kbps } => match bitrate_kbps {
            Some(kbps) => format!("{} ~{kbps}k", codec_name(codec)),
            None => codec_name(codec).to_owned(),
        },
        AudioQuality::Lossless { codec, bits, sample_rate } => {
            let khz = f64::from(sample_rate) / 1000.0;
            match bits {
                Some(bits) => format!("{} {bits}/{khz}", codec_name(codec)),
                None => format!("{} {khz}kHz", codec_name(codec)),
            }
        }
    }
}

/// The bitrate of what was just heard.
pub fn live_bitrate(kbps: u32) -> String {
    format!("{kbps} kbps")
}

fn codec_name(codec: Codec) -> &'static str {
    match codec {
        Codec::Mp1 => "MP1",
        Codec::Mp2 => "MP2",
        Codec::Mp3 => "MP3",
        Codec::Aac => "AAC",
        Codec::Vorbis => "Vorbis",
        Codec::Opus => "Opus",
        Codec::Flac => "FLAC",
        Codec::Alac => "ALAC",
        Codec::Pcm => "PCM",
        Codec::Ape => "APE",
        Codec::WavPack => "WavPack",
        Codec::Tta => "TTA",
        Codec::Dsd => "DSD",
        Codec::Wma => "WMA",
        Codec::Musepack => "Musepack",
        _ => "?",
    }
}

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
/// Row hints in the Queue and Playlists pages' pane titles and on the Local page's filter
/// line, for the row under the cursor.
pub const ROW_PLAY: &str = "播放";
pub const ROW_REMOVE: &str = "移出";
pub const ROW_SKIP: &str = "跳过";
pub const ROW_RELINK: &str = "重新关联";
pub const ROW_RENAME: &str = "重命名";
pub const ROW_DELETE: &str = "删除";
pub const ROW_MOVE: &str = "移动";
/// Joins the keys of two actions hinted as one, such as moving down and up.
pub const KEY_JOINER: &str = "/";
pub const QUEUE_EMPTY: &str = "队列为空";

/// A piece of a sentence that names keys, styled by what it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phrase {
    Word(String),
    Key(String),
}

/// What the empty queue suggests: choosing tracks on `pages`, each by its key when bound.
pub fn choose_tracks(pages: &[(Option<String>, Page)]) -> Vec<Phrase> {
    let mut phrases = vec![Phrase::Word("从 ".to_owned())];
    for (at, (key, page)) in pages.iter().enumerate() {
        let joiner = match at {
            0 => "",
            _ if at + 1 == pages.len() => " 或 ",
            _ => "、",
        };
        phrases.push(Phrase::Word(joiner.to_owned()));
        if let Some(key) = key {
            phrases.push(Phrase::Key(key.clone()));
            phrases.push(Phrase::Word(" ".to_owned()));
        }
        phrases.push(Phrase::Word(page.label().to_owned()));
    }
    phrases.push(Phrase::Word(" 选择曲目播放".to_owned()));
    phrases
}
/// The queue pane over a source with no entries, while 待播 still lists something.
pub const SOURCE_EMPTY: &str = "没有曲目";
/// Favorites, stored without a name.
pub const FAVORITES: &str = "我的收藏";
/// State of the queue's source beside its name.
pub const BOUND: &str = "已绑定";
pub const DELETED: &str = "已删除";

/// The source the queue plays, as its header names it.
pub fn source(source: Option<&Source>) -> String {
    match source {
        Some(Source::Playlist { name, .. }) => {
            format!("歌单「{}」", name.as_deref().unwrap_or(FAVORITES))
        }
        Some(Source::Smart { name, .. }) => format!("智能歌单「{name}」"),
        Some(Source::Deleted { name }) => format!("歌单「{name}」"),
        Some(Source::Filter { name }) => format!("本地「{name}」"),
        Some(Source::Search { name }) => format!("搜索「{name}」"),
        Some(Source::Album { name }) => format!("专辑「{name}」"),
        Some(Source::ArtistHotTracks { name }) => format!("艺术家「{name}」热门曲目"),
        Some(Source::RemotePlaylist { name }) => format!("歌单「{name}」"),
        Some(Source::Unknown(_)) | None => "队列".to_owned(),
    }
}

/// A playlist by its name; Favorites is stored without one.
pub fn playlist_name(name: Option<&str>) -> &str {
    name.unwrap_or(FAVORITES)
}
/// Group labels in the Playlists page's list: the app's lists, and its smart playlists.
pub const LOCAL_GROUP: &str = "本地";
pub const SMART_GROUP: &str = "智能";
pub const PLAYLIST_EMPTY: &str = "歌单为空";
/// What an empty playlist suggests: adding tracks on `pages`, each with the key it goes to
/// and the key it adds with; one adding key shared by all is said once.
pub fn add_tracks_on(pages: &[(Option<String>, Page, String)]) -> Vec<Phrase> {
    let Some((_, _, first)) = pages.first() else { return Vec::new() };
    let shared = pages.iter().all(|(_, _, key)| key == first);
    let press = |phrases: &mut Vec<Phrase>, key: &str| {
        phrases.push(Phrase::Word(" 按 ".to_owned()));
        phrases.push(Phrase::Key(key.to_owned()));
    };
    let mut phrases = vec![Phrase::Word("在 ".to_owned())];
    for (at, (page_key, page, key)) in pages.iter().enumerate() {
        if at > 0 {
            phrases.push(Phrase::Word(" 或 ".to_owned()));
        }
        if let Some(page_key) = page_key {
            phrases.push(Phrase::Key(page_key.clone()));
            phrases.push(Phrase::Word(" ".to_owned()));
        }
        phrases.push(Phrase::Word(page.label().to_owned()));
        if !shared {
            press(&mut phrases, key);
        }
    }
    if shared {
        press(&mut phrases, first);
    }
    phrases.push(Phrase::Word(" 加入曲目".to_owned()));
    phrases
}
/// Beside Local's counts: the rows selected.
pub fn marked_count(count: usize) -> String {
    format!("已选中 {count}")
}

/// A track table's column names.
pub fn column(column: Column) -> &'static str {
    match column {
        Column::Title => "标题",
        Column::Artist => "艺术家",
        Column::Album => "专辑",
        Column::Duration => "时长",
        Column::Source => "来源",
        Column::Quality => "音质",
    }
}

/// Before a track row's mark, in the attention color, so the row stands out.
pub const MARK_SIGN: &str = "! ";
/// Before the title of a track row marked for a command on several rows, ahead of its mark.
pub const MARKED_SIGN: &str = "✓ ";
/// Between a track row's mark and its title, in the attention color.
pub const MARK_END: &str = " · ";
/// The mark of a queue row that could not play.
pub const FAILED_MARK: &str = "无法播放";
/// The mark of a track row, shown before its title.
pub fn mark(mark: Mark) -> &'static str {
    match mark {
        Mark::Missing => "文件缺失",
        Mark::Broken => "需重新关联",
        Mark::Outside => "不在曲库中",
        Mark::Unsupported => "格式不支持",
    }
}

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
pub const NO_ROOTS: &str = "未配置曲库目录";
pub fn add_roots(key: Option<String>) -> Vec<Phrase> {
    press(key, "打开设置, 添加曲库目录")
}
pub const ROOTS_OFFLINE: &str = "曲库目录都无法访问";
pub const LIBRARY_EMPTY: &str = "曲库目录里没有可播放的曲目";
pub const MOUNTED: &str = "确认目录已挂载后";
pub const FILES_ADDED: &str = "放入音频文件后";
/// What an empty library suggests: a rescan after `when`.
pub fn rescan_when(when: &str, key: Option<String>) -> Vec<Phrase> {
    let mut phrases = press(key, "重新扫描");
    if !phrases.is_empty() {
        phrases.insert(0, Phrase::Word(when.to_owned()));
    }
    phrases
}
pub const NO_MATCHES: &str = "没有符合筛选的曲目";
/// Tells to press `key` for `what`; an unbound key leaves nothing to tell.
fn press(key: Option<String>, what: &str) -> Vec<Phrase> {
    let Some(key) = key else { return Vec::new() };
    vec![Phrase::Word("按 ".to_owned()), Phrase::Key(key), Phrase::Word(format!(" {what}"))]
}
/// What a filter without matches suggests: changing it.
pub fn change_filter(key: Option<String>) -> Vec<Phrase> {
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

pub const RELINK_TITLE: &str = "重新关联";
/// The relink dialog's line on the track whose references move.
pub fn relink_from(title: &str) -> String {
    format!("将「{title}」的引用关联到:")
}
pub const LOOKING_UP: &str = "查找中";
pub const NO_CANDIDATES: &str = "没有大小与标签都相同的曲目";
/// A relink candidate by its file, a CUE track with its number.
pub fn candidate(path: &str, cue_track: Option<u32>) -> String {
    match cue_track {
        Some(number) => format!("{path} #{number}"),
        None => path.to_owned(),
    }
}
pub const TARGET_NOT_PRESENT: &str = "缺失或损坏的曲目不能作为关联目标";
pub const NOT_PUSHABLE: &str = "这首曲目无法播放, 不能插播";
pub const PICK_OTHER: &str = "从列表选择其他曲目";
/// The line over Local while a relink target is picked.
pub fn picking_target(confirm: Option<String>) -> Vec<Phrase> {
    let mut phrases = vec![Phrase::Word("选择要关联到的曲目, ".to_owned())];
    phrases.extend(press(confirm, "确认, "));
    phrases.push(Phrase::Key("esc".to_owned()));
    phrases.push(Phrase::Word(" 取消".to_owned()));
    phrases
}
pub const CONFIRM_TITLE: &str = "确认";
/// Asks before the queue is emptied: playback stops and the source goes with it.
pub const CONFIRM_CLEAR_QUEUE: &str = "清空队列并停止播放? ";
/// Asks before references move to a track picked from the list, which may be an unrelated
/// song.
pub fn confirm_relink(from: &str, to: &str) -> String {
    format!("将「{from}」的所有引用改为「{to}」?")
}
pub const CONFIRM: &str = "确认";
pub const SAVE: &str = "保存";
pub const CHOOSE: &str = "选择";
/// Hints under a dialog: the key that does `what`, when bound, and the one that cancels.
pub fn dialog_keys(confirm: Option<String>, what: &str) -> Vec<Phrase> {
    let mut phrases = Vec::new();
    if let Some(confirm) = confirm {
        phrases.push(Phrase::Key(confirm));
        phrases.push(Phrase::Word(format!(" {what}  ")));
    }
    phrases.push(Phrase::Key("esc".to_owned()));
    phrases.push(Phrase::Word(" 取消".to_owned()));
    phrases
}
pub const RELINKED: &str = "已重新关联";
pub const RELINK_REFUSED: &str = "无法重新关联: 曲目已变化";

pub const HELP_TITLE: &str = "按键";
/// Leads the help's query line.
pub const QUERY_PROMPT: &str = "/ ";
pub const INPUT_SECTION: &str = "输入框";
pub const CLOSE: &str = "关闭";
pub const NO_MATCHING_KEYS: &str = "没有匹配的按键";
pub const RESCAN_STARTED: &str = "开始重新扫描曲库";
pub const NO_ROOTS_TO_SCAN: &str = "未配置曲库目录, 无法扫描";
pub const REGROUP_STARTED: &str = "开始重新拆分艺人";
pub const REGROUPED: &str = "艺人拆分完成";
pub fn sync_failed(failure: SyncFailure) -> &'static str {
    match failure {
        SyncFailure::Regroup => "艺人拆分失败, 原因见日志",
        SyncFailure::Scan => "曲库扫描失败, 原因见日志",
        SyncFailure::Read => "曲库读取失败, 原因见日志",
    }
}

/// What a rescan found: the counts that are not zero.
pub fn scan_done(stats: &SyncStats) -> String {
    let parts: Vec<String> = [
        ("读取", stats.read),
        ("移动", stats.relocated),
        ("移除", stats.removed),
        ("缺失", stats.lost),
    ]
    .into_iter()
    .filter(|(_, count)| *count > 0)
    .map(|(label, count)| format!("{label} {count}"))
    .collect();
    if parts.is_empty() {
        "扫描完成, 曲库没有变化".to_owned()
    } else {
        format!("扫描完成: {}", parts.join(SEPARATOR))
    }
}

/// Offline roots, folders and files a sync could not read; what was indexed there stays.
pub fn unreachable(count: usize) -> String {
    format!("{count} 处文件或目录无法读取, 原有曲目保留")
}

pub fn config_file(path: &str) -> String {
    format!("配置文件: {path}")
}

pub const SEARCH_ESCAPE: &str = "收起分组或返回结果";
pub const INPUT_SWITCH: &str = "输入时切换来源";
pub const SEARCH_EMPTY: &str = "没有搜索结果";
pub const NO_HITS: &str = "没有匹配的结果";
pub const END_INPUT: &str = "结束输入";
pub const BROWSE: &str = "浏览结果";
pub const SUBMIT_SEARCH: &str = "搜索";
pub const EXPAND: &str = "展开";
pub const COLLAPSE: &str = "收起";
pub const BACK: &str = "返回";
pub const OPEN: &str = "打开";
pub const RETRY: &str = " 重试";
pub const FOLDED: &str = "已折叠";

pub fn start_search(key: Option<String>) -> Vec<Phrase> {
    press(key, "开始搜索")
}

pub fn edit_search(key: Option<String>) -> Vec<Phrase> {
    press(key, "修改关键词")
}

pub fn remote_search(has_query: bool) -> Vec<Phrase> {
    let mut phrases = press(Some(super::input::SUBMIT_KEY.to_owned()), "搜索");
    if !has_query {
        phrases.insert(0, Phrase::Word("输入关键词后".to_owned()));
    }
    phrases
}

pub fn search_failure(error: &provider::Error) -> &'static str {
    match error {
        provider::Error::Unplayable(_) => "搜索失败: 内容不可用",
        provider::Error::Transient(_) => "搜索失败: 服务暂时不可用",
        provider::Error::Other(_) => "搜索失败, 原因见日志",
    }
}

pub fn search_group(kind: provider::SearchKind) -> &'static str {
    use provider::SearchKind::*;
    match kind {
        Tracks => "曲目",
        Albums => "专辑",
        Artists => "艺术家",
        Playlists => "歌单",
    }
}

pub fn search_columns(kind: provider::SearchKind, remote: bool) -> &'static [&'static str] {
    use provider::SearchKind::*;
    match (kind, remote) {
        (Albums, false) => &["专辑", "专辑艺术家", "曲目"],
        (Albums, true) => &["专辑", "专辑艺术家"],
        (Artists, false) => &["艺术家", "", "曲目"],
        (Artists, true) => &["艺术家"],
        (Playlists, false) => &["歌单", "类型", "曲目"],
        (Playlists, true) => &["歌单", "创建者", "曲目"],
        (Tracks, _) => &[],
    }
}

pub fn search_position(at: usize, total: usize) -> String {
    format!("{at} / {total}")
}

/// Overview group state when not every hit fits in the group's visible rows.
pub fn search_shown(shown: usize, total: usize) -> String {
    if total > shown { format!("显示 {shown} / {total}") } else { format!("显示 {shown}+") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choose_tracks_joins_pages_into_one_sentence() {
        let pages = [(Some("3".to_owned()), Page::Search), (None, Page::Playlists)];
        let sentence: String = choose_tracks(&pages)
            .into_iter()
            .map(|phrase| match phrase {
                Phrase::Word(text) | Phrase::Key(text) => text,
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

pub const SAVE_FAILED: &str = "设置保存失败, 原因见日志";
pub mod settings {
    use crate::config::{REPLAYGAIN_DB_RANGE, ReplayGainMode, Setting, Value};
    use crate::consts::LOG_ENV_VAR;
    pub const CATEGORIES: [&str; 4] = ["播放", "曲库", "界面", "日志"];
    pub const PENDING: &str = "重启后生效";
    pub const LIVE: &str = "即时生效";
    pub const EDIT: &str = "编辑";
    pub const SWITCH: &str = "切换";
    pub const ADJUST: &str = "调整";
    pub const CANCEL: &str = "取消";
    pub const EMPTY: &str = "列表为空";
    pub const PROMPT: &str = "输入 › ";
    pub const DEVICES_FAILED: &str = "无法读取输出设备列表";
    pub const INVALID_ROOT: &str = "请输入绝对路径或以 ~/ 开头的目录";
    pub const INVALID_SEPARATOR: &str = "分隔符不能为空";
    pub fn info(key: Setting) -> (&'static str, &'static str) {
        use Setting::*;
        match key {
            Device => ("输出设备", "选择播放设备。指定设备不可用时，使用系统默认设备。"),
            Mode => ("响度均衡", "按单曲或专辑标签调整音量。"),
            Preamp => ("预增益", "在响度均衡的基础上调整音量。"),
            Untagged => ("无标签增益", "用于没有响度标签的曲目。"),
            Roots => ("曲库目录", "递归扫描这些目录。移除目录会更新曲库，保留磁盘上的文件。"),
            Separators => {
                ("艺人分隔符", "按列表顺序匹配，保留首尾空格。保存后重新拆分艺人和专辑艺人。")
            }
            Accent => ("强调色", "选择终端调色板中用于突出显示的颜色。"),
            Spectrum => ("频谱", "在播放页显示实时频谱。关闭可减少终端重绘。"),
            Level => ("日志级别", "记录所选级别及更严重的事件。"),
        }
    }
    /// A list entry; separators are quoted, as their spaces count.
    pub fn entry(key: Setting, entry: &str) -> String {
        match key {
            Setting::Separators => format!("「{entry}」"),
            _ => entry.into(),
        }
    }
    pub fn value(key: Setting, v: &Value) -> String {
        match v {
            Value::Device(None) => "跟随系统默认".into(),
            Value::Device(Some(id)) => id.clone(),
            Value::Mode(ReplayGainMode::Track) => "单曲".into(),
            Value::Mode(ReplayGainMode::Album) => "专辑".into(),
            Value::Mode(ReplayGainMode::Off) => "关闭".into(),
            // Shown as the config writes them.
            Value::Level(level) => level.as_str().into(),
            Value::Gain(db) => format!("{db} dB"),
            Value::Index(n) => n.to_string(),
            Value::Toggle(true) => "开启".into(),
            Value::Toggle(false) => "关闭".into(),
            Value::List(items) if items.is_empty() => "无".into(),
            Value::List(items) => {
                items.iter().map(|s| entry(key, s)).collect::<Vec<_>>().join("  ")
            }
        }
    }
    pub fn range(key: Setting) -> String {
        match key {
            Setting::Preamp | Setting::Untagged => {
                format!("{} 至 {} dB", REPLAYGAIN_DB_RANGE.start(), REPLAYGAIN_DB_RANGE.end())
            }
            Setting::Accent => format!("{} 至 {}", u8::MIN, u8::MAX),
            Setting::Level if std::env::var_os(LOG_ENV_VAR).is_some_and(|s| !s.is_empty()) => {
                format!("受 {LOG_ENV_VAR} 覆盖")
            }
            Setting::Spectrum => "开启 / 关闭".into(),
            _ => key.choices().iter().map(|v| value(key, v)).collect::<Vec<_>>().join(" / "),
        }
    }
    pub fn default_value(key: Setting, v: &Value) -> String {
        let when = if key.restart() { PENDING } else { LIVE };
        format!("{when}    默认 {}", value(key, v))
    }
    pub fn missing(id: &str) -> String {
        format!("不可用  {id}")
    }
    pub fn device(name: &str, id: &str) -> String {
        format!("{name}  {id}")
    }
}
