//! What the user asks of playback and the library, whichever control asked.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;

use crate::library::filter::FilterSet;
use crate::library::{Library, lost};
use crate::playlists::{self, Refusal};
use crate::queue::{EntryId, Repeat, StackId};
use crate::refs;
use crate::session::Session;
use crate::store::StoreHandle;

/// Distance one seek step moves.
const SEEK_STEP: Duration = Duration::from_secs(5);
/// Volume change per step, on the `0.0..=1.0` scale.
const VOLUME_STEP: f32 = 0.05;
/// Past this much of a track, "previous" starts it over instead of going back.
const RESTART_AFTER: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Playback(Playback),
    Rescan,
    /// Likes the current track, or unlikes it when it is in Favorites.
    ToggleFavorite,
    Queue(QueueEdit),
    /// Plays library tracks a filter matched, from `start`; `name` words the filter.
    PlayFilter {
        tracks: Tracks,
        start: Option<i64>,
        name: String,
    },
    /// Queues a library track to play next.
    PushTrack(i64),
    SaveSmart {
        name: String,
        filter: Box<FilterSet>,
    },
    /// Moves every reference of lost track `lost` to present track `to`.
    Relink {
        lost: i64,
        to: i64,
    },
}

/// Library track ids, shared with the list that shows them.
#[derive(Clone, PartialEq)]
pub struct Tracks(pub Arc<[i64]>);

/// By count: a log line naming every track of a large library says nothing.
impl fmt::Debug for Tracks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} tracks", self.0.len())
    }
}

/// What a command did that the user is told about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Feedback {
    SmartSaved(String),
    Refused(Refusal),
    Relinked,
    /// The lost track was relinked or removed meanwhile, or the target went.
    RelinkRefused,
}

/// A change made on the queue's own entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueEdit {
    /// Plays a source entry.
    Pick(EntryId),
    /// Plays a stack entry now.
    PlayNow(StackId),
    /// Queues a source entry to play next.
    Push(EntryId),
    Remove(StackId),
    /// Leaves a source entry out of this pass.
    Skip(EntryId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Playback {
    PlayPause,
    Next,
    Previous,
    SeekBackward,
    SeekForward,
    SeekTo(Duration),
    VolumeDown,
    VolumeUp,
    SetVolume {
        percent: u8,
    },
    ToggleShuffle,
    /// Off, all, one, then off again.
    CycleRepeat,
}

/// Runs `command`; those on playback or the current track do nothing without a session.
pub(crate) fn run(
    command: Command,
    session: Option<&mut Session>,
    library: &Library,
    store: &StoreHandle,
) -> Result<Option<Feedback>> {
    match command {
        Command::Playback(playback) => {
            if let Some(session) = session {
                run_playback(playback, session);
            }
        }
        Command::Rescan => library.rescan(),
        Command::ToggleFavorite => {
            let Some(session) = session else { return Ok(None) };
            let Some(pick) = session.player().queue().current() else { return Ok(None) };
            session.toggle_favorite(pick.track.clone())?;
        }
        Command::Queue(edit) => {
            let Some(session) = session else { return Ok(None) };
            match edit {
                QueueEdit::Pick(id) => session.pick(id),
                QueueEdit::PlayNow(id) => session.play_next_now(id),
                QueueEdit::Push(id) => session.push_entry(id),
                QueueEdit::Remove(id) => session.remove_next(id),
                QueueEdit::Skip(id) => session.skip(id),
            }
        }
        Command::PlayFilter { tracks, start, name } => {
            if let Some(session) = session {
                session.play_filter(&tracks.0, start, name);
            }
        }
        Command::PushTrack(id) => {
            if let Some(session) = session {
                session.push_next(refs::local(id), None);
            }
        }
        Command::SaveSmart { name, filter } => {
            let created = store.call(move |conn| {
                playlists::create(conn, &name, Some(&filter)).map(|_| name.trim().to_owned())
            })?;
            return match created {
                Ok(name) => Ok(Some(Feedback::SmartSaved(name))),
                Err(err) => match err.downcast_ref::<Refusal>() {
                    Some(&refusal) => Ok(Some(Feedback::Refused(refusal))),
                    None => Err(err),
                },
            };
        }
        Command::Relink { lost, to } => {
            let moved = match session {
                Some(session) => session.relink(lost, to)?,
                None => store.call(move |conn| lost::relink(conn, lost, to))??,
            };
            let feedback = if moved { Feedback::Relinked } else { Feedback::RelinkRefused };
            return Ok(Some(feedback));
        }
    }
    Ok(None)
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
