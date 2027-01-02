//! The system's media controls, with the player as it ships: what the system asks for has to
//! arrive and take effect, which the player's log tells; what the system shows is asked.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;

use crate::desk::{Desk, Verdict};
use crate::player::{ASKED, CONTROLS_ON, Place, TRACK_SECS, Told};

/// Past this, going back restarts the track instead of changing to the one before.
const WELL_UNDER_WAY: Duration = Duration::from_secs(4);
/// Where a restarted track may be by the time it is told.
const RESTARTED_BY: f64 = 1.0;
/// Where a slider dragged to the middle may land, as parts of the track.
const MIDDLE: std::ops::Range<f64> = 0.3..0.7;

#[cfg(target_os = "macos")]
const PANEL: &str = "Now Playing in Control Center";
#[cfg(windows)]
const PANEL: &str = "the media flyout in the quick settings (Win+A)";
#[cfg(not(any(target_os = "macos", windows)))]
const PANEL: &str = "the desktop's media panel";
/// The flyout of Windows 11 shows no timeline for any app.
const PANEL_HAS_TIMELINE: bool = !cfg!(windows);

pub fn run(desk: &mut Desk, program: &Path) -> Result<()> {
    println!("running {}", program.display());
    println!("Close other players first: the system sends its media keys to one of them.");
    // With what a path can hold that a URL cannot.
    let dir = tempfile::Builder::new().prefix("t #雪").tempdir()?;
    let place = Place::new(dir.path(), program)?;
    place.fill()?;

    let mut player = place.start(CONTROLS_ON)?;
    let clock = if PANEL_HAS_TIMELINE { ", and a position that advances" } else { "" };
    desk.ask(
        "the panel shows the track",
        &format!(
            "Open {PANEL}. Does it show \"第一首 One\" by Solo, album \"Album #雪\", a red \
             cover{clock}?"
        ),
    );
    desk.act("the key pauses", "Press the play/pause key once.", player.log.expect(paused));
    desk.act("the key resumes", "Press the play/pause key again.", player.log.expect(plays));
    desk.act("the key goes on", "Press the next track key.", player.log.expect(second_track));
    desk.ask(
        "the panel follows the track",
        "Does the panel show \"Second Track\" by Alpha and 贝塔, album \"Another Album\", and a \
         blue cover?",
    );
    std::thread::sleep(WELL_UNDER_WAY);
    desk.act(
        "the key restarts a track under way",
        "Press the previous track key once.",
        player.log.expect(|told| told.entry == Some(2) && told.jumped && told.at < RESTARTED_BY),
    );
    desk.act("the panel's buttons pause", "Press pause in the panel.", player.log.expect(paused));
    desk.act("the panel's buttons resume", "Press play in the panel.", player.log.expect(plays));
    if PANEL_HAS_TIMELINE {
        desk.act(
            "the panel's slider seeks",
            "Drag the panel's position slider to about the middle.",
            player
                .log
                .expect(|told| told.jumped && MIDDLE.contains(&(told.at / f64::from(TRACK_SECS)))),
        );
    } else {
        desk.pass_over("the panel's slider seeks", "this panel has none");
    }
    desk.act(
        "the headphones' button pauses",
        "If you have headphones with buttons, press play/pause on them.",
        player.log.expect(paused),
    );

    let verdict = player.quit()?;
    desk.verify("the player quits in time", verdict);
    desk.ask("the panel lets go of the player", "Is the player gone from the panel?");

    let mut player = place.start("[playback]\nmedia_controls = false\n")?;
    desk.ask(
        "controls turned off stay out of the panel",
        "The player plays again, with media controls turned off. Press play/pause once. Does it \
         play on, and is it absent from the panel?",
    );
    let asked = player.log.read()?.iter().any(|line| line.contains(ASKED));
    let verdict = if asked {
        Verdict::Failed("the player was asked all the same".into())
    } else {
        Verdict::Passed
    };
    desk.verify("controls turned off ask for nothing", verdict);
    player.quit()?;
    Ok(())
}

fn paused(told: &Told) -> bool {
    told.paused
}

fn plays(told: &Told) -> bool {
    told.playing
}

fn second_track(told: &Told) -> bool {
    told.playing && told.entry == Some(2)
}
