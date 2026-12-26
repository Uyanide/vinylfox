//! Identity follows the resource across promotion, even when a worker skips intermediate
//! requests. Returning to a discarded target issues a fresh identity.

use provider::TrackRef;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub track: TrackRef,
    pub seq: u64,
}

#[derive(Default, Clone)]
pub(crate) struct Targets {
    pub current: Option<Target>,
    pub next: Option<Target>,
    seq: u64,
}

impl Targets {
    pub fn track(&self) -> Option<&TrackRef> {
        self.current.as_ref().map(|target| &target.track)
    }

    fn new_target(&mut self, track: &TrackRef) -> Target {
        self.seq += 1;
        Target { track: track.clone(), seq: self.seq }
    }

    pub fn follow(&mut self, current: Option<&TrackRef>, next: Option<&TrackRef>) {
        if self.current.as_ref().map(|t| &t.track) != current {
            self.current = current.map(|track| {
                self.next.take_if(|t| &t.track == track).unwrap_or_else(|| self.new_target(track))
            });
        }
        let next = next.filter(|track| Some(*track) != current);
        if self.next.as_ref().map(|t| &t.track) != next {
            self.next = next.map(|track| self.new_target(track));
        }
    }

    pub fn invalidate(&mut self, local: bool) {
        for slot in [&mut self.current, &mut self.next] {
            slot.take_if(|t| (t.track.provider == store::LOCAL_PROVIDER) == local);
        }
    }
}

#[test]
fn promotion_reuses_only_an_uninterrupted_target() {
    let a = store::refs::local(1);
    let b = store::refs::local(2);
    let mut targets = Targets::default();
    targets.follow(Some(&a), Some(&b));
    let abandoned = targets.next.clone();
    targets.follow(Some(&a), Some(&a));
    assert!(targets.next.is_none());
    targets.follow(Some(&a), Some(&b));
    let live = targets.next.clone();
    assert_ne!(abandoned, live);
    targets.follow(Some(&b), None);
    assert_eq!(live, targets.current);
    targets.invalidate(true);
    targets.follow(Some(&b), None);
    assert_ne!(live, targets.current);
}
