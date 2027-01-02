//! Checks by hand that run alike on every platform: a person does what is asked, such as
//! unplugging headphones or pressing a media key, and the program judges what came of it. Only
//! what a person alone can see is asked as a question.
//!
//! `sound` and `devices` drive the engine and listen to what the output devices play; `sound`
//! needs nobody. The others run the player itself, without a terminal or in this one, and read
//! its log.

#![allow(clippy::print_stdout, reason = "a command-line example: stdout is its interface")]

mod account;
mod close;
mod desk;
mod devices;
mod discord;
mod ear;
mod fixture;
mod media;
mod player;
mod sound;
mod terminal;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use desk::Desk;

const USAGE: &str = "\
usage: check sound [<audio host>]     what reaches the output device; runs by itself
       check devices [<audio host>]   switching and removing output devices
       check media [<player>]         the system's media controls
       check terminal [<player>]      colors and covers in the terminal this runs in
       check close [<player>]         closing the terminal of a player; on Windows signing out
       check discord [<player>]       what shows on the profile; needs the Discord client
       check account [<player>]       signing in to NetEase; needs a test account
<player> is the program to run, by default the one built beside this";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let (group, target) = (args.next(), args.next());
    let mut desk = Desk::new();
    let result = match group.as_deref() {
        Some("sound") => sound::run(&mut desk, target),
        Some("devices") => devices::run(&mut desk, target),
        Some("media") => player(target).and_then(|player| media::run(&mut desk, &player)),
        Some("terminal") => player(target).and_then(|player| terminal::run(&mut desk, &player)),
        Some("close") => player(target).and_then(|player| close::run(&mut desk, &player)),
        #[cfg(windows)]
        Some(close::SIGNED_OUT) if target.is_some() => {
            close::signed_out(&mut desk, target.unwrap_or_default().as_ref())
        }
        Some("discord") => player(target).and_then(|player| discord::run(&mut desk, &player)),
        Some("account") => player(target).and_then(|player| account::run(&mut desk, &player)),
        _ => {
            println!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(err) = result {
        desk.fail("the check could go on", &format!("{err:#}"));
    }
    if desk.report() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// The program given, or the one in the folder of this one or above: a build puts examples in a
/// folder of their own.
fn player(given: Option<String>) -> Result<PathBuf> {
    if let Some(given) = given {
        // Named to a person in another folder too.
        return Ok(std::path::absolute(given)?);
    }
    let here = std::env::current_exe().context("cannot locate this program")?;
    let name = format!("{}{}", env!("CARGO_PKG_NAME"), std::env::consts::EXE_SUFFIX);
    let found = here.ancestors().skip(1).take(2).map(|dir| dir.join(&name)).find(|p| p.is_file());
    let Some(found) = found else { bail!("no {name} beside this program: build it or name it") };
    Ok(found)
}
