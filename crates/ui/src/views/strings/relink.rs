pub const RELINK_TITLE: &str = "重新关联";
/// The relink dialog's line on the track whose references move.
pub fn relink_from(title: &str) -> String {
    format!("将「{title}」的引用关联到:")
}

pub const LOOKING_UP: &str = "查找中";
pub const READ_FAILED: &str = "读取失败";
pub const NO_CANDIDATES: &str = "没有大小与标签都相同的曲目";
/// A relink candidate by its file, a CUE track with its number.
pub fn candidate(path: &str, cue_track: Option<u32>) -> String {
    match cue_track {
        Some(number) => format!("{path} #{number}"),
        None => path.to_owned(),
    }
}

pub const TARGET_NOT_PRESENT: &str = "缺失或损坏的曲目不能作为关联目标";
pub const PICK_OTHER: &str = "从列表选择其他曲目";
/// Heads the line over Local while a relink target is picked, its keys after it.
pub const PICKING_TARGET: &str = "选择要关联到的曲目";
/// Asks before references move to a track picked from the list, which may be an unrelated
/// song.
pub fn confirm_relink(from: &str, to: &str) -> String {
    format!("将「{from}」的所有引用改为「{to}」?")
}

pub const RELINKED: &str = "已重新关联";
pub const RELINK_REFUSED: &str = "无法重新关联: 曲目已变化";
