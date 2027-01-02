//! Covers and colors in the terminal this runs in: what the player finds out and is told to use
//! is read from its log, how it looks is asked.

use std::path::Path;

use anyhow::{Context, Result};

use crate::desk::{Desk, Verdict};
use crate::player::Place;

/// Protocols by the name of `terminal.graphics`; halfblocks work everywhere and come with the
/// colors.
const PROTOCOLS: [&str; 3] = ["kitty", "sixel", "iterm2"];
const FOUND: &str = "terminal probe";

/// Above this the background counts as light; of 255.
const LIGHT: u32 = 128;

pub fn run(desk: &mut Desk, program: &Path) -> Result<()> {
    println!("The player opens several times, each time for one thing to look at.");
    println!("Two tracks wait in it, one with a red cover and one with a blue one.");
    let dir = tempfile::tempdir()?;
    let place = Place::new(dir.path(), program)?;
    place.fill()?;

    let first = desk.look(
        "the player comes up clean",
        "Only look.",
        "Is the cover square and whole, with no stray characters anywhere?",
        || Probe::read(&place.attend("")?),
    )?;
    let Some((probe, _)) = first else { return Ok(()) };
    let tmux = if probe.tmux { " in tmux" } else { "" };
    println!(
        "  found{tmux}: {} / {} / {}, {}; fallback: {}",
        probe.graphics, probe.cell, probe.background, probe.colors, probe.fallback
    );
    desk.ask("the terminal is left as it was", "Does this terminal look and type as before?");
    for (name, todo, question) in [
        (
            "the colors follow the cover",
            "Press > for the next track.",
            "Do the tabs and the title turn from red to blue with the cover? (s in 16 colors)",
        ),
        (
            "the cover makes way for a window",
            "Press ? twice, to open the help and close it.",
            "Is the cover back whole once the help is closed?",
        ),
        (
            "the cover fits a resized terminal",
            "Make the terminal window smaller, then large again.",
            "Does the cover stay square and end up as at first?",
        ),
        (
            "the cover fits another font size",
            "Make the terminal's font larger, then as it was. Skip if it cannot.",
            "Does the cover stay square and end up as at first?",
        ),
    ] {
        desk.look(name, todo, question, || place.attend(""))?;
    }

    for protocol in PROTOCOLS.into_iter().filter(|name| !probe.graphics.eq_ignore_ascii_case(name))
    {
        let seen = desk.look(
            &format!("covers drawn by {protocol}"),
            &format!("Press ? twice. Skip if this terminal does not know {protocol}."),
            "Is the cover right, and back once the help is closed?",
            || place.attend(&format!("[terminal]\ngraphics = '{protocol}'\n")),
        )?;
        if let Some((log, _)) = seen {
            uses(desk, &log, protocol, None)?;
        }
    }
    // The other one than the terminal has, which the runs above used.
    let background = if probe.is_light() { "dark" } else { "light" };
    for (colors, logged) in [("truecolor", "Truecolor"), ("256", "Indexed"), ("16", "Ansi")] {
        let seen = desk.look(
            &format!("{colors} colors on a {background} background"),
            "Press 2, then 5.",
            "Is all text easy to read?",
            || {
                place.attend(&format!(
                    "[terminal]\ngraphics = 'halfblocks'\ncolors = '{colors}'\n\
                     background = '{background}'\n"
                ))
            },
        )?;
        if let Some((log, _)) = seen {
            uses(desk, &log, "halfblocks", Some(logged))?;
        }
    }
    Ok(())
}

fn uses(desk: &mut Desk, log: &str, graphics: &str, colors: Option<&str>) -> Result<()> {
    let probe = Probe::read(log)?;
    let right = probe.graphics.eq_ignore_ascii_case(graphics)
        && colors.is_none_or(|colors| colors == probe.colors);
    let verdict = if right {
        Verdict::Passed
    } else {
        Verdict::Failed(format!("it uses {} in {}", probe.graphics, probe.colors))
    };
    let colors = colors.map(|colors| format!(" in {colors}")).unwrap_or_default();
    desk.verify(&format!("the player uses {graphics}{colors} when told to"), verdict);
    Ok(())
}

/// What the log says about the terminal.
struct Probe {
    graphics: String,
    cell: String,
    background: String,
    colors: String,
    fallback: String,
    tmux: bool,
}

impl Probe {
    fn is_light(&self) -> bool {
        let channels = self.background.split(|c: char| !c.is_ascii_digit());
        let channels: Vec<u32> = channels.filter_map(|channel| channel.parse().ok()).collect();
        channels.iter().sum::<u32>() > LIGHT * channels.len() as u32
    }

    fn read(log: &str) -> Result<Self> {
        let line = log.lines().find(|line| line.contains(FOUND));
        let line = line.context("the log does not tell what the terminal can do")?;
        let field = |name: &str| -> Result<String> {
            let (_, value) = line
                .split_once(&format!(" {name}="))
                .with_context(|| format!("the log lacks {name}"))?;
            // Lists have spaces in them.
            let end = if value.starts_with('[') {
                value.find(']').map(|end| end + 1)
            } else {
                value.find(' ')
            };
            Ok(value[..end.unwrap_or(value.len())].to_owned())
        };
        Ok(Self {
            graphics: field("graphics")?,
            cell: field("cell")?,
            background: field("background")?,
            colors: field("colors")?,
            fallback: field("fallback")?,
            tmux: field("tmux")? == "true",
        })
    }
}
