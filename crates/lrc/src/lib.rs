//! Synchronized lyrics. All times and offsets are in milliseconds.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

mod lrc;
#[cfg(test)]
mod tests;

const MAX_STAMPS: usize = 10_000;
const TRANSLATION_TOLERANCE: u64 = 500;

#[derive(Debug)]
pub struct Group {
    pub at: i64,
    /// What shares the stamp, in the author's order: a duet or an inline translation, which
    /// nothing tells apart. An empty group marks the start of a gap.
    pub lines: Vec<Arc<str>>,
    pub translation: Vec<Arc<str>>,
    timings: Vec<(usize, Arc<[Word]>)>,
}

#[derive(Debug)]
struct Word {
    start: i64,
    end: usize,
}

type Timings = HashMap<(i64, usize), Arc<[Word]>>;

/// The latest reached start across simultaneous lines identifies all their
/// highlighted prefixes without allocating a list on every playback tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub group: usize,
    through: Option<i64>,
}

impl Group {
    /// Exclusive byte end of the sung prefix: cumulative, as one tick can span several short
    /// words. Plain lines light up as a whole.
    ///
    /// The cursor must refer to this group in the same timeline.
    pub fn highlighted(&self, line: usize, cursor: Cursor) -> usize {
        let Ok(i) = self.timings.binary_search_by_key(&line, |&(index, _)| index) else {
            return self.lines[line].len();
        };
        let words = &self.timings[i].1;
        let n = words.partition_point(|w| Some(w.start) <= cursor.through);
        words[..n].last().map_or(0, |w| w.end)
    }
}

#[derive(Debug)]
pub struct Timeline(Vec<Group>);

impl Timeline {
    pub fn groups(&self) -> &[Group] {
        &self.0
    }

    /// Earliest playable position of a phrase under the same offset as `cursor`.
    pub fn start(&self, index: usize, offset: i64, duration: Duration) -> Option<Duration> {
        let group = self.0.get(index)?;
        if group.lines.is_empty() || self.0.get(index + 1).is_some_and(|next| next.at <= offset) {
            return None;
        }
        let at =
            Duration::from_millis(if group.at > offset { group.at.abs_diff(offset) } else { 0 });
        (at < duration).then_some(at)
    }

    /// The neighboring phrase across any gaps. `None` starts before the first timestamp.
    pub fn neighbor(&self, from: Option<usize>, previous: bool) -> Option<usize> {
        let phrase = |&i: &usize| !self.0[i].lines.is_empty();
        if previous {
            (0..from?.min(self.0.len())).rev().find(phrase)
        } else {
            (from.map_or(0, |i| i.saturating_add(1))..self.0.len()).find(phrase)
        }
    }

    pub fn cursor(&self, position: Option<Duration>, offset: i64) -> Option<Cursor> {
        let group = self.current(position, offset)?;
        let active = &self.0[group];
        let elapsed = position?.as_millis() as i128 + i128::from(offset) - i128::from(active.at);
        let through = active
            .timings
            .iter()
            .filter_map(|(_, words)| {
                let n = words.partition_point(|w| i128::from(w.start) <= elapsed);
                words[..n].last().map(|w| w.start)
            })
            .max();
        Some(Cursor { group, through })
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
    let mut timings = Timings::new();
    let original = lrc::document(original, &mut texts, Some(&mut timings))?;
    let translation =
        translation.and_then(|s| lrc::document(s, &mut texts, None)).unwrap_or_default();
    let matches = align(&original, &translation);
    let line = |&id: &usize| texts.lines[id].clone();
    let mut groups = Vec::with_capacity(original.len());
    for (at, lines) in original {
        let mut translated = Vec::new();
        if let Some(time) = matches.get(&at) {
            let seen: HashSet<_> = lines.iter().copied().collect();
            translated.extend(translation[time].iter().filter(|id| !seen.contains(*id)).map(line));
        }
        let timings = lines
            .iter()
            .enumerate()
            .filter_map(|(i, &id)| timings.remove(&(at, id)).map(|words| (i, words)))
            .collect();
        groups.push(Group {
            at,
            lines: lines.iter().map(line).collect(),
            translation: translated,
            timings,
        });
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
