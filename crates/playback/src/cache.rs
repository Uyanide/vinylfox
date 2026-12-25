//! Shared disk budget for remote audio and artwork.
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, SystemTime};

use engine::{
    Prepared,
    download::{Download, Monitor},
};
use provider::{Error, Gain, Input, Playback, Provider, ReplayGain, Segment, Source, TrackRef};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::{Builder, NamedTempFile};
use tokio::sync::Notify;

const STALE: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_ARTWORK: usize = 16 * 1024 * 1024;

// Three encoded components, separators and a generation fit a 255-byte filename.
const INLINE_KEY_BYTES: usize = 32;

struct Temporary {
    file: NamedTempFile,
    meta: Metadata,
}

// The owner holds the slot from lookup through publication. A cancelled download releases
// the waiter to resolve afresh. An oversized file lives only across consecutive plays.
type Slot = tokio::sync::Mutex<Option<Arc<Temporary>>>;

#[derive(Clone)]
pub struct Cache {
    dir: PathBuf,
    cap: u64,
    client: Client,
    maintenance: Arc<Mutex<()>>,
    slots: Arc<Mutex<HashMap<TrackRef, Weak<Slot>>>>,
}

#[derive(Default)]
pub(crate) struct Resolution {
    pub stream: Monitor,
    refresh_error: Arc<Mutex<Option<Error>>>,
    pub reload: bool,
    pub epoch: u64,
    cancelled: Notify,
    slot: OnceLock<Arc<Slot>>,
    hit: OnceLock<PathBuf>,
}

impl Resolution {
    pub fn new(reload: bool, epoch: u64) -> Self {
        Self { reload, epoch, ..Self::default() }
    }

    pub fn failure(&self, error: engine::Error) -> Error {
        if self.stream.failed() {
            if let Some(cause) = self.refresh_error.lock().unwrap().take() {
                return cause;
            }
            return Error::Transient(Box::new(error));
        }
        Error::Unplayable(error.to_string())
    }

    pub fn cancel(&self) {
        self.stream.cancel();
        self.cancelled.notify_one();
    }

    fn check(&self) -> Result<(), Error> {
        if self.stream.failed() { Err(cancelled()) } else { Ok(()) }
    }

    /// Marks a cache hit as used, only now: a track lined up can still be withdrawn unheard.
    pub fn started(&self, runtime: &tokio::runtime::Handle) {
        if let Some(path) = self.hit.get().cloned() {
            runtime.spawn_blocking(move || touch(&path));
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Metadata {
    generation: Option<u64>,
    size: u64,
    format: Option<String>,
    quality: String,
    track: Option<(f32, Option<f32>)>,
    album: Option<(f32, Option<f32>)>,
    segment: Option<(Duration, Option<Duration>)>,
}

impl Metadata {
    fn read(path: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }

    fn audio(&self, sidecar: &Path) -> PathBuf {
        match self.generation {
            Some(id) => sidecar.with_extension(format!("{id:016x}.audio")),
            None => sidecar.with_extension("audio"),
        }
    }

    fn prepare(&self, path: &Path) -> Option<Prepared> {
        let gain = |(db, peak)| Gain { db, peak };
        let source = Source {
            input: Input::File(path.into()),
            segment: self.segment.map(|(start, end)| Segment { start, end }),
            gain: ReplayGain { track: self.track.map(gain), album: self.album.map(gain) },
        };
        Prepared::cached(source, self.format.as_deref()).ok()
    }
}

fn encode(s: &str) -> String {
    if s.len() > INLINE_KEY_BYTES {
        format!("h{}", hex::encode(Sha256::digest(s.as_bytes())))
    } else {
        hex::encode(s)
    }
}

fn key(track: &TrackRef) -> String {
    format!("{}-{}", encode(&track.provider), encode(&track.id))
}

fn touch(path: &Path) {
    if let Ok(file) = File::options().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

impl Cache {
    pub fn new(dir: PathBuf, cap: u64, client: Client) -> Self {
        Self { dir, cap, client, maintenance: Default::default(), slots: Default::default() }
    }

    fn slot(&self, track: &TrackRef) -> Arc<Slot> {
        let mut slots = self.slots.lock().unwrap();
        slots.retain(|_, slot| slot.strong_count() > 0);
        if let Some(slot) = slots.get(track).and_then(Weak::upgrade) {
            return slot;
        }
        let slot = Arc::new(Slot::default());
        slots.insert(track.clone(), Arc::downgrade(&slot));
        slot
    }

    fn sidecar(&self, track: &TrackRef, quality: &str) -> PathBuf {
        self.dir.join(format!("{}-{}.json", key(track), encode(quality)))
    }

    fn temp(&self) -> io::Result<NamedTempFile> {
        fs::create_dir_all(&self.dir)?;
        Builder::new().suffix(".part").tempfile_in(&self.dir)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut temp = self.temp()?;
        temp.write_all(bytes)?;
        temp.persist(path)?;
        Ok(())
    }

    pub fn clean(&self) {
        let _guard = self.maintenance.lock().unwrap();
        self.evict();
    }

    fn evict(&self) {
        let Ok(entries) = fs::read_dir(&self.dir) else { return };
        let mut files = Vec::new();
        let mut total = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            let Ok(at) = meta.modified() else { continue };
            let stale = at.elapsed().is_ok_and(|age| age > STALE);
            match path.extension().and_then(|ext| ext.to_str()) {
                Some("audio" | "cover") => {
                    total += meta.len();
                    files.push((at, path, meta.len()));
                }
                Some("part") if stale => {
                    let _ = fs::remove_file(path);
                }
                Some("json")
                    if stale && Metadata::read(&path).is_none_or(|m| !m.audio(&path).exists()) =>
                {
                    let _ = fs::remove_file(path);
                }
                _ => {}
            }
        }
        files.sort_unstable();
        for (_, path, size) in files {
            if total <= self.cap {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total -= size;
                if path.extension().is_some_and(|ext| ext == "audio") {
                    let sidecar = path.with_extension("").with_extension("json");
                    if Metadata::read(&sidecar).is_some_and(|m| m.audio(&sidecar) == path) {
                        let _ = fs::remove_file(sidecar);
                    }
                }
            }
        }
    }

    pub fn artwork(&self, track: &TrackRef) -> Option<Vec<u8>> {
        let path = self.dir.join(format!("{}.cover", key(track)));
        if fs::metadata(&path).ok()?.len() > self.cap.min(MAX_ARTWORK as u64) {
            return None;
        }
        let bytes = fs::read(&path).ok()?;
        touch(&path);
        Some(bytes)
    }

    pub async fn fetch_artwork(&self, url: &str) -> Option<Vec<u8>> {
        let report =
            |e: reqwest::Error| tracing::warn!(error = %e.without_url(), "artwork request failed");
        let mut response = self.client.get(url).send().await.map_err(report).ok()?;
        if !response.status().is_success() {
            tracing::warn!(status = %response.status(), "artwork request refused");
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(report).ok()? {
            if bytes.len() + chunk.len() > MAX_ARTWORK {
                tracing::warn!(limit = MAX_ARTWORK, "artwork exceeds size limit");
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        if bytes.is_empty() {
            tracing::warn!("empty artwork response");
            return None;
        }
        Some(bytes)
    }

    pub async fn cache_artwork(&self, track: &TrackRef, bytes: Vec<u8>) -> Option<Vec<u8>> {
        if bytes.len() as u64 > self.cap || bytes.len() > MAX_ARTWORK || bytes.is_empty() {
            return Some(bytes);
        }
        let path = self.dir.join(format!("{}.cover", key(track)));
        let disk = self.clone();
        tokio::task::spawn_blocking(move || {
            match disk.write(&path, &bytes) {
                Ok(()) => disk.clean(),
                Err(err) => tracing::warn!(%err, "cannot cache artwork"),
            }
            bytes
        })
        .await
        .inspect_err(|err| tracing::warn!(%err, "artwork cache task failed"))
        .ok()
    }

    fn lookup(&self, track: &TrackRef, quality: &str) -> Option<(Prepared, PathBuf)> {
        let sidecar = self.sidecar(track, quality);
        let meta = Metadata::read(&sidecar)?;
        let path = meta.audio(&sidecar);
        if meta.quality != quality
            || meta.size > self.cap
            || fs::metadata(&path).ok()?.len() != meta.size
        {
            return None;
        }
        Some((meta.prepare(&path)?, path))
    }

    fn publish(&self, temp: NamedTempFile, track: TrackRef, meta: Metadata) -> io::Result<()> {
        // Eviction must see the same generation when checking and deleting a sidecar.
        let _guard = self.maintenance.lock().unwrap();
        // A single atomic sidecar replacement selects both the data and its metadata.
        let sidecar = self.sidecar(&track, &meta.quality);
        let previous = Metadata::read(&sidecar).map(|m| m.audio(&sidecar));
        let path = meta.audio(&sidecar);
        fs::create_dir_all(&self.dir)?;
        // The reader can still have the temporary file open on Windows.
        if let Err(err) = temp.persist(&path) {
            let mut copy = self.temp()?;
            io::copy(&mut err.file.reopen()?, &mut copy)?;
            copy.persist(&path)?;
        }
        if let Err(err) = self.write(&sidecar, &serde_json::to_vec(&meta)?) {
            let _ = fs::remove_file(path);
            return Err(err);
        }
        if let Some(old) = previous
            && old != path
        {
            let _ = fs::remove_file(old);
        }
        self.evict();
        Ok(())
    }
}

fn cancelled() -> Error {
    Error::Other("cancelled playback request".into())
}

pub(crate) async fn resolve(
    cache: Option<Cache>,
    provider: Arc<dyn Provider>,
    track: TrackRef,
    resolution: Arc<Resolution>,
) -> Result<Prepared, Error> {
    tokio::select! {
        biased;
        _ = resolution.cancelled.notified() => Err(cancelled()),
        result = prepare(cache, provider, track, &resolution) => result,
    }
}

async fn prepare(
    cache: Option<Cache>,
    provider: Arc<dyn Provider>,
    track: TrackRef,
    resolution: &Resolution,
) -> Result<Prepared, Error> {
    let reuse = provider.audio_reuse(&track.id);
    let mut lease = if let Some(cache) = &cache
        && reuse != provider::AudioReuse::None
    {
        let slot = resolution.slot.get_or_init(|| cache.slot(&track));
        Some(slot.clone().lock_owned().await)
    } else {
        None
    };
    let qualities = match reuse {
        provider::AudioReuse::Disk(keys) => Some(keys),
        _ => None,
    };
    if !resolution.reload
        && let Some(temp) = lease.as_deref().and_then(Option::as_ref).cloned()
        && qualities.as_ref().is_none_or(|keys| keys.contains(&temp.meta.quality))
        && let Ok(Some(prepared)) =
            tokio::task::spawn_blocking(move || temp.meta.prepare(temp.file.path())).await
    {
        return Ok(prepared);
    }
    let cacheable = qualities.is_some();
    if !resolution.reload
        && let Some(cache) = cache.clone()
        && let Some(qualities) = qualities
    {
        let id = track.clone();
        if let Ok(Some((source, path))) =
            tokio::task::spawn_blocking(move || qualities.iter().find_map(|q| cache.lookup(&id, q)))
                .await
        {
            let _ = resolution.hit.set(path);
            return Ok(source);
        }
    }
    if resolution.epoch != provider.account_epoch() {
        return Err(cancelled());
    }
    let Playback::Engine(source) =
        provider::for_account(provider.as_ref(), provider.resolve(&track.id)).await?
    else {
        return Err(Error::Unplayable("unsupported playback".into()));
    };
    resolution.check()?;
    let Input::Http(input) = &source.input else {
        return Ok(source.into());
    };
    let cache = cache.ok_or_else(|| Error::Unplayable("HTTP unavailable".into()))?;
    let disk = cache.clone();
    let (temp, reader, writer) = tokio::task::spawn_blocking(move || -> io::Result<_> {
        let temp = disk.temp()?;
        let reader = temp.reopen()?;
        let writer = temp.reopen()?;
        Ok((temp, reader, writer))
    })
    .await
    .map_err(|e| Error::Other(Box::new(e)))?
    .map_err(|e| Error::Other(Box::new(e)))?;
    resolution.check()?;
    let id = track.id.clone();
    let cause = resolution.refresh_error.clone();
    let epoch = resolution.epoch;
    let refresh = Box::new(move || -> provider::BoxFuture<'static, _> {
        let provider = provider.clone();
        let id = id.clone();
        let cause = cause.clone();
        Box::pin(async move {
            let error = if provider.account_epoch() != epoch {
                cancelled()
            } else {
                match provider::for_account(provider.as_ref(), provider.resolve(&id)).await {
                    Ok(Playback::Engine(Source { input: Input::Http(input), .. })) => {
                        return Some(input);
                    }
                    Ok(_) => Error::Unplayable("stream unavailable".into()),
                    Err(error) => error,
                }
            };
            // Returning None lets the download wake the probe or decoder immediately.
            *cause.lock().unwrap() = Some(error);
            None
        })
    });
    let gain = |g: Gain| (g.db, g.peak);
    let mut meta = Metadata {
        generation: Some(fastrand::u64(..)),
        size: 0,
        quality: input.quality_key.clone(),
        format: input.format.clone(),
        track: source.gain.track.map(gain),
        album: source.gain.album.map(gain),
        segment: source.segment.map(|s| (s.start, s.end)),
    };

    let download = Download::start(
        cache.client.clone(),
        input.clone(),
        refresh,
        reader,
        writer,
        move |size| {
            meta.size = size;
            if size > cache.cap || !cacheable {
                if let Some(slot) = &mut lease {
                    **slot = Some(Arc::new(Temporary { file: temp, meta }));
                }
                return;
            }
            if let Err(err) = cache.publish(temp, track, meta) {
                tracing::warn!(%err, "cannot cache audio");
            }
            drop(lease);
        },
        resolution.stream.clone(),
    );
    tokio::task::spawn_blocking(move || Prepared::stream(source, download))
        .await
        .map_err(|e| Error::Other(Box::new(e)))?
        .map_err(|e| resolution.failure(e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_replacement_preserves_the_published_pair() -> io::Result<()> {
        #[expect(deprecated, reason = "ring keeps release binaries independent of system AWS-LC")]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let dir = tempfile::tempdir()?;
        let cache = Cache::new(dir.path().into(), 1024, Client::new());
        let track = TrackRef { provider: "remote".into(), id: "1".into() };
        let meta = |generation| Metadata {
            generation: Some(generation),
            size: 3,
            format: None,
            quality: "q".into(),
            track: None,
            album: None,
            segment: None,
        };
        let sidecar = cache.sidecar(&track, "q");
        let mut first = cache.temp()?;
        first.write_all(b"old")?;
        cache.publish(first, track.clone(), meta(1))?;
        fs::create_dir(meta(2).audio(&sidecar))?;
        let mut next = cache.temp()?;
        next.write_all(b"new")?;
        assert!(cache.publish(next, track, meta(2)).is_err());
        let current = Metadata::read(&sidecar).unwrap();
        assert_eq!(fs::read(current.audio(&sidecar))?, b"old");
        Ok(())
    }
}
