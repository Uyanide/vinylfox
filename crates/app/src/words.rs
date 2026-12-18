//! Follow the committed pick and cancel work that cannot update it.

use crate::{action::Commands, event::AppEvent, reader::Lookup};
use lyrics::{
    Timeline,
    lookup::{Cancellation, ResultSet, Status},
};
use provider::TrackRef;
use std::{sync::mpsc::Sender, time::Duration};
use tokio::task::JoinHandle;

#[derive(Default)]
pub struct Lyrics {
    track: Option<TrackRef>,
    seq: u64,
    task: Option<JoinHandle<()>>,
    cancel: Cancellation,
    pending: bool,
    config: config::LyricsConfig,
    reload: bool,
    result: ResultSet,
    current: Option<usize>,
    offset: i64,
}

#[derive(Debug)]
pub struct Reply {
    seq: u64,
    track: TrackRef,
    result: ResultSet,
}

impl Drop for Lyrics {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Lyrics {
    fn stop(&mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.seq += 1;
    }

    fn request(&mut self) {
        self.stop();
        self.pending = self.track.is_some();
        self.result.status = Status::Preparing;
    }

    pub fn configure(&mut self, config: &config::LyricsConfig) {
        if self.config != *config {
            self.config.clone_from(config);
            if config.enabled {
                self.request();
            } else {
                self.follow(None);
            }
        }
    }

    pub fn library_changed(&mut self) {
        if self.track.as_ref().is_some_and(|t| t.provider == store::LOCAL_PROVIDER) {
            self.request();
        }
    }

    fn follow(&mut self, current: Option<&TrackRef>) {
        let current = current.filter(|_| self.config.enabled);
        if current != self.track.as_ref() {
            self.track = current.cloned();
            self.result = ResultSet::default();
            self.current = None;
            self.reload = false;
            self.request();
        }
    }

    pub fn refresh(&mut self, current: Option<&TrackRef>, lookup: &Lookup, tx: &Sender<AppEvent>) {
        self.follow(current);
        if !std::mem::take(&mut self.pending) {
            return;
        }
        let Some(track) = self.track.clone() else { return };
        let Some(chain) = &lookup.lyrics else { return };
        let chain = chain.configured(self.config.sources.as_deref());
        let seq = self.seq;
        let tx = tx.clone();
        let online = self.config.online;
        let reload = std::mem::take(&mut self.reload);
        self.cancel = Cancellation::default();
        let cancel = self.cancel.clone();
        self.task = Some(lookup.runtime.spawn(async move {
            let result = chain
                .run_with(&track, online, reload, cancel, |info, offset| {
                    let result = ResultSet {
                        status: Status::Loading,
                        info: info.clone(),
                        settings: store::lyrics::Override { offset, pin: None },
                        ..Default::default()
                    };
                    let _ = tx.send(AppEvent::Lyrics(Box::new(Reply {
                        seq,
                        track: track.clone(),
                        result,
                    })));
                })
                .await;
            let _ = tx.send(AppEvent::Lyrics(Box::new(Reply { seq, track, result })));
        }));
    }

    pub fn receive(&mut self, reply: Reply) -> bool {
        if reply.seq != self.seq || Some(&reply.track) != self.track.as_ref() {
            return false;
        }
        let mut result = reply.result;
        if result.status == Status::Loading {
            result.timeline = self.result.timeline.take();
        } else if self.result.status == Status::Loading {
            // An offset edit can commit while the network request is pending.
            result.settings.offset = self.result.settings.offset;
        }
        self.result = result;
        true
    }

    pub fn saved(&mut self, track: TrackRef, settings: store::lyrics::Override) {
        if self.track.as_ref() != Some(&track) {
            return;
        }
        if settings.pin != self.result.settings.pin || self.result.status == Status::Preparing {
            self.request();
        }
        self.result.settings = settings;
    }

    pub fn tick(&mut self, position: Option<Duration>, commands: &Commands) -> bool {
        self.offset = self
            .track
            .as_ref()
            .and_then(|t| commands.offset(t))
            .unwrap_or(self.result.settings.offset);
        let next = self.result.timeline.as_ref().and_then(|t| t.current(position, self.offset));
        let changed = next != self.current;
        self.current = next;
        changed
    }

    pub fn reload(&mut self) {
        if self.result.settings.pin.is_none() {
            self.reload = true;
            self.request();
        }
    }

    pub fn state(&self) -> Option<(&ResultSet, i64)> {
        self.track.as_ref().map(|_| (&self.result, self.offset))
    }

    pub fn view(&self) -> Option<(&Timeline, Option<usize>)> {
        Some((self.result.timeline.as_ref()?, self.current))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dropping_a_stalled_lookup_does_not_wait_for_the_service() {
        let runtime =
            tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut state = Lyrics::default();
        state.task = Some(runtime.spawn(async move {
            tx.send(()).unwrap();
            std::future::pending::<()>().await;
        }));
        rx.recv().unwrap();
        let start = std::time::Instant::now();
        drop(state);
        runtime.shutdown_timeout(crate::consts::RUNTIME_SHUTDOWN);
        assert!(start.elapsed() < crate::consts::QUIT_BUDGET);
    }

    #[test]
    fn disabling_cancels_lookup_until_enabled_again() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let mut state = Lyrics::default();
        let track = store::refs::local(1);
        state.follow(Some(&track));
        let reply = Reply { seq: state.seq, track: track.clone(), result: ResultSet::default() };
        state.result.timeline = lyrics::parse("[0:00]line", None);
        let task = runtime.spawn(std::future::pending());
        let handle = task.abort_handle();
        state.task = Some(task);

        state.configure(&config::LyricsConfig { enabled: false, ..Default::default() });
        runtime.block_on(tokio::task::yield_now());
        assert!(handle.is_finished());
        state.follow(Some(&store::refs::local(2)));
        state.library_changed();
        assert!(!state.pending);
        assert!(state.state().is_none() && state.view().is_none());

        state.configure(&config::LyricsConfig::default());
        state.follow(Some(&track));
        assert!(state.pending);
        assert!(!state.receive(reply));
    }

    #[test]
    fn late_reply_after_returning_to_the_same_track() {
        let mut state = Lyrics::default();
        let a = store::refs::local(1);
        let b = store::refs::local(2);
        let reply = |seq| Reply {
            seq,
            track: a.clone(),
            result: ResultSet {
                timeline: lyrics::parse("[0:00]a\n[0:00.1]b", None),
                ..Default::default()
            },
        };
        state.follow(Some(&a));
        let old = reply(state.seq);
        state.follow(Some(&b));
        state.follow(Some(&a));
        assert!(!state.receive(old));
        assert!(state.receive(reply(state.seq)));
        let tick =
            |s: &mut Lyrics, ms| s.tick(Some(Duration::from_millis(ms)), &Commands::default());
        assert!(tick(&mut state, 0));
        assert!(!tick(&mut state, 0));
        assert!(tick(&mut state, 100));
        state.follow(Some(&a));
        assert!(tick(&mut state, 0));
        state.follow(Some(&b));
        assert!(state.view().is_none());
    }
}
