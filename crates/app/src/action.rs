//! What the user asks of playback and the library, whichever control asked.

use std::time::Duration;

use anyhow::Result;

use crate::library::Library;
use crate::player::Phase;
use crate::queue::Repeat;
use crate::session::Session;

/// Distance one seek step moves.
const SEEK_STEP: Duration = Duration::from_secs(5);
/// Volume change per step, on the `0.0..=1.0` scale.
const VOLUME_STEP: f32 = 0.05;
/// Past this much of a track, "previous" starts it over instead of going back.
const RESTART_AFTER: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Playback(Playback),
    Rescan,
    /// Likes the current track, or unlikes it when it is in Favorites.
    ToggleFavorite,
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

/// Runs `command`; playback commands do nothing without a session.
pub(crate) fn run(
    command: Command,
    session: Option<&mut Session>,
    library: &Library,
) -> Result<()> {
    match command {
        Command::Playback(playback) => {
            if let Some(session) = session {
                run_playback(playback, session);
            }
        }
        Command::Rescan => library.rescan(),
        Command::ToggleFavorite => {
            let Some(session) = session else { return Ok(()) };
            let Some(pick) = session.player().queue().current() else { return Ok(()) };
            session.toggle_favorite(pick.track.clone())?;
        }
    }
    Ok(())
}

pub fn run_playback(playback: Playback, session: &mut Session) {
    let player = session.player();
    match playback {
        Playback::PlayPause => {
            if player.phase() == Phase::Idle || player.engine().is_paused() {
                session.play();
            } else {
                session.pause();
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
