//! Follow the committed pick and cancel work that cannot update it. The track expected next
//! is looked up once the current one has its answer.

use crate::{
    action::Commands,
    event::AppEvent,
    model::{Target, Targets},
};
use lyrics::{
    Cursor,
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
    /// The lookup whose replies count.
    seq: u64,
    last_seq: u64,
    /// The lookup that supplied the visible timeline, retained during a refresh.
    shown: u64,
    task: Option<JoinHandle<()>>,
    cancel: Cancellation,
    pending: bool,
    config: config::LyricsConfig,
    reload: bool,
    /// The track's tags and stored choice; saved edits keep the choice current.
    prepared: Option<Prepared>,
    result: ResultSet,
    current: Option<Cursor>,
    offset: i64,
    ahead: Option<Ahead>,
}

/// The lookup for the track expected next, taken over when that track becomes current.
struct Ahead {
    target: Target,
    seq: u64,
    task: JoinHandle<()>,
    cancel: Cancellation,
    prepared: Option<Prepared>,
    result: Option<ResultSet>,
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
        self.forget_next();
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
        self.seq = self.new_seq();
    }

    fn new_seq(&mut self) -> u64 {
        self.last_seq += 1;
        self.last_seq
    }

    /// Drops what was looked up for the next track: its tags, choice or sources may differ now.
    fn forget_next(&mut self) {
        if let Some(ahead) = self.ahead.take() {
            ahead.cancel.cancel();
            ahead.task.abort();
        }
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
            self.forget_next();
            if config.enabled {
                self.request();
            } else {
                // Hiding the view alone would keep sending metadata to services.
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
            if let Some(ahead) = self.ahead.take_if(|ahead| Some(&ahead.target.track) == current) {
                self.adopt(ahead);
            }
        }
    }

    fn adopt(&mut self, ahead: Ahead) {
        self.prepared = ahead.prepared;
        // A service may answer by now.
        if ahead
            .result
            .as_ref()
            .is_some_and(|r| matches!(r.status, Status::Failed | Status::Offline))
        {
            return;
        }
        self.pending = false;
        self.seq = ahead.seq;
        self.task = Some(ahead.task);
        self.cancel = ahead.cancel;
        match ahead.result {
            Some(result) => self.show(result),
            None if self.prepared.is_some() => self.result.status = Status::Loading,
            None => {}
        }
    }

    pub fn refresh(&mut self, targets: &Targets, tx: &Sender<AppEvent>) {
        if let Some(ahead) = &self.ahead
            && Some(&ahead.target) != targets.current.as_ref()
            && Some(&ahead.target) != targets.next.as_ref()
        {
            self.forget_next();
        }
        self.follow(targets.current.as_ref().map(|t| &t.track));
        if std::mem::take(&mut self.pending)
            && let Some(track) = self.track.clone()
        {
            let reload = std::mem::take(&mut self.reload);
            if let Some((task, cancel)) = self.look_up(track, self.seq, reload, tx) {
                self.task = Some(task);
                self.cancel = cancel;
            }
        }
        if let Some(target) = &targets.next
            && self.config.enabled
            && self.ahead.is_none()
            && !matches!(self.result.status, Status::Preparing | Status::Loading)
        {
            let seq = self.new_seq();
            self.ahead =
                self.look_up(target.track.clone(), seq, false, tx).map(|(task, cancel)| Ahead {
                    target: target.clone(),
                    seq,
                    task,
                    cancel,
                    prepared: None,
                    result: None,
                });
        }
    }

    fn look_up(
        &self,
        track: TrackRef,
        seq: u64,
        reload: bool,
        tx: &Sender<AppEvent>,
    ) -> Option<(JoinHandle<()>, Cancellation)> {
        let (chain, runtime) = self.services.as_ref()?;
        let chain = chain.configured(self.config.sources.as_deref());
        let (tx, online) = (tx.clone(), self.config.online);
        let cancel = Cancellation::default();
        let watched = cancel.clone();
        let task = runtime.spawn(async move {
            let send = |update| {
                let _ = tx.send(AppEvent::Lyrics(Box::new(Reply {
                    seq,
                    track: track.clone(),
                    update,
                })));
            };
            let result = chain
                .run(&track, online, reload, watched, |prepared| {
                    send(Update::Prepared(prepared.clone()));
                })
                .await;
            send(Update::Done(result));
        });
        Some((task, cancel))
    }

    fn show(&mut self, result: ResultSet) {
        self.shown = self.seq;
        self.current = None;
        self.result = result;
    }

    pub fn receive(&mut self, reply: Reply) -> bool {
        if let Some(ahead) = self.ahead.as_mut().filter(|ahead| ahead.seq == reply.seq) {
            match reply.update {
                Update::Prepared(prepared) => ahead.prepared = Some(prepared),
                Update::Done(result) => ahead.result = Some(result),
            }
            return false;
        }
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
            Update::Done(result) => self.show(result),
        }
        true
    }

    pub fn saved(&mut self, track: TrackRef, settings: store::lyrics::Override) {
        if self.ahead.as_ref().is_some_and(|ahead| ahead.target.track == track) {
            self.forget_next();
        }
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

    /// `track` took over another's stored choice; what was read of its own may be replaced.
    pub fn relinked(&mut self, track: &TrackRef) {
        if self.ahead.as_ref().is_some_and(|ahead| ahead.target.track == *track) {
            self.forget_next();
        }
        if self.track.as_ref() == Some(track) {
            self.prepared = None;
            self.request();
        }
    }

    pub fn tick(&mut self, position: Option<Duration>, commands: &Commands) -> bool {
        let stored = self.prepared.as_ref().map_or(0, |p| p.settings.offset);
        self.offset = self.track.as_ref().and_then(|t| commands.offset(t)).unwrap_or(stored);
        let next = self.result.timeline.as_ref().and_then(|t| t.cursor(position, self.offset));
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

    pub fn view(&self) -> Option<ui::LyricView<'_>> {
        Some(ui::LyricView {
            timeline: self.result.timeline.as_ref()?,
            cursor: self.current,
            revision: self.shown,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dropping_lyrics_cancels_a_stalled_lookup() {
        use crate::consts::TEST_WAIT;
        use std::sync::mpsc::RecvTimeoutError;

        let runtime =
            tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut state = Lyrics::default();
        state.task = Some(runtime.spawn(async move {
            tx.send(()).unwrap();
            std::future::pending::<()>().await;
        }));
        rx.recv_timeout(TEST_WAIT).unwrap();
        drop(state);
        // Verify cancellation while the runtime is live. Shutdown itself drops pending tasks.
        assert_eq!(rx.recv_timeout(TEST_WAIT), Err(RecvTimeoutError::Disconnected));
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
                timeline: lyrics::parse("[0:00]a<0:00.05>b\n[0:00.1]b", None),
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
        assert!(!tick(&mut state, 49));
        assert!(tick(&mut state, 50));
        assert!(!tick(&mut state, 51));
        assert!(tick(&mut state, 49));
        assert!(tick(&mut state, 100));
        state.follow(Some(&a));
        assert!(tick(&mut state, 0));
        let shown = state.view().unwrap().revision;
        state.request();
        assert_eq!(state.view().unwrap().revision, shown);
        assert!(state.receive(reply(state.seq)));
        assert_ne!(state.view().unwrap().revision, shown);
        state.follow(Some(&b));
        assert!(state.view().is_none());
    }

    #[test]
    fn the_next_lookup_is_taken_over_unless_it_failed() {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let (a, b) = (store::refs::local(1), store::refs::local(2));
        let ahead = |state: &mut Lyrics, status: Option<Status>| {
            state.follow(Some(&a));
            let seq = state.new_seq();
            state.ahead = Some(Ahead {
                target: Target { track: b.clone(), seq },
                seq,
                task: runtime.spawn(std::future::pending()),
                cancel: Cancellation::default(),
                prepared: None,
                result: None,
            });
            let done = |status| Reply {
                seq,
                track: b.clone(),
                update: Update::Done(ResultSet { status, ..Default::default() }),
            };
            if let Some(status) = status {
                assert!(!state.receive(done(status)), "nothing shown changes");
            }
            state.follow(Some(&b));
            done(Status::Found)
        };
        let mut state = Lyrics::default();
        ahead(&mut state, Some(Status::Missing));
        assert!(!state.pending && state.result.status == Status::Missing);
        // Still running: its answer arrives for the track now current.
        let late = ahead(&mut state, None);
        assert!(!state.pending);
        assert!(state.receive(late) && state.result.status == Status::Found);
        ahead(&mut state, Some(Status::Offline));
        assert!(state.pending && state.result.status == Status::Preparing);
    }
}
