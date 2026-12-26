//! Synchronized lyrics. All times and offsets are in milliseconds.

pub mod lookup;
pub mod lrclib;
mod matcher;
pub mod picker;
pub use lrc::{Cursor, Group, Timeline, parse, timeline};
pub use matcher::{automatic, queryable, same_length};
