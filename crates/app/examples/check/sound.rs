//! What reaches the output device, heard by recording it: that nothing is lost on the way, and
//! that commands take effect there. What the engine hands out is for its own tests.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Result, bail, ensure};
use engine::{Engine, Event, OutputConfig};
use provider::{Input, ReplayGain, Source};

use crate::desk::{Desk, Verdict};
use crate::ear::{self, Recording, Sound};
use crate::fixture;

const LEFT_HZ: f64 = 440.0;
const RIGHT_HZ: f64 = 660.0;
const RATES: [u32; 4] = [44_100, 48_000, 96_000, 192_000];
/// Of the files that are played on, not through.
const LONG_SECS: u32 = 60;
/// A file played through, cut into parts at frames where no codec or buffer ends.
const JOINED_RATE: u32 = 44_100;
const CUTS: [u32; 4] = [0, 58_301, 116_617, 176_400];

/// Time for a stream to start, or for a command to be heard.
const SETTLE: f64 = 1.0;
/// What is judged once things settled.
const JUDGED: f64 = 1.5;
/// The sound is judged in windows, each half over the one before, so that no fault falls
/// between two; short enough for clocks that drift apart.
const WINDOW: f64 = 0.1;
/// Energy beside the tone. A millisecond missing leaves about half of a window; resampling and
/// the 16 bits leave under a ten-thousandth.
const TOLERANCE: f64 = 0.01;
/// Against the tone as it was.
const SILENCE: f64 = 0.01;
/// Pauses on either side of the time after which the engine gives the device back.
const PAUSES: [(&str, Duration); 2] =
    [("a pause", Duration::from_secs(2)), ("a pause without the device", Duration::from_secs(7))];
const QUIET: f32 = 0.2;
const START_TIMEOUT: Duration = Duration::from_secs(5);

pub fn run(desk: &mut Desk, host: Option<String>) -> Result<()> {
    let hosts = engine::hosts();
    println!("audio hosts: {}", hosts.join(", "));
    let host = host.or_else(|| hosts.first().map(|&host| host.to_owned()));
    println!("playing through {}", host.as_deref().unwrap_or("the default host"));
    println!("Nothing else may play. This takes about a minute and needs nobody.");
    ear::tell_unheard()?;

    let dir = tempfile::tempdir()?;
    let stereo = |t: f64| [(LEFT_HZ * t).fract(), (RIGHT_HZ * t).fract()];
    let long = |rate: u32| -> Result<PathBuf> {
        let path = dir.path().join(format!("{rate}.wav"));
        fixture::stereo(&path, rate, 0..rate * LONG_SECS, stereo)?;
        Ok(path)
    };

    // A device that is not there, so that the default one has to take its place.
    let mut player = Player::start(host.clone(), Some("nosuch:id".into()))?;
    let fell_back = player.events.try_iter().any(|e| matches!(e, Event::DeviceFallback { .. }));
    player.load(&long(RATES[0])?)?;
    sleep(secs(SETTLE));
    let devices = ear::playing(LEFT_HZ)?;
    let Some(device) = devices.first() else {
        bail!("no device plays the tone; is this program allowed to record?");
    };
    println!("the tone plays on {devices:?}");
    desk.verify(
        "a missing device is replaced by the default one",
        verdict(fell_back, || "the engine did not tell".into()),
    );
    drop(player);

    let recording = Recording::start(device)?;
    ensure!(recording.is_stereo(), "the default device is mono: make another one the default");
    let mut player = Player::start(host, None)?;
    let mut level = 0.0;
    for rate in RATES {
        let heard = player.load(&long(rate)?).map(|()| {
            sleep(secs(SETTLE));
            recording.take();
            sleep(secs(JUDGED));
            recording.take()
        })?;
        level = heard.sine(0, LEFT_HZ, 0.0, WINDOW).map_or(0.0, |sine| sine.amplitude);
        desk.verify(
            &format!("{rate} Hz arrives whole, left and right apart"),
            clean(&heard, LEFT_HZ, RIGHT_HZ),
        );
    }

    for (name, length) in PAUSES {
        player.engine.pause();
        sleep(secs(SETTLE));
        recording.take();
        let held = player.at()?;
        sleep(length);
        let (still, paused) = (player.at()? == held, recording.take());
        player.engine.play();
        sleep(secs(SETTLE));
        recording.take();
        sleep(secs(JUDGED));
        let (after, heard) = (player.at()?, recording.take());
        let on = after.saturating_sub(held);
        desk.verify(
            &format!("{name} is silent and ends where it began"),
            if !is_silent(&paused, level) {
                Verdict::Failed("something plays on".into())
            } else if !still || on.is_zero() || on > secs(2.0 * (SETTLE + JUDGED)) {
                Verdict::Failed(format!("the position went from {held:?} to {after:?}"))
            } else {
                clean(&heard, LEFT_HZ, RIGHT_HZ)
            },
        );
    }

    player.engine.set_volume(QUIET);
    sleep(secs(SETTLE));
    recording.take();
    sleep(secs(WINDOW * 2.0));
    let quiet = recording.take().sine(0, LEFT_HZ, 0.0, WINDOW).map_or(0.0, |s| s.amplitude);
    player.engine.set_volume(1.0);
    let (ratio, wanted) = (quiet / level, f64::from(QUIET));
    desk.verify(
        "the volume scales what is heard",
        verdict((ratio / wanted - 1.0).abs() < 0.05, || {
            format!("at {QUIET} the tone has {ratio:.3} of its level")
        }),
    );

    let seek = dir.path().join("seek.wav");
    // An octave up from the middle on.
    let half = f64::from(LONG_SECS / 2);
    let octave = |t: f64| if t < half { LEFT_HZ } else { 2.0 * LEFT_HZ };
    fixture::stereo(&seek, RATES[1], 0..RATES[1] * LONG_SECS, |t| [(octave(t) * t).fract(); 2])?;
    player.load(&seek)?;
    player.engine.seek(secs(half));
    sleep(secs(SETTLE));
    recording.take();
    sleep(secs(JUDGED));
    desk.verify("a seek is heard", clean(&recording.take(), 2.0 * LEFT_HZ, 2.0 * LEFT_HZ));

    player.engine.stop();
    sleep(secs(SETTLE));
    recording.take();
    sleep(secs(JUDGED));
    let silent = is_silent(&recording.take(), level) && player.engine.position().is_none();
    desk.verify("stopping silences", verdict(silent, || "something plays on".into()));

    let parts = CUTS.windows(2).enumerate().map(|(n, cut)| {
        let path = dir.path().join(format!("part-{n}.wav"));
        fixture::stereo(&path, JOINED_RATE, cut[0]..cut[1], stereo)?;
        Ok(path)
    });
    let parts = parts.collect::<Result<Vec<_>>>()?;
    recording.take();
    player.load(&parts[0])?;
    for part in &parts[1..] {
        player.engine.set_next(source(part));
        player.wait_for(|event| matches!(event, Event::Started { .. }))?;
    }
    player.wait_for(|event| matches!(event, Event::Ended { .. }))?;
    sleep(secs(SETTLE));
    let whole = f64::from(CUTS[3]) / f64::from(JOINED_RATE);
    desk.verify("tracks join without a gap", joined(&recording.take(), whole, level));
    Ok(())
}

fn secs(secs: f64) -> Duration {
    Duration::from_secs_f64(secs)
}

fn verdict(good: bool, why: impl FnOnce() -> String) -> Verdict {
    if good { Verdict::Passed } else { Verdict::Failed(why()) }
}

/// Passes if the sound is one tone on each side all along.
fn clean(sound: &Sound, left: f64, right: f64) -> Verdict {
    match faults(sound, left, right).next() {
        _ if sound.secs() < WINDOW => Verdict::Failed("nothing was recorded".into()),
        None => Verdict::Passed,
        Some((at, rest)) => {
            Verdict::Failed(format!("{:.1} % is not the tone at {at:.2} s", rest * 100.0))
        }
    }
}

/// Where the sound is anything but the tones, and by how much.
fn faults(sound: &Sound, left: f64, right: f64) -> impl Iterator<Item = (f64, f64)> {
    let windows = (sound.secs() / (WINDOW / 2.0)) as usize;
    (0..windows).map(|n| n as f64 * WINDOW / 2.0).filter_map(move |at| {
        let rest = |channel, hz| sound.sine(channel, hz, at, WINDOW).map(|sine| sine.rest);
        let rest = rest(0, left)?.max(rest(1, right)?);
        (rest > TOLERANCE).then_some((at, rest))
    })
}

/// Passes if the sound holds the tones for `whole` seconds on end.
fn joined(sound: &Sound, whole: f64, level: f64) -> Verdict {
    // Silence comes before and after; the windows at either edge hold some of it.
    let sounds = |at: &f64| f64::from(sound.peak(*at, WINDOW)) > SILENCE * level;
    let step = WINDOW / 2.0;
    let windows = (sound.secs() / step) as usize;
    let mut sounding = (0..windows).map(|n| n as f64 * step).filter(sounds);
    let Some(start) = sounding.next() else {
        return Verdict::Failed("nothing plays".into());
    };
    let end = sounding.next_back().unwrap_or(start);
    let fault = faults(sound, LEFT_HZ, RIGHT_HZ)
        .find(|(at, _)| (start + WINDOW..end - WINDOW).contains(at));
    let length = end - start;
    if let Some((at, rest)) = fault {
        let at = at - start;
        Verdict::Failed(format!("{:.1} % is not the tone {at:.2} s in", rest * 100.0))
    } else if (length - whole).abs() > 2.0 * WINDOW {
        Verdict::Failed(format!("{length:.2} s were heard of {whole:.2} s"))
    } else {
        Verdict::Passed
    }
}

/// A device that nothing plays on may hand out nothing at all.
fn is_silent(sound: &Sound, level: f64) -> bool {
    f64::from(sound.peak(0.0, sound.secs())) < SILENCE * level
}

fn source(path: &Path) -> Source {
    let input = Input::File(path.to_owned());
    Source { input, segment: None, gain: ReplayGain::default() }
}

struct Player {
    engine: Engine,
    events: Receiver<Event>,
}

impl Player {
    fn start(host: Option<String>, device: Option<String>) -> Result<Self> {
        let (tx, events) = mpsc::channel();
        let engine = Engine::start(&OutputConfig { host, device }, move |event| {
            let _ = tx.send(event);
        })?;
        Ok(Self { engine, events })
    }

    fn load(&mut self, path: &Path) -> Result<()> {
        while self.events.try_recv().is_ok() {}
        self.engine.load(source(path));
        self.wait_for(|event| matches!(event, Event::Started { .. }))
    }

    fn wait_for(&self, wanted: impl Fn(&Event) -> bool) -> Result<()> {
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(event) = self.events.recv_timeout(left) else {
                bail!("the engine does not play");
            };
            ensure!(
                !matches!(event, Event::Failed { .. } | Event::DeviceLost { .. }),
                "playback stopped: {event:?}"
            );
            if wanted(&event) {
                return Ok(());
            }
        }
    }

    fn at(&self) -> Result<Duration> {
        match self.engine.position() {
            Some(position) => Ok(position.at),
            None => bail!("the tone is not loaded"),
        }
    }
}
