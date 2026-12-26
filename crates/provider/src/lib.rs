//! Provider interface shared by the app and out-of-tree providers.
pub mod catalog;
pub mod settings;

use std::collections::HashMap;
use std::error::Error as StdError;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// The providers available this run, by id.
pub type Providers = HashMap<&'static str, Arc<dyn Provider>>;
pub type Profiles = HashMap<&'static str, Profile>;

pub fn profiles(providers: &Providers) -> Profiles {
    providers.iter().map(|(&id, p)| (id, Profile(p.clone()))).collect()
}

/// Capabilities and live account state visible to a client that delegates requests.
#[derive(Clone)]
pub struct Profile(Arc<dyn Provider>);

impl Profile {
    pub fn id(&self) -> &'static str {
        self.0.id()
    }
    pub fn name(&self) -> &'static str {
        self.0.name()
    }
    pub fn has_library(&self) -> bool {
        self.0.library().is_some()
    }
    pub fn can_browse(&self) -> bool {
        self.0.browse().is_some()
    }
    pub fn search_kinds(&self) -> &[SearchKind] {
        self.0.search().map_or(&[], Search::kinds)
    }
    pub fn personalization_hint(&self) -> Option<&'static str> {
        self.0.stations()?.personalization_hint()
    }
    pub fn supports_auth(&self) -> bool {
        self.0.auth().is_some()
    }
    pub fn account(&self) -> Option<Account> {
        Some(self.0.auth()?.account())
    }
    pub fn account_epoch(&self) -> u64 {
        self.0.account_epoch()
    }
}

/// Their names as the UI shows them, by id.
pub type ProviderNames = HashMap<&'static str, &'static str>;

pub fn provider_name(providers: &Providers, id: &str) -> Option<&'static str> {
    providers.get(id).map(|p| p.name())
}

pub fn provider_names(providers: &Providers) -> ProviderNames {
    providers.iter().map(|(&id, provider)| (id, provider.name())).collect()
}

/// Boxed so that `Provider` stays usable as a trait object.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, PartialEq, Eq)]
pub enum AudioReuse {
    None,
    /// Overlapping requests can share a download until the last listener releases it.
    Temporary,
    /// Also reuse complete copies, in descending order of acceptable quality keys.
    Disk(Vec<String>),
}

/// An audio source provider; optional capabilities are separate traits.
pub trait Provider: Send + Sync {
    /// Stable identity, stored in track refs; never shown to users.
    fn id(&self) -> &'static str;

    /// What the UI calls this provider wherever it names a track's source, in the UI's
    /// language (Simplified Chinese).
    fn name(&self) -> &'static str;

    fn audio_reuse(&self, _track_id: &str) -> AudioReuse {
        AudioReuse::None
    }

    fn can_reload(&self, _track_id: &str) -> bool {
        false
    }

    fn artwork(&self) -> Option<&dyn Artwork> {
        None
    }

    fn lyrics(&self) -> Option<&dyn Lyrics> {
        None
    }

    fn lyrics_search(&self) -> Option<&dyn LyricsSearch> {
        None
    }

    fn library(&self) -> Option<&dyn Library> {
        None
    }

    fn browse(&self) -> Option<&dyn Browse> {
        None
    }

    fn stations(&self) -> Option<&dyn Stations> {
        None
    }

    fn auth(&self) -> Option<&dyn Auth> {
        None
    }

    fn account_epoch(&self) -> u64 {
        self.auth().map_or(0, Auth::epoch)
    }

    fn search(&self) -> Option<&dyn Search> {
        None
    }

    /// Resolves a track on demand; results may expire (e.g. signed URLs).
    fn resolve<'a>(&'a self, track_id: &'a str) -> BoxFuture<'a, Result<Playback, Error>>;
}

/// Only an invalidation committed by this request belongs to the resulting epoch.
pub fn response_epoch<T>(requested: u64, result: &Result<T, Error>) -> u64 {
    match result {
        Err(Error::Expired(epoch)) => *epoch,
        _ => requested,
    }
}

/// A request can finish after sign-out even when the caller drops its view.
pub async fn for_account<T>(
    provider: &dyn Provider,
    request: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    let epoch = provider.account_epoch();
    let result = request.await;
    if response_epoch(epoch, &result) == provider.account_epoch() {
        result
    } else {
        Err(Error::Other("account changed".into()))
    }
}

pub trait Artwork: Send + Sync {
    fn disk_reuse(&self, _track_id: &str) -> bool {
        false
    }

    /// Whether `get` answers with an address anyone can load, so that it may be handed to
    /// other services.
    fn public(&self, _track_id: &str) -> bool {
        false
    }

    /// `None` when the track has no artwork; `Err` when it may have some that cannot be read.
    fn get<'a>(
        &'a self,
        track_id: &'a str,
        pixels: u32,
    ) -> BoxFuture<'a, Result<Option<ArtworkSource>, Error>>;
}

#[derive(Debug)]
pub enum ArtworkSource {
    /// Encoded image in its original format.
    Bytes(Vec<u8>),
    Url(String),
}

#[derive(Clone, Copy)]
pub struct LyricAccess {
    pub network: bool,
    /// Automatic answers, including misses, can be stored by request key.
    pub cache: bool,
}

impl LyricAccess {
    pub fn allowed(self, online: bool) -> bool {
        online || !self.network
    }
}

pub trait Lyrics: Send + Sync {
    fn access(&self) -> LyricAccess;

    fn get<'a>(&'a self, track_id: &'a str) -> BoxFuture<'a, Result<LyricAnswer, Error>>;
}

#[derive(Clone, Debug)]
pub enum LyricAnswer {
    Instrumental,
    /// In preference order. An empty list is a successful miss.
    Documents(Vec<LyricDocument>),
}

/// Byte limit per UTF-8 lyric text, including its tags: it bounds what any source, a
/// network answer included, can hand the parser.
pub const MAX_LYRIC_DOCUMENT: usize = 1024 * 1024;

/// Where lyrics that come with a track are kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LyricOrigin {
    /// A lyric file beside the audio file.
    Sidecar,
    /// The audio file's tags.
    Embedded,
}

#[derive(Clone, Debug, Default)]
pub struct LyricDocument {
    pub id: String,
    /// None where the source has a single place to keep them.
    pub origin: Option<LyricOrigin>,
    pub info: TrackInfo,
    pub original: String,
    pub translation: Option<String>,
    /// For documents timed against a larger input containing this track.
    pub segment: Option<Segment>,
}

pub trait LyricsSearch: Send + Sync {
    /// Network access covers metadata lookup, manual search and fetching a candidate.
    fn access(&self) -> LyricAccess;

    fn lookup<'a>(
        &'a self,
        info: &'a TrackInfo,
    ) -> BoxFuture<'a, Result<Vec<LyricCandidate>, Error>>;
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<LyricCandidate>, Error>>;
    fn fetch<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<LyricAnswer, Error>>;
}

#[derive(Clone, Debug)]
pub struct LyricCandidate {
    pub id: String,
    pub info: TrackInfo,
    /// The source chose this result for the supplied track.
    pub matched: bool,
    /// None requires a separate fetch by id.
    pub inline: Option<LyricAnswer>,
}

/// External reference to a track: `(provider_id, track_id)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TrackRef {
    pub provider: String,
    pub id: String,
}

/// What a track of another provider looked like when it was referenced.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackInfo {
    pub title: Option<String>,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration: Option<Duration>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchTrack {
    /// Listing-time hint only. Rights can change before resolve.
    pub playable: bool,
    pub track: TrackRef,
    pub info: Option<TrackInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKind {
    Tracks,
    Albums,
    Artists,
    Playlists,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Collection {
    Custom(String),
    Album(String),
    ArtistHotTracks(String),
    Playlist(String),
}

#[derive(Debug)]
pub enum SearchItems {
    Tracks(Vec<SearchTrack>),
    Albums(Vec<Album>),
    Artists(Vec<Artist>),
    Playlists(Vec<Playlist>),
}

impl SearchItems {
    pub fn kind(&self) -> SearchKind {
        match self {
            Self::Tracks(_) => SearchKind::Tracks,
            Self::Albums(_) => SearchKind::Albums,
            Self::Artists(_) => SearchKind::Artists,
            Self::Playlists(_) => SearchKind::Playlists,
        }
    }
}

#[derive(Debug)]
pub struct Album {
    pub id: String,
    pub name: String,
    pub artists: Vec<String>,
}

#[derive(Debug)]
pub struct Artist {
    pub id: String,
    pub name: String,
}

#[derive(Debug)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub creator: String,
    pub track_count: usize,
}

#[derive(Debug)]
pub struct SearchPage {
    pub items: SearchItems,
    /// Hits of this kind in all, for display.
    pub total: usize,
    /// Alone says whether to go on: a page can come short before the end.
    pub more: bool,
}

pub trait Search: Send + Sync {
    /// The kinds accepted by `page`, in any order.
    fn kinds(&self) -> &[SearchKind];

    /// One kind in platform order. The next offset advances by the number returned.
    /// Even an empty page must carry the requested kind.
    fn page<'a>(
        &'a self,
        query: &'a str,
        kind: SearchKind,
        offset: usize,
        limit: usize,
    ) -> BoxFuture<'a, Result<SearchPage, Error>>;

    /// What the provider offers of `list`, which can be a selection: an artist's hot tracks.
    fn tracks<'a>(&'a self, list: &'a Collection)
    -> BoxFuture<'a, Result<Vec<SearchTrack>, Error>>;
}

#[derive(Clone, Debug)]
pub struct SavedCollection {
    pub collection: Collection,
    pub name: String,
    pub count: Option<usize>,
    pub liked: bool,
}

pub trait Library: Send + Sync {
    fn collections(&self) -> BoxFuture<'_, Result<Vec<SavedCollection>, Error>>;
    fn tracks<'a>(&'a self, list: &'a Collection)
    -> BoxFuture<'a, Result<Vec<SearchTrack>, Error>>;
}

#[derive(Debug)]
pub struct Section {
    pub title: String,
    /// Opaque first page token. Sections load and retry independently.
    pub page: String,
}

#[derive(Debug)]
pub struct Link {
    pub name: String,
    pub id: String,
}

#[derive(Debug)]
pub enum Content {
    Tracks(Vec<SearchTrack>),
    Albums(Vec<Album>),
    Playlists(Vec<Playlist>),
    Stations(Vec<Link>),
    Links(Vec<Link>),
}

#[derive(Debug)]
pub struct SectionPage {
    pub items: Content,
    pub next: Option<String>,
    pub total: Option<usize>,
}

pub trait Browse: Send + Sync {
    /// None selects the root.
    fn sections<'a>(&'a self, page: Option<&'a str>) -> BoxFuture<'a, Result<Vec<Section>, Error>>;
    fn section<'a>(&'a self, page: &'a str) -> BoxFuture<'a, Result<SectionPage, Error>>;
    fn tracks<'a>(&'a self, list: &'a Collection)
    -> BoxFuture<'a, Result<Vec<SearchTrack>, Error>>;
}

pub trait Stations: Send + Sync {
    fn personalization_hint(&self) -> Option<&'static str> {
        None
    }

    /// The last delivered track, including any unplayed tail restored with the queue.
    /// Stateful feeds may ignore the seed.
    fn batch<'a>(
        &'a self,
        id: &'a str,
        seed: Option<&'a TrackRef>,
    ) -> BoxFuture<'a, Result<Vec<SearchTrack>, Error>>;
}

#[derive(Clone, PartialEq, Eq)]
pub enum Account {
    SignedOut,
    SigningIn(Prompt),
    SignedIn(String),
}

#[derive(Clone, PartialEq, Eq)]
pub enum Prompt {
    Paste,
    /// Square matrix including the quiet zone, one row per vector.
    Qr {
        modules: Vec<Vec<bool>>,
        scanned: bool,
        paste: bool,
    },
    Waiting,
}

pub enum AuthAction {
    Start,
    Paste(String),
    Cancel,
    SignOut,
}

pub trait Auth: Send + Sync {
    /// Called once at registration. Providers serialize updates to their own file.
    /// Return I/O errors to the caller. Treat invalid credentials as signed out.
    fn restore(&self, file: Box<dyn Credentials>) -> std::io::Result<()>;
    fn account(&self) -> Account;
    /// Changes on every account boundary, even when signing back into the same account.
    /// Providers must also guard credential changes from late responses with this epoch.
    fn epoch(&self) -> u64;
    /// Start and cancellation update the visible state before returning the future.
    fn act(&self, action: AuthAction) -> BoxFuture<'static, Result<(), Error>>;
}

/// Opaque provider-owned bytes, accessed off the main thread.
pub trait Credentials: Send + Sync {
    fn read(&self) -> std::io::Result<Option<Vec<u8>>>;
    fn write(&self, bytes: &[u8]) -> std::io::Result<()>;
}

/// How a resolved track is played.
#[derive(Debug, Clone)]
pub enum Playback {
    /// Decoded and output by the engine.
    Engine(Source),
    /// Played by the platform's own client; only controlled and polled. Not implemented yet.
    Remote,
}

/// Transport (`input`) kept apart from properties of the track itself.
#[derive(Debug, Clone)]
pub struct Source {
    pub input: Input,
    /// Part of the input to play, e.g. a CUE virtual track; `None` plays all of it.
    pub segment: Option<Segment>,
    pub gain: ReplayGain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub start: Duration,
    /// `None` runs to the end of the input, whose length may be known only roughly.
    pub end: Option<Duration>,
}

#[derive(Debug, Clone)]
pub enum Input {
    File(PathBuf),
    Http(HttpInput),
}

#[derive(Debug, Clone)]
pub struct HttpInput {
    pub url: String,
    /// Sent on when a redirect leads to another host, except the standard credential headers, so
    /// nothing else here may be secret.
    pub headers: Vec<(String, String)>,
    /// File extension hint for format probing, e.g. `flac`.
    pub format: Option<String>,
    /// Total size in bytes when known ahead.
    pub size: Option<u64>,
    /// Opaque quality level, matched against the provider's acceptable cache keys.
    pub quality_key: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ReplayGain {
    pub track: Option<Gain>,
    pub album: Option<Gain>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gain {
    /// Relative to the ReplayGain 2.0 reference, -18 LUFS; R128 gains (-23 LUFS) add 5 dB.
    pub db: f32,
    /// Linear sample peak; `None` disables peak limiting for this gain.
    pub peak: Option<f32>,
}

/// Measured stream properties, comparable across providers.
///
/// A lossy bitrate is the audio's bytes over its duration, an average over the whole stream.
/// A provider's quality tier is no such value: it bounds the bandwidth a platform grants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioQuality {
    Lossy { codec: Codec, bitrate_kbps: Option<u32> },
    Lossless { codec: Codec, bits: Option<u8>, sample_rate: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Codec {
    Mp1,
    Mp2,
    Mp3,
    Aac,
    Vorbis,
    Opus,
    Flac,
    Alac,
    Pcm,
    Ape,
    WavPack,
    Tta,
    Dsd,
    Wma,
    Musepack,
}

#[derive(Debug)]
pub enum Error {
    /// Epoch captured under the session lock when this request invalidated it.
    Expired(u64),
    SignInRequired,
    PersonalizationDisabled,
    /// The track cannot be played at all (e.g. no rights, file gone); skip it.
    Unplayable(String),
    /// Likely to succeed on retry (e.g. network failure, rate limit).
    Transient(Box<dyn StdError + Send + Sync>),
    Other(Box<dyn StdError + Send + Sync>),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PersonalizationDisabled => f.write_str("personalization disabled"),
            Self::SignInRequired | Self::Expired(_) => f.write_str("sign in required"),
            Self::Unplayable(reason) => write!(f, "unplayable: {reason}"),
            Self::Transient(err) => write!(f, "transient: {err}"),
            Self::Other(err) => err.fmt(f),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::PersonalizationDisabled
            | Self::SignInRequired
            | Self::Expired(_)
            | Self::Unplayable(_) => None,
            Self::Transient(err) | Self::Other(err) => Some(err.as_ref()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::task::{Context, Poll, Waker};

    use super::*;

    struct Mock;

    impl Lyrics for Mock {
        fn access(&self) -> LyricAccess {
            LyricAccess { network: true, cache: true }
        }

        fn get<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<LyricAnswer, Error>> {
            Box::pin(async { Ok(LyricAnswer::Documents(Vec::new())) })
        }
    }
    impl LyricsSearch for Mock {
        fn access(&self) -> LyricAccess {
            LyricAccess { network: true, cache: true }
        }

        fn lookup<'a>(
            &'a self,
            _: &'a TrackInfo,
        ) -> BoxFuture<'a, Result<Vec<LyricCandidate>, Error>> {
            LyricsSearch::search(self, "")
        }
        fn search<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Vec<LyricCandidate>, Error>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn fetch<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<LyricAnswer, Error>> {
            Box::pin(async { Ok(LyricAnswer::Instrumental) })
        }
    }
    impl Provider for Mock {
        fn lyrics(&self) -> Option<&dyn Lyrics> {
            Some(self)
        }
        fn lyrics_search(&self) -> Option<&dyn LyricsSearch> {
            Some(self)
        }
        fn id(&self) -> &'static str {
            "mock"
        }

        fn name(&self) -> &'static str {
            "模拟"
        }

        fn resolve<'a>(&'a self, track_id: &'a str) -> BoxFuture<'a, Result<Playback, Error>> {
            Box::pin(async move {
                match track_id {
                    "gone" => Err(Error::Unplayable("removed".into())),
                    _ => Ok(Playback::Engine(Source {
                        input: Input::File(PathBuf::from(track_id)),
                        segment: None,
                        gain: ReplayGain::default(),
                    })),
                }
            })
        }
    }

    fn ready<T>(mut future: BoxFuture<'_, T>) -> T {
        match future.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("mock future pending"),
        }
    }

    #[test]
    fn resolves_through_trait_object() {
        let provider: &dyn Provider = &Mock;
        assert!(
            matches!(ready(provider.lyrics().unwrap().get("a")), Ok(LyricAnswer::Documents(d)) if d.is_empty())
        );
        assert!(matches!(
            ready(provider.lyrics_search().unwrap().fetch("a")),
            Ok(LyricAnswer::Instrumental)
        ));
        let Ok(Playback::Engine(source)) = ready(provider.resolve("a.flac")) else {
            panic!("expected engine playback");
        };
        assert!(matches!(source.input, Input::File(path) if path == Path::new("a.flac")));
        assert!(matches!(ready(provider.resolve("gone")), Err(Error::Unplayable(_))));
    }
}
