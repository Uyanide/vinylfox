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

pub(crate) fn run(
    command: &mut Command,
    session: &mut Session,
    library: &Library,
    store: &StoreHandle,
) -> Result<Option<Feedback>> {
    match command {
        Command::Playback(playback) => {
            run_playback(*playback, session);
        }
        Command::Rescan => library.rescan(),
        Command::ToggleFavorite => {
            let Some(pick) = session.player().queue().current() else { return Ok(None) };
            session.toggle_favorite(pick.track.clone())?;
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
            return told(created, Feedback::SmartSaved);
        }
        Command::PlayPlaylist { id, start } => {
            session.play_playlist(*id, *start)?;
        }
        Command::CreatePlaylist { name } => {
            let name = name.clone();
            let created = store.call(move |conn| {
                playlists::create(conn, &name, None).map(|id| (id, name.trim().to_owned()))
            })?;
            return told(created, |(id, name)| Feedback::Created { id, name });
        }
        Command::RenamePlaylist { id, name } => {
            let (id, name) = (*id, name.clone());
            let renamed = session.rename_playlist(id, name);
            return told(renamed, Feedback::Renamed);
        }
        Command::DeletePlaylist { id, name } => {
            let (id, name) = (*id, name.clone());
            let deleted = session.delete_playlist(id);
            return told(deleted.map(|()| name), Feedback::Deleted);
        }
        Command::AddToPlaylist { id, name, tracks } => {
            let (id, name, tracks) = (*id, name.clone(), Arc::clone(&tracks.0));
            let added = session.edit_playlist(id, move |conn| playlists::add(conn, id, &tracks));
            return told(added, |added| Feedback::Added { name, added });
        }
        Command::RemoveEntry { id, entry } => {
            let (id, entry) = (*id, *entry);
            let removed =
                session.edit_playlist(id, move |conn| playlists::remove(conn, id, &[entry]));
            return told(removed, |()| None);
        }
        Command::MoveEntry { id, entry, to } => {
            let (id, entry, to) = (*id, *entry, *to);
            let moved =
                session.edit_playlist(id, move |conn| playlists::move_entry(conn, id, entry, to));
            return told(moved, |_| None);
        }
        Command::Relink { lost, to } => {
            let (lost, to) = (*lost, *to);
            let moved = session.relink(lost, to)?;
            let feedback = if moved { Feedback::Relinked } else { Feedback::RelinkRefused };
            return Ok(Some(feedback));
        }
    }
    Ok(None)
}

fn told<T, F: Into<Option<Feedback>>>(
    result: Result<T>,
    done: impl FnOnce(T) -> F,
) -> Result<Option<Feedback>> {
    match result {
        Ok(value) => Ok(done(value).into()),
        Err(err) => match err.downcast_ref::<Refusal>() {
            Some(&refusal) => Ok(Some(Feedback::Refused(refusal))),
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
