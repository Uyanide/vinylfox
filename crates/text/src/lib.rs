//! Text normalization and matching for names, shared by every matcher.
//!
//! Folds width and compatibility forms, case, Latin diacritics and Traditional Chinese,
//! then keeps only letters and digits, split into words.
//!
//! A Han character also matches any non-empty prefix of any of its readings, which covers
//! full pinyin, initials, mixes and polyphones.
//!
//! Kana also match their romaji, and hiragana and katakana match each other.

mod kana;

use std::collections::HashMap;
use std::sync::OnceLock;

use pinyin::ToPinyinMulti;
use unicode_normalization::UnicodeNormalization;

/// OpenCC's Traditional to Simplified character table (Apache-2.0).
const TS_CHARACTERS: &str = include_str!("../data/TSCharacters.txt");

/// Combining diacritics of Latin, Greek and Cyrillic letters.
///
/// Kana voicing marks lie outside, so `が` never folds into `か`.
const DIACRITICS: std::ops::RangeInclusive<char> = '\u{300}'..='\u{36f}';

/// The words of `text` after folding; punctuation, symbols and spaces only separate words.
///
/// Hiragana and katakana stay apart here, as lyrics are matched by comparing these words; only
/// the matcher takes them as equal.
pub fn words(text: &str) -> Vec<String> {
    let folded: String = if text.is_ascii() {
        text.to_ascii_lowercase()
    } else {
        let stripped = text.nfkd().filter(|c| !DIACRITICS.contains(c)).nfc();
        stripped.flat_map(char::to_lowercase).map(simplified).collect()
    };
    folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `c` in Simplified Chinese; the first candidate where OpenCC lists several.
fn simplified(c: char) -> char {
    static TABLE: OnceLock<HashMap<char, char>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        TS_CHARACTERS
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| {
                let (from, to) = line.split_once('\t')?;
                let mut from = from.chars();
                let single = from.next().filter(|_| from.next().is_none())?;
                Some((single, to.chars().next()?))
            })
            .collect()
    });
    table.get(&c).copied().unwrap_or(c)
}

/// Longest term the matcher holds: one bit per position, plus the end.
pub const MAX_TERM: usize = u128::BITS as usize - 1;

/// The folded words of `text` joined, so a match may span punctuation and spaces.
pub fn joined(text: &str) -> Box<[char]> {
    words(text).iter().flat_map(|word| word.chars()).collect()
}

/// The whitespace-separated terms of `query`, folded; past `MAX_TERM` a term is cut short,
/// which only widens what it matches.
pub fn terms(query: &str) -> Vec<Box<[char]>> {
    query
        .split_whitespace()
        .map(|term| -> Box<[char]> { joined(term).iter().copied().take(MAX_TERM).collect() })
        .filter(|term| !term.is_empty())
        .collect()
}

pub fn contains(text: &[char], term: &[char]) -> bool {
    matches(text, term, false, false)
}

/// Whether `term` matches `text` from its start (`anchored`) or anywhere, through to its
/// end if `to_end`.
///
/// Tracks the set of term positions reached so far as a bitset, so polyphones sharing
/// prefixes cost O(text x term) instead of backtracking. `term` holds at most `MAX_TERM`.
pub fn matches(text: &[char], term: &[char], anchored: bool, to_end: bool) -> bool {
    let len = term.len();
    let done = 1u128 << len;
    let mut reached = 1u128;
    // Positions past the next character, reached by two kana read as one syllable.
    let mut ahead = 0u128;
    for (at, &c) in text.iter().enumerate() {
        if !anchored {
            reached |= 1;
        }
        if reached & done != 0 && !to_end {
            return true;
        }
        let mut next = std::mem::take(&mut ahead);
        let mut readings = None;
        let mut pending = reached & (done - 1);
        if kana::is_kana(c) {
            let (one, two) = kana::advance(text, at, term, reached);
            next |= one;
            ahead = two;
            pending = 0;
        }
        while pending != 0 {
            let j = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            let query = term[j];
            if c == query {
                next |= 1 << (j + 1);
            }
            if !query.is_ascii_lowercase() {
                continue;
            }
            let Some(multi) = *readings.get_or_insert_with(|| c.to_pinyin_multi()) else {
                continue;
            };
            for reading in multi {
                for (k, letter) in (j..len).zip(reading.plain().chars()) {
                    if !same_letter(letter, term[k]) {
                        break;
                    }
                    next |= 1 << (k + 1);
                }
            }
        }
        reached = next;
        if anchored && reached | ahead == 0 {
            return false;
        }
    }
    reached & done != 0
}

/// `ü` is typed as `v` by convention, or as `u`.
fn same_letter(reading: char, query: char) -> bool {
    reading == query || (reading == 'ü' && matches!(query, 'v' | 'u'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_and_splits() {
        let cases: &[(&str, &[&str])] = &[
            ("Re:Zero", &["re", "zero"]),
            ("A・I・B", &["a", "i", "b"]),
            ("君の名は。", &["君の名は"]),
            ("ＦＵＬＬ　Ｗｉｄｔｈ", &["full", "width"]),
            ("Rocky Ⅱ", &["rocky", "ii"]),
            ("Beyoncé", &["beyonce"]),
            ("がっこう", &["がっこう"]),
            ("周杰倫〜晴天☆", &["周杰伦", "晴天"]),
            ("÷", &[]),
        ];
        for (text, expected) in cases {
            assert_eq!(words(text), *expected, "{text}");
        }
    }
}
