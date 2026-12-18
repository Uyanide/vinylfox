use std::collections::HashSet;

use super::{Document, MAX_STAMPS, Texts};
use provider::MAX_LYRIC_DOCUMENT;

pub(super) fn document(input: &str, texts: &mut Texts) -> Option<Document> {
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
                if let Some(at) = time.checked_sub(offset) {
                    times.push(at);
                }
            } else if !tag.starts_with(|c: char| c.is_ascii_digit()) || !tag.contains(':') {
                break;
            }
            rest = tail.trim_start();
        }
        if times.is_empty() {
            continue;
        }
        let text = clean(rest);
        let id = (!text.is_empty()).then(|| texts.insert(text));
        for &at in &times {
            let group = groups.entry(at).or_default();
            if let Some(id) = id
                && seen.insert((at, id))
            {
                group.push(id);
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

fn clean(text: &str) -> String {
    let mut parts = text.split('<');
    let mut out = parts.next().unwrap().to_owned();
    for part in parts {
        if let Some((tag, tail)) = part.split_once('>')
            && stamp(tag).is_some()
        {
            out.push_str(tail);
        } else {
            out.push('<');
            out.push_str(part);
        }
    }
    out.retain(|c| !c.is_control());
    out.trim().to_owned()
}
