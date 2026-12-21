use super::{Phrase, press};
use crate::views::input;
use crate::views::key::Key;

pub const SEARCH_ESCAPE: &str = "收起分组或返回结果";
pub const INPUT_SWITCH: &str = "输入时切换来源";
pub const SEARCH_EMPTY: &str = "没有搜索结果";
pub const NO_HITS: &str = "没有匹配的结果";
pub const END_INPUT: &str = "结束输入";
pub const BROWSE: &str = "浏览结果";
pub const SUBMIT_SEARCH: &str = "搜索";
pub const EXPAND: &str = "展开";
pub const COLLAPSE: &str = "收起";
pub const FOLDED: &str = "已折叠";

pub fn start_search(key: Option<Key>) -> Vec<Phrase> {
    press(key, "开始搜索")
}

pub fn edit_search(key: Option<Key>) -> Vec<Phrase> {
    press(key, "修改关键词")
}

pub fn remote_search(has_query: bool) -> Vec<Phrase> {
    let mut phrases = press(Some(input::fixed_key(input::SUBMIT_KEY)), "搜索");
    if !has_query {
        phrases.insert(0, Phrase::Word("输入关键词后".to_owned()));
    }
    phrases
}

pub fn search_failure(error: &provider::Error) -> &'static str {
    match error {
        provider::Error::Unplayable(_) => "搜索失败: 内容不可用",
        provider::Error::Transient(_) => "搜索失败: 服务暂时不可用",
        provider::Error::SignInRequired | provider::Error::Expired(_) => super::SIGN_IN_REQUIRED,
        provider::Error::PersonalizationDisabled | provider::Error::Other(_) => {
            "搜索失败, 原因见日志"
        }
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

/// Overview group state when not every hit fits in the group's visible rows.
pub fn search_shown(shown: usize, total: usize) -> String {
    if total > shown { format!("显示 {shown} / {total}") } else { format!("显示 {shown}+") }
}
