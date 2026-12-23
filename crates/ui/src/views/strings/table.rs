use crate::views::layout::Column;
use store::index::Mark;

/// Row hints in the Queue and Playlists pages' pane titles and on the Local page's filter
/// line, for the row under the cursor.
pub const ROW_PLAY: &str = "播放";
pub const ROW_REMOVE: &str = "移出";
pub const ROW_SKIP: &str = "跳过";
pub const ROW_RELINK: &str = "重新关联";
pub const ROW_RENAME: &str = "重命名";
pub const ROW_DELETE: &str = "删除";
pub const ROW_CLEAR: &str = "清空";
pub const ROW_MOVE: &str = "移动";
/// A track table's column names.
pub fn column(column: Column) -> &'static str {
    match column {
        Column::Title => "标题",
        Column::Artist => "艺术家",
        Column::Album => "专辑",
        Column::Duration => "时长",
        Column::Source => "来源",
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

pub const NOT_PUSHABLE: &str = "这首曲目无法播放, 不能插播";
