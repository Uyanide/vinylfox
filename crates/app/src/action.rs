use anyhow::Result;
use library::Library;
use playback::session::Session;
use queue::Repeat;
use std::sync::Arc;
use std::time::Duration;
use store::{
    StoreHandle,
    playlists::{self, Refusal},
};
pub use ui::action::*;

/// Distance one seek step moves.
const SEEK_STEP: Duration = Duration::from_secs(5);
/// Volume change per step, on the `0.0..=1.0` scale.
const VOLUME_STEP: f32 = 0.05;
/// Past this much of a track, "previous" starts it over instead of going back.
const RESTART_AFTER: Duration = Duration::from_secs(3);

#[derive(Debug, Default)]
pub(crate) struct Effects {
    pub feedback: Option<Feedback>,
    pub playlists_changed: bool,
    pub details_changed: bool,
}

impl Effects {
    fn playlists(feedback: Feedback) -> Self {
        Self { feedback: Some(feedback), playlists_changed: true, details_changed: false }
    }
    fn membership(changed: bool, favorites: bool) -> Self {
        Self { playlists_changed: changed, details_changed: changed && favorites, feedback: None }
    }
}
pub(crate) fn run(
    command: &mut Command,
    session: &mut Session,
    library: &Library,
    store: &StoreHandle,
) -> Result<Effects> {
    match command {
        Command::Playback(playback) => {
            run_playback(*playback, session);
        }
        Command::Rescan => library.rescan(),
        Command::ToggleFavorite => {
            let Some(pick) = session.player().queue().current() else {
                return Ok(Effects::default());
            };
            session.toggle_favorite(pick.track.clone())?;
            return Ok(Effects::membership(true, true));
        }
        Command::Queue(edit) => match *edit {
            QueueEdit::Pick(id) => session.pick(id),
            QueueEdit::PlayNow(id) => session.play_next_now(id),
            QueueEdit::Push(id) => session.push_entry(id),
            QueueEdit::Remove(id) => session.remove_next(id),
            QueueEdit::Skip(id) => session.skip(id),
            QueueEdit::Clear => session.clear_queue(),
        },
        Command::PlayFilter { tracks, start, name } => {
            session.play_filter(&tracks.0, *start, std::mem::take(name));
        }
        Command::PlaySearch { tracks, start, source } => {
            session.play_search(std::mem::take(&mut tracks.0), *start, source.clone());
        }
        Command::PushTrack(track, info) => {
            session.push_next(track.clone(), info.take().map(|snapshot| snapshot.0));
        }
        Command::SaveSmart { name, filter } => {
            let (name, filter) = (name.clone(), Arc::clone(&filter.0));
            let created = store.call(move |conn| {
                playlists::create(conn, &name, Some(&filter)).map(|_| name.trim().to_owned())
            })?;
            return told(created, |name| Effects::playlists(Feedback::SmartSaved(name)));
        }
        Command::PlayPlaylist { id, start } => {
            session.play_playlist(*id, *start)?;
        }
        Command::CreatePlaylist { name } => {
            let name = name.clone();
            let created = store.call(move |conn| {
                playlists::create(conn, &name, None).map(|id| (id, name.trim().to_owned()))
            })?;
            return told(created, |(id, name)| Effects::playlists(Feedback::Created { id, name }));
        }
        Command::RenamePlaylist { id, name } => {
            let (id, name) = (*id, name.clone());
            let renamed = session.rename_playlist(id, name);
            return told(renamed, |name| Effects::playlists(Feedback::Renamed(name)));
        }
        Command::DeletePlaylist { id, name } => {
            let (id, name) = (*id, name.clone());
            let deleted = session.delete_playlist(id);
            return told(deleted.map(|()| name), |name| {
                Effects::playlists(Feedback::Deleted(name))
            });
        }
        Command::AddToPlaylist { id, name, tracks } => {
            let (id, name, tracks) = (*id, name.clone(), Arc::clone(&tracks.0));
            let added = session.edit_playlist(id, move |conn| {
                let favorites = playlists::favorites(conn)? == id;
                Ok((playlists::add(conn, id, &tracks)?, favorites))
            });
            return told(added, |(added, favorites)| Effects {
                feedback: Some(Feedback::Added { name, added }),
                ..Effects::membership(added.added > 0, favorites)
            });
        }
        Command::RemoveEntry { id, entry } => {
            let (id, entry) = (*id, *entry);
            let removed = session.edit_playlist(id, move |conn| {
                let favorites = playlists::favorites(conn)? == id;
                Ok(Effects::membership(playlists::remove(conn, id, &[entry])?, favorites))
            });
            return told(removed, |effects| effects);
        }
        Command::MoveEntry { id, entry, to } => {
            let (id, entry, to) = (*id, *entry, *to);
            let moved =
                session.edit_playlist(id, move |conn| playlists::move_entry(conn, id, entry, to));
            return told(moved, |changed| Effects::membership(changed, false));
        }
        Command::Relink { lost, to } => {
            let (lost, to) = (*lost, *to);
            let moved = session.relink(lost, to)?;
            let feedback = if moved { Feedback::Relinked } else { Feedback::RelinkRefused };
            return Ok(Effects { feedback: Some(feedback), ..Effects::membership(moved, true) });
        }
    }
    Ok(Effects::default())
}

fn told<T>(result: Result<T>, done: impl FnOnce(T) -> Effects) -> Result<Effects> {
    match result {
        Ok(value) => Ok(done(value)),
        Err(err) => match err.downcast_ref::<Refusal>() {
            Some(&refusal) => {
                Ok(Effects { feedback: Some(Feedback::Refused(refusal)), ..Effects::default() })
            }
            None => Err(err),
        },
    }
}

pub fn run_playback(playback: Playback, session: &mut Session) {
    let player = session.player();
    match playback {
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
        Playback::SetVolume { percent } => session.set_volume(f32::from(percent) / 100.0),
        Playback::ToggleShuffle => {
            let on = !player.queue().shuffle();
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
    fn only_applied_edits_refresh_views() -> Result<()> {
        let mut db = rusqlite::Connection::open_in_memory()?;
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
        let settings = library::Settings { roots: vec![], separators: vec![] };
        let (library, _task) =
            Library::prepare(handle.clone(), std::path::Path::new(""), &settings, |_| true)?;
        let mut execute = |mut command| run(&mut command, &mut session, &library, &handle);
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
