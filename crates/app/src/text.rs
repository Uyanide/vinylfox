//! Text normalization for matching names, shared by every matcher.
//!
//! Folds width and compatibility forms, case, Latin diacritics and Traditional Chinese,
//! then keeps only letters and digits, split into words.

use std::collections::HashMap;
use std::sync::OnceLock;

use unicode_normalization::UnicodeNormalization;

/// OpenCC's Traditional to Simplified character table (Apache-2.0).
const TS_CHARACTERS: &str = include_str!("../data/TSCharacters.txt");

/// Combining diacritics of Latin, Greek and Cyrillic letters.
///
/// Kana voicing marks lie outside, so `が` never folds into `か`.
const DIACRITICS: std::ops::RangeInclusive<char> = '\u{300}'..='\u{36f}';

/// The words of `text` after folding; punctuation, symbols and spaces only separate words.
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
