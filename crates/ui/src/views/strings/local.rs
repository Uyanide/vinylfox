use super::SEPARATOR;
use super::{Phrase, press};
use crate::views::key::Key;
use library::{SyncFailure, SyncStats};

/// Beside Local's counts: the rows selected.
pub fn marked_count(count: usize) -> String {
    format!("已选中 {count}")
}

pub const NO_ROOTS: &str = "未配置曲库目录";
pub fn add_roots(key: Option<Key>) -> Vec<Phrase> {
    press(key, "打开设置, 添加曲库目录")
}

pub const ROOTS_OFFLINE: &str = "曲库目录都无法访问";
pub const LIBRARY_EMPTY: &str = "曲库目录里没有可播放的曲目";
pub const MOUNTED: &str = "确认目录已挂载后";
pub const FILES_ADDED: &str = "放入音频文件后";
/// What an empty library suggests: a rescan after `when`.
pub fn rescan_when(when: &str, key: Option<Key>) -> Vec<Phrase> {
    let mut phrases = press(key, "重新扫描");
    if !phrases.is_empty() {
        phrases.insert(0, Phrase::Word(when.to_owned()));
    }
    phrases
}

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
