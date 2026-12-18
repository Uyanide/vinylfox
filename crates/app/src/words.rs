//! Follow the committed pick and cancel work that cannot update it.

use crate::{action::Commands, event::AppEvent};
use lyrics::{
    Timeline,
    lookup::{Cancellation, Chain, Prepared, ResultSet, State, Status},
};
use provider::TrackRef;
use std::{sync::mpsc::Sender, time::Duration};
use tokio::{runtime::Handle, task::JoinHandle};

#[derive(Default)]
pub struct Lyrics {
    /// Absent where no lookup can run, as in tests of the event loop.
    services: Option<(Chain, Handle)>,
    track: Option<TrackRef>,
    seq: u64,
    task: Option<JoinHandle<()>>,
    cancel: Cancellation,
    pending: bool,
    config: config::LyricsConfig,
    reload: bool,
    /// The track's tags and stored choice; saved edits keep the choice current.
    prepared: Option<Prepared>,
    result: ResultSet,
    current: Option<usize>,
    offset: i64,
}

#[derive(Debug)]
pub struct Reply {
    seq: u64,
    track: TrackRef,
    update: Update,
}

#[derive(Debug)]
enum Update {
    Prepared(Prepared),
    Done(ResultSet),
}

impl Drop for Lyrics {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Lyrics {
    pub fn attach(&mut self, chain: Chain, runtime: Handle) {
        self.services = Some((chain, runtime));
    }

    fn stop(&mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.seq += 1;
    }

    /// Looks up again; the shown timeline stays until the new result replaces it.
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
            self.prepared = None;
            self.result = ResultSet::default();
            self.current = None;
            self.reload = false;
            self.request();
        }
    }

    pub fn refresh(&mut self, current: Option<&TrackRef>, tx: &Sender<AppEvent>) {
        self.follow(current);
        if !std::mem::take(&mut self.pending) {
            return;
        }
        let Some(track) = self.track.clone() else { return };
        let Some((chain, runtime)) = &self.services else { return };
        let chain = chain.configured(self.config.sources.as_deref());
        let (seq, tx, online) = (self.seq, tx.clone(), self.config.online);
        let reload = std::mem::take(&mut self.reload);
        self.cancel = Cancellation::default();
        let cancel = self.cancel.clone();
        self.task = Some(runtime.spawn(async move {
            let send = |update| {
                let _ = tx.send(AppEvent::Lyrics(Box::new(Reply {
                    seq,
                    track: track.clone(),
                    update,
                })));
            };
            let result = chain
                .run(&track, online, reload, cancel, |prepared| {
                    send(Update::Prepared(prepared.clone()));
                })
                .await;
            send(Update::Done(result));
        }));
    }

    pub fn receive(&mut self, reply: Reply) -> bool {
        if reply.seq != self.seq || Some(&reply.track) != self.track.as_ref() {
            return false;
        }
        match reply.update {
            Update::Prepared(prepared) => {
                self.result.status = Status::Loading;
                match &mut self.prepared {
                    // Saved edits keep the known choice current; a store read queued before
                    // the last edit committed would bring back the old one.
                    Some(known) => known.info = prepared.info,
                    None => self.prepared = Some(prepared),
                }
            }
            Update::Done(result) => self.result = result,
        }
        true
    }

    pub fn saved(&mut self, track: TrackRef, settings: store::lyrics::Override) {
        if self.track.as_ref() != Some(&track) {
            return;
        }
        let Some(prepared) = &mut self.prepared else {
            // The running lookup may have read the store before this edit; read again.
            self.request();
            return;
        };
        let chosen = prepared.settings.pin != settings.pin;
        prepared.settings = settings;
        if chosen {
            self.request();
        }
    }

    pub fn tick(&mut self, position: Option<Duration>, commands: &Commands) -> bool {
        let stored = self.prepared.as_ref().map_or(0, |p| p.settings.offset);
        self.offset = self.track.as_ref().and_then(|t| commands.offset(t)).unwrap_or(stored);
        let next = self.result.timeline.as_ref().and_then(|t| t.current(position, self.offset));
        let changed = next != self.current;
        self.current = next;
        changed
    }

    pub fn reload(&mut self) {
        if self.prepared.as_ref().is_none_or(|p| p.settings.pin.is_none()) {
            self.reload = true;
            self.request();
        }
    }

    pub fn state(&self) -> Option<State<'_>> {
        self.track.as_ref()?;
        Some(State { result: &self.result, prepared: self.prepared.as_ref(), offset: self.offset })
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
        let reply = Reply {
            seq: state.seq,
            track: track.clone(),
            update: Update::Done(ResultSet::default()),
        };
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
            update: Update::Done(ResultSet {
                timeline: lyrics::parse("[0:00]a\n[0:00.1]b", None),
                ..Default::default()
            }),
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
