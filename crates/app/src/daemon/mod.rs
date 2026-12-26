//! The player as a process of its own, and terminals that attach to it through a socket in the
//! data dir. Each terminal has a process that runs its half of the app and nothing else.
//!
//! A process that finds no player starts one and asks it like any other. The data dir's lock
//! decides between players that start at once.

pub mod client;
pub mod server;
pub mod start;
mod wire;

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The first message of a connection. Any two builds may meet here, so this and `Answer` only
/// ever gain optional fields, and a player's own command line stays understood; everything after
/// `Welcome` passes between equal builds. That command line includes `check` and the lock on the
/// standard input.
#[derive(Debug, Deserialize, Serialize)]
struct Hello {
    request: Request,
    exe: ExeId,
    /// Where that is.
    program: PathBuf,
    /// The config file, if one was named.
    config: Option<PathBuf>,
    /// The player just restarted. Asking for another would let two builds take turns forever.
    resumed: bool,
    /// Play at once. `Keep` says so itself too, for builds that do not know this.
    #[serde(default)]
    play: bool,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
pub enum Request {
    /// Show the player in the terminal of the process that asks.
    Attach,
    /// Go on without a terminal, and play at once if so.
    Keep { play: bool },
}

#[derive(Debug, Deserialize, Serialize)]
enum Answer {
    Welcome,
    /// Ask again once this connection closed and there is a player.
    Restarting,
    /// Why not, for the user.
    Refused(String),
}

/// Tells one build of the program from another, also after an update replaced the file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ExeId {
    device: u64,
    inode: u64,
    modified: (i64, i64),
}

impl ExeId {
    /// Of the running program; to be read before an update can replace its file.
    pub fn current() -> io::Result<Self> {
        // The link reaches the file that runs even once another took its place.
        #[cfg(target_os = "linux")]
        return Self::of(Path::new("/proc/self/exe"));
        #[cfg(not(target_os = "linux"))]
        Self::of(&std::env::current_exe()?)
    }

    fn of(program: &Path) -> io::Result<Self> {
        let file = fs::metadata(program)?;
        Ok(Self {
            device: file.dev(),
            inode: file.ino(),
            modified: (file.mtime(), file.mtime_nsec()),
        })
    }
}
