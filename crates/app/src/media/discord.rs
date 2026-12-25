//! What plays, shown on the user's Discord profile through the client on this machine.

mod ipc;

use super::{Clock, Snapshot, Status, Track};
use crate::consts::{APP_NAME, DISCORD_APP_ID};
use ipc::Client;
use provider::{ArtworkSource, Providers, TrackRef};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    runtime::Handle,
    sync::watch,
    task::JoinSet,
    time::{Instant, sleep_until, timeout},
};

/// Wait before looking for a client again.
const RETRY: Duration = Duration::from_secs(15);
/// Shortest time between two updates; the latest state waits out the rest. Discord documents no
/// limit; quick skipping at this pace was not refused.
const UPDATE_GAP: Duration = Duration::from_secs(4);
/// An activity waits this long for its cover, then shows the app's icon.
const COVER_WAIT: Duration = Duration::from_secs(3);
/// Edge of the requested cover.
const COVER_PIXELS: u32 = 512;
/// Seconds a start may move without an update: whole seconds round either way.
const START_TOLERANCE: u64 = 1;
/// Text limits in UTF-16 units. Discord refuses an activity outside them.
const TEXT_MIN: usize = 2;
const TEXT_MAX: usize = 127;

/// `type` of an activity shown as "Listening to".
const LISTENING: u8 = 2;
/// `status_display_type` that puts `details`, the title, in the member list.
const SHOW_DETAILS: u8 = 2;

/// `None` while the user has the presence off.
type Shown = Option<Arc<Snapshot>>;

pub struct Discord {
    /// Dropped to end the task.
    feed: Option<watch::Sender<Shown>>,
    /// Never sent on; disconnects when the task ends.
    done: mpsc::Receiver<()>,
}

impl Discord {
    pub fn start(providers: Providers, runtime: &Handle) -> Self {
        Self::spawn(ipc::endpoints(), UPDATE_GAP, providers, runtime)
    }

    fn spawn(endpoints: Vec<PathBuf>, gap: Duration, providers: Providers, on: &Handle) -> Self {
        let (feed, shown) = watch::channel(None);
        let (alive, done) = mpsc::channel();
        on.spawn(async move {
            let _alive = alive;
            Presence::new(endpoints, gap, providers).run(shown).await;
        });
        Self { feed: Some(feed), done }
    }

    pub fn publish(&self, shown: Shown) {
        if let Some(feed) = &self.feed {
            feed.send_replace(shown);
        }
    }

    /// Asks the task to clear the activity and end.
    pub fn stop(&mut self) {
        self.feed = None;
    }

    pub fn finish(mut self, deadline: std::time::Instant) {
        self.stop();
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if let Err(RecvTimeoutError::Timeout) = self.done.recv_timeout(left) {
            tracing::warn!("Discord presence did not stop in time");
        }
    }
}

#[derive(Clone, Debug)]
struct Activity {
    title: Option<String>,
    artists: String,
    album: Option<String>,
    cover: Option<String>,
    /// Seconds since the epoch at which the track would have started to be here now.
    start: u64,
    /// Seconds.
    duration: Option<u64>,
}

impl Activity {
    fn new(track: &Track, clock: &Clock, cover: Option<String>) -> Self {
        let position = clock.at(std::time::Instant::now());
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        // Everyone can read the profile, and a file name can reveal personal information.
        let title = track.info.title.as_deref().filter(|_| !track.title_from_file);
        Self {
            title: title.and_then(text),
            artists: track.info.artists.join(", "),
            album: track.info.album.as_deref().and_then(text),
            cover,
            start: now.saturating_sub(position).as_secs(),
            duration: track.info.duration.map(|length| length.as_secs()),
        }
    }

    /// Whether both read the same on the profile.
    fn matches(&self, other: &Self) -> bool {
        self.start.abs_diff(other.start) <= START_TOLERANCE
            && (&self.title, &self.artists, &self.album, &self.cover, self.duration)
                == (&other.title, &other.artists, &other.album, &other.cover, other.duration)
    }

    fn json(&self) -> Value {
        // Clients take seconds here, though Discord's table of the fields says milliseconds.
        let mut timestamps = json!({ "start": self.start });
        if let Some(duration) = self.duration {
            timestamps["end"] = json!(self.start + duration);
        }
        // The key of the icon uploaded to the Discord application is the app's name.
        let mut assets = json!({ "large_image": self.cover.as_deref().unwrap_or(APP_NAME) });
        if let Some(album) = &self.album {
            assets["large_text"] = json!(album);
        }
        let mut activity = json!({
            "type": LISTENING,
            "status_display_type": SHOW_DETAILS,
            "timestamps": timestamps,
            "assets": assets,
        });
        if let Some(title) = &self.title {
            activity["details"] = json!(title);
        }
        if let Some(artists) = text(&self.artists) {
            activity["state"] = json!(artists);
        }
        activity
    }
}

/// `value` within Discord's limits; `None` when blank.
fn text(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let mut units = 0;
    let mut text: String = value
        .chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= TEXT_MAX
        })
        .collect();
    while text.encode_utf16().count() < TEXT_MIN {
        text.push(' ');
    }
    Some(text)
}

/// The public address of the current track's cover.
#[derive(Default)]
struct Cover {
    track: Option<TrackRef>,
    url: Option<String>,
    /// The running lookup, aborted on drop.
    lookup: JoinSet<Option<String>>,
}

impl Cover {
    /// Looks up the cover of `track` unless that is done or under way.
    fn follow(&mut self, track: &TrackRef, providers: &Providers) {
        if self.track.as_ref() == Some(track) {
            return;
        }
        *self = Self { track: Some(track.clone()), ..Self::default() };
        let Some(provider) = providers.get(track.provider.as_str()).cloned() else { return };
        // Discord loads images by public address only. A local cover is neither uploaded nor
        // matched online, which could show a wrong one.
        if !provider.artwork().is_some_and(|art| art.public(&track.id)) {
            return;
        }
        let id = track.id.clone();
        self.lookup.spawn(async move {
            let request = provider.artwork()?.get(&id, COVER_PIXELS);
            match timeout(COVER_WAIT, provider::for_account(provider.as_ref(), request)).await {
                Ok(Ok(Some(ArtworkSource::Url(url)))) => Some(url),
                Ok(Ok(_)) => None,
                Ok(Err(err)) => {
                    tracing::debug!(%err, "no cover address for Discord");
                    None
                }
                Err(_) => {
                    tracing::debug!("cover address for Discord timed out");
                    None
                }
            }
        });
    }
}

/// What the profile should show.
enum Target {
    /// The user has the presence off.
    Off,
    /// Loading: what is shown stays until the outcome is known.
    Hold,
    Show(Option<Activity>),
}

struct Presence {
    endpoints: Vec<PathBuf>,
    gap: Duration,
    providers: Providers,
    client: Option<Client>,
    cover: Cover,
    /// The activity the client was last told, refused or not.
    sent: Option<Activity>,
    /// Whether the last command cleared the profile.
    cleared: bool,
    /// Earliest time of the next update, or of the next connection without a client.
    next: Instant,
}

impl Presence {
    fn new(endpoints: Vec<PathBuf>, gap: Duration, providers: Providers) -> Self {
        Self {
            endpoints,
            gap,
            providers,
            client: None,
            cover: Cover::default(),
            sent: None,
            cleared: false,
            next: Instant::now(),
        }
    }

    /// Runs until the sender is dropped.
    async fn run(mut self, mut shown: watch::Receiver<Shown>) {
        loop {
            let snapshot = shown.borrow_and_update().clone();
            let target = self.target(snapshot.as_deref());
            if matches!(target, Target::Off) {
                self.hang_up().await;
                self.next = Instant::now();
            }
            let pending = match &target {
                Target::Show(activity) => match (activity, &self.sent) {
                    (Some(new), Some(old)) => !new.matches(old),
                    (None, None) => false,
                    _ => true,
                },
                Target::Off | Target::Hold => false,
            };
            let looking_up = !self.cover.lookup.is_empty();
            // Without a client there is no activity to clear, only one to show.
            let due = pending && !(looking_up && matches!(target, Target::Show(Some(_))));
            let connected = self.client.is_some();
            tokio::select! {
                changed = shown.changed() => if changed.is_err() {
                    return self.hang_up().await;
                },
                Some(found) = self.cover.lookup.join_next(), if looking_up => {
                    self.cover.url = found.ok().flatten();
                }
                answer = async { self.client.as_mut().expect("connected").read().await },
                    if connected => self.answered(answer).await,
                () = sleep_until(self.next), if due => {
                    if connected {
                        let Target::Show(activity) = target else { unreachable!("due") };
                        self.send(activity).await;
                    } else {
                        // A change during the attempt starts it over with the new state.
                        tokio::select! {
                            changed = shown.changed() => if changed.is_err() { return },
                            client = Client::connect(&self.endpoints, DISCORD_APP_ID) => {
                                self.connected(client);
                            }
                        }
                    }
                }
            }
        }
    }

    fn target(&mut self, snapshot: Option<&Snapshot>) -> Target {
        let Some(Snapshot { state, clock, .. }) = snapshot else { return Target::Off };
        let (Status::Playing, Some(track)) = (state.status, &state.track) else {
            return Target::Show(None);
        };
        // Nothing would use the address until there is a client.
        if self.client.is_some() {
            self.cover.follow(&track.source, &self.providers);
        }
        if !clock.runs {
            return Target::Hold;
        }
        Target::Show(Some(Activity::new(track, clock, self.cover.url.clone())))
    }

    fn connected(&mut self, client: std::io::Result<Client>) {
        match client {
            Ok(client) => {
                tracing::info!("connected to Discord");
                self.client = Some(client);
                self.next = Instant::now();
            }
            Err(err) => {
                tracing::debug!(%err, "Discord unavailable");
                self.next = Instant::now() + RETRY;
            }
        }
    }

    fn lost(&mut self, err: &std::io::Error) {
        tracing::info!(%err, "disconnected from Discord");
        self.client = None;
        self.sent = None;
        self.next = Instant::now() + RETRY;
    }

    async fn send(&mut self, activity: Option<Activity>) {
        let Some(client) = &mut self.client else { return };
        let payload = activity.as_ref().map_or(Value::Null, Activity::json);
        match client.set_activity(&payload).await {
            Ok(()) => {
                self.cleared = activity.is_none();
                self.sent = activity;
                self.next = Instant::now() + self.gap;
            }
            Err(err) => self.lost(&err),
        }
    }

    async fn answered(&mut self, answer: std::io::Result<Value>) {
        let answer = match answer {
            Ok(answer) => answer,
            Err(err) => return self.lost(&err),
        };
        if answer["evt"] != "ERROR" {
            return;
        }
        tracing::warn!(error = %answer["data"], "Discord refused an activity");
        let Some(client) = &mut self.client else { return };
        // A later command already replaces what an earlier one left on the profile.
        if !client.answers_last(&answer) {
            return;
        }
        // The previous track would stay on the profile; hanging up is the other way to end it.
        if std::mem::replace(&mut self.cleared, true) {
            self.lost(&std::io::Error::other("clearing the activity was refused"));
        } else if let Err(err) = client.set_activity(&Value::Null).await {
            self.lost(&err);
        }
    }

    async fn hang_up(&mut self) {
        self.sent = None;
        if let Some(client) = self.client.take() {
            client.close().await;
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
