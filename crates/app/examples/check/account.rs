//! Signing in to NetEase with the player in this terminal. What ends up on disk is checked here,
//! what the player shows is asked.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use crate::desk::{Desk, Verdict};
use crate::player::Place;

const CREDENTIALS: &str = "credentials";
/// Where the steps take place.
const PAGE: &str = "Open the settings with , and go to 网易云, 账号.";

pub fn run(desk: &mut Desk, program: &Path) -> Result<()> {
    println!("Use a test account, and keep the screen private while you sign in.");
    // Removed at the end, and the session stored in it too.
    let dir = tempfile::tempdir()?;
    let place = Place::new(dir.path(), program)?;
    // Returns whether the answer was yes.
    let look = |desk: &mut Desk, name: &str, todo: &str, question: &str| -> Result<bool> {
        let seen = desk.look(name, todo, question, || place.attend(""))?;
        Ok(seen.is_some_and(|(_, yes)| yes))
    };

    look(
        desk,
        "canceling a sign-in",
        &format!("{PAGE} Start to sign in, then cancel."),
        "Does the QR code go away?",
    )?;
    let todo = format!("{PAGE} Sign in with the QR code.");
    if !look(desk, "signing in by QR code", &todo, "Does your name show?")? {
        return Ok(());
    }
    desk.verify("the session is stored for this user alone", stored_privately(place.data())?);
    let todo = format!("{PAGE} Look for your name, then sign out.");
    if look(desk, "the session survives a restart", &todo, "Is your name there from the start?")? {
        desk.verify("signing out leaves no cookie", nothing_stored(place.data())?);
    }

    look(
        desk,
        "an invalid cookie",
        &format!("{PAGE} Start to sign in and paste MUSIC_U=invalid."),
        "Does it fail and stay at 未登录?",
    )?;
    let signed_in = look(
        desk,
        "signing in by a pasted cookie",
        &format!(
            "Copy the value of the cookie MUSIC_U from a browser that is signed in. {PAGE} Start \
             to sign in and paste it."
        ),
        "Does your name show, and the value never?",
    )?;
    println!("  Clear the clipboard now.");
    if signed_in {
        look(
            desk,
            "an expired session",
            "End the player's session from the official client. In the player open 发现 with 6 and \
             enter 每日推荐.",
            "Does it ask you to sign in instead of showing other recommendations?",
        )?;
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
