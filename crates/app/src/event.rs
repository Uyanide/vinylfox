//! Events merged into the main loop: terminal input, OS signals, library and playback.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

use anyhow::Result;
use crossterm::event::{self, Event, KeyEvent, MouseEvent};
use provider::TrackRef;
use tokio::runtime::Runtime;

use crate::consts::INPUT_POLL;
use crate::reader::{Candidate, Details, EntriesRead};
use crate::worker::Worker;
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
    Devices(u64, Option<Vec<engine::OutputDevice>>),
    /// A request from the OS media controls.
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos", windows)),
        expect(dead_code, reason = "no media control backend on this platform yet")
    )]
    Media(crate::media::Request),
    Key(KeyEvent),
    /// Pointer moves and clicks; motion arrives without a button held too.
    Mouse(MouseEvent),
    /// Text pasted at once (bracketed paste), apart from keys.
    Paste(String),
    /// Size is read at draw time.
    Resize,
    /// The terminal took the frame that kept the loop from drawing, or the write failed.
    Output(std::io::Result<()>),
    Cover(crate::cover::Reply),
    NextCover(crate::cover::Ready),
    Quit(QuitReason),
    /// The library changed; carries what searching and browsing read of it.
    LibraryChanged {
        index: Arc<SearchIndex>,
        catalog: Arc<Catalog>,
    },
    /// A sync of the library thread ended.
    Synced(SyncReport),
    Player(PlayerEvent),
    Lyrics(Box<crate::words::Reply>),
    Searched(ui::search::Reply),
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
    /// What a filter set selects in the catalog the `seq`-th request ran on.
    Filtered {
        seq: u64,
        filtered: Filtered,
    },
    /// Present tracks the lost track `lost` may have become, with their paths.
    Candidates {
        lost: i64,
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
    /// The saved source's total length, as of the session's `writes`-th source write.
    SourceTotal {
        writes: u64,
        total: Option<Total>,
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
    /// Terminal input failed, e.g. the terminal was closed.
    InputClosed,
}

impl fmt::Display for QuitReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Key => f.write_str("quit key"),
            Self::MediaControls => f.write_str("media controls"),
            Self::Signal(name) => f.write_str(name),
            Self::InputClosed => f.write_str("terminal input closed"),
        }
    }
}

/// Reads terminal input until `stop` is set; polls so it can be joined.
///
/// A hangup can make crossterm spin inside `poll` forever, past any join deadline
/// [code: crossterm-0.29.0/src/event/source/unix/mio.rs, `try_read` inner loop].
pub fn spawn_input(
    tx: Sender<AppEvent>,
    stop: Arc<AtomicBool>,
    mut replies: crate::terminal::probe::LateReplies,
) -> Result<Worker> {
    let reader = move || {
        while !stop.load(Ordering::SeqCst) {
            let event = match event::poll(INPUT_POLL) {
                Ok(false) => continue,
                Ok(true) => event::read(),
                Err(err) => Err(err),
            };
            let app_event = match event {
                Ok(Event::Key(key)) if replies.consumes(key) => continue,
                Ok(Event::Key(key)) => AppEvent::Key(key),
                Ok(Event::Paste(text)) => AppEvent::Paste(text),
                Ok(Event::Mouse(mouse)) => AppEvent::Mouse(mouse),
                Ok(Event::Resize(..)) => AppEvent::Resize,
                Ok(_) => continue,
                Err(err) => {
                    tracing::warn!("terminal input failed: {err}");
                    let _ = tx.send(AppEvent::Quit(QuitReason::InputClosed));
                    return;
                }
            };
            if tx.send(app_event).is_err() {
                return;
            }
        }
    };
    Ok(Worker::spawn("input", reader)?)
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
