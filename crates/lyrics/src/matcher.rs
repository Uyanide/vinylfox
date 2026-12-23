use provider::{LyricAnswer, LyricCandidate, TrackInfo};
use std::time::Duration;

const DURATION_TOLERANCE: Duration = Duration::from_millis(2000);

pub fn queryable(info: &TrackInfo) -> bool {
    info.duration.is_some_and(|d| !d.is_zero())
        && info.title.as_deref().is_some_and(|s| !text::words(s).is_empty())
        && info.artists.first().is_some_and(|s| !text::words(s).is_empty())
}

/// Whether two recordings are close enough in length to be one version.
pub fn same_length(a: Duration, b: Duration) -> bool {
    a.abs_diff(b) <= DURATION_TOLERANCE
}

fn qualifies(track: &TrackInfo, candidate: &TrackInfo) -> bool {
    let words = |s: &Option<String>| text::words(s.as_deref().unwrap_or_default());
    let credit = |info: &TrackInfo| text::words(&info.artists.join(" "));
    let album = words(&track.album);
    let other = words(&candidate.album);
    track.duration.zip(candidate.duration).is_some_and(|(a, b)| !b.is_zero() && same_length(a, b))
        && words(&track.title) == words(&candidate.title)
        && credit(track) == credit(candidate)
        && (album.is_empty() || other.is_empty() || album == other)
}

enum Content<'a> {
    Deferred,
    Instrumental,
    Timed(&'a provider::LyricDocument),
}

impl Content<'_> {
    /// Equal answers are one result however many records repeat them. Deferred candidates
    /// cannot be compared before they are fetched.
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Instrumental, Self::Instrumental) => true,
            (Self::Timed(a), Self::Timed(b)) => {
                a.original == b.original && a.translation == b.translation && a.segment == b.segment
            }
            _ => false,
        }
    }
}

fn content(candidate: &LyricCandidate) -> Option<Content<'_>> {
    match &candidate.inline {
        None => Some(Content::Deferred),
        Some(LyricAnswer::Instrumental) => Some(Content::Instrumental),
        Some(LyricAnswer::Documents(docs)) => {
            docs.iter().find(|doc| crate::timeline(doc).is_some()).map(Content::Timed)
        }
    }
}

/// A source's direct match still has to agree with the track. For search
/// results, order and a slightly closer duration cannot resolve ambiguity.
pub fn automatic<'a>(
    track: &TrackInfo,
    candidates: &'a [LyricCandidate],
) -> Option<&'a LyricCandidate> {
    select(track, candidates).ok().flatten()
}

pub(crate) struct Ambiguous;

pub(crate) fn select<'a>(
    track: &TrackInfo,
    candidates: &'a [LyricCandidate],
) -> Result<Option<&'a LyricCandidate>, Ambiguous> {
    if !queryable(track) {
        return Ok(None);
    }
    let mut choice = None;
    let mut ambiguous = false;
    for candidate in candidates {
        if !qualifies(track, &candidate.info) {
            continue;
        }
        let Some(value) = content(candidate) else { continue };
        if candidate.matched {
            return Ok(Some(candidate));
        }
        match &choice {
            None => choice = Some((candidate, value)),
            Some((_, kept)) if kept.same(&value) => {}
            Some(_) => ambiguous = true,
        }
    }
    if ambiguous { Err(Ambiguous) } else { Ok(choice.map(|(c, _)| c)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_credits_and_duration_with_ambiguous_search() {
        let track = TrackInfo {
            title: Some("晴天 Live".into()),
            artists: vec!["A".into(), "B".into()],
            album: None,
            duration: Some(Duration::from_secs(60)),
        };
        let candidate =
            LyricCandidate { id: "1".into(), info: track.clone(), matched: false, inline: None };
        for (ms, accept) in [(57999, false), (58000, true), (62000, true), (62001, false)] {
            let mut c = candidate.clone();
            c.info.duration = Some(Duration::from_millis(ms));
            assert_eq!(automatic(&track, &[c]).is_some(), accept);
        }
        let mut other = candidate.clone();
        other.id = "2".into();
        assert!(automatic(&track, &[candidate.clone(), other.clone()]).is_none());
        other.matched = true;
        for title in ["情天 Live", "晴天", "晴天 Live remix"] {
            other.info.title = Some(title.into());
            assert!(automatic(&track, &[other.clone()]).is_none());
        }
        other.info = track.clone();
        other.info.artists.reverse();
        assert!(automatic(&track, &[other]).is_none());
        let instrumental = LyricCandidate { inline: Some(LyricAnswer::Instrumental), ..candidate };
        let repeated = LyricCandidate { id: "2".into(), ..instrumental.clone() };
        assert!(automatic(&track, &[instrumental, repeated]).is_some());
    }
}
