//! Checks by hand that run alike on every platform: a person does what is asked, such as
//! unplugging headphones or pressing a media key, and the program judges what came of it. Only
//! what a person alone can see is asked as a question.
//!
//! `devices` drives the engine and listens to what the output devices play. `media` runs the
//! player itself without a terminal and reads its log.

#![allow(clippy::print_stdout, reason = "a command-line example: stdout is its interface")]

mod desk;
mod devices;
mod fixture;
mod media;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use desk::Desk;

const USAGE: &str = "\
usage: check devices [<audio host>]   switching and removing output devices
       check media [<player>]         the system's media controls; <player> is the program
                                      to run, by default the one built beside this";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let (group, target) = (args.next(), args.next());
    let mut desk = Desk::new();
    let result = match group.as_deref() {
        Some("devices") => devices::run(&mut desk, target),
        Some("media") => player(target).and_then(|player| media::run(&mut desk, &player)),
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
        return Ok(given.into());
    }
    let here = std::env::current_exe().context("cannot locate this program")?;
    let name = format!("{}{}", env!("CARGO_PKG_NAME"), std::env::consts::EXE_SUFFIX);
    let found = here.ancestors().skip(1).take(2).map(|dir| dir.join(&name)).find(|p| p.is_file());
    let Some(found) = found else { bail!("no {name} beside this program: build it or name it") };
    Ok(found)
}
