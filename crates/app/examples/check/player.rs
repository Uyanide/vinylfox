//! The player as it ships, run in a place of its own; what it does is read from its log.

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

use crate::desk::Verdict;
use crate::fixture;

/// Below the directory of a place.
pub const DATA: &str = "data";
pub const TRACK_SECS: u32 = 180;
const START_TIMEOUT: Duration = Duration::from_secs(15);
const QUIT_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(50);

// What the log says, as the player writes it.
pub const ASKED: &str = "media control request=";
const TOLD: &str = "told the media controls ";
/// The last line, with the reason.
pub const QUIT: &str = "quit: ";
const QUIT_LATE: &str = "shutdown exceeded its budget";

/// Settings that have the player told what the system's media controls are.
pub const CONTROLS_ON: &str = "[playback]\nmedia_controls = true\n";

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

/// What the player last told the system.
pub struct Told {
    pub playing: bool,
    pub paused: bool,
    pub entry: Option<u64>,
    /// In seconds.
    pub at: f64,
    /// Since the step began.
    pub jumped: bool,
}

/// The log of a player with its data in `data`.
pub fn log_of(data: &Path) -> PathBuf {
    data.join("log").join("latest.log")
}

/// A program for a person to type, from any folder.
pub fn typed(program: &Path) -> String {
    // PowerShell takes a quoted program for a text unless told to call it.
    let call = if cfg!(windows) { "& " } else { "" };
    format!("{call}\"{}\"", program.display())
}

pub struct Place {
    program: PathBuf,
    data: PathBuf,
    music: PathBuf,
    config: PathBuf,
}

impl Place {
    pub fn new(dir: &Path, program: &Path) -> Result<Self> {
        let place = Self {
            program: program.to_owned(),
            data: dir.join(DATA),
            music: dir.join("music"),
            config: dir.join("config.toml"),
        };
        fs::create_dir(&place.data)?;
        fs::create_dir(&place.music)?;
        Ok(place)
    }

    /// Has both tracks wait in the queue, as if left there by an earlier run.
    pub fn fill(&self) -> Result<()> {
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

    /// Has the player run with these `settings`, in TOML, on top of what every check needs. One
    /// that runs takes them over.
    pub fn configure(&self, settings: &str) -> Result<()> {
        let root = toml::Value::from(self.music.display().to_string());
        let config = format!(
            "[library]\nroots = [{root}]\n[log]\nlevel = 'debug'\n[lyrics]\nonline = false\n{settings}"
        );
        Ok(fs::write(&self.config, config)?)
    }

    pub fn data(&self) -> &Path {
        &self.data
    }

    pub fn log(&self) -> PathBuf {
        log_of(&self.data)
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command
            .arg("--config")
            .arg(&self.config)
            .arg("--data-dir")
            .arg(&self.data)
            // It would take the place of the level above.
            .env_remove(format!("{}_LOG", env!("CARGO_PKG_NAME").to_uppercase()));
        command
    }

    /// The command for a person to type in another terminal.
    pub fn typed(&self) -> String {
        format!(
            "{} --config \"{}\" --data-dir \"{}\"",
            typed(&self.program),
            self.config.display(),
            self.data.display()
        )
    }

    /// Hands this terminal to the player until the person quits it. Returns its log.
    pub fn attend(&self, settings: &str) -> Result<String> {
        self.configure(settings)?;
        // The next run moves the log on; one left here would be read for the new one.
        let _ = fs::remove_file(self.log());
        let status = self.command().status().context("cannot run the player")?;
        ensure!(status.success(), "the player ended with {status}");
        // On some systems it is a process of its own, which outlives its terminal a little.
        let start = Instant::now();
        loop {
            let log = fs::read_to_string(self.log()).unwrap_or_default();
            if log.contains(QUIT) {
                return Ok(log);
            }
            ensure!(start.elapsed() < QUIT_TIMEOUT, "the player does not quit");
            std::thread::sleep(POLL);
        }
    }

    /// Starts it without a terminal and has it play.
    pub fn start(&self, settings: &str) -> Result<Player> {
        self.configure(settings)?;
        let mut command = self.command();
        command.args(["headless", "--play"]).stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // A group of its own can be sent Ctrl-Break without this program getting it too.
            command.creation_flags(windows::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP.0);
        }
        // The next run moves the log on; one left here would be read for the new one.
        let _ = fs::remove_file(self.log());
        let child = command.spawn().context("cannot run the player")?;
        let mut player = Player { child, log: Log::new(self.log()) };
        let start = Instant::now();
        // Without controls nothing tells of playback; that it runs is enough.
        let sign = if settings.contains(CONTROLS_ON) { "status=Playing" } else { "started" };
        while !player.log.read()?.iter().any(|line| line.contains(sign)) {
            ensure!(player.child.try_wait()?.is_none(), "the player ended at once");
            ensure!(start.elapsed() < START_TIMEOUT, "the player does not play");
            std::thread::sleep(POLL);
        }
        Ok(player)
    }
}

pub struct Player {
    child: Child,
    pub log: Log,
}

impl Player {
    /// Has it quit by itself, as at the end of a session.
    pub fn quit(mut self) -> Result<Verdict> {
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
        if !status.success() {
            return Ok(Verdict::Failed(format!("the player ended with {status}")));
        }
        let lines = self.log.read()?.join("\n");
        Ok(quit_in_time(&lines, None)
            .unwrap_or_else(|| Verdict::Failed("the log does not tell of an end".into())))
    }
}

/// Judges the end that a log tells of, if it does. `reason` is the one it should have had.
pub fn quit_in_time(log: &str, reason: Option<&str>) -> Option<Verdict> {
    let (_, told) = log.split_once(QUIT)?;
    let told = told.lines().next().unwrap_or_default().trim();
    Some(if log.contains(QUIT_LATE) {
        Verdict::Failed("quitting took longer than its budget".into())
    } else if reason.is_some_and(|reason| reason != told) {
        Verdict::Failed(format!("the player quit for another reason: {told}"))
    } else {
        Verdict::Passed
    })
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Reads on from where it last was.
pub struct Log {
    path: PathBuf,
    read: u64,
    jumps: u64,
}

impl Log {
    fn new(path: PathBuf) -> Self {
        Self { path, read: 0, jumps: 0 }
    }

    pub fn read(&mut self) -> Result<Vec<String>> {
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
    pub fn expect(&mut self, wanted: impl Fn(&Told) -> bool) -> impl FnMut() -> Option<Verdict> {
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

    /// Passes once the player writes `what`.
    pub fn says<'a>(&'a mut self, what: &'a str) -> impl FnMut() -> Option<Verdict> + 'a {
        // What was written before the step is no answer to it.
        let mut start = self.read().err();
        move || {
            let lines = match start.take() {
                Some(err) => Err(err),
                None => self.read(),
            };
            match lines {
                Ok(lines) => {
                    lines.iter().any(|line| line.contains(what)).then_some(Verdict::Passed)
                }
                Err(err) => Some(Verdict::Failed(format!("{err:#}"))),
            }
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
