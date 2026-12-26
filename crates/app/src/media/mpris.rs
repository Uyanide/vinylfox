//! MPRIS over the session bus, on the app's tokio runtime.

use super::{Request, Snapshot, Status, Track};
use crate::{
    action::Playback,
    artwork::Location,
    consts::APP_NAME,
    event::{AppEvent, QuitReason},
};
use queue::{ItemId, Repeat};
use std::{
    collections::HashMap,
    sync::{Arc, mpsc::Sender},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use zbus::{
    ObjectPath, Variant,
    connection::Builder,
    fdo,
    object_server::{Interface, SignalEmitter},
};

const PATH: &str = "/org/mpris/MediaPlayer2";
const RATE: f64 = 1.0;

/// Per process, as players on separate data directories share the session bus.
fn bus_name(instance: u32) -> String {
    format!("org.mpris.MediaPlayer2.{APP_NAME}.instance{instance}")
}

/// Paths under `/org/mpris` are reserved by the spec, so track ids live under the app's own.
fn track_path(item: ItemId) -> ObjectPath<'static> {
    let path = match item {
        ItemId::Source(source, id) => format!("/{APP_NAME}/track/source{source}/entry{}", id.0),
        ItemId::Stack(id) => format!("/{APP_NAME}/track/stack{id}"),
    };
    ObjectPath::try_from(path).expect("identifier and decimal path components")
}

fn micros(at: Duration) -> i64 {
    i64::try_from(at.as_micros()).unwrap_or(i64::MAX)
}

type Metadata = HashMap<&'static str, Variant<'static>>;

fn metadata(snapshot: &Snapshot) -> Metadata {
    let Some(Track { item, info, cover, .. }) = &snapshot.state.track else {
        return Metadata::new();
    };
    let mut fields = HashMap::from([("mpris:trackid", Variant::from(track_path(*item)))]);
    if let Some(duration) = info.duration {
        fields.insert("mpris:length", micros(duration).into());
    }
    if let Some(title) = &info.title {
        fields.insert("xesam:title", title.clone().into());
    }
    if let Some(album) = &info.album {
        fields.insert("xesam:album", album.clone().into());
    }
    if !info.artists.is_empty() {
        fields.insert("xesam:artist", info.artists.clone().into());
    }
    let url = match cover {
        Some(Location::File(path)) => url::Url::from_file_path(path).ok().map(String::from),
        None => None,
    };
    if let Some(url) = url {
        fields.insert("mpris:artUrl", url.into());
    }
    fields
}

fn playback_status(snapshot: &Snapshot) -> &'static str {
    match snapshot.state.status {
        Status::Stopped => "Stopped",
        Status::Paused => "Paused",
        Status::Playing => "Playing",
    }
}

fn loop_status(snapshot: &Snapshot) -> &'static str {
    match snapshot.state.repeat {
        Repeat::Off => "None",
        Repeat::All => "Playlist",
        Repeat::One => "Track",
    }
}

type Getter = fn(&Snapshot) -> Variant<'static>;

/// Player properties that follow playback. The getters read the same functions, so what is
/// signalled is what a read returns.
const FOLLOWED: [(&str, Getter); 10] = [
    ("PlaybackStatus", |s| playback_status(s).into()),
    ("Metadata", |s| metadata(s).into()),
    ("LoopStatus", |s| loop_status(s).into()),
    ("Shuffle", |s| s.state.shuffle.into()),
    ("Volume", |s| f64::from(s.state.volume).into()),
    ("CanGoNext", |s| s.state.can_next.into()),
    ("CanGoPrevious", |s| s.state.can_previous.into()),
    ("CanSeek", |s| s.state.can_seek.into()),
    ("CanPlay", |s| s.state.can_play.into()),
    ("CanPause", |s| s.state.can_pause.into()),
];

struct Root(Sender<AppEvent>);

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {}

    fn quit(&self) {
        let _ = self.0.send(AppEvent::Quit(QuitReason::MediaControls));
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_quit(&self) -> bool {
        true
    }

    /// A terminal cannot be raised portably.
    #[zbus(property(emits_changed_signal = "const"))]
    fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn identity(&self) -> &'static str {
        APP_NAME
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Player {
    tx: Sender<AppEvent>,
    current: Arc<Snapshot>,
}

impl Player {
    fn request(&self, request: Request) {
        let _ = self.tx.send(AppEvent::Media(request));
    }

    fn control(&self, action: Playback) {
        self.request(Request::Control(action));
    }

    async fn publish(
        &mut self,
        emitter: &SignalEmitter<'_>,
        new: Arc<Snapshot>,
    ) -> zbus::Result<()> {
        let old = std::mem::replace(&mut self.current, new);
        let changed: HashMap<_, _> = FOLLOWED
            .iter()
            .filter_map(|(name, get)| {
                let value = get(&self.current);
                (value != get(&old)).then_some((*name, value))
            })
            .collect();
        if !changed.is_empty() {
            fdo::Properties::properties_changed(emitter, Self::name(), changed, Default::default())
                .await?;
        }
        // While a track loads it shows as playing with its clock standing, and clients extrapolate
        // past it: the rate cannot be 0, the spec saves that for pausing.
        let started =
            old.state.status == Status::Playing && !old.clock.runs && self.current.clock.runs;
        if (self.current.jumps != old.jumps || started) && self.current.item() == old.item() {
            Self::seeked(emitter, micros(self.current.clock.position())).await?;
        }
        Ok(())
    }
}

// Setters only queue a request; the snapshot the main loop publishes afterwards signals the
// result.
//
// zbus echoes the unchanged value right after a setter: the request is not applied yet.
#[zbus::interface(name = "org.mpris.MediaPlayer2.Player", spawn = false)]
impl Player {
    fn next(&self) {
        self.control(Playback::Next);
    }

    fn previous(&self) {
        self.control(Playback::Previous);
    }

    fn pause(&self) {
        self.control(Playback::Pause);
    }

    fn play_pause(&self) {
        self.control(Playback::PlayPause);
    }

    fn stop(&self) {
        self.control(Playback::Stop);
    }

    fn play(&self) {
        self.control(Playback::Play);
    }

    fn seek(&self, offset: i64) {
        let by = Duration::from_micros(offset.unsigned_abs());
        self.request(Request::SeekBy { by, backward: offset < 0 });
    }

    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        if let Some(item) = self.current.item()
            && track_path(item) == track_id
            && let Ok(us) = u64::try_from(position)
        {
            self.request(Request::SeekTo(item, Duration::from_micros(us)));
        }
    }

    fn open_uri(&self, _uri: String) -> fdo::Result<()> {
        Err(fdo::Error::NotSupported("OpenUri".into()))
    }

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> &'static str {
        playback_status(&self.current)
    }

    #[zbus(property)]
    fn loop_status(&self) -> &'static str {
        loop_status(&self.current)
    }

    #[zbus(property)]
    fn set_loop_status(&self, value: &str) -> fdo::Result<()> {
        let repeat = match value {
            "None" => Repeat::Off,
            "Playlist" => Repeat::All,
            "Track" => Repeat::One,
            _ => return Err(fdo::Error::InvalidArgs(value.into())),
        };
        self.control(Playback::SetRepeat(repeat));
        Ok(())
    }

    #[zbus(property)]
    fn shuffle(&self) -> bool {
        self.current.state.shuffle
    }

    #[zbus(property)]
    fn set_shuffle(&self, value: bool) {
        self.control(Playback::SetShuffle(value));
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.current.state.volume.into()
    }

    #[zbus(property)]
    fn set_volume(&self, value: f64) {
        self.control(Playback::SetVolume(value as f32));
    }

    #[zbus(property)]
    fn metadata(&self) -> Metadata {
        metadata(&self.current)
    }

    /// Read on demand; the spec has clients extrapolate it and rely on `Seeked` for jumps.
    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        micros(self.current.clock.at(Instant::now()))
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn rate(&self) -> f64 {
        RATE
    }

    /// The spec defines rate 0 as pause; other rates are not supported.
    #[zbus(property)]
    fn set_rate(&self, value: f64) -> fdo::Result<()> {
        if value == 0.0 {
            self.pause();
        } else if value != RATE {
            return Err(fdo::Error::NotSupported("Rate".into()));
        }
        Ok(())
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn minimum_rate(&self) -> f64 {
        RATE
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn maximum_rate(&self) -> f64 {
        RATE
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.current.state.can_next
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.current.state.can_previous
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.current.state.can_play
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.current.state.can_pause
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.current.state.can_seek
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }
}

pub(super) async fn serve(
    instance: u32,
    tx: Sender<AppEvent>,
    mut updates: watch::Receiver<Arc<Snapshot>>,
) -> zbus::Result<()> {
    let current = updates.borrow_and_update().clone();
    let bus = Builder::session()
        .serve_at(PATH, Root(tx.clone()))
        .serve_at(PATH, Player { tx, current })
        .name(bus_name(instance))
        .build()
        .await?;
    let player = bus.object_server().interface::<_, Player>(PATH).await?;
    while updates.changed().await.is_ok() {
        let new = updates.borrow_and_update().clone();
        player.get_mut().await.publish(player.signal_emitter(), new).await?;
    }
    Ok(())
}
