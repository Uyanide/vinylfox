//! Plays files on the output device chosen by flags (the default one without), driven by
//! commands on stdin.
//!
//! The file list is the queue: each file is set as the next track once the one before starts,
//! so they join without a gap.
//!
//! A file that cannot be opened is skipped at once; its failure is printed when the file
//! before it ends, which is when it would have played.
//!
//! `<file>@<start>-<end>` plays only that part of the file, in seconds; `<end>` may be left
//! out to play to the end.
//!
//! `--gain <dB>` tags every file with that track gain, for trying ReplayGain modes.

#![allow(clippy::print_stdout, reason = "a command-line example: stdout is its interface")]

use std::io::BufRead;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use engine::{Engine, Event, OutputConfig, ReplayGainMode, ReplayGainSettings, Token};
use provider::{Gain, Input, ReplayGain, Segment, Source};

const USAGE: &str = "\
usage: play [--host <name>] [--device <id>] [--gain <dB>] <file>[@<start>-[<end>]]...
commands: p (pause/resume) | s <secs> (seek) | v <0..1> (volume) | n (next) | x (stop)
          g track|album|off (ReplayGain) | i (position) | d (devices) | q (quit)";

enum Message {
    Engine(Event),
    Line(String),
}

fn main() {
    tracing_subscriber::fmt().with_writer(std::io::stderr).init();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut config = OutputConfig::default();
    let mut gain = None;
    loop {
        let slot = match args.first().map(String::as_str) {
            Some("--host") => &mut config.host,
            Some("--device") => &mut config.device,
            Some("--gain") => &mut gain,
            _ => break,
        };
        if args.len() < 2 {
            break;
        }
        *slot = args.drain(..2).nth(1);
    }
    let gain = match gain.map(|db| db.parse()) {
        None => ReplayGain::default(),
        Some(Ok(db)) => ReplayGain { track: Some(Gain { db, peak: None }), album: None },
        Some(Err(_)) => {
            println!("{USAGE}");
            return;
        }
    };
    let files = args;
    if files.is_empty() {
        println!("{USAGE}\nhosts: {}", engine::hosts().join(", "));
        list_devices(config.host.as_deref());
        return;
    }
    let (tx, rx) = mpsc::channel();
    let events = tx.clone();
    let mut engine = match Engine::start(&config, move |event| {
        let _ = events.send(Message::Engine(event));
    }) {
        Ok(engine) => engine,
        Err(err) => {
            println!("{err}");
            return;
        }
    };
    println!("output at {} Hz\n{USAGE}", engine.output_rate());
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if tx.send(Message::Line(line)).is_err() {
                break;
            }
        }
    });

    let mut index = 0;
    let mut current = engine.load(source(&files[index], gain));
    let mut started = false;
    // The file set as next, and failures of skipped files, held until the current one ends.
    let mut next: Option<(usize, Token)> = None;
    let mut held = Vec::new();
    println!("loading {}", files[index]);
    while let Ok(message) = rx.recv() {
        // A file to load, for when no next track carries playback on.
        let mut load = None;
        match message {
            Message::Engine(event) => {
                let token = match &event {
                    Event::Started { token, .. }
                    | Event::Ended { token }
                    | Event::Failed { token, .. } => *token,
                    _ => {
                        println!("{event:?}");
                        continue;
                    }
                };
                // Events carry only the token; this queue knows its file.
                if let Some((i, t)) = next
                    && t == token
                {
                    if let Event::Failed { .. } = event {
                        held.push(format!("{event:?} ({})", files[i]));
                        next = set_next(&mut engine, &files, gain, i + 1);
                        continue;
                    }
                    (index, current, started, next) = (i, token, false, None);
                }
                if token != current {
                    println!("{event:?}");
                    continue;
                }
                println!("{event:?} ({})", files[index]);
                match event {
                    Event::Started { .. } => {
                        started = true;
                        next = set_next(&mut engine, &files, gain, index + 1);
                    }
                    _ => {
                        held.drain(..).for_each(|line| println!("{line}"));
                        match next {
                            // Never started, so no next track was set.
                            None if !started => load = Some(index + 1),
                            None => println!("queue finished"),
                            Some(_) => {}
                        }
                    }
                }
            }
            Message::Line(line) => {
                let mut words = line.split_whitespace();
                match (words.next(), words.next()) {
                    (Some("p"), _) if engine.is_paused() => engine.play(),
                    (Some("p"), _) => engine.pause(),
                    (Some("s"), Some(secs)) => {
                        match secs.parse().ok().and_then(|s| Duration::try_from_secs_f64(s).ok()) {
                            Some(to) => engine.seek(to),
                            None => println!("bad seconds: {secs}"),
                        }
                    }
                    (Some("v"), Some(volume)) => match volume.parse() {
                        Ok(volume) => engine.set_volume(volume),
                        Err(_) => println!("bad volume: {volume}"),
                    },
                    (Some("g"), Some(mode)) => {
                        let mode = match mode {
                            "track" => ReplayGainMode::Track,
                            "album" => ReplayGainMode::Album,
                            "off" => ReplayGainMode::Off,
                            _ => {
                                println!("bad mode: {mode}");
                                continue;
                            }
                        };
                        engine.set_replaygain(ReplayGainSettings { mode, ..Default::default() });
                    }
                    (Some("x"), _) => engine.stop(),
                    (Some("i"), _) => println!("{:?}", engine.position()),
                    (Some("d"), _) => list_devices(config.host.as_deref()),
                    (Some("q"), _) => break,
                    (Some("n"), _) => load = Some(index + 1),
                    _ => println!("{USAGE}"),
                }
            }
        }
        if let Some(i) = load {
            held.drain(..).for_each(|line| println!("{line}"));
            next = None;
            let Some(file) = files.get(i) else {
                println!("queue finished");
                continue;
            };
            println!("loading {file}");
            (index, current, started) = (i, engine.load(source(file, gain)), false);
        }
    }
}

/// Sets `files[from]` as the next track; `None` past the end.
fn set_next(
    engine: &mut Engine,
    files: &[String],
    gain: ReplayGain,
    from: usize,
) -> Option<(usize, Token)> {
    let file = files.get(from)?;
    println!("next {file}");
    Some((from, engine.set_next(source(file, gain))))
}

fn list_devices(host: Option<&str>) {
    match engine::devices(host) {
        Ok(devices) => {
            for device in devices {
                println!("device {}: {}", device.id, device.name);
            }
        }
        Err(err) => println!("{err}"),
    }
}

/// A file argument, with the part to play when it names one.
fn source(arg: &str, gain: ReplayGain) -> Source {
    let secs = |s: &str| s.parse().ok().and_then(|s| Duration::try_from_secs_f64(s).ok());
    let part = arg.rsplit_once('@').and_then(|(path, part)| {
        let (start, end) = part.split_once('-')?;
        let end = if end.is_empty() { None } else { Some(secs(end)?) };
        Some((path, Segment { start: secs(start)?, end }))
    });
    let (path, segment) = match part {
        Some((path, segment)) => (path, Some(segment)),
        None => (arg, None),
    };
    Source { input: Input::File(PathBuf::from(path)), segment, gain }
}
