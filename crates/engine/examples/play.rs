//! Plays files on the output device chosen by flags (the default one without), driven by
//! commands on stdin.
//!
//! The file list is the queue: the next file loads when one ends or fails.

use std::io::BufRead;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use engine::{Engine, Event, OutputConfig};
use provider::{Input, ReplayGain, Source};

const USAGE: &str = "\
usage: play [--host <name>] [--device <id>] <file>...
commands: p (pause/resume) | s <secs> (seek) | v <0..1> (volume) | n (next) | x (stop)
          i (position) | d (devices) | q (quit)";

enum Message {
    Engine(Event),
    Line(String),
}

fn main() {
    tracing_subscriber::fmt().with_writer(std::io::stderr).init();
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut config = OutputConfig::default();
    loop {
        let slot = match args.first().map(String::as_str) {
            Some("--host") => &mut config.host,
            Some("--device") => &mut config.device,
            _ => break,
        };
        if args.len() < 2 {
            break;
        }
        *slot = args.drain(..2).nth(1);
    }
    let files: Vec<PathBuf> = args.into_iter().map(PathBuf::from).collect();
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
    let mut current = engine.load(source(&files[index]));
    println!("loading {}", files[index].display());
    while let Ok(message) = rx.recv() {
        let advance = match message {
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
                let is_current = token == current;
                // Events carry only the token; this queue knows its file.
                match is_current {
                    true => println!("{event:?} ({})", files[index].display()),
                    false => println!("{event:?}"),
                }
                is_current && matches!(event, Event::Ended { .. } | Event::Failed { .. })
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
                    (Some("x"), _) => engine.stop(),
                    (Some("i"), _) => println!("{:?}", engine.position()),
                    (Some("d"), _) => list_devices(config.host.as_deref()),
                    (Some("q"), _) => break,
                    (Some("n"), _) => {}
                    _ => println!("{USAGE}"),
                }
                line.trim() == "n"
            }
        };
        if advance {
            index += 1;
            let Some(file) = files.get(index) else {
                println!("queue finished");
                continue;
            };
            println!("loading {}", file.display());
            current = engine.load(source(file));
        }
    }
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

fn source(path: &std::path::Path) -> Source {
    Source { input: Input::File(path.to_owned()), segment: None, gain: ReplayGain::default() }
}
