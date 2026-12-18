use lyrics::lookup::{State, Status};
use provider::TrackInfo;

pub const INTERLUDE: &str = "♫";
pub fn empty(status: Status) -> Option<&'static str> {
    Some(match status {
        Status::Preparing | Status::Loading => "正在查找歌词…",
        Status::Missing => INVALID,
        Status::Offline => "暂无离线歌词",
        Status::Failed => FAILED,
        Status::Instrumental => "纯音乐",
        Status::Hidden => "本曲歌词已隐藏",
        Status::Found => return None,
    })
}

pub const AUTO: &str = "自动匹配";
pub const RESTORE: &str = "恢复自动匹配（重置偏移）";
pub const HIDE: &str = "隐藏本曲歌词";
pub const INVALID: &str = "没有可用的同步歌词";
pub const FAILED: &str = "歌词请求失败";
pub const DISABLED: &str = "歌词已关闭";
pub const OFFLINE: &str = "已关闭在线歌词";
pub const PINNED: &str = "先恢复自动匹配，再清缓存重取";
pub const NO_SEARCH: &str = "没有启用可搜索的歌词来源";
pub const NO_SOURCES: &str = "没有可用来源，请检查歌词设置";
pub const ASSIGN: &str = "应用";
pub const PIN: &str = "固定歌词";
pub const FETCH: &str = "正在获取所选歌词…";
pub const TRY_SEARCH: &str = "可按歌名或艺人搜索其他版本";
pub const TRY_LOCAL: &str = "可在音频旁放置同名 .lrc 文件";
pub const NO_MATCH: &str = "无可选歌词";
pub const LOOKUP: &str = "候选歌词";
pub const CLEAR: &str = "清缓存并离线重读";
pub fn query(query: &str) -> String {
    format!("搜索结果「{query}」")
}
pub fn search(name: &str) -> String {
    format!("搜索来源  {name}")
}
pub fn track(info: &TrackInfo) -> String {
    let title = info.title.as_deref().unwrap_or(super::UNKNOWN_TRACK);
    let credit = info.artists.join(super::ARTIST_JOINER);
    let mut parts = vec![title];
    if !credit.is_empty() {
        parts.push(&credit);
    }
    if let Some(album) = info.album.as_deref().filter(|a| !a.is_empty()) {
        parts.push(album);
    }
    clean(&parts.join(super::SEPARATOR))
}

pub fn offset(ms: i64) -> String {
    format!("歌词偏移 {ms:+} ms")
}
pub fn reset(title: &str) -> String {
    format!("重置「{title}」的歌词选择和偏移？")
}
pub fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}
pub fn seed(info: &TrackInfo) -> String {
    clean(&format!("{} {}", info.title.as_deref().unwrap_or_default(), info.artists.join(" ")))
        .trim()
        .into()
}
pub fn label(source: &str, info: &TrackInfo) -> String {
    let artists = info.artists.join(", ");
    let duration = info.duration.map(super::clock);
    let fields = [
        Some(source),
        Some(&artists),
        info.title.as_deref(),
        info.album.as_deref(),
        duration.as_deref(),
    ];
    clean(
        &fields
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(super::SEPARATOR),
    )
}
pub fn status(state: State, name: Option<&str>) -> [(&'static str, String); 3] {
    use store::lyrics::Choice;
    let (result, ms) = (state.result, state.offset);
    let mode = match state.choice() {
        Some(Choice::Hidden) => "手动隐藏",
        Some(Choice::Pinned(_)) => "手动指定",
        None => AUTO,
    };
    let source = if let Some(source) = name.or(result.source.as_deref()) {
        ("歌词来源", clean(source))
    } else {
        ("歌词状态", empty(result.status).unwrap_or("已隐藏").into())
    };
    let shift = if ms == 0 { "0".into() } else { format!("{ms:+}") };
    [source, ("选择方式", mode.into()), ("时间偏移", format!("{shift} ms"))]
}
pub fn service(name: &str, status: &str) -> String {
    format!("{name}  {status}")
}
pub fn local(name: &str, number: usize, preview: &str) -> String {
    format!("{name} #{number}  {preview}")
}
