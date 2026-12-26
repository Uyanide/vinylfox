//! Windows System Media Transport Controls, on a thread of their own.
//!
//! SMTC attaches to a hidden window of that thread, which blocks for the window's messages.
//!
//! The publisher leaves the latest snapshot in a shared slot and posts a message for it:
//! every SMTC call other than the event handlers runs on that thread.

use super::{Request, Snapshot, Status, Track};
use crate::{
    action::Playback,
    artwork::Location,
    event::AppEvent,
    hidden_window::{self, HiddenWindow, WindowHandle},
    worker::Worker,
};
use queue::{ItemId, Repeat};
use std::{
    path::Path,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};
use windows::{
    Foundation::{TimeSpan, TypedEventHandler},
    Media::{
        AutoRepeatModeChangeRequestedEventArgs, MediaPlaybackAutoRepeatMode, MediaPlaybackStatus,
        MediaPlaybackType, PlaybackPositionChangeRequestedEventArgs,
        ShuffleEnabledChangeRequestedEventArgs, SystemMediaTransportControls,
        SystemMediaTransportControlsButton, SystemMediaTransportControlsButtonPressedEventArgs,
        SystemMediaTransportControlsTimelineProperties,
    },
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference},
    Win32::{
        System::{
            Com::{CO_MTA_USAGE_COOKIE, CoDecrementMTAUsage, CoIncrementMTAUsage},
            WinRT::ISystemMediaTransportControlsInterop,
        },
        UI::WindowsAndMessaging::WM_APP,
    },
    core::{HSTRING, Ref},
};

/// Posted to the window when a new snapshot waits in the slot.
const SNAPSHOT: u32 = WM_APP;
/// Posted to end the thread. A message of its own: `WM_CLOSE` can also come from another
/// process, and destroys the window the default way.
const STOP: u32 = WM_APP + 1;

/// WinRT time spans count 100 ns ticks.
const TICKS_PER_SECOND: f64 = 1e7;

type Slot = Arc<Mutex<Option<Arc<Snapshot>>>>;

pub struct Smtc {
    window: WindowHandle,
    latest: Slot,
    worker: Option<Worker>,
}

impl Smtc {
    /// `None` when SMTC cannot start, e.g. outside a desktop session.
    pub fn start(tx: mpsc::Sender<AppEvent>) -> Option<Self> {
        let latest = Slot::default();
        let (ready_tx, ready) = mpsc::channel();
        let slot = Arc::clone(&latest);
        let worker = Worker::spawn("smtc", move || run(&tx, &slot, &ready_tx))
            .inspect_err(|err| tracing::warn!(%err, "cannot start the SMTC thread"))
            .ok()?;
        match ready.recv() {
            Ok(Ok(window)) => Some(Self { window, latest, worker: Some(worker) }),
            Ok(Err(err)) => {
                tracing::warn!(%err, "SMTC unavailable");
                worker.finish(Instant::now() + crate::consts::THREAD_JOIN_TIMEOUT);
                None
            }
            // The thread ended without a word: it panicked, which the hook logged.
            Err(_) => None,
        }
    }

    pub fn publish(&self, snapshot: &Arc<Snapshot>) {
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(snapshot));
        self.window.post(SNAPSHOT);
    }
}

impl Smtc {
    /// Stops the thread, waiting for it until `deadline`.
    pub fn finish(mut self, deadline: Instant) {
        self.stop(deadline);
    }

    fn stop(&mut self, deadline: Instant) {
        self.window.post(STOP);
        if let Some(worker) = self.worker.take() {
            worker.finish(deadline);
        }
    }
}

impl Drop for Smtc {
    fn drop(&mut self) {
        self.stop(Instant::now() + crate::consts::THREAD_JOIN_TIMEOUT);
    }
}

fn run(
    tx: &mpsc::Sender<AppEvent>,
    latest: &Slot,
    ready: &mpsc::Sender<windows::core::Result<WindowHandle>>,
) {
    let mut controls = match Controls::new(tx) {
        Ok(controls) => controls,
        Err(err) => {
            let _ = ready.send(Err(err));
            return;
        }
    };
    let _ = ready.send(Ok(controls.window.handle()));
    while let Some(message) = hidden_window::next_message() {
        match message.message {
            SNAPSHOT => {
                let snapshot = latest.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(snapshot) = snapshot
                    && let Err(err) = controls.apply(&snapshot)
                {
                    tracing::warn!(%err, "cannot update SMTC");
                }
            }
            STOP => break,
            _ => hidden_window::dispatch(&message),
        }
    }
}

/// Handler registrations, removed when the controls close.
struct Tokens {
    button: i64,
    position: i64,
    shuffle: i64,
    repeat: i64,
}

struct Controls {
    smtc: SystemMediaTransportControls,
    tokens: Tokens,
    /// The item a position change applies to; the handlers run on threads of WinRT's choice.
    item: Arc<Mutex<Option<ItemId>>>,
    /// The track whose display properties are shown.
    shown: Option<Track>,
    // Dropped after the controls: they live in the MTA and attach to the window.
    _mta: Mta,
    window: HiddenWindow,
}

impl Controls {
    fn new(tx: &mpsc::Sender<AppEvent>) -> windows::core::Result<Self> {
        let window = HiddenWindow::new(&format!("{}-smtc", crate::consts::APP_NAME), None)?;
        let mta = Mta::enter()?;
        let interop = windows::core::factory::<
            SystemMediaTransportControls,
            ISystemMediaTransportControlsInterop,
        >()?;
        // SAFETY: a top-level window of this process, alive as long as the controls.
        let smtc: SystemMediaTransportControls = unsafe { interop.GetForWindow(window.hwnd())? };
        let item = Arc::new(Mutex::new(None));
        let tokens = Tokens {
            button: {
                let tx = tx.clone();
                smtc.ButtonPressed(&TypedEventHandler::new(
                    move |_, args: Ref<SystemMediaTransportControlsButtonPressedEventArgs>| {
                        let action = match args.ok()?.Button()? {
                            SystemMediaTransportControlsButton::Play => Playback::Play,
                            SystemMediaTransportControlsButton::Pause => Playback::Pause,
                            SystemMediaTransportControlsButton::Stop => Playback::Stop,
                            SystemMediaTransportControlsButton::Next => Playback::Next,
                            SystemMediaTransportControlsButton::Previous => Playback::Previous,
                            _ => return Ok(()),
                        };
                        send(&tx, Request::Control(action));
                        Ok(())
                    },
                ))?
            },
            position: {
                let (tx, item) = (tx.clone(), Arc::clone(&item));
                smtc.PlaybackPositionChangeRequested(&TypedEventHandler::new(
                    move |_, args: Ref<PlaybackPositionChangeRequestedEventArgs>| {
                        let ticks = args.ok()?.RequestedPlaybackPosition()?.Duration;
                        // Clamped at the start.
                        let to = Duration::from_secs_f64(ticks.max(0) as f64 / TICKS_PER_SECOND);
                        if let Some(current) = *item.lock().unwrap_or_else(|e| e.into_inner()) {
                            send(&tx, Request::SeekTo(current, to));
                        }
                        Ok(())
                    },
                ))?
            },
            shuffle: {
                let tx = tx.clone();
                smtc.ShuffleEnabledChangeRequested(&TypedEventHandler::new(
                    move |_, args: Ref<ShuffleEnabledChangeRequestedEventArgs>| {
                        let on = args.ok()?.RequestedShuffleEnabled()?;
                        send(&tx, Request::Control(Playback::SetShuffle(on)));
                        Ok(())
                    },
                ))?
            },
            repeat: {
                let tx = tx.clone();
                smtc.AutoRepeatModeChangeRequested(&TypedEventHandler::new(
                    move |_, args: Ref<AutoRepeatModeChangeRequestedEventArgs>| {
                        let repeat = match args.ok()?.RequestedAutoRepeatMode()? {
                            MediaPlaybackAutoRepeatMode::Track => Repeat::One,
                            MediaPlaybackAutoRepeatMode::List => Repeat::All,
                            _ => Repeat::Off,
                        };
                        send(&tx, Request::Control(Playback::SetRepeat(repeat)));
                        Ok(())
                    },
                ))?
            },
        };
        smtc.SetPlaybackRate(1.0)?;
        smtc.SetIsEnabled(true)?;
        Ok(Self { smtc, tokens, item, shown: None, _mta: mta, window })
    }

    fn apply(&mut self, snapshot: &Snapshot) -> windows::core::Result<()> {
        let state = &snapshot.state;
        *self.item.lock().unwrap_or_else(|e| e.into_inner()) = snapshot.item();
        let smtc = &self.smtc;
        smtc.SetPlaybackStatus(match state.status {
            Status::Stopped => MediaPlaybackStatus::Stopped,
            Status::Paused => MediaPlaybackStatus::Paused,
            Status::Playing => MediaPlaybackStatus::Playing,
        })?;
        smtc.SetIsPlayEnabled(state.can_play)?;
        smtc.SetIsPauseEnabled(state.can_pause)?;
        smtc.SetIsStopEnabled(state.can_pause)?;
        smtc.SetIsNextEnabled(state.can_next)?;
        smtc.SetIsPreviousEnabled(state.can_previous)?;
        smtc.SetShuffleEnabled(state.shuffle)?;
        smtc.SetAutoRepeatMode(match state.repeat {
            Repeat::Off => MediaPlaybackAutoRepeatMode::None,
            Repeat::All => MediaPlaybackAutoRepeatMode::List,
            Repeat::One => MediaPlaybackAutoRepeatMode::Track,
        })?;
        if self.shown != state.track {
            display(smtc, state.track.as_ref())?;
            self.shown = state.track.clone();
        }
        smtc.UpdateTimelineProperties(&timeline(snapshot)?)
    }
}

impl Drop for Controls {
    fn drop(&mut self) {
        let smtc = &self.smtc;
        let _ = smtc.RemoveButtonPressed(self.tokens.button);
        let _ = smtc.RemovePlaybackPositionChangeRequested(self.tokens.position);
        let _ = smtc.RemoveShuffleEnabledChangeRequested(self.tokens.shuffle);
        let _ = smtc.RemoveAutoRepeatModeChangeRequested(self.tokens.repeat);
        let _ = smtc.SetPlaybackStatus(MediaPlaybackStatus::Closed);
        let _ = smtc.DisplayUpdater().and_then(|updater| {
            updater.ClearAll()?;
            updater.Update()
        });
        let _ = smtc.SetIsEnabled(false);
    }
}

/// Keeps the multithreaded apartment alive, which the controls and their events live in.
struct Mta(CO_MTA_USAGE_COOKIE);

impl Mta {
    fn enter() -> windows::core::Result<Self> {
        // SAFETY: paired with the decrement on drop.
        unsafe { CoIncrementMTAUsage() }.map(Self)
    }
}

impl Drop for Mta {
    fn drop(&mut self) {
        // SAFETY: the cookie the increment returned.
        let _ = unsafe { CoDecrementMTAUsage(self.0) };
    }
}

fn display(
    smtc: &SystemMediaTransportControls,
    track: Option<&Track>,
) -> windows::core::Result<()> {
    let updater = smtc.DisplayUpdater()?;
    updater.ClearAll()?;
    if let Some(Track { info, cover, .. }) = track {
        updater.SetType(MediaPlaybackType::Music)?;
        let music = updater.MusicProperties()?;
        if let Some(title) = &info.title {
            music.SetTitle(&HSTRING::from(title))?;
        }
        if !info.artists.is_empty() {
            music.SetArtist(&HSTRING::from(info.artists.join(ui::strings::ARTIST_JOINER)))?;
        }
        if let Some(album) = &info.album {
            music.SetAlbumTitle(&HSTRING::from(album))?;
        }
        // Only a file can be read here; a cover given by URL is not shown.
        if let Some(Location::File(path)) = cover {
            match thumbnail(path) {
                Ok(thumbnail) => updater.SetThumbnail(&thumbnail)?,
                Err(err) => tracing::warn!(%err, "cannot pass the cover to SMTC"),
            }
        }
    }
    updater.Update()
}

/// The cover's bytes in memory. A reference to the file would have the shell open it later,
/// while the cover worker keeps its write handle open and deletes it on the next track.
fn thumbnail(path: &Path) -> anyhow::Result<RandomAccessStreamReference> {
    let bytes = std::fs::read(path)?;
    let stream = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&stream)?;
    writer.WriteBytes(&bytes)?;
    writer.StoreAsync()?.join()?;
    writer.DetachStream()?;
    stream.Seek(0)?;
    Ok(RandomAccessStreamReference::CreateFromStream(&stream)?)
}

/// Sent on changes only: Windows 11's flyout shows no timeline for any app, and other readers
/// extrapolate from the time of the last update.
fn timeline(
    snapshot: &Snapshot,
) -> windows::core::Result<SystemMediaTransportControlsTimelineProperties> {
    let timeline = SystemMediaTransportControlsTimelineProperties::new()?;
    let duration = snapshot.state.track.as_ref().and_then(|track| track.info.duration);
    if let Some(end) = duration {
        let at = snapshot.clock.at(Instant::now()).min(end);
        timeline.SetStartTime(span(Duration::ZERO))?;
        timeline.SetEndTime(span(end))?;
        timeline.SetPosition(span(at))?;
        if snapshot.state.can_seek {
            timeline.SetMinSeekTime(span(Duration::ZERO))?;
            timeline.SetMaxSeekTime(span(end))?;
        }
    }
    Ok(timeline)
}

fn span(at: Duration) -> TimeSpan {
    TimeSpan { Duration: (at.as_secs_f64() * TICKS_PER_SECOND) as i64 }
}

fn send(tx: &mpsc::Sender<AppEvent>, request: Request) {
    let _ = tx.send(AppEvent::Media(request));
}
