//! What the Discord client makes of what it is sent. That the right things are sent at the right
//! time is for the automated test against a fake client.

use std::path::Path;

use anyhow::Result;

use crate::desk::Desk;
use crate::player::{Place, Told};

const ON: &str = "[playback]\nmedia_controls = true\ndiscord_status = true\n";
const OFF: &str = "[playback]\nmedia_controls = true\ndiscord_status = false\n";
const CONNECTED: &str = "connected to Discord";
const DISCONNECTED: &str = "disconnected from Discord";

pub fn run(desk: &mut Desk, program: &Path) -> Result<()> {
    println!(
        "What plays shows to everyone who can see the profile: use a test account if that matters."
    );
    let dir = tempfile::tempdir()?;
    let place = Place::new(dir.path(), program)?;
    place.fill()?;
    let mut player = place.start(OFF)?;
    // Off at first: watched from before it is turned on.
    let connected = player.log.says(CONNECTED);
    place.configure(ON)?;
    let connected = desk.act(
        "the player finds the client",
        "Have the Discord desktop client run, signed in.",
        connected,
    );
    if !connected {
        return Ok(());
    }
    desk.ask(
        "the profile shows the track",
        "Does the profile say \"Listening to\" the player, with \"第一首 One\", Solo, \"Album \
         #雪\", the player's icon and a progress bar that moves?",
    );
    desk.act(
        "on to the next track",
        "Press the next track key.",
        player.log.expect(|told: &Told| told.entry == Some(2)),
    );
    desk.ask(
        "the profile follows the track",
        "Within about 5 seconds, does it show \"Second Track\" by Alpha, 贝塔?",
    );
    desk.act("pausing", "Press the play/pause key.", player.log.expect(|told| told.paused));
    desk.ask("a pause clears the profile", "Is the activity gone?");
    desk.act("resuming", "Press the play/pause key.", player.log.expect(|told| told.playing));
    desk.ask("it returns", "Is the activity back, with the bar where it was?");
    desk.act("the client quits", "Quit Discord altogether.", player.log.says(DISCONNECTED));
    desk.act("the client is found again", "Start Discord again.", player.log.says(CONNECTED));
    desk.ask("the activity returns with it", "Is the activity back?");
    let verdict = player.quit()?;
    desk.verify("the player quits in time", verdict);
    desk.ask("quitting clears the profile", "Is the activity gone?");
    Ok(())
}
