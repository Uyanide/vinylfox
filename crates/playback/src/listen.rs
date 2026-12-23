//! Decides when the heard track counts as played.

use std::time::Duration;

use engine::Token;

/// Share of a track to hear before it counts as played, as a divisor of its length, and the
/// most that is asked of a long one. Last.fm's scrobbling rule.
const PLAYED_SHARE: u32 = 2;
const PLAYED_MAX: Duration = Duration::from_secs(4 * 60);

/// The furthest playback moves between two looks; a longer move is a seek.
///
/// Well above the main loop's tick and below a seek step.
const LISTEN_STEP_MAX: Duration = Duration::from_secs(1);

/// How much of the heard track was listened to, from the positions seen.
#[derive(Default)]
pub(crate) struct Listen {
    /// The track and its position at the last look.
    last: Option<(Token, Duration)>,
    listened: Duration,
    counted: bool,
}

impl Listen {
    /// Takes the heard track's position; `true` once per load, when it counts as played.
    pub fn at(&mut self, token: Token, at: Duration, duration: Option<Duration>) -> bool {
        match self.last {
            Some((last, from)) if last == token => {
                let step = at.saturating_sub(from);
                if step <= LISTEN_STEP_MAX {
                    self.listened += step;
                }
            }
            _ => *self = Self::default(),
        }
        self.last = Some((token, at));
        let enough = duration.map_or(PLAYED_MAX, |all| (all / PLAYED_SHARE).min(PLAYED_MAX));
        let played = !self.counted && self.listened >= enough;
        self.counted |= played;
        played
    }
}
