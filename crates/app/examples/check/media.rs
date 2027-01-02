//! The system's media controls, with the player as it ships: what the system asks for has to
//! arrive and take effect, which the player's log tells; what the system shows is asked.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use playback::state;
use queue::{EntryId, SourceEntry};
use store::Store;

use crate::desk::{Desk, Verdict};
use crate::fixture;

const TRACK_SECS: u32 = 180;
/// Past this, going back restarts the track instead of changing to the one before.
const WELL_UNDER_WAY: Duration = Duration::from_secs(4);
/// Where a restarted track may be by the time it is told.
const RESTARTED_BY: f64 = 1.0;
/// Where a slider dragged to the middle may land, as parts of the track.
const MIDDLE: std::ops::Range<f64> = 0.3..0.7;
const START_TIMEOUT: Duration = Duration::from_secs(15);
const QUIT_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(50);

// What the log says, as the player writes it.
const ASKED: &str = "media control request=";
const TOLD: &str = "told the media controls ";
const QUIT: &str = "quit: ";
const QUIT_LATE: &str = "shutdown exceeded its budget";

#[cfg(target_os = "macos")]
const PANEL: &str = "Now Playing in Control Center";
#[cfg(windows)]
const PANEL: &str = "the media flyout in the quick settings (Win+A)";
#[cfg(not(any(target_os = "macos", windows)))]
const PANEL: &str = "the desktop's media panel";
/// The flyout of Windows 11 shows no timeline for any app.
const PANEL_HAS_TIMELINE: bool = !cfg!(windows);

/// Title, artists, album, tone and cover of each track.
const TRACKS: [(&str, &str, &str, f64, &[u8]); 2] = [
    (
        "第一首 One",
        "Solo",
        "Album #雪",
        330.0,
        include_bytes!("../../tests/fixtures/artwork/red.png"),
    ),
    (
        "Second Track",
        "Alpha / 贝塔",
        "Another Album",
        440.0,
        include_bytes!("../../tests/fixtures/artwork/blue.png"),
    ),
];

pub fn run(desk: &mut Desk, program: &Path) -> Result<()> {
    println!("running {}", program.display());
    println!("Close other players first: the system sends its media keys to one of them.");
    // With what a path can hold that a URL cannot.
    let dir = tempfile::Builder::new().prefix("t #雪").tempdir()?;
    let place = Place::new(dir.path(), program)?;
    place.fill()?;

    let mut player = place.start(true)?;
    let clock = if PANEL_HAS_TIMELINE { ", and a position that advances" } else { "" };
    desk.ask(
        "the panel shows the track",
        &format!(
            "Open {PANEL}. Does it show \"第一首 One\" by Solo, album \"Album #雪\", a red \
             cover{clock}?"
        ),
    );
    desk.act("the key pauses", "Press the play/pause key once.", player.log.expect(paused));
    desk.act("the key resumes", "Press the play/pause key again.", player.log.expect(plays));
    desk.act("the key goes on", "Press the next track key.", player.log.expect(second_track));
    desk.ask(
        "the panel follows the track",
        "Does the panel show \"Second Track\" by Alpha and 贝塔, album \"Another Album\", and a \
         blue cover?",
    );
    std::thread::sleep(WELL_UNDER_WAY);
    desk.act(
        "the key restarts a track under way",
        "Press the previous track key once.",
        player.log.expect(|told| told.entry == Some(2) && told.jumped && told.at < RESTARTED_BY),
    );
    desk.act("the panel's buttons pause", "Press pause in the panel.", player.log.expect(paused));
    desk.act("the panel's buttons resume", "Press play in the panel.", player.log.expect(plays));
    if PANEL_HAS_TIMELINE {
        desk.act(
            "the panel's slider seeks",
            "Drag the panel's position slider to about the middle.",
            player
                .log
                .expect(|told| told.jumped && MIDDLE.contains(&(told.at / f64::from(TRACK_SECS)))),
        );
    } else {
        desk.pass_over("the panel's slider seeks", "this panel has none");
    }
    desk.act(
        "the headphones' button pauses",
        "If you have headphones with buttons, press play/pause on them.",
        player.log.expect(paused),
    );

    let verdict = player.quit()?;
    desk.verify("the player quits in time", verdict);
    desk.ask("the panel lets go of the player", "Is the player gone from the panel?");

    let mut player = place.start(false)?;
    desk.ask(
        "controls turned off stay out of the panel",
        "The player plays again, with media controls turned off. Press play/pause once. Does it \
         play on, and is it absent from the panel?",
    );
    let asked = player.log.read()?.iter().any(|line| line.contains(ASKED));
    let verdict = if asked {
        Verdict::Failed("the player was asked all the same".into())
    } else {
        Verdict::Passed
    };
    desk.verify("controls turned off ask for nothing", verdict);
    player.quit()?;
    Ok(())
}

/// What the player last told the system.
struct Told {
    playing: bool,
    paused: bool,
    entry: Option<u64>,
    /// In seconds.
    at: f64,
    /// Since the step began.
    jumped: bool,
}

fn paused(told: &Told) -> bool {
    told.paused
}

fn plays(told: &Told) -> bool {
    told.playing
}

fn second_track(told: &Told) -> bool {
    told.playing && told.entry == Some(2)
}

struct Place {
    program: PathBuf,
    data: PathBuf,
    music: PathBuf,
    config: PathBuf,
}

impl Place {
    fn new(dir: &Path, program: &Path) -> Result<Self> {
        let place = Self {
            program: program.to_owned(),
            data: dir.join("data"),
            music: dir.join("music"),
            config: dir.join("config.toml"),
        };
        fs::create_dir(&place.data)?;
        Ok(place)
    }

    /// Has both tracks wait in the queue, as if left there by an earlier run.
    fn fill(&self) -> Result<()> {
        for (n, (title, artists, album, hz, cover)) in TRACKS.into_iter().enumerate() {
            let dir = self.music.join(n.to_string());
            fs::create_dir_all(&dir)?;
            fixture::tone(&dir.join("audio.wav"), hz, TRACK_SECS)?;
            fs::write(dir.join("cover.png"), cover)?;
            let sheet = format!(
                "TITLE \"{album}\"\nFILE \"audio.wav\" WAVE\n  TRACK 01 AUDIO\n    \
                 TITLE \"{title}\"\n    PERFORMER \"{artists}\"\n    INDEX 01 00:00:00\n"
            );
            fs::write(dir.join("audio.cue"), sheet)?;
        }
        let store = Store::spawn(store::open(&self.data.join("store.db"))?)?;
        let separators: Vec<_> =
            config::DEFAULT_ARTIST_SEPARATORS.iter().map(|&s| s.to_owned()).collect();
        let roots = [self.music.clone()];
        library::sync(&store.handle(), &roots, &separators, &AtomicBool::new(false))?;
        let filled = store.handle().call(|conn| -> Result<usize> {
            let tracks: Vec<i64> = conn
                .prepare("SELECT id FROM tracks ORDER BY path")?
                .query_map([], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            let entries = (1..).zip(&tracks).map(|(entry, &track)| {
                (SourceEntry { id: EntryId(entry), track: store::refs::local(track) }, None)
            });
            let write = state::Write {
                entries: Some(entries.collect()),
                volume: 1.0,
                ..Default::default()
            };
            state::save(conn, &write)?;
            Ok(tracks.len())
        })??;
        store.close();
        ensure!(filled == TRACKS.len(), "the library holds {filled} tracks");
        Ok(())
    }

    fn start(&self, controls: bool) -> Result<Player> {
        // Single quotes: a path can hold backslashes.
        let config = format!(
            "[library]\nroots = ['{}']\n[log]\nlevel = 'debug'\n[lyrics]\nonline = false\n\
             [playback]\nmedia_controls = {controls}\n",
            self.music.display()
        );
        fs::write(&self.config, config)?;
        let log = self.data.join("log").join("latest.log");
        let mut command = Command::new(&self.program);
        command
            .args(["headless", "--play", "--config"])
            .arg(&self.config)
            .arg("--data-dir")
            .arg(&self.data)
            // It would take the place of the level above.
            .env_remove(format!("{}_LOG", env!("CARGO_PKG_NAME").to_uppercase()))
            .stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // A group of its own can be sent Ctrl-Break without this program getting it too.
            command.creation_flags(windows::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP.0);
        }
        // The next run moves the log on; one left here would be read for the new one.
        let _ = fs::remove_file(&log);
        let child = command.spawn().context("cannot run the player")?;
        let mut player = Player { child, log: Log::new(log) };
        let start = Instant::now();
        // Without controls nothing tells of playback; that it runs is enough.
        let sign = if controls { "status=Playing" } else { "started" };
        while !player.log.read()?.iter().any(|line| line.contains(sign)) {
            ensure!(player.child.try_wait()?.is_none(), "the player ended at once");
            ensure!(start.elapsed() < START_TIMEOUT, "the player does not play");
            std::thread::sleep(POLL);
        }
        Ok(player)
    }
}

struct Player {
    child: Child,
    log: Log,
}

impl Player {
    /// Has it quit by itself, as at the end of a session.
    fn quit(mut self) -> Result<Verdict> {
        #[cfg(unix)]
        rustix::process::kill_process(
            rustix::process::Pid::from_child(&self.child),
            rustix::process::Signal::TERM,
        )?;
        #[cfg(windows)]
        {
            use windows::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
            // SAFETY: a plain call; the player leads a process group of its own.
            unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, self.child.id())? };
        }
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait()? {
                break status;
            }
            if start.elapsed() > QUIT_TIMEOUT {
                return Ok(Verdict::Failed("the player does not quit".into()));
            }
            std::thread::sleep(POLL);
        };
        let lines = self.log.read()?;
        let says = |what: &str| lines.iter().any(|line| line.contains(what));
        Ok(if !status.success() || !says(QUIT) {
            Verdict::Failed(format!("the player ended with {status}"))
        } else if says(QUIT_LATE) {
            Verdict::Failed("quitting took longer than its budget".into())
        } else {
            Verdict::Passed
        })
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Reads on from where it last was.
struct Log {
    path: PathBuf,
    read: u64,
    jumps: u64,
}

impl Log {
    fn new(path: PathBuf) -> Self {
        Self { path, read: 0, jumps: 0 }
    }

    fn read(&mut self) -> Result<Vec<String>> {
        let Ok(mut file) = File::open(&self.path) else { return Ok(Vec::new()) };
        file.seek(SeekFrom::Start(self.read))?;
        let mut new = Vec::new();
        file.read_to_end(&mut new)?;
        // The rest of a line still being written comes with the next read.
        let whole = new.iter().rposition(|&byte| byte == b'\n').map_or(0, |end| end + 1);
        self.read += whole as u64;
        Ok(String::from_utf8_lossy(&new[..whole]).lines().map(str::to_owned).collect())
    }

    /// Passes once the system asked for something and the player then told what `wanted` is.
    fn expect(&mut self, wanted: impl Fn(&Told) -> bool) -> impl FnMut() -> Option<Verdict> {
        // What happened before the step is no answer to it.
        let mut start = self.read().map(|lines| self.note_jumps(&lines)).err();
        let (mut asked, jumps) = (false, self.jumps);
        move || {
            if let Some(err) = start.take() {
                return Some(Verdict::Failed(format!("{err:#}")));
            }
            let lines = match self.read() {
                Ok(lines) => lines,
                Err(err) => return Some(Verdict::Failed(format!("{err:#}"))),
            };
            self.note_jumps(&lines);
            for line in lines {
                asked |= line.contains(ASKED);
                let told = told(&line, jumps);
                if asked && told.is_some_and(|told| wanted(&told)) {
                    return Some(Verdict::Passed);
                }
            }
            None
        }
    }

    fn note_jumps(&mut self, lines: &[String]) {
        let last = lines.iter().rev().find_map(|line| field(line, "jumps")?.parse().ok());
        self.jumps = last.unwrap_or(self.jumps);
    }
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let (_, fields) = line.split_once(TOLD)?;
    fields.split(' ').find_map(|field| field.strip_prefix(name)?.strip_prefix('='))
}

fn told(line: &str, jumps_before: u64) -> Option<Told> {
    let status = field(line, "status")?;
    Some(Told {
        playing: status == "Playing",
        paused: status == "Paused",
        entry: field(line, "entry").and_then(|entry| entry.parse().ok()),
        at: field(line, "at")?.parse().ok()?,
        jumped: field(line, "jumps")?.parse::<u64>().ok()? > jumps_before,
    })
}
