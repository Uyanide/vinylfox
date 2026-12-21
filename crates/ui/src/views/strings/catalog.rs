pub const BACK: &str = "返回";
pub const OPEN: &str = "打开";
pub const SIGN_IN_REQUIRED: &str = "请先在设置中登录";
pub const RETRY: &str = "重试";
pub const NO_CONTENT: &str = "暂无内容";
pub const AUTH_FAILED: &str = "账号操作失败";

pub fn content_failure(error: &provider::Error) -> &'static str {
    match error {
        provider::Error::SignInRequired | provider::Error::Expired(_) => SIGN_IN_REQUIRED,
        provider::Error::Transient(_) => "服务暂时不可用",
        _ => "内容不可用",
    }
}

pub fn catalog_columns(kind: provider::SearchKind, remote: bool) -> &'static [&'static str] {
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

pub fn list_position(at: usize, total: usize) -> String {
    format!("{at} / {total}")
}
