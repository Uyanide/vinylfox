//! Ends that come from outside: the player has to save and quit in the time the system leaves.

use std::fs;
use std::path::Path;

use anyhow::Result;

use crate::desk::Desk;
#[cfg(windows)]
use crate::player::typed;
use crate::player::{Place, quit_in_time};

const CLOSED: &str = if cfg!(windows) { "console close" } else { "terminal closed" };
/// The group that reads what a sign-out left.
#[cfg(windows)]
pub const SIGNED_OUT: &str = "signed-out";

pub fn run(desk: &mut Desk, program: &Path) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let place = Place::new(dir.path(), program)?;
    place.fill()?;
    place.configure("")?;
    desk.act(
        "closing the terminal quits the player",
        &format!(
            "In another terminal window run\n\n  {}\n\n  and start playing with p. Then close that \
             window.",
            place.typed()
        ),
        || quit_in_time(&fs::read_to_string(place.log()).ok()?, Some(CLOSED)),
    );
    #[cfg(windows)]
    sign_out(program)?;
    Ok(())
}

/// Nothing here outlives the sign-out, so what follows is for another run.
#[cfg(windows)]
fn sign_out(program: &Path) -> Result<()> {
    let dir = tempfile::tempdir()?.keep();
    let place = Place::new(&dir, program)?;
    place.fill()?;
    place.configure("")?;
    println!(
        "\n> Signing out is left. In another terminal window run\n\n  {}\n\n  and start playing with \
         p. Sign out of Windows with the player open, sign in again and run\n\n  {} \
         {SIGNED_OUT} \"{}\"\n",
        place.typed(),
        typed(&std::env::current_exe()?),
        dir.display()
    );
    Ok(())
}

#[cfg(windows)]
pub fn signed_out(desk: &mut Desk, dir: &Path) -> Result<()> {
    use crate::desk::Verdict;
    use crate::player::{DATA, log_of};
    use anyhow::Context;

    let log = fs::read_to_string(log_of(&dir.join(DATA))).context("no player ran there")?;
    let verdict = quit_in_time(&log, Some("session end"))
        .unwrap_or_else(|| Verdict::Failed("the player was ended before it could quit".into()));
    desk.verify("signing out quits the player", verdict);
    println!("{} can be deleted now.", dir.display());
    Ok(())
}
