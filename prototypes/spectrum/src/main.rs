mod demo;
mod paint;
#[path = "../../../crates/ui/src/spectrum.rs"]
mod spectrum;
mod strings;
mod theme;
use crossterm::event::{self, Event, KeyCode::*, KeyEventKind, KeyModifiers};
use engine::{Engine, Event as Playback};
use paint::Canvas;
use provider::{Input, Source};
use std::{
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

const FRAME: Duration = Duration::from_millis(33);
const SKIP: Duration = Duration::from_secs(5);
const VOLUME: f32 = 0.35;
const DEFAULTS: [i32; 5] = [100, 65, 60, 55, 55];
const STEP: i32 = 5;
const MAX: [i32; 5] = [250, 100, 100, 100, 100];

#[derive(Default)]
struct Loop {
    a: Option<Duration>,
    b: Option<Duration>,
}
impl Loop {
    fn mark(&mut self, at: Duration) {
        match (self.a, self.b) {
            (None, _) => self.a = Some(at),
            (Some(a), None) if at > a => self.b = Some(at),
            (Some(_), None) => self.a = Some(at),
            _ => *self = Self::default(),
        }
    }
}
#[derive(Default)]
struct View {
    mode: usize,
    mock: bool,
    param: usize,
    tuning: [[i32; 5]; 4],
    silent: bool,
    at: Duration,
    total: Option<Duration>,
    paused: bool,
    repeat: Loop,
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut silent = false;
    let mut path = None;
    for arg in std::env::args_os().skip(1) {
        if arg == "--silent" {
            silent = true
        } else if arg == "--help" || arg == "-h" || path.is_some() {
            println!("{}", strings::HELP);
            return Ok(());
        } else {
            path = Some(PathBuf::from(arg))
        }
    }
    let generated = if path.is_none() { Some(demo::track()?) } else { None };
    let path = path.unwrap_or_else(|| generated.as_ref().unwrap().path().into());
    let source = Source { input: Input::File(path), segment: None, gain: Default::default() };
    let (tx, rx) = mpsc::channel();
    let send = move |e| {
        let _ = tx.send(e);
    };
    let mut output = None;
    let mut engine =
        if !silent { Engine::start(&Default::default(), send.clone()).ok() } else { None };
    if engine.is_none() {
        let (e, o) = Engine::with_test_output(demo::RATE, send)?;
        engine = Some(e);
        output = Some(o);
    }
    let mut engine = engine.unwrap();
    engine.set_volume(VOLUME);
    let mut token = engine.load(source.clone());
    let mut view = View {
        mode: 1,
        mock: true,
        silent: output.is_some(),
        tuning: [DEFAULTS; 4],
        ..Default::default()
    };
    let mut canvas = Canvas::new(engine.output_rate());
    ratatui::run(|terminal| -> Result<(), Box<dyn std::error::Error>> {
        let mut next = Instant::now();
        let mut last = next;
        loop {
            let now = Instant::now();
            if now >= next {
                next = now + FRAME;
                if let Some(o) = &mut output {
                    let frames = ((now - last).as_secs_f32().min(0.1) * demo::RATE as f32) as usize;
                    o.render(frames.max(1));
                }
                last = now;
                for e in rx.try_iter() {
                    match e {
                        Playback::Started { token: t, info } if token == t => {
                            view.total = info.duration
                        }
                        Playback::Failed { error, .. } => return Err(error.into()),
                        Playback::Ended { token: t } if token == t => {
                            token = engine.load(source.clone());
                            if let (Some(a), Some(_)) = (view.repeat.a, view.repeat.b) {
                                engine.seek(a)
                            }
                        }
                        _ => {}
                    }
                }
                view.paused = engine.is_paused();
                view.at =
                    engine.position().filter(|p| p.token == token).map_or(Duration::ZERO, |p| p.at);
                if let (Some(a), Some(b)) = (view.repeat.a, view.repeat.b)
                    && view.at >= b
                    && !view.paused
                {
                    engine.seek(a);
                }
                canvas.advance(&engine, now, &view);
                terminal.draw(|f| canvas.draw(f, &view))?;
            }
            if !event::poll(next.saturating_duration_since(Instant::now()))? {
                continue;
            }
            let Event::Key(key) = event::read()? else { continue };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            match key.code {
                Esc | Char('q') => break,
                Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break,
                Char(c @ '1'..='4') => view.mode = c as usize - '1' as usize,
                Tab => view.mock = !view.mock,
                Char(' ') => {
                    if engine.is_paused() {
                        engine.play()
                    } else {
                        engine.pause()
                    }
                }
                Char('l') => view.repeat.mark(view.at),
                Left | Right => {
                    let to = if key.code == Left {
                        view.at.saturating_sub(SKIP)
                    } else {
                        view.at + SKIP
                    };
                    let to = to.min(view.total.unwrap_or(Duration::MAX).saturating_sub(FRAME));
                    engine.seek(to);
                }
                Up => view.param = (view.param + DEFAULTS.len() - 1) % DEFAULTS.len(),
                Down => view.param = (view.param + 1) % DEFAULTS.len(),
                Char('-' | '+' | '=') => {
                    let n = &mut view.tuning[view.mode][view.param];
                    *n = (*n + if key.code == Char('-') { -STEP } else { STEP })
                        .clamp(STEP, MAX[view.param]);
                }
                Char('r') => view.tuning[view.mode] = DEFAULTS,
                _ => {}
            }
        }
        Ok(())
    })
}
