//! Signing in to NetEase with the player in this terminal. What ends up on disk is checked here,
//! what the player shows is asked.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use crate::desk::{Desk, Verdict};
use crate::player::Place;

const CREDENTIALS: &str = "credentials";
const PAGE: &str = "open the settings with , and go to 网易云, 账号";

pub fn run(desk: &mut Desk, program: &Path) -> Result<()> {
    println!("Use a test account, and keep the screen private while you sign in.");
    // Removed at the end, and the session stored in it too.
    let dir = tempfile::tempdir()?;
    let place = Place::new(dir.path(), program)?;

    let name = "signing in by QR code";
    let todo = format!(
        "In the player: {PAGE}. Start to sign in and cancel; start again and sign in. Quit with q."
    );
    if !desk.brief(name, &todo) {
        return Ok(());
    }
    place.attend("")?;
    let signed_in = desk
        .ask(name, "Did the code go away when you canceled, and did your name show at the end?");
    desk.verify("the session is stored for this user alone", stored_privately(place.data())?);
    if !signed_in {
        return Ok(());
    }

    let name = "the session survives a restart";
    let todo = format!("In the player: {PAGE}. Look for the name, sign out, quit with q.");
    if desk.brief(name, &todo) {
        place.attend("")?;
        desk.ask(name, "Did your name show without signing in?");
        desk.verify("signing out leaves no cookie", nothing_stored(place.data())?);
    }

    let name = "signing in by a pasted cookie";
    let todo = format!(
        "Copy the value of the cookie MUSIC_U from a browser that is signed in. In the player: \
         {PAGE}. It should say 未登录. Start to sign in and paste MUSIC_U=invalid; then start again \
         and paste the value. Quit with q, and clear the clipboard."
    );
    if !desk.brief(name, &todo) {
        return Ok(());
    }
    place.attend("")?;
    let signed_in = desk.ask(
        name,
        "Was it signed out at first, did the invalid value fail, and did the right one sign \
             you in without being shown?",
    );
    if !signed_in {
        return Ok(());
    }

    let name = "an expired session";
    let todo = format!(
        "End the player's session from the official client. In the player: open 发现 with 6 and \
         enter 每日推荐. Then {PAGE}. Quit with q."
    );
    if desk.brief(name, &todo) {
        place.attend("")?;
        desk.ask(
            name,
            "Did it ask you to sign in instead of showing other recommendations, and was it signed \
             out?",
        );
    }
    Ok(())
}

fn stored(data: &Path) -> Result<Vec<std::path::PathBuf>> {
    let entries = fs::read_dir(data.join(CREDENTIALS)).context("nothing was stored")?;
    Ok(entries.map(|entry| Ok(entry?.path())).collect::<std::io::Result<_>>()?)
}

fn nothing_stored(data: &Path) -> Result<Verdict> {
    for file in stored(data)? {
        if fs::read_to_string(&file)?.contains("MUSIC_U") {
            return Ok(Verdict::Failed(format!("there is one in {}", file.display())));
        }
    }
    Ok(Verdict::Passed)
}

/// Passes on Windows if there is a file: who may read it follows from the folder above.
fn stored_privately(data: &Path) -> Result<Verdict> {
    let files = stored(data)?;
    if files.is_empty() {
        return Ok(Verdict::Failed("nothing was stored".into()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        for path in files.iter().chain([&data.join(CREDENTIALS)]) {
            let mode = fs::metadata(path)?.permissions().mode();
            if mode & 0o077 != 0 {
                let why = format!("{} has the mode {:o}", path.display(), mode & 0o777);
                return Ok(Verdict::Failed(why));
            }
        }
    }
    Ok(Verdict::Passed)
}
