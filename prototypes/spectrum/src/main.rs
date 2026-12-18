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

const RATES: [u32; 4] = [15, 20, 24, 30];
const DEFAULT_RATE: usize = RATES.len() - 1;
const METER_INTERVAL: Duration = Duration::from_secs(1);
const SEEK_END_MARGIN: Duration = Duration::from_millis(33);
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
    rate: usize,
    measured: Option<f64>,
    mock: bool,
    param: usize,
    tuning: [i32; 5],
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
        rate: DEFAULT_RATE,
        mock: true,
        silent: output.is_some(),
        tuning: DEFAULTS,
        ..Default::default()
    };
    let mut canvas = Canvas::new(engine.output_rate());
    ratatui::run(|terminal| -> Result<(), Box<dyn std::error::Error>> {
        let mut next = Instant::now();
        let mut last = next;
        let mut meter_start = next;
        let mut frames_drawn = 0;
        let mut active_rate = view.rate;
        loop {
            let now = Instant::now();
            if now >= next {
                if active_rate != view.rate {
                    active_rate = view.rate;
                    meter_start = now;
                    frames_drawn = 0;
                    view.measured = None;
                    next = now;
                }
                let interval = Duration::from_secs_f64(1. / f64::from(RATES[view.rate]));
                next += interval;
                if next <= now {
                    next = now + interval;
                }
                let elapsed = now - meter_start;
                if elapsed >= METER_INTERVAL {
                    view.measured = Some(f64::from(frames_drawn) / elapsed.as_secs_f64());
                    meter_start = now;
                    frames_drawn = 0;
                }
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
                frames_drawn += 1;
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
                Char(c @ '1'..='4') => view.rate = c as usize - '1' as usize,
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
                    let to =
                        to.min(view.total.unwrap_or(Duration::MAX).saturating_sub(SEEK_END_MARGIN));
                    engine.seek(to);
                }
                Up => view.param = (view.param + DEFAULTS.len() - 1) % DEFAULTS.len(),
                Down => view.param = (view.param + 1) % DEFAULTS.len(),
                Char('-' | '+' | '=') => {
                    let n = &mut view.tuning[view.param];
                    *n = (*n + if key.code == Char('-') { -STEP } else { STEP })
                        .clamp(STEP, MAX[view.param]);
                }
                Char('r') => {
                    view.tuning = DEFAULTS;
                    view.rate = DEFAULT_RATE;
                }
                _ => {}
            }
        }
        Ok(())
    })
}
