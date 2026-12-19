//! Shared disk budget for remote audio and artwork.
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use engine::{
    Prepared,
    download::{Download, Monitor},
};
use provider::{Error, Gain, Input, Playback, Provider, ReplayGain, Segment, Source, TrackRef};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tempfile::{Builder, NamedTempFile};

const STALE: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_ARTWORK: usize = 16 * 1024 * 1024;

#[derive(Clone)]
pub struct Cache {
    dir: PathBuf,
    cap: u64,
    client: Client,
}

#[derive(Default)]
pub(crate) struct Resolution {
    pub stream: Monitor,
    hit: OnceLock<PathBuf>,
}

impl Resolution {
    pub fn started(&self, runtime: &tokio::runtime::Handle) {
        if let Some(path) = self.hit.get().cloned() {
            runtime.spawn_blocking(move || touch(&path));
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Metadata {
    size: u64,
    format: Option<String>,
    quality: String,
    track: Option<(f32, Option<f32>)>,
    album: Option<(f32, Option<f32>)>,
    segment: Option<(Duration, Option<Duration>)>,
}

fn encode(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for byte in s.bytes() {
        write!(out, "{byte:02x}").unwrap();
    }
    out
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
        Self { dir, cap, client }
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
                Some("json") if stale && !path.with_extension("audio").exists() => {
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
                    let _ = fs::remove_file(path.with_extension("json"));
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

    pub async fn fetch_artwork(&self, track: &TrackRef, url: &str) -> Option<Vec<u8>> {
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
        if bytes.len() as u64 > self.cap {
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
        let path = self.dir.join(format!("{}-{}.audio", key(track), encode(quality)));
        let meta: Metadata =
            serde_json::from_slice(&fs::read(path.with_extension("json")).ok()?).ok()?;
        if meta.quality != quality
            || meta.size > self.cap
            || fs::metadata(&path).ok()?.len() != meta.size
        {
            return None;
        }
        let gain = |(db, peak)| Gain { db, peak };
        let source = Source {
            input: Input::File(path.clone()),
            segment: meta.segment.map(|(start, end)| Segment { start, end }),
            gain: ReplayGain { track: meta.track.map(gain), album: meta.album.map(gain) },
        };
        Some((Prepared::cached(source, meta.format.as_deref()).ok()?, path))
    }

    fn publish(&self, temp: NamedTempFile, track: TrackRef, meta: Metadata) -> io::Result<()> {
        if meta.size > self.cap || meta.size == 0 {
            return Ok(());
        }
        let path = self.dir.join(format!("{}-{}.audio", key(&track), encode(&meta.quality)));
        let sidecar = path.with_extension("json");
        fs::create_dir_all(&self.dir)?;
        let _ = fs::remove_file(&sidecar);
        // The reader can still have the temporary file open on Windows.
        if let Err(err) = temp.persist(&path) {
            let mut copy = self.temp()?;
            io::copy(&mut err.file.reopen()?, &mut copy)?;
            copy.persist(&path)?;
        }
        self.write(&sidecar, &serde_json::to_vec(&meta)?)?;
        self.clean();
        Ok(())
    }
}

pub(crate) async fn resolve(
    cache: Option<Cache>,
    provider: Arc<dyn Provider>,
    track: TrackRef,
    resolution: Arc<Resolution>,
) -> Result<Prepared, Error> {
    let qualities = provider.cached_qualities(&track.id);
    if let Some(cache) = cache.clone()
        && !qualities.is_empty()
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
    let Playback::Engine(source) = provider.resolve(&track.id).await? else {
        return Err(Error::Unplayable("unsupported playback".into()));
    };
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
    let id = track.id.clone();
    let refresh = Box::new(move || -> provider::BoxFuture<'static, _> {
        let provider = provider.clone();
        let id = id.clone();
        Box::pin(async move {
            if let Playback::Engine(Source { input: Input::Http(input), .. }) =
                provider.resolve(&id).await?
            {
                Ok(input)
            } else {
                Err(Error::Unplayable("stream unavailable".into()))
            }
        })
    });
    let gain = |g: Gain| (g.db, g.peak);
    let mut meta = Metadata {
        size: 0,
        quality: input.quality_key.clone(),
        format: input.format.clone(),
        track: source.gain.track.map(gain),
        album: source.gain.album.map(gain),
        segment: source.segment.map(|s| (s.start, s.end)),
    };
    let monitor = resolution.stream.clone();
    let download = Download::start(
        cache.client.clone(),
        input.clone(),
        refresh,
        reader,
        writer,
        move |size| {
            meta.size = size;
            if let Err(err) = cache.publish(temp, track, meta) {
                tracing::warn!(%err, "cannot cache audio");
            }
        },
        monitor.clone(),
    );
    tokio::task::spawn_blocking(move || {
        Prepared::stream(source, download).map_err(|e| {
            if monitor.transient() {
                Error::Transient(Box::new(e))
            } else {
                Error::Unplayable(e.to_string())
            }
        })
    })
    .await
    .map_err(|e| Error::Other(Box::new(e)))?
}
