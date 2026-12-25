use crate::event::AppEvent;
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

enum Job {
    Play(PlaylistId, Option<EntryId>),
    Create(String, Option<SmartFilter>),
    Rename(PlaylistId, String),
    Delete(PlaylistId, String),
    Add(PlaylistId, String, PlaylistTracks),
    Remove(PlaylistId, EntryId),
    Move(PlaylistId, EntryId, usize),
    Toggle(TrackRef),
    Lyrics(TrackRef, store::lyrics::Edit),
    Relink(i64, i64),
    Record(TrackRef, SystemTime),
    ClearHistory,
    Refresh(PlaylistId),
}

type Refresh = Option<(PlaylistId, Result<Vec<Entry>>)>;

#[derive(Debug)]
pub(crate) enum Reply {
    Done(Feedback),
    Start(Playlist, Vec<Entry>, Option<EntryId>),
    Renamed(PlaylistId, String),
    Deleted(PlaylistId, String),
    Edited(Effects, Refresh),
    Relinked(Option<(i64, i64)>, Refresh),
}

impl Job {
    fn retarget(&mut self, from: &TrackRef, to: &TrackRef) {
        match self {
            Self::Lyrics(track, _) | Self::Toggle(track) | Self::Record(track, _)
                if track == from =>
            {
                *track = to.clone()
            }
            Self::Add(_, _, tracks) if tracks.iter().any(|(t, _)| t == from) => {
                for (track, info) in Arc::make_mut(tracks) {
                    if track == from {
                        *track = to.clone();
                        *info = None;
                    }
                }
            }
            _ => {}
        }
    }

    fn run(self, db: &mut Connection, bound: Option<PlaylistId>) -> Result<Reply> {
        let (effects, affected) = match self {
            Self::Lyrics(track, edit) => {
                let value = store::lyrics::apply(db, &track, edit)?;
                return Ok(Reply::Edited(
                    Effects { lyrics: Some((track, value)), ..Default::default() },
                    None,
                ));
            }
            Self::Play(id, start) => {
                let entries = playlists::playable(db, id)?;
                // The queue would take the entries and stop, having nowhere to start.
                if start.is_some_and(|start| entries.iter().all(|entry| entry.id != start)) {
                    return Ok(Reply::Done(Feedback::StartGone));
                }
                return Ok(Reply::Start(playlists::get(db, id)?, entries, start));
            }
            Self::Create(name, filter) => {
                let id = playlists::create(db, &name, filter.as_ref().map(|f| f.0.as_ref()))?;
                let name = name.trim().to_owned();
                return Ok(Reply::Done(if filter.is_some() {
                    Feedback::SmartSaved(name)
                } else {
                    Feedback::Created { id, name }
                }));
            }
            Self::Rename(id, name) => {
                return Ok(Reply::Renamed(id, playlists::rename(db, id, &name)?));
            }
            Self::Delete(id, name) => {
                playlists::delete(db, id)?;
                return Ok(Reply::Deleted(id, name));
            }
            Self::Add(id, name, tracks) => {
                let favorites = playlists::favorites(db)? == id;
                let added = playlists::add(db, id, &tracks)?;
                (
                    Effects {
                        feedback: Some(Feedback::Added { name, added }),
                        ..Effects::membership(added.added > 0, favorites)
                    },
                    Some(id),
                )
            }
            Self::Remove(id, entry) => {
                let favorites = playlists::favorites(db)? == id;
                (Effects::membership(playlists::remove(db, id, &[entry])?, favorites), Some(id))
            }
            Self::Move(id, entry, to) => {
                (Effects::membership(playlists::move_entry(db, id, entry, to)?, false), Some(id))
            }
            Self::Toggle(track) => {
                let id = playlists::favorites(db)?;
                let on = !playlists::is_favorite(db, &track)?;
                playlists::set_favorite(db, &track, None, on)?;
                (Effects::membership(true, true), Some(id))
            }
            Self::Relink(from, to) => {
                let moved = lost::relink(db, from, to)?;
                let refresh = bound.filter(|_| moved).map(|id| (id, playlists::entries(db, id)));
                return Ok(Reply::Relinked(moved.then_some((from, to)), refresh));
            }
            Self::Record(track, at) => {
                (Effects::membership(history::record(db, &track, at)?, false), None)
            }
            Self::ClearHistory => {
                history::clear(db)?;
                return Ok(Reply::Done(Feedback::HistoryCleared));
            }
            Self::Refresh(id) => {
                return Ok(Reply::Edited(
                    Effects::default(),
                    Some((id, playlists::entries(db, id))),
                ));
            }
        };
        // The mutation committed. A failed read can be retried independently.
        let refresh = bound
            .filter(|_| effects.playlists_changed && bound == affected)
            .map(|id| (id, playlists::entries(db, id)));
        Ok(Reply::Edited(effects, refresh))
    }
}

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
    queue: VecDeque<Job>,
    pending: Option<Pending>,
    retry: Option<(PlaylistId, Instant)>,
}

impl Commands {
    pub fn offset(&self, track: &TrackRef) -> Option<i64> {
        self.queue
            .iter()
            .rev()
            .find_map(|job| match job {
                Job::Lyrics(t, store::lyrics::Edit::Offset(ms)) if t == track => Some(*ms),
                _ => None,
            })
            .or(match &self.pending {
                Some(Pending::Offset(t, ms)) if t == track => Some(*ms),
                _ => None,
            })
    }

    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    /// Records a play of `track`, queued with the edits so a relink ahead of it retargets it.
    pub fn record(&mut self, track: TrackRef) {
        self.queue.push_back(Job::Record(track, SystemTime::now()));
    }

    pub fn cancel_start(&mut self) {
        self.queue.retain(|job| !matches!(job, Job::Play(..)));
        if let Some(Pending::Start { cancelled }) = &mut self.pending {
            *cancelled = true;
        }
    }

    pub fn run(
        &mut self,
        command: Command,
        session: &mut Session,
        library: &Library,
        ui: &mut ui::Ui,
    ) {
        if matches!(command, Command::Playback(Playback::ReloadAudio))
            && !session.player().can_reload_audio()
        {
            return;
        }
        if matches!(
            command,
            Command::PlayPlaylist { .. }
                | Command::PlayFilter { .. }
                | Command::Station { .. }
                | Command::PlaySearch { .. }
                | Command::Queue(QueueEdit::Pick(_) | QueueEdit::PlayNow(_) | QueueEdit::Clear)
                | Command::Playback(
                    Playback::Play
                        | Playback::Pause
                        | Playback::Stop
                        | Playback::PlayPause
                        | Playback::ReloadAudio
                        | Playback::Next
                        | Playback::Previous
                        | Playback::SeekBackward
                        | Playback::SeekForward
                        | Playback::SeekTo(_)
                )
        ) {
            self.cancel_start();
            session.cancel_station_start();
        }
        let job = match command {
            Command::Playback(playback) => return run_playback(playback, session),
            Command::Rescan => return library.rescan(),
            Command::Lyrics(track, edit) => {
                if session.relinking() {
                    return;
                }
                if let store::lyrics::Edit::Offset(value) = &edit
                    && let Some(Job::Lyrics(t, store::lyrics::Edit::Offset(last))) =
                        self.queue.back_mut()
                    && *t == track
                {
                    *last = *value;
                    return;
                }
                Job::Lyrics(track, edit)
            }
            Command::ToggleFavorite => {
                let Some(pick) = session.player().queue().current() else { return };
                Job::Toggle(pick.track.clone())
            }
            Command::Queue(edit) => {
                return match edit {
                    QueueEdit::Pick(id) => session.pick(id),
                    QueueEdit::PlayNow(id) => session.play_next_now(id),
                    QueueEdit::Push(id) => session.push_entry(id),
                    QueueEdit::Remove(id) => session.remove_next(id),
                    QueueEdit::Skip(id) => session.skip(id),
                    QueueEdit::Clear => session.clear_queue(),
                };
            }
            Command::PlayFilter { tracks, start, name } => {
                return session.play_filter(&tracks.0, start, name);
            }
            Command::Station { provider, id, name } => {
                return session.play_station(provider, id, name);
            }
            Command::LeaveStation => return session.leave_station(),
            Command::PlaySearch { tracks, start, source } => {
                return session.play_search(tracks.0, start, source);
            }
            Command::PushTrack(track, info) => {
                session.push_next(track, info.map(|s| s.0));
                return;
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
        if let Job::Move(id, ..) | Job::Remove(id, ..) = job {
            ui.edit_started(id);
        }
        self.queue.push_back(job);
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
        let job = if let Some(job) = self.queue.pop_front() {
            job
        } else if let Some((id, _)) = self.retry.take_if(|(_, at)| *at <= now)
            && bound == Some(id)
        {
            Job::Refresh(id)
        } else {
            return;
        };
        self.pending = Some(match job {
            Job::Lyrics(ref track, store::lyrics::Edit::Offset(ms)) => {
                Pending::Offset(track.clone(), ms)
            }
            Job::Play(..) => Pending::Start { cancelled: false },
            Job::Relink(..) => {
                session.begin_relink();
                Pending::Other
            }
            Job::Move(id, ..) | Job::Remove(id, ..) => Pending::Edit(id),
            _ => Pending::Other,
        });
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
        ui: Option<&mut ui::Ui>,
        now: Instant,
    ) -> Result<Effects> {
        match self.pending.take().expect("one reply per command") {
            Pending::Start { cancelled: true } => return Ok(Effects::default()),
            Pending::Edit(id) => {
                if let Some(ui) = ui {
                    ui.edit_finished(id);
                }
            }
            _ => {}
        }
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
                    for job in &mut self.queue {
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
        Playback::SeekTo(to) => session.seek(to),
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
            commands.complete(*reply, session, None, Instant::now())?;
            Ok(())
        };
        let add = |name: &str| {
            Job::Add(
                id,
                String::new(),
                Arc::from([(TrackRef { provider: "remote".into(), id: name.into() }, None)]),
            )
        };
        commands.queue.extend([Job::Play(id, None), add("a"), add("b")]);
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
        commands.queue.push_back(Job::Play(id, None));
        commands.dispatch(&mut session, &handle, &tx, Instant::now());
        commands.cancel_start();
        finish(&mut commands, &mut session)?;
        assert!(session.bound().is_none());
        commands.queue.extend([Job::Play(id, None), Job::Play(id, Some(EntryId(99)))]);
        for _ in 0..2 {
            commands.dispatch(&mut session, &handle, &tx, Instant::now());
            finish(&mut commands, &mut session)?;
        }
        assert!(session.player().queue().current().is_some(), "a gone start leaves the queue");
        store.close();
        Ok(())
    }

    #[test]
    fn only_applied_edits_refresh_views() -> Result<()> {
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
        let mut session = Session::restore(player, handle.clone())?;
        let mut commands = Commands::default();
        let local: Arc<dyn provider::Provider> =
            Arc::new(library::local::LocalProvider::new(Connection::open_in_memory()?));
        let providers = provider::Providers::from([(local.id(), local)]);
        let mut ui = ui::Ui::new(&config::Config::default(), None, &providers);
        commands.queue.push_back(Job::Play(id, None));
        commands.run(Command::Playback(Playback::ReloadAudio), &mut session, &library, &mut ui);
        assert!(matches!(commands.queue.pop_front(), Some(Job::Play(..))));
        let (tx, rx) = std::sync::mpsc::channel();
        let mut execute = |command| {
            commands.run(command, &mut session, &library, &mut ui);
            commands.dispatch(&mut session, &handle, &tx, Instant::now());
            let AppEvent::Stored(reply) = rx.recv_timeout(Duration::from_secs(2)).unwrap() else {
                panic!()
            };
            commands.complete(*reply, &mut session, Some(&mut ui), Instant::now())
        };
        let created = execute(Command::CreatePlaylist { name: "list".into() })?;
        assert!(created.playlists_changed && !created.details_changed);
        let refused = execute(Command::DeletePlaylist { id, name: String::new() })?;
        assert_eq!(refused.feedback, Some(Feedback::Refused(Refusal::Builtin)));
        assert!(!refused.playlists_changed && !refused.details_changed);
        let track = provider::TrackRef { provider: "remote".into(), id: "1".into() };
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
        assert!(execute(Command::CreatePlaylist { name: "other".into() }).is_err());
        Ok(())
    }
}
