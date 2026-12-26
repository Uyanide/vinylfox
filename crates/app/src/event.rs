//! Events merged into the main loop: terminals, OS signals, library and playback.

use std::fmt;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;

use anyhow::Result;
use provider::TrackRef;
use tokio::runtime::Runtime;

use crate::link::{TerminalInfo, ToCore, ToTerminal};
use crate::reader::{Candidate, Details, EntriesRead};
use library::SyncReport;
use library::catalog::{Catalog, Filtered};
use library::search::SearchIndex;
use playback::player::PlayerEvent;
use store::playlists::{Playlist, PlaylistId};
use store::refs::Total;
use ui::rows::TrackRow;

#[derive(Debug)]
pub enum AppEvent {
    Stored(Box<Result<crate::action::Reply>>),
    /// A request from the OS media controls.
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos", windows)),
        expect(dead_code, reason = "no media control backend on this platform yet")
    )]
    Media(crate::media::Request),
    /// A terminal opened; its `Front` events come after this.
    Opened(Box<Opened>),
    /// What concerns one terminal; dropped once that terminal is gone.
    Front(FrontId, FrontEvent),
    Artwork(crate::artwork::Reply),
    NextArtwork(crate::artwork::Art),
    Quit(QuitReason),
    /// The library changed; carries what searching and browsing read of it.
    LibraryChanged {
        index: Arc<SearchIndex>,
        catalog: Arc<Catalog>,
    },
    /// A sync of the library thread ended.
    Synced(SyncReport),
    Player(PlayerEvent),
    /// The config file may have changed on disk.
    ConfigTouched,
    /// The sender takes the reply; it is dropped unused if the player ends instead.
    #[cfg(unix)]
    Asked(Asked, Sender<Reply>),
    Lyrics(Box<crate::words::Reply>),
    /// What the store holds about `track`, looked up for the UI.
    Details {
        track: TrackRef,
        seq: u64,
        details: Option<Details>,
    },
    /// What the store holds about the track expected next.
    NextDetails {
        track: TrackRef,
        seq: u64,
        details: Option<Details>,
    },
    /// Rows of tracks a list drew, looked up for the UI in the rows' `generation`.
    Rows {
        generation: u64,
        found: Vec<(TrackRef, TrackRow)>,
        failed: Vec<TrackRef>,
    },
    /// The saved source's total length, as of the session's `writes`-th source write.
    SourceTotal {
        writes: u64,
        total: Option<Total>,
    },
}

/// What another process asks of the player.
#[cfg(unix)]
#[derive(Debug)]
pub enum Asked {
    /// Its terminal is about to open. `Outdated` where a restart would help, for settings or
    /// an audio output it began without, unless it is to attach regardless.
    /// Once agreed, plays at once if so.
    Attach { id: FrontId, regardless: bool, play: bool },
    /// It is not going to, after `Attach`.
    Gone(FrontId),
    /// To go on without a terminal, and to play at once if so.
    Keep { play: bool },
    /// To save, end and go on as `program`.
    Restart { program: PathBuf },
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    Agreed,
    Outdated,
}

#[derive(Debug)]
pub struct Opened {
    pub id: FrontId,
    pub info: TerminalInfo,
    pub terminal: Sender<ToTerminal>,
}

/// Tells the terminals of one run apart. A new terminal counts its requests from the start, so
/// only this keeps a late reply to an earlier one from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrontId(u64);

impl FrontId {
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Debug)]
pub enum FrontEvent {
    Terminal(ToCore),
    Cover(crate::cover::Reply),
    NextCover(crate::cover::Ready),
    Devices(u64, Option<Vec<engine::OutputDevice>>),
    Searched(ui::search::Reply),
    /// What a filter set selects in the catalog the `seq`-th request ran on.
    Filtered {
        seq: u64,
        filtered: Filtered,
    },
    Candidates {
        request: ui::CandidateRequest,
        found: Option<Vec<Candidate>>,
    },
    /// Every playlist with its track count, read for the `seq`-th request.
    Playlists {
        seq: u64,
        summaries: Option<Vec<(Playlist, usize)>>,
    },
    /// A playlist's entries and length, read for the `seq`-th request.
    Entries {
        seq: u64,
        id: PlaylistId,
        read: EntriesRead,
    },
}

#[derive(Debug, Clone, Copy)]
pub enum QuitReason {
    Key,
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "only MPRIS asks the app to quit")
    )]
    MediaControls,
    Signal(&'static str),
    TerminalClosed,
    /// To go on as another process image.
    #[cfg(unix)]
    Restart,
}

impl fmt::Display for QuitReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key => f.write_str("quit key"),
            Self::MediaControls => f.write_str("media controls"),
            Self::Signal(name) => f.write_str(name),
            Self::TerminalClosed => f.write_str("terminal closed"),
            #[cfg(unix)]
            Self::Restart => f.write_str("restart"),
        }
    }
}

/// Turns termination signals into `Quit`.
#[cfg(unix)]
pub fn spawn_signals(runtime: &Runtime, tx: Sender<AppEvent>) -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let _guard = runtime.enter();
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    runtime.spawn(async move {
        let name = tokio::select! {
            _ = interrupt.recv() => "SIGINT",
            _ = terminate.recv() => "SIGTERM",
            _ = hangup.recv() => "SIGHUP",
        };
        let _ = tx.send(AppEvent::Quit(QuitReason::Signal(name)));
    });
    Ok(())
}

/// Turns console events and the end of the session into `Quit`.
///
/// Windows waits a few seconds for a closed console before ending the process; tokio holds
/// the event until then, so the normal quit runs.
#[cfg(windows)]
pub fn spawn_signals(runtime: &Runtime, tx: Sender<AppEvent>) -> Result<()> {
    use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};

    let _guard = runtime.enter();
    let mut interrupt = ctrl_c()?;
    let mut brk = ctrl_break()?;
    let mut close = ctrl_close()?;
    let signals = tx.clone();
    runtime.spawn(async move {
        let name = tokio::select! {
            _ = interrupt.recv() => "Ctrl-C",
            _ = brk.recv() => "Ctrl-Break",
            _ = close.recv() => "console close",
        };
        let _ = signals.send(AppEvent::Quit(QuitReason::Signal(name)));
    });
    crate::session_end::spawn(tx)?;
    Ok(())
}

#[cfg(not(any(unix, windows)))]
pub fn spawn_signals(runtime: &Runtime, tx: Sender<AppEvent>) -> Result<()> {
    runtime.spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = tx.send(AppEvent::Quit(QuitReason::Signal("Ctrl-C")));
        }
    });
    Ok(())
}
