//! macOS Now Playing through the MediaPlayer framework, applied on the main thread.
//!
//! `MPRemoteCommandCenter` delivers commands on the main dispatch queue, which only runs with
//! the main run loop; the main loop runs it through [`NowPlaying::pump`].
//!
//! The app creates no `NSApplication`: that registers the process as a GUI app, and without an
//! AppKit event loop to answer quit Apple Events, quit and logout requests hang.
//!
//! Without it no autorelease pool on the main thread ever drains, so every call into
//! Objective-C here runs in a pool of its own.

use super::{Request, Snapshot, Status, Track};
use crate::{action::Playback, artwork::Location, event::AppEvent};
use block2::RcBlock;
use objc2::{
    AnyThread, MainThreadMarker,
    rc::{Retained, autoreleasepool},
    runtime::AnyObject,
};
use objc2_app_kit::NSImage;
use objc2_core_foundation::{CFRunLoop, CGSize, kCFRunLoopDefaultMode};
use objc2_foundation::{NSMutableDictionary, NSNumber, NSString};
use objc2_media_player::{
    MPChangePlaybackPositionCommandEvent, MPMediaItemArtwork, MPMediaItemPropertyAlbumTitle,
    MPMediaItemPropertyArtist, MPMediaItemPropertyArtwork, MPMediaItemPropertyPlaybackDuration,
    MPMediaItemPropertyTitle, MPNowPlayingInfoCenter, MPNowPlayingInfoPropertyElapsedPlaybackTime,
    MPNowPlayingInfoPropertyPlaybackRate, MPNowPlayingPlaybackState, MPRemoteCommand,
    MPRemoteCommandCenter, MPRemoteCommandEvent, MPRemoteCommandHandlerStatus,
};
use queue::ItemId;
use std::{
    path::{Path, PathBuf},
    ptr::NonNull,
    sync::{Arc, Mutex, mpsc::Sender},
    time::{Duration, Instant},
};

type Handler = RcBlock<dyn Fn(NonNull<MPRemoteCommandEvent>) -> MPRemoteCommandHandlerStatus>;

struct Command {
    command: Retained<MPRemoteCommand>,
    /// The opaque target `addTargetWithHandler:` returns, needed to remove the handler.
    target: Retained<AnyObject>,
}

struct Commands {
    play: Command,
    pause: Command,
    toggle: Command,
    next: Command,
    previous: Command,
    position: Command,
}

impl Commands {
    fn all(&self) -> [&Command; 6] {
        [&self.play, &self.pause, &self.toggle, &self.next, &self.previous, &self.position]
    }
}

#[derive(Clone, Copy)]
struct PublishedItem {
    id: ItemId,
    duration: Option<Duration>,
}

pub struct NowPlaying {
    center: Retained<MPNowPlayingInfoCenter>,
    commands: Commands,
    /// Keep the slider's range and item together across track changes. MediaPlayer does
    /// not promise the thread it calls handlers on.
    item: Arc<Mutex<Option<PublishedItem>>>,
    /// The artwork of the last published cover file, reused while the cover stays.
    artwork: Option<(PathBuf, Retained<MPMediaItemArtwork>)>,
    _main: MainThreadMarker,
}

impl NowPlaying {
    /// `None` off the main thread, whose run loop the commands arrive on.
    pub fn start(tx: Sender<AppEvent>) -> Option<Self> {
        let Some(main) = MainThreadMarker::new() else {
            tracing::warn!("Now Playing needs the main thread");
            return None;
        };
        let item = Arc::new(Mutex::new(None));
        autoreleasepool(|_| {
            // SAFETY: MediaPlayer's shared object.
            let shared = unsafe { MPRemoteCommandCenter::sharedCommandCenter() };
            let control = |command: Retained<MPRemoteCommand>, action: Playback| {
                let tx = tx.clone();
                let handler = RcBlock::new(move |_| send(&tx, Request::Control(action)));
                // SAFETY: the handler returns a status value.
                unsafe { add(command, handler) }
            };
            let position = {
                let (tx, item) = (tx.clone(), Arc::clone(&item));
                let handler = RcBlock::new(move |event: NonNull<MPRemoteCommandEvent>| {
                    // SAFETY: MediaPlayer passes an event that lives for the call.
                    let event = unsafe { event.as_ref() };
                    let Some(event) = event.downcast_ref::<MPChangePlaybackPositionCommandEvent>()
                    else {
                        return MPRemoteCommandHandlerStatus::CommandFailed;
                    };
                    let current = *item.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(PublishedItem { id, duration }) = current else {
                        return MPRemoteCommandHandlerStatus::NoActionableNowPlayingItem;
                    };
                    // SAFETY: a plain getter.
                    let secs = unsafe { event.positionTime() };
                    match seek_position(secs, duration) {
                        Some(to) => send(&tx, Request::SeekTo(id, to)),
                        None => MPRemoteCommandHandlerStatus::CommandFailed,
                    }
                });
                // SAFETY: a getter of the shared object; the handler returns a status value.
                unsafe {
                    add(Retained::into_super(shared.changePlaybackPositionCommand()), handler)
                }
            };
            // SAFETY: getters of MediaPlayer's shared objects.
            let (commands, center) = unsafe {
                let commands = Commands {
                    play: control(shared.playCommand(), Playback::Play),
                    pause: control(shared.pauseCommand(), Playback::Pause),
                    toggle: control(shared.togglePlayPauseCommand(), Playback::PlayPause),
                    next: control(shared.nextTrackCommand(), Playback::Next),
                    previous: control(shared.previousTrackCommand(), Playback::Previous),
                    position,
                };
                (commands, MPNowPlayingInfoCenter::defaultCenter())
            };
            Some(Self { center, commands, item, artwork: None, _main: main })
        })
    }

    pub fn publish(&mut self, snapshot: &Snapshot) {
        let state = &snapshot.state;
        *self.item.lock().unwrap_or_else(|e| e.into_inner()) = state
            .track
            .as_ref()
            .map(|track| PublishedItem { id: track.item, duration: track.info.duration });
        let artwork = match state.track.as_ref().and_then(|track| track.cover.as_ref()) {
            Some(Location::File(path)) => self.artwork(path),
            _ => {
                self.artwork = None;
                None
            }
        };
        let enabled = [
            (&self.commands.play, state.can_play),
            (&self.commands.pause, state.can_pause),
            (&self.commands.toggle, state.can_play || state.can_pause),
            (&self.commands.next, state.can_next),
            (&self.commands.previous, state.can_previous),
            (&self.commands.position, state.can_seek),
        ];
        let playback = match state.status {
            Status::Stopped => MPNowPlayingPlaybackState::Stopped,
            Status::Paused => MPNowPlayingPlaybackState::Paused,
            Status::Playing => MPNowPlayingPlaybackState::Playing,
        };
        autoreleasepool(|_| {
            let info = state.track.as_ref().map(|track| info(snapshot, track, artwork.as_deref()));
            // SAFETY: plain setters of MediaPlayer's shared objects, called on the main thread.
            unsafe {
                for (command, on) in enabled {
                    command.command.setEnabled(on);
                }
                self.center.setNowPlayingInfo(info.as_deref().map(|info| &**info));
                self.center.setPlaybackState(playback);
            }
        });
    }

    /// Only a file can be read later from another thread; a cover given by URL is not shown.
    fn artwork(&mut self, path: &Path) -> Option<Retained<MPMediaItemArtwork>> {
        if self.artwork.as_ref().is_none_or(|(shown, _)| shown != path) {
            self.artwork = None;
            // Reads only the header; the image is decoded when MediaPlayer asks for it.
            let (width, height) = image::image_dimensions(path)
                .inspect_err(|err| tracing::warn!(%err, "cannot read exported cover"))
                .ok()?;
            let file = NSString::from_str(&path.to_string_lossy());
            // MediaPlayer calls this off the main thread [measured], so decoding stays off it.
            // The file is gone once the next cover replaces it: an empty image then.
            let request = RcBlock::new(move |_: CGSize| -> NonNull<NSImage> {
                let image =
                    NSImage::initWithContentsOfFile(NSImage::alloc(), &file).unwrap_or_default();
                NonNull::new(Retained::autorelease_return(image)).expect("retained image")
            });
            let bounds = CGSize { width: f64::from(width), height: f64::from(height) };
            // SAFETY: the handler returns a valid image, autoreleased for the caller.
            let artwork = unsafe {
                MPMediaItemArtwork::initWithBoundsSize_requestHandler(
                    MPMediaItemArtwork::alloc(),
                    bounds,
                    &request,
                )
            };
            self.artwork = Some((path.to_owned(), artwork));
        }
        self.artwork.as_ref().map(|(_, artwork)| artwork.clone())
    }

    /// Runs what the main run loop has pending, without waiting.
    pub fn pump(&self) {
        autoreleasepool(|_| {
            // SAFETY: a constant CoreFoundation exports.
            let mode = unsafe { kCFRunLoopDefaultMode };
            CFRunLoop::run_in_mode(mode, 0.0, false);
        });
    }
}

impl Drop for NowPlaying {
    fn drop(&mut self) {
        // SAFETY: removes the targets this backend added; clears what it published.
        autoreleasepool(|_| unsafe {
            for command in self.commands.all() {
                command.command.removeTarget(Some(&command.target));
                command.command.setEnabled(false);
            }
            self.center.setNowPlayingInfo(None);
            self.center.setPlaybackState(MPNowPlayingPlaybackState::Stopped);
        });
    }
}

fn seek_position(secs: f64, duration: Option<Duration>) -> Option<Duration> {
    if secs < 0.0 {
        return Some(Duration::ZERO);
    }
    let to = Duration::try_from_secs_f64(secs).ok()?;
    // Even a nanosecond past the slider's end would make the app discard the seek.
    Some(to.min(duration.unwrap_or(Duration::MAX)))
}

fn info(
    snapshot: &Snapshot,
    Track { info, .. }: &Track,
    artwork: Option<&MPMediaItemArtwork>,
) -> Retained<NSMutableDictionary<NSString, AnyObject>> {
    let fields = NSMutableDictionary::<NSString, AnyObject>::new();
    let text = |key: &NSString, value: &str| fields.insert(key, &NSString::from_str(value));
    let number = |key: &NSString, value: f64| fields.insert(key, &NSNumber::new_f64(value));
    // Control Center extrapolates the position from the elapsed time and the rate; without
    // the rate it stands still between updates.
    let rate = if snapshot.clock.runs { 1.0 } else { 0.0 };
    let elapsed = snapshot.clock.at(Instant::now()).as_secs_f64();
    // SAFETY: the keys are constant strings MediaPlayer exports.
    unsafe {
        if let Some(title) = &info.title {
            text(MPMediaItemPropertyTitle, title);
        }
        if !info.artists.is_empty() {
            text(MPMediaItemPropertyArtist, &info.artists.join(ui::strings::ARTIST_JOINER));
        }
        if let Some(album) = &info.album {
            text(MPMediaItemPropertyAlbumTitle, album);
        }
        if let Some(duration) = info.duration {
            number(MPMediaItemPropertyPlaybackDuration, duration.as_secs_f64());
        }
        number(MPNowPlayingInfoPropertyElapsedPlaybackTime, elapsed);
        number(MPNowPlayingInfoPropertyPlaybackRate, rate);
        if let Some(artwork) = artwork {
            fields.insert(MPMediaItemPropertyArtwork, artwork);
        }
    }
    fields
}

/// # Safety
///
/// `handler` must return a status value.
unsafe fn add(command: Retained<MPRemoteCommand>, handler: Handler) -> Command {
    // SAFETY: per the caller.
    let target = unsafe { command.addTargetWithHandler(&handler) };
    Command { command, target }
}

fn send(tx: &Sender<AppEvent>, request: Request) -> MPRemoteCommandHandlerStatus {
    match tx.send(AppEvent::Media(request)) {
        Ok(()) => MPRemoteCommandHandlerStatus::Success,
        Err(_) => MPRemoteCommandHandlerStatus::CommandFailed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_seeks_stay_within_the_published_range() {
        let end = Duration::from_millis(123_456);
        assert_eq!(seek_position(123.456_000_001, Some(end)), Some(end));
        assert_eq!(seek_position(7.5, Some(end)), Some(Duration::from_millis(7500)));
        assert_eq!(seek_position(-0.1, Some(end)), Some(Duration::ZERO));
        assert_eq!(seek_position(7.5, None), Some(Duration::from_millis(7500)));
        assert_eq!(seek_position(f64::NAN, Some(end)), None);
    }
}
