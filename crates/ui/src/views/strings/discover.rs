pub const NO_BROWSE: &str = "没有支持发现的来源";
pub const BROWSE_SEPARATOR: &str = " › ";

pub fn browse_partial_count(loaded: usize) -> String {
    format!("{loaded}+")
}
