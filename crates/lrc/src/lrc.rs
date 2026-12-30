use std::collections::HashSet;

use std::sync::Arc;

use super::{Document, MAX_STAMPS, Texts, Timings, Word};
use provider::MAX_LYRIC_DOCUMENT;

pub(super) fn document(
    input: &str,
    texts: &mut Texts,
    mut timings: Option<&mut Timings>,
) -> Option<Document> {
    if input.len() > MAX_LYRIC_DOCUMENT {
        return None;
    }
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let lines = input.split(['\r', '\n']).map(str::trim);
    let offset = lines.clone().rev().find_map(offset).unwrap_or(0);
    let mut groups = Document::new();
    let mut seen = HashSet::new();
    let mut count = 0;
    let mut times = Vec::new();
    for mut rest in lines {
        times.clear();
        while let Some((tag, tail)) = rest.strip_prefix('[').and_then(|s| s.split_once(']')) {
            if let Some(time) = stamp(tag) {
                count += 1;
                if count > MAX_STAMPS {
                    return None;
                }
                times.push(time);
            } else if !tag.starts_with(|c: char| c.is_ascii_digit()) || !tag.contains(':') {
                break;
            }
            rest = tail.trim_start();
        }
        let Some(&base) = times.first() else { continue };
        let (text, words) = clean(rest, timings.is_some().then_some(base));
        let id = (!text.is_empty()).then(|| texts.insert(text));
        for at in times.iter().filter_map(|time| time.checked_sub(offset)) {
            let group = groups.entry(at).or_default();
            if let Some(id) = id {
                if seen.insert((at, id)) {
                    group.push(id);
                }
                if let (Some(map), Some(words)) = (&mut timings, &words) {
                    map.entry((at, id)).or_insert_with(|| words.clone());
                }
            }
        }
    }
    (!seen.is_empty()).then_some(groups)
}

fn offset(line: &str) -> Option<i64> {
    let (key, value) = line.strip_prefix('[')?.strip_suffix(']')?.split_once(':')?;
    if key.trim().eq_ignore_ascii_case("offset") { value.trim().parse().ok() } else { None }
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn stamp(tag: &str) -> Option<i64> {
    let (minutes, rest) = tag.split_once(':')?;
    let (seconds, fraction) = match rest.split_once(['.', ',', ':']) {
        Some((seconds, f)) if digits(f) => (seconds, f),
        Some(_) => return None,
        None => (rest, ""),
    };
    if !digits(minutes) || !digits(seconds) || seconds.len() > 2 {
        return None;
    }
    let seconds = seconds.parse::<i64>().ok()?;
    if seconds >= 60 {
        return None;
    }
    let mut ms = 0;
    for (digit, place) in fraction.bytes().zip([100, 10, 1]) {
        ms += i64::from(digit - b'0') * place;
    }
    minutes.parse::<i64>().ok()?.checked_mul(60_000)?.checked_add(seconds * 1000 + ms)
}

fn clean(text: &str, base: Option<i64>) -> (String, Option<Arc<[Word]>>) {
    let mut out = String::new();
    let mut marks = Vec::new();
    let visible = |c: &char| !c.is_control();
    for part in text.split_inclusive(['>', ']']) {
        let candidate = part
            .strip_suffix('>')
            .and_then(|s| s.rsplit_once('<'))
            .or_else(|| part.strip_suffix(']')?.rsplit_once('['));
        if let Some((prefix, tag)) = candidate
            && let Some(at) = stamp(tag)
        {
            out.extend(prefix.chars().filter(visible));
            if let Some(base) = base {
                marks.push((out.len(), at - base));
            }
        } else {
            out.extend(part.chars().filter(visible));
        }
    }
    let skip = out.len() - out.trim_start().len();
    let text = out.trim();
    let words = fragments(marks, skip, text.len());
    (text.to_owned(), words)
}

fn fragments(marks: Vec<(usize, i64)>, skip: usize, len: usize) -> Option<Arc<[Word]>> {
    if marks.is_empty() {
        return None;
    }
    let mut words = Vec::new();
    let (mut begin, mut start) = (0, 0);
    for (byte, next) in marks.into_iter().chain([(skip + len, 0)]) {
        let end = byte.saturating_sub(skip).min(len);
        if end > begin {
            if words.last().is_some_and(|w: &Word| w.start > start) {
                return None;
            }
            words.push(Word { start, end });
            begin = end;
        }
        start = next;
    }
    (!words.is_empty()).then(|| words.into())
}
