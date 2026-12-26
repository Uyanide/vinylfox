use crate::event::{AppEvent, FrontId};
use anyhow::Result;
use library::Library;
use playback::session::Session;
use provider::TrackRef;
use queue::{EntryId, Repeat};
use rusqlite::Connection;
use std::collections::VecDeque;
use std::sync::{Arc, mpsc::Sender};
use std::time::{Duration, Instant, SystemTime};
use store::playlists::{self, Entry, Playlist, PlaylistId, Refusal};
use store::{StoreHandle, history, lost, refs};
pub use ui::action::*;

/// Delay before rereading a bound playlist after its edit committed.
const PLAYLIST_RETRY_DELAY: Duration = Duration::from_secs(1);
/// Distance one seek step moves.
const SEEK_STEP: Duration = Duration::from_secs(5);
/// Volume change per step, on the `0.0..=1.0` scale.
const VOLUME_STEP: f32 = 0.05;
/// Past this much of a track, "previous" starts it over instead of going back.
const RESTART_AFTER: Duration = Duration::from_secs(3);

#[derive(Debug, Default)]
pub(crate) struct Effects {
    pub feedback: Option<Feedback>,
    pub lyrics: Option<(TrackRef, store::lyrics::Override)>,
    pub playlists_changed: bool,
    pub details_changed: bool,
    /// The track that took over another's references, its stored lyric choice included.
    pub relinked: Option<TrackRef>,
}

pub(crate) struct Completion {
    /// The terminal the command came from; `None` for work of the app itself.
    pub from: Option<FrontId>,
    pub edit_finished: Option<PlaylistId>,
    pub result: Result<Effects>,
}

impl Effects {
    fn playlists(feedback: Feedback) -> Self {
        Self { feedback: Some(feedback), playlists_changed: true, ..Self::default() }
    }
    fn membership(changed: bool, favorites: bool) -> Self {
        Self {
            playlists_changed: changed,
            details_changed: changed && favorites,
            ..Self::default()
        }
    }
}

mod write;
pub(crate) use write::Reply;
use write::{Job, Refresh};

enum Pending {
    Start { cancelled: bool },
    Edit(PlaylistId),
    Offset(TrackRef, i64),
    Other,
}

/// Runs one job at a time and applies its reply before the next, which may depend on it.
///
/// Only the head can establish a binding. A different source chosen while an edit
/// runs can break that binding, but cannot rebind the same list before the reply.
#[derive(Default)]
pub(crate) struct Commands {
    queue: VecDeque<(Job, Option<FrontId>)>,
    pending: Option<(Pending, Option<FrontId>)>,
    retry: Option<(PlaylistId, Instant)>,
}

fn applicable(command: &Command, session: &Session) -> bool {
    let queue = session.player().queue();
    match *command {
        Command::Playback(Playback::ReloadAudio) => session.player().can_reload_audio(),
        Command::SeekTo(item, _) => queue.current_id() == Some(item),
        Command::Queue(
            QueueEdit::Pick(source, id) | QueueEdit::Push(source, id) | QueueEdit::Skip(source, id),
        ) => source == queue.source_id() && queue.entry(id).is_some(),
        Command::Queue(QueueEdit::PlayNow(id) | QueueEdit::Remove(id)) => {
            queue.stack().iter().any(|entry| entry.id == id)
        }
        Command::Queue(QueueEdit::Clear(source)) | Command::LeaveStation(source) => {
            source == queue.source_id()
        }
        _ => true,
    }
}

fn interrupts_start(command: &Command) -> bool {
    match command {
        Command::PlayPlaylist { .. }
        | Command::SeekTo(..)
        | Command::PlayFilter { .. }
        | Command::Station { .. }
        | Command::PlaySearch { .. }
        | Command::Queue(QueueEdit::Pick(..) | QueueEdit::PlayNow(_) | QueueEdit::Clear(_))
        | Command::Playback(
            Playback::Play
            | Playback::Pause
            | Playback::Stop
            | Playback::PlayPause
            | Playback::ReloadAudio
            | Playback::Next
            | Playback::Previous
            | Playback::SeekBackward
            | Playback::SeekForward,
        ) => true,
        Command::Playback(
            Playback::SetRepeat(_)
            | Playback::SetShuffle(_)
            | Playback::VolumeDown
            | Playback::VolumeUp
            | Playback::SetVolume(_)
            | Playback::ToggleShuffle
            | Playback::CycleRepeat,
        )
        | Command::Queue(QueueEdit::Push(..) | QueueEdit::Remove(_) | QueueEdit::Skip(..))
        | Command::Rescan
        | Command::Lyrics(..)
        | Command::ToggleFavorite(_)
        | Command::LeaveStation(_)
        | Command::PushTrack(..)
        | Command::SaveSmart { .. }
        | Command::CreatePlaylist { .. }
        | Command::RenamePlaylist { .. }
        | Command::DeletePlaylist { .. }
        | Command::AddToPlaylist { .. }
        | Command::RemoveEntry { .. }
        | Command::MoveEntry { .. }
        | Command::Relink { .. }
        | Command::ClearHistory => false,
    }
}

impl Commands {
    pub fn offset(&self, track: &TrackRef) -> Option<i64> {
        self.queue
            .iter()
            .rev()
            .find_map(|(job, _)| match job {
                Job::Lyrics(t, store::lyrics::Edit::Offset(ms)) if t == track => Some(*ms),
                _ => None,
            })
            .or(match &self.pending {
                Some((Pending::Offset(t, ms), _)) if t == track => Some(*ms),
                _ => None,
            })
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// Records a play of `track`, queued with the edits so a relink ahead of it retargets it.
    pub fn record(&mut self, track: TrackRef) {
        self.queue.push_back((Job::Record(track, SystemTime::now()), None));
    }

    pub fn cancel_start(&mut self) {
        self.queue.retain(|(job, _)| !matches!(job, Job::Play(..)));
        if let Some((Pending::Start { cancelled }, _)) = &mut self.pending {
            *cancelled = true;
        }
    }

    /// Returns the playlist whose displayed entries must wait for this edit.
    pub fn run(
        &mut self,
        from: Option<FrontId>,
        command: Command,
        session: &mut Session,
        library: &Library,
    ) -> Option<PlaylistId> {
        if !applicable(&command, session) {
            return None;
        }
        if interrupts_start(&command) {
            self.cancel_start();
            session.cancel_station_start();
        }
        let job = match command {
            Command::Playback(playback) => {
                run_playback(playback, session);
                return None;
            }
            Command::SeekTo(_, to) => {
                session.seek(to);
                return None;
            }
            Command::Rescan => {
                library.rescan();
                return None;
            }
            Command::Lyrics(track, edit) => {
                if session.relinking() {
                    return None;
                }
                if let store::lyrics::Edit::Offset(value) = &edit
                    && let Some((Job::Lyrics(t, store::lyrics::Edit::Offset(last)), _)) =
                        self.queue.back_mut()
                    && *t == track
                {
                    *last = *value;
                    return None;
                }
                Job::Lyrics(track, edit)
            }
            Command::ToggleFavorite(track) => Job::Toggle(track),
            Command::Queue(edit) => {
                match edit {
                    QueueEdit::Pick(_, id) => session.pick(id),
                    QueueEdit::PlayNow(id) => session.play_next_now(id),
                    QueueEdit::Push(_, id) => session.push_entry(id),
                    QueueEdit::Remove(id) => session.remove_next(id),
                    QueueEdit::Skip(_, id) => session.skip(id),
                    QueueEdit::Clear(_) => session.clear_queue(),
                }
                return None;
            }
            Command::PlayFilter { tracks, start, name } => {
                session.play_filter(&tracks.0, start, name);
                return None;
            }
            Command::Station { provider, id, name } => {
                session.play_station(provider, id, name);
                return None;
            }
            Command::LeaveStation(_) => {
                session.leave_station();
                return None;
            }
            Command::PlaySearch { tracks, start, source } => {
                session.play_search(tracks.0, start, source);
                return None;
            }
            Command::PushTrack(track, info) => {
                session.push_next(track, info.map(|s| s.0));
                return None;
            }
            Command::SaveSmart { name, filter } => Job::Create(name, Some(filter)),
            Command::CreatePlaylist { name } => Job::Create(name, None),
            Command::PlayPlaylist { id, start } => Job::Play(id, start),
            Command::RenamePlaylist { id, name } => Job::Rename(id, name),
            Command::DeletePlaylist { id, name } => Job::Delete(id, name),
            Command::AddToPlaylist { id, name, tracks } => Job::Add(id, name, tracks.0),
            Command::RemoveEntry { id, entry } => Job::Remove(id, entry),
            Command::MoveEntry { id, entry, to } => Job::Move(id, entry, to),
            Command::Relink { lost, to } => Job::Relink(lost, to),
            Command::ClearHistory => Job::ClearHistory,
        };
        let edit_started = job.editing();
        self.queue.push_back((job, from));
        edit_started
    }

    pub fn dispatch(
        &mut self,
        session: &mut Session,
        store: &StoreHandle,
        tx: &Sender<AppEvent>,
        now: Instant,
    ) {
        if self.busy() {
            return;
        }
        let bound = session.bound();
        let (job, from) = if let Some(queued) = self.queue.pop_front() {
            queued
        } else if let Some((id, _)) = self.retry.take_if(|(_, at)| *at <= now)
            && bound == Some(id)
        {
            (Job::Refresh(id), None)
        } else {
            return;
        };
        let pending = match job {
            Job::Lyrics(ref track, store::lyrics::Edit::Offset(ms)) => {
                Pending::Offset(track.clone(), ms)
            }
            Job::Play(..) => Pending::Start { cancelled: false },
            Job::Relink(..) => {
                session.begin_relink();
                Pending::Other
            }
            _ => job.editing().map_or(Pending::Other, Pending::Edit),
        };
        self.pending = Some((pending, from));
        let events = tx.clone();
        if let Err(err) = store.submit(move |db| {
            let _ = events.send(AppEvent::Stored(Box::new(job.run(db, bound))));
        }) {
            let _ = tx.send(AppEvent::Stored(Box::new(Err(err))));
        }
    }

    pub fn complete(
        &mut self,
        result: Result<Reply>,
        session: &mut Session,
        now: Instant,
    ) -> Completion {
        let (pending, from) = self.pending.take().expect("one reply per command");
        let edit_finished = match pending {
            Pending::Edit(id) => Some(id),
            _ => None,
        };
        let result = match pending {
            Pending::Start { cancelled: true } => Ok(Effects::default()),
            _ => self.apply(result, session, now),
        };
        Completion { from, edit_finished, result }
    }

    fn apply(
        &mut self,
        result: Result<Reply>,
        session: &mut Session,
        now: Instant,
    ) -> Result<Effects> {
        Ok(match result {
            Err(err) => {
                if session.relinking() {
                    session.finish_relink(None);
                }
                let Some(&refusal) = err.downcast_ref::<Refusal>() else { return Err(err) };
                Effects { feedback: Some(Feedback::Refused(refusal)), ..Effects::default() }
            }
            Ok(Reply::Start(list, entries, start)) => {
                session.start_playlist(list, entries, start);
                self.retry = None;
                Effects::default()
            }
            Ok(Reply::Done(feedback)) => Effects::playlists(feedback),
            Ok(Reply::Renamed(id, name)) => {
                session.renamed(id, &name);
                Effects::playlists(Feedback::Renamed(name))
            }
            Ok(Reply::Deleted(id, name)) => {
                session.deleted(id);
                Effects::playlists(Feedback::Deleted(name))
            }
            Ok(Reply::Edited(effects, read)) => {
                self.refresh(session, read, now);
                effects
            }
            Ok(Reply::Relinked(moved, read)) => {
                if let Some((from, to)) = moved {
                    let (old, new) = (refs::local(from), refs::local(to));
                    for (job, _) in &mut self.queue {
                        job.retarget(&old, &new);
                    }
                    self.refresh(session, read, now);
                }
                session.finish_relink(moved);
                let feedback =
                    if moved.is_some() { Feedback::Relinked } else { Feedback::RelinkRefused };
                Effects {
                    feedback: Some(feedback),
                    relinked: moved.map(|(_, to)| refs::local(to)),
                    ..Effects::membership(moved.is_some(), true)
                }
            }
        })
    }

    fn refresh(&mut self, session: &mut Session, read: Refresh, now: Instant) {
        if let Some((id, result)) = read
            && session.bound() == Some(id)
        {
            match result {
                Ok(entries) => {
                    self.retry = None;
                    session.refresh_playlist(id, entries);
                }
                Err(err) => {
                    tracing::warn!("cannot refresh bound playlist {id:?}: {err:#}");
                    self.retry = Some((id, now + PLAYLIST_RETRY_DELAY));
                }
            }
        }
    }
}

pub fn run_playback(playback: Playback, session: &mut Session) {
    let player = session.player();
    match playback {
        Playback::Play => session.play(),
        Playback::Pause => session.pause(),
        Playback::Stop => session.stop(),
        Playback::SetRepeat(mode) => session.set_repeat(mode),
        Playback::SetShuffle(on) => session.set_shuffle(on),
        Playback::ReloadAudio => session.reload_audio(),
        Playback::PlayPause => {
            if player.is_running() {
                session.pause();
            } else {
                session.play();
            }
        }
        Playback::Next => session.next(),
        Playback::Previous => match player.position() {
            Some(at) if at > RESTART_AFTER => session.seek(Duration::ZERO),
            _ => session.prev(),
        },
        Playback::SeekBackward | Playback::SeekForward => {
            let Some(at) = player.position() else { return };
            let to = if playback == Playback::SeekForward {
                at + SEEK_STEP
            } else {
                at.saturating_sub(SEEK_STEP)
            };
            session.seek(to);
        }
        Playback::VolumeDown => session.set_volume(volume_step(session.volume(), -1.0)),
        Playback::VolumeUp => session.set_volume(volume_step(session.volume(), 1.0)),
        Playback::SetVolume(level) => session.set_volume(level),
        Playback::ToggleShuffle => {
            let on = !session.shuffle();
            session.set_shuffle(on);
        }
        Playback::CycleRepeat => {
            let repeat = match player.queue().repeat() {
                Repeat::Off => Repeat::All,
                Repeat::All => Repeat::One,
                Repeat::One => Repeat::Off,
            };
            session.set_repeat(repeat);
        }
    }
}

/// The step `direction` of `volume`, landing on a multiple of the step, so repeated steps
/// never drift off it.
fn volume_step(volume: f32, direction: f32) -> f32 {
    ((volume / VOLUME_STEP).round() + direction) * VOLUME_STEP
}

#[cfg(test)]
mod tests {
    use super::*;
    use playback::player::Player;

    #[test]
    fn playlist_start_and_edits_follow_the_live_binding() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        store::migrate(&mut db, store::MIGRATIONS)?;
        let id = playlists::favorites(&db)?;
        let store = store::Store::spawn(db)?;
        let handle = store.handle();
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let player = Player::new(
            None,
            Default::default(),
            runtime.handle().clone(),
            Arc::new(|_| panic!()),
            fastrand::Rng::new(),
        );
        let mut session = Session::restore(player, handle.clone())?;
        let mut commands = Commands::default();
        let (tx, rx) = std::sync::mpsc::channel();
        let finish = |commands: &mut Commands, session: &mut Session| -> Result<()> {
            let AppEvent::Stored(reply) = rx.recv_timeout(Duration::from_secs(2))? else {
                panic!()
            };
            commands.complete(*reply, session, Instant::now()).result?;
            Ok(())
        };
        let add = |name: &str| {
            Job::Add(
                id,
                String::new(),
                Arc::from([(TrackRef { provider: "remote".into(), id: name.into() }, None)]),
            )
        };
        commands.queue.extend([Job::Play(id, None), add("a"), add("b")].map(|job| (job, None)));
        for _ in 0..2 {
            commands.dispatch(&mut session, &handle, &tx, Instant::now());
            finish(&mut commands, &mut session)?;
        }
        assert_eq!(session.player().queue().entries().len(), 1);
        commands.dispatch(&mut session, &handle, &tx, Instant::now());
        session.clear_queue();
        finish(&mut commands, &mut session)?;
        assert!(session.player().queue().is_empty());
        assert_eq!(handle.call(move |db| playlists::entries(db, id))??.len(), 2);
        commands.queue.push_back((Job::Play(id, None), None));
        commands.dispatch(&mut session, &handle, &tx, Instant::now());
        commands.cancel_start();
        finish(&mut commands, &mut session)?;
        assert!(session.bound().is_none());
        commands
            .queue
            .extend([Job::Play(id, None), Job::Play(id, Some(EntryId(99)))].map(|job| (job, None)));
        for _ in 0..2 {
            commands.dispatch(&mut session, &handle, &tx, Instant::now());
            finish(&mut commands, &mut session)?;
        }
        assert!(session.player().queue().current().is_some(), "a gone start leaves the queue");
        store.close();
        Ok(())
    }

    fn with_commands(
        test: impl FnOnce(store::Store, Library, Session, PlaylistId) -> Result<()>,
    ) -> Result<()> {
        let mut db = rusqlite::Connection::open_in_memory()?;
        store::migrate(&mut db, store::MIGRATIONS)?;
        let id = playlists::favorites(&db)?;
        let settings = library::Settings { roots: vec![], separators: vec![] };
        let store = store::Store::spawn(db)?;
        let (library, _task) =
            Library::prepare(&store.handle(), std::path::Path::new(""), &settings, |_| true)?;
        let handle = store.handle();
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let player = Player::new(
            None,
            Default::default(),
            runtime.handle().clone(),
            Arc::new(|_| panic!()),
            fastrand::Rng::new(),
        );
        let session = Session::restore(player, handle)?;
        test(store, library, session, id)
    }

    #[test]
    fn old_queue_controls_cannot_clear_a_replacement_or_cancel_a_start() -> Result<()> {
        with_commands(|store, library, mut session, id| {
            let mut commands = Commands::default();
            let entry = |name: &str| Entry {
                id: EntryId(1),
                track: TrackRef { provider: "remote".into(), id: name.into() },
                info: None,
            };
            session.play_snapshot(vec![entry("a")], None);
            let source = session.player().queue().source_id();
            let clear = Command::Queue(QueueEdit::Clear(source));
            let seek =
                Command::SeekTo(session.player().queue().current_id().unwrap(), Duration::ZERO);
            session.play_snapshot(vec![entry("b")], None);
            commands.queue.push_back((Job::Play(id, None), None));
            commands.run(
                None,
                Command::Queue(QueueEdit::Push(source, EntryId(1))),
                &mut session,
                &library,
            );
            assert!(session.player().queue().stack().is_empty());
            commands.run(None, seek, &mut session, &library);
            commands.run(None, clear, &mut session, &library);
            assert_eq!(session.player().queue().current().unwrap().track.id, "b");
            assert!(matches!(commands.queue.pop_front(), Some((Job::Play(..), _))));
            let player = session.shutdown();
            let restored = Session::restore(player, store.handle())?;
            assert_eq!(restored.player().queue().current().unwrap().track.id, "b");
            store.close();
            Ok(())
        })
    }

    #[test]
    fn only_applied_edits_refresh_views() -> Result<()> {
        with_commands(|store, library, mut session, id| {
            let handle = store.handle();
            let mut commands = Commands::default();
            commands.queue.push_back((Job::Play(id, None), None));
            commands.run(None, Command::Playback(Playback::ReloadAudio), &mut session, &library);
            assert!(matches!(commands.queue.pop_front(), Some((Job::Play(..), _))));
            let (tx, rx) = std::sync::mpsc::channel();
            let front = Some(FrontId::next());
            let mut execute = |command| {
                let started = commands.run(front, command, &mut session, &library);
                commands.dispatch(&mut session, &handle, &tx, Instant::now());
                let AppEvent::Stored(reply) = rx.recv_timeout(Duration::from_secs(2)).unwrap()
                else {
                    panic!()
                };
                let completion = commands.complete(*reply, &mut session, Instant::now());
                assert_eq!(completion.edit_finished, started);
                assert_eq!(completion.from, front);
                completion.result
            };
            let created = execute(Command::CreatePlaylist { name: "list".into() })?;
            assert!(created.playlists_changed && !created.details_changed);
            let refused = execute(Command::DeletePlaylist { id, name: String::new() })?;
            assert_eq!(refused.feedback, Some(Feedback::Refused(Refusal::Builtin)));
            assert!(!refused.playlists_changed && !refused.details_changed);
            let track = provider::TrackRef { provider: "remote".into(), id: "1".into() };
            let toggle = Command::ToggleFavorite(track.clone());
            execute(toggle.clone())?;
            let target = track.clone();
            assert!(handle.call(move |db| playlists::is_favorite(db, &target))??);
            execute(toggle)?;
            let add = Command::AddToPlaylist {
                id,
                name: String::new(),
                tracks: Tracks(Arc::from([(track, None)])),
            };
            let added = execute(add.clone())?;
            assert!(added.playlists_changed && added.details_changed);
            let duplicate = execute(add)?;
            assert!(!duplicate.playlists_changed && !duplicate.details_changed);
            store.close();
            assert_eq!(
                commands.run(
                    None,
                    Command::RemoveEntry { id, entry: EntryId(1) },
                    &mut session,
                    &library
                ),
                Some(id)
            );
            commands.dispatch(&mut session, &handle, &tx, Instant::now());
            let AppEvent::Stored(reply) = rx.recv_timeout(Duration::from_secs(2))? else {
                panic!()
            };
            let completion = commands.complete(*reply, &mut session, Instant::now());
            assert_eq!(completion.edit_finished, Some(id));
            assert!(completion.result.is_err());
            Ok(())
        })
    }
}
