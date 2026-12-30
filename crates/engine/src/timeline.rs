//! Maps output frames back to tracks and positions.
//!
//! The decode thread runs up to a ring ahead of what is heard, so it records marks at
//! output frame numbers; events fire once the output has consumed up to a mark.
//!
//! Compressed bytes are recorded the same way, so the live bitrate follows what is heard.

use std::collections::VecDeque;
use std::time::Duration;

use crate::{Error, Event, Position, Token, TrackInfo};

/// Stretch of heard audio the live bitrate averages over.
const BITRATE_WINDOW: Duration = Duration::from_secs(1);
/// Heard audio needed before a bitrate is reported, as mpv's 0.5 s (`demux/demux.c`): a
/// span of a few packets swings by half either way.
const BITRATE_MIN_SPAN: Duration = Duration::from_millis(500);

pub enum Mark {
    /// A track starts playing from its beginning.
    Start { token: Token, info: TrackInfo },
    /// The current track continues from `at` after a seek.
    Seek { at: Duration, explicit: bool },
    /// The current track ran to its end.
    End,
    /// The current track stopped on an error.
    Failed(Error),
    /// A track could not be opened; nothing plays.
    Rejected { token: Token, error: Error },
    /// The caller is resolving a replacement.
    Waiting,
    /// Nothing plays (stopped).
    Idle,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Activity {
    Playing,
    Waiting,
    Paused,
    Idle,
}

struct Current {
    token: Token,
    seeks: u64,
    /// Track position at `frame`; also where the bitrate window starts.
    base: Duration,
    frame: u64,
}

pub struct Timeline {
    /// Output sample rate.
    rate: u32,
    pub pending_seeks: u64,
    marks: VecDeque<(u64, Mark)>,
    current: Option<Current>,
    waiting: bool,
    /// `(frame where the audio of these bytes ends, compressed bytes)`, not yet heard.
    bytes: VecDeque<(u64, u64)>,
    /// Bytes heard within the last `BITRATE_WINDOW` of the current track.
    heard: VecDeque<(u64, u64)>,
}

impl Timeline {
    pub fn new(rate: u32) -> Self {
        let (marks, bytes, heard) = (VecDeque::new(), VecDeque::new(), VecDeque::new());
        Self { rate, pending_seeks: 0, marks, current: None, waiting: false, bytes, heard }
    }

    pub fn push(&mut self, frame: u64, mark: Mark) {
        self.marks.push_back((frame, mark));
    }

    /// Records compressed input whose audio ends at output `frame`.
    pub fn push_bytes(&mut self, frame: u64, bytes: u64) {
        match self.bytes.back_mut() {
            Some((last, total)) if *last == frame => *total += bytes,
            _ => self.bytes.push_back((frame, bytes)),
        }
    }

    #[cfg(test)]
    pub fn pending_marks(&self) -> usize {
        self.marks.len()
    }

    /// Drops marks and bytes after `frame`: their audio was flushed unheard.
    pub fn discard_after(&mut self, frame: u64) {
        self.marks.retain(|(at, _)| *at <= frame);
        self.bytes.retain(|(at, _)| *at <= frame);
    }

    /// Applies the marks and bytes the output reached by `consumed` frames, appending events.
    pub fn advance(&mut self, consumed: u64, events: &mut Vec<Event>) {
        loop {
            let mark = self.marks.front().map(|(frame, _)| *frame).filter(|f| *f <= consumed);
            let bytes = self.bytes.front().map(|(frame, _)| *frame).filter(|f| *f <= consumed);
            match (mark, bytes) {
                // Bytes at a mark's frame belong to the audio before it.
                (Some(m), Some(b)) if b <= m => self.hear_bytes(),
                (None, Some(_)) => self.hear_bytes(),
                (Some(_), _) => self.apply_mark(events),
                (None, None) => break,
            }
        }
        let window = self.window_frames();
        while self.heard.front().is_some_and(|(frame, _)| frame + window <= consumed) {
            self.heard.pop_front();
        }
    }

    fn hear_bytes(&mut self) {
        let entry = self.bytes.pop_front().expect("front exists");
        if self.current.is_some() {
            self.heard.push_back(entry);
        }
    }

    fn window_frames(&self) -> u64 {
        (BITRATE_WINDOW.as_secs_f64() * f64::from(self.rate)) as u64
    }

    fn apply_mark(&mut self, events: &mut Vec<Event>) {
        let (frame, mark) = self.marks.pop_front().expect("front exists");
        // Every mark starts a new stretch of audio: a track, a seek target, or none.
        self.heard.clear();
        self.waiting = matches!(mark, Mark::Waiting);
        match mark {
            Mark::Start { token, info } => {
                self.current = Some(Current { token, seeks: 0, base: Duration::ZERO, frame });
                events.push(Event::Started { token, info });
            }
            Mark::Seek { at, explicit } => {
                if explicit {
                    self.pending_seeks -= 1;
                }
                if let Some(current) = &mut self.current {
                    current.seeks += u64::from(explicit);
                    current.base = at;
                    current.frame = frame;
                }
            }
            Mark::End => {
                if let Some(current) = self.current.take() {
                    events.push(Event::Ended { token: current.token });
                }
            }
            Mark::Failed(error) => {
                if let Some(current) = self.current.take() {
                    events.push(Event::Failed { token: current.token, error });
                }
            }
            Mark::Rejected { token, error } => {
                self.current = None;
                events.push(Event::Failed { token, error });
            }
            Mark::Idle | Mark::Waiting => self.current = None,
        }
    }

    pub fn activity(&self, paused: bool) -> Activity {
        match (self.current.is_some(), self.waiting, paused) {
            (false, false, _) => Activity::Idle,
            (_, _, true) => Activity::Paused,
            (_, true, _) => Activity::Waiting,
            _ => Activity::Playing,
        }
    }

    /// Position after `advance`.
    pub fn position(&self, consumed: u64) -> Option<Position> {
        let current = self.current.as_ref()?;
        let frames = consumed.saturating_sub(current.frame);
        let nanos = u128::from(frames) * 1_000_000_000 / u128::from(self.rate);
        let played = Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX));
        let span = frames.min(self.window_frames());
        let min_span = (BITRATE_MIN_SPAN.as_secs_f64() * f64::from(self.rate)) as u64;
        let bitrate_kbps = (span >= min_span.max(1)).then(|| {
            let bits = self.heard.iter().map(|(_, bytes)| bytes).sum::<u64>() * 8;
            let kbps = u128::from(bits) * u128::from(self.rate) / u128::from(span) / 1000;
            u32::try_from(kbps).unwrap_or(u32::MAX)
        });
        Some(Position {
            seeks: current.seeks,
            seeking: self.pending_seeks != 0,
            token: current.token,
            at: current.base + played,
            bitrate_kbps,
        })
    }
}
