//! Name normalization: artist splitting and case-folded identity keys.

/// Identity key for names that differ only in case.
pub fn fold(name: &str) -> String {
    name.to_lowercase()
}

/// Splits tag values into artist names, each kept once (first spelling wins).
///
/// Separators match ASCII-case-insensitively, so ` FEAT. ` splits like ` feat. `.
pub fn split_artists<'a>(
    values: impl IntoIterator<Item = &'a str>,
    separators: &[String],
) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut push = |name: &str| {
        let name = name.trim();
        if !name.is_empty() && !names.iter().any(|known| fold(known) == fold(name)) {
            names.push(name.to_owned());
        }
    };
    for value in values {
        let (mut start, mut index) = (0, 0);
        while index < value.len() {
            let at = |sep: &&String| {
                // An empty separator would never advance.
                !sep.is_empty()
                    && value
                        .get(index..index + sep.len())
                        .is_some_and(|s| s.eq_ignore_ascii_case(sep))
            };
            if let Some(sep) = separators.iter().find(at) {
                push(&value[start..index]);
                index += sep.len();
                start = index;
            } else {
                index += value[index..].chars().next().map_or(1, char::len_utf8);
            }
        }
        push(&value[start..]);
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::DEFAULT_ARTIST_SEPARATORS;

    #[test]
    fn splits_with_default_separators() {
        let separators: Vec<String> =
            DEFAULT_ARTIST_SEPARATORS.iter().map(|s| (*s).to_owned()).collect();
        let split = |values: &[&str]| split_artists(values.iter().copied(), &separators);
        assert_eq!(split(&["A / B"]), ["A", "B"]);
        assert_eq!(split(&["A;B; C"]), ["A", "B", "C"]);
        assert_eq!(split(&["甲、乙"]), ["甲", "乙"]);
        assert_eq!(split(&["A FEAT. B ft. C"]), ["A", "B", "C"]);
        assert_eq!(split(&["Earth, Wind & Fire"]), ["Earth, Wind & Fire"]);
        assert_eq!(split(&["AC/DC"]), ["AC/DC"]);
        assert_eq!(split(&["A", "a / B", " "]), ["A", "B"]);
    }
}
