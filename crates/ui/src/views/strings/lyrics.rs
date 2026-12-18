use lyrics::lookup::{ResultSet, Status};
use provider::TrackInfo;

pub const AUTO: &str = "自动";
pub const HIDE: &str = "不显示歌词";
pub const PROMPT: &str = "搜索 › ";
pub const INVALID: &str = "没有可用的同步歌词";
pub const FAILED: &str = "歌词请求失败";
pub const OFFLINE: &str = "已关闭在线歌词";
pub const PINNED: &str = "已固定，选择自动后可重新加载";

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
pub fn status(result: &ResultSet, ms: i64, name: Option<&str>) -> String {
    let status = match result.status {
        Status::Preparing | Status::Loading => super::LOADING,
        Status::Missing => INVALID,
        Status::Offline => OFFLINE,
        Status::Failed => FAILED,
        Status::Hidden => return format!("{}  {}", HIDE, offset(ms)),
        Status::Instrumental => "纯音乐",
        Status::Found => "同步歌词",
    };
    let choice = match &result.settings.pin {
        Some(store::lyrics::Choice::Hidden) => HIDE.into(),
        Some(store::lyrics::Choice::Pinned(pin)) => format!("已固定 {}", clean(&pin.label)),
        None => format!("{} {}", AUTO, name.unwrap_or_default()),
    };
    format!("{}  {}  {}", status, offset(ms), choice)
}
pub fn service(name: &str, status: &str) -> String {
    format!("{name}  {status}")
}
pub fn local(name: &str, number: usize, preview: &str) -> String {
    format!("{name} #{number}  {preview}")
}
