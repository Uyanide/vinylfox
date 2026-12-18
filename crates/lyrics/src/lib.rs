//! Line-synced lyrics. All times and offsets are in milliseconds.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

pub mod lookup;
mod lrc;
pub mod lrclib;
mod matcher;
pub use matcher::{automatic, queryable};
#[cfg(test)]
mod tests;

/// Byte limit per UTF-8 document, including its tags.
pub const MAX_DOCUMENT: usize = 1024 * 1024;
const MAX_STAMPS: usize = 10_000;
const TRANSLATION_TOLERANCE: u64 = 500;

#[derive(Debug)]
pub struct Group {
    pub at: i64,
    /// An empty group marks the start of a gap.
    pub lines: Vec<Arc<str>>,
    pub translation: Vec<Arc<str>>,
}

#[derive(Debug)]
pub struct Timeline(Vec<Group>);

impl Timeline {
    pub fn groups(&self) -> &[Group] {
        &self.0
    }

    /// Index of the current group, including gaps. Positive offsets advance the lyrics.
    pub fn current(&self, position: Option<Duration>, offset: i64) -> Option<usize> {
        let at = position?.as_millis() as i128 + i128::from(offset);
        self.0.partition_point(|g| i128::from(g.at) <= at).checked_sub(1)
    }
}

// One long line can have thousands of stamps. Share its storage and compare
// indices so neither copying nor hashing the text scales with the repeat count.
#[derive(Default)]
struct Texts {
    indices: HashMap<Arc<str>, usize>,
    lines: Vec<Arc<str>>,
}

impl Texts {
    fn insert(&mut self, text: String) -> usize {
        *self.indices.entry(text.into()).or_insert_with_key(|line| {
            self.lines.push(line.clone());
            self.lines.len() - 1
        })
    }
}

type Document = BTreeMap<i64, Vec<usize>>;

pub fn timeline(doc: &provider::LyricDocument) -> Option<Timeline> {
    let mut timeline = parse(&doc.original, doc.translation.as_deref())?;
    if let Some(segment) = doc.segment {
        let start = i64::try_from(segment.start.as_millis()).ok()?;
        let end = segment.end.map(|d| d.as_millis() as i128);
        timeline.0.retain_mut(|group| {
            if (start != 0 && group.at < start)
                || end.is_some_and(|end| i128::from(group.at) >= end)
            {
                return false;
            }
            group.at -= start;
            true
        });
        if timeline.0.iter().all(|g| g.lines.is_empty()) {
            return None;
        }
    }
    Some(timeline)
}

/// A missing or unusable translation leaves the original intact.
/// Returns a miss for oversized documents or lyrics without timed words.
pub fn parse(original: &str, translation: Option<&str>) -> Option<Timeline> {
    let mut texts = Texts::default();
    let original = lrc::document(original, &mut texts)?;
    let translation = translation.and_then(|s| lrc::document(s, &mut texts)).unwrap_or_default();
    let matches = align(&original, &translation);
    let line = |&id: &usize| texts.lines[id].clone();
    let mut groups = Vec::with_capacity(original.len());
    for (at, lines) in original {
        let mut translated = Vec::new();
        if let Some(time) = matches.get(&at) {
            let seen: HashSet<_> = lines.iter().copied().collect();
            translated.extend(translation[time].iter().filter(|id| !seen.contains(*id)).map(line));
        }
        groups.push(Group { at, lines: lines.iter().map(line).collect(), translation: translated });
    }
    Some(Timeline(groups))
}

fn align(original: &Document, translation: &Document) -> HashMap<i64, i64> {
    if translation.is_empty() {
        return HashMap::new();
    }
    // Only neighbors can pair. An intervening line would either win a closer
    // match with one endpoint or already belong to a pair we would cross.
    let mut events = Vec::new();
    for (doc, translated) in [(original, false), (translation, true)] {
        for (&at, lines) in doc {
            if !lines.is_empty() {
                events.push((at, translated));
            }
        }
    }
    events.sort_unstable();
    let mut candidates = Vec::new();
    for pair in events.windows(2) {
        let (a, left) = pair[0];
        let (b, right) = pair[1];
        let gap = a.abs_diff(b);
        if left != right && gap <= TRANSLATION_TOLERANCE {
            let (o, t) = if left { (b, a) } else { (a, b) };
            candidates.push((gap, o, t));
        }
    }
    candidates.sort_unstable();
    let mut pairs = HashMap::new();
    let mut used = HashSet::new();
    for (_, o, t) in candidates {
        if !pairs.contains_key(&o) && used.insert(t) {
            pairs.insert(o, t);
        }
    }
    pairs
}
