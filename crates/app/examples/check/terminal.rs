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

pub fn run(desk: &mut Desk, program: &Path) -> Result<()> {
    println!("Two tracks wait in the queue, one with a red cover and one with a blue one.");
    let dir = tempfile::tempdir()?;
    let place = Place::new(dir.path(), program)?;
    place.fill()?;

    let name = "the player finds its way in this terminal";
    let todo = "In the player: go to the next track with > and back with <; open and close the \
                help with ?; make the window smaller and restore it; make the terminal's font \
                smaller, larger and restore it. Watch the cover. Then quit with q.";
    if !desk.brief(name, todo) {
        return Ok(());
    }
    let probe = Probe::read(&place.attend("")?)?;
    let tmux = if probe.tmux { " in tmux" } else { "" };
    println!(
        "  found{tmux}: {} / {} / {}, {}; fallback: {}",
        probe.graphics, probe.cell, probe.background, probe.colors, probe.fallback
    );
    desk.ask(
        "the cover keeps its place",
        "Was the cover always square and whole, gone only where the help or a small window left \
         no room, and back afterwards?",
    );
    desk.ask(
        "the colors follow the cover",
        "Did the tabs and the title turn red and blue with the cover? (s in 16 colors)",
    );
    desk.ask(
        "nothing is left behind",
        "Did the player start without stray characters, and did it leave the terminal as it was?",
    );

    for protocol in PROTOCOLS.into_iter().filter(|name| !probe.graphics.eq_ignore_ascii_case(name))
    {
        let name = format!("covers drawn by {protocol}");
        let todo = format!(
            "Skip this if the terminal does not know {protocol}. In the player: next track with >, \
             help with ? twice, quit with q."
        );
        if desk.brief(&name, &todo) {
            let log = place.attend(&format!("[terminal]\ngraphics = '{protocol}'\n"))?;
            uses(desk, &log, protocol, None)?;
            desk.ask(&name, "Was the cover right, and back after the help?");
        }
    }
    for (colors, logged, look) in [
        ("truecolor", "Truecolor", "Does the cover show in coarse blocks of its color?"),
        ("256", "Indexed", "Does the cover show in coarse blocks of about its color?"),
        ("16", "Ansi", "Is the place of the cover empty, and the rest in the terminal's colors?"),
    ] {
        for background in ["dark", "light"] {
            let name = format!("{colors} colors, {background}");
            if desk.brief(&name, "In the player: look at some pages (1 to 6), quit with q.") {
                let log = place.attend(&format!(
                    "[terminal]\ngraphics = 'halfblocks'\ncolors = '{colors}'\n\
                     background = '{background}'\n"
                ))?;
                uses(desk, &log, "halfblocks", Some(logged))?;
                desk.ask(&name, &format!("{look} Was all text easy to read?"));
            }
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
