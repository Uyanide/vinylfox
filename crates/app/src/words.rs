//! Follow the committed pick. A blocking read can outlive a track change.

use crate::{event::AppEvent, reader::Lookup};
use lyrics::Timeline;
use provider::{LyricAnswer, TrackRef};
use std::{sync::mpsc::Sender, time::Duration};

#[derive(Default)]
pub struct Lyrics {
    track: Option<TrackRef>,
    seq: u64,
    busy: bool,
    pending: bool,
    timeline: Option<Timeline>,
    current: Option<usize>,
}

#[derive(Debug)]
pub struct Reply {
    seq: u64,
    track: TrackRef,
    timeline: Option<Timeline>,
}

impl Lyrics {
    pub fn library_changed(&mut self) {
        if self.track.as_ref().is_some_and(|t| t.provider == store::LOCAL_PROVIDER) {
            self.seq += 1;
            self.pending = true;
        }
    }

    fn follow(&mut self, current: Option<&TrackRef>) {
        if current != self.track.as_ref() {
            self.seq += 1;
            self.track = current.cloned();
            self.pending = current.is_some();
            self.timeline = None;
            self.current = None;
        }
    }

    pub fn refresh(&mut self, current: Option<&TrackRef>, lookup: &Lookup, tx: &Sender<AppEvent>) {
        self.follow(current);
        if self.busy || !std::mem::take(&mut self.pending) {
            return;
        }
        let Some(track) = self.track.clone() else { return };
        let Some(provider) = lookup.providers.get(track.provider.as_str()).cloned() else { return };

        let seq = self.seq;
        let tx = tx.clone();
        self.busy = true;
        lookup.runtime.spawn(async move {
            let answer = match provider.lyrics() {
                Some(source) => source.get(&track.id).await,
                None => Ok(LyricAnswer::Documents(Vec::new())),
            };
            let timeline = match answer {
                Ok(LyricAnswer::Documents(docs)) => docs.iter().find_map(lyrics::timeline),
                Ok(LyricAnswer::Instrumental) => None,
                Err(err) => {
                    tracing::warn!(%err, "lyrics lookup failed");
                    None
                }
            };
            let _ = tx.send(AppEvent::Lyrics(Box::new(Reply { seq, track, timeline })));
        });
    }

    pub fn receive(&mut self, reply: Reply) -> bool {
        self.busy = false;
        if reply.seq != self.seq || Some(&reply.track) != self.track.as_ref() {
            return false;
        }
        self.timeline = reply.timeline;
        true
    }

    pub fn tick(&mut self, position: Option<Duration>) -> bool {
        let next = self.timeline.as_ref().and_then(|t| t.current(position, 0));
        let changed = next != self.current;
        self.current = next;
        changed
    }

    pub fn view(&self) -> Option<(&Timeline, Option<usize>)> {
        Some((self.timeline.as_ref()?, self.current))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_reply_after_returning_to_the_same_track() {
        let mut state = Lyrics::default();
        let a = store::refs::local(1);
        let b = store::refs::local(2);
        let reply = |seq| Reply {
            seq,
            track: a.clone(),
            timeline: lyrics::parse("[0:00]a\n[0:00.1]b", None),
        };
        state.follow(Some(&a));
        let old = reply(state.seq);
        state.follow(Some(&b));
        state.follow(Some(&a));
        assert!(!state.receive(old));
        assert!(state.receive(reply(state.seq)));
        let tick = |s: &mut Lyrics, ms| s.tick(Some(Duration::from_millis(ms)));
        assert!(tick(&mut state, 0));
        assert!(!tick(&mut state, 0));
        assert!(tick(&mut state, 100));
        state.follow(Some(&a));
        assert!(tick(&mut state, 0));
        state.follow(Some(&b));
        assert!(state.view().is_none());
    }
}
