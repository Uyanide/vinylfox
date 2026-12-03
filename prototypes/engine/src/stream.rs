//! Online source: a re-resolving `SourceStream` and a cache-file storage layer.
//!
//! The stream asks a resolver for a fresh URL whenever the server rejects the
//! current one (403/410), then retries the same byte range.

use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use reqwest::StatusCode;
use stream_download::source::{ContentLength, DecodeError, SourceStream, StreamOutcome};
use stream_download::storage::StorageProvider;
use stream_download::{Settings, StreamDownload};
use symphonia::core::io::MediaSource;
use tokio_util::sync::CancellationToken;

use crate::consts::stream as k;
use crate::log;

pub type ResolveFuture = Pin<Box<dyn Future<Output = io::Result<String>> + Send>>;

/// Produces a playable URL; called again whenever the current one is rejected.
pub type Resolver = Arc<dyn Fn() -> ResolveFuture + Send + Sync>;

pub struct Params {
    pub client: reqwest::Client,
    pub resolver: Resolver,
    /// Final cache path; data is written to `<path>.part` until complete.
    pub cache: PathBuf,
}

type ByteStream = Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Unpin + Send + Sync>;

pub struct ResolvingStream {
    client: reqwest::Client,
    resolver: Resolver,
    url: String,
    body: ByteStream,
    length: Option<u64>,
    cache: PathBuf,
}

#[derive(Debug)]
pub struct StreamError(String);

impl std::fmt::Display for StreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StreamError {}
impl DecodeError for StreamError {}

fn rejected(status: StatusCode) -> bool {
    status == StatusCode::FORBIDDEN || status == StatusCode::GONE
}

impl ResolvingStream {
    /// Requests `start..end` and re-resolves the URL when it was rejected.
    async fn request(&mut self, start: u64, end: Option<u64>) -> io::Result<reqwest::Response> {
        for attempt in 0..=k::RESOLVE_ATTEMPTS {
            let mut req = self.client.get(&self.url);
            if start > 0 || end.is_some() {
                let range = match end {
                    Some(e) => format!("bytes={start}-{}", e - 1),
                    None => format!("bytes={start}-"),
                };
                req = req.header(reqwest::header::RANGE, range);
            }
            let resp = req.send().await.map_err(io::Error::other)?;
            let status = resp.status();
            if status.is_success() {
                return Ok(resp);
            }
            if !rejected(status) || attempt == k::RESOLVE_ATTEMPTS {
                return Err(io::Error::other(format!("HTTP {status}")));
            }
            log!("stream: HTTP {status} at byte {start}, re-resolving URL");
            self.url = (self.resolver)().await?;
        }
        unreachable!()
    }
}

impl Stream for ResolvingStream {
    type Item = Result<Bytes, reqwest::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.body.poll_next_unpin(cx)
    }
}

impl SourceStream for ResolvingStream {
    type Params = Params;
    type StreamCreationError = StreamError;

    async fn create(params: Params) -> Result<Self, StreamError> {
        let url = (params.resolver)().await.map_err(|e| StreamError(e.to_string()))?;
        let mut this = Self {
            client: params.client,
            resolver: params.resolver,
            url,
            body: Box::new(futures_util::stream::empty()),
            length: None,
            cache: params.cache,
        };
        let resp = this.request(0, None).await.map_err(|e| StreamError(e.to_string()))?;
        this.length = resp.content_length();
        this.body = Box::new(resp.bytes_stream());
        Ok(this)
    }

    fn content_length(&self) -> ContentLength {
        self.length.map_or_else(ContentLength::new_unknown, ContentLength::new_static)
    }

    async fn seek_range(&mut self, start: u64, end: Option<u64>) -> io::Result<()> {
        // stream-download can compute end < start when seeking past its writer.
        let end = end.filter(|e| *e > start);
        if Some(start) == self.length {
            self.body = Box::new(futures_util::stream::empty());
            return Ok(());
        }
        log!("stream: range request {start}..{}", end.map_or("".into(), |e| e.to_string()));
        let resp = self.request(start, end).await?;
        self.body = Box::new(resp.bytes_stream());
        Ok(())
    }

    async fn reconnect(&mut self, current_position: u64) -> io::Result<()> {
        log!("stream: reconnect at byte {current_position}");
        self.seek_range(current_position, None).await
    }

    fn supports_seek(&self) -> bool {
        true
    }

    async fn on_finish(&mut self, result: io::Result<()>, outcome: StreamOutcome) -> io::Result<()> {
        match (&result, outcome) {
            (Ok(()), StreamOutcome::Completed) => {
                // Renaming an open file is fine on Unix; Windows would need a copy.
                let part = part_path(&self.cache);
                match fs::rename(&part, &self.cache) {
                    Ok(()) => log!("stream: complete, cached as {}", self.cache.display()),
                    Err(e) => log!("stream: complete, cache rename failed: {e}"),
                }
            }
            _ => log!("stream: finished without completing ({outcome:?}): {result:?}"),
        }
        result
    }
}

pub fn part_path(cache: &std::path::Path) -> PathBuf {
    let mut p = cache.as_os_str().to_owned();
    p.push(".part");
    p.into()
}

/// Writes straight into `<cache>.part`; hole tracking is stream-download's job.
pub struct CacheStorage {
    pub cache: PathBuf,
}

impl StorageProvider for CacheStorage {
    type Reader = File;
    type Writer = File;

    fn into_reader_writer(self, content_length: Option<u64>) -> io::Result<(File, File)> {
        let part = part_path(&self.cache);
        if let Some(dir) = part.parent() {
            fs::create_dir_all(dir)?;
        }
        let writer = OpenOptions::new().create(true).write(true).truncate(true).open(&part)?;
        if let Some(len) = content_length {
            writer.set_len(len)?;
        }
        let reader = File::open(&part)?;
        Ok((reader, writer))
    }
}

/// Adapts a `StreamDownload` to symphonia's `MediaSource`.
///
/// Keeps a virtual position: stream-download blocks a seek to exactly EOF
/// until the whole file is downloaded, but demuxers seek there to learn the length.
pub struct Online {
    inner: StreamDownload<CacheStorage>,
    len: Option<u64>,
    pos: u64,
}

impl Online {
    pub async fn open(params: Params) -> anyhow::Result<(Self, CancellationToken)> {
        let settings = Settings::default()
            .prefetch_bytes(k::PREFETCH_BYTES)
            .retry_timeout(k::RETRY_TIMEOUT);
        let storage = CacheStorage { cache: params.cache.clone() };
        let inner = match StreamDownload::new::<ResolvingStream>(params, storage, settings).await {
            Ok(s) => s,
            Err(e) => anyhow::bail!("{}", e.decode_error().await),
        };
        let len = inner.content_length();
        let token = inner.cancellation_token();
        Ok((Self { inner, len, pos: 0 }, token))
    }

    fn at_eof(&self) -> bool {
        self.len.is_some_and(|len| self.pos >= len)
    }
}

impl Read for Online {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at_eof() {
            return Ok(0);
        }
        let n = self.inner.read(buf)?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Online {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::Current(d) => self.pos as i64 + d,
            SeekFrom::End(d) => match self.len {
                Some(len) => len as i64 + d,
                None => return self.inner.seek(pos).inspect(|p| self.pos = *p),
            },
        };
        if target < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = target as u64;
        if !self.at_eof() {
            self.inner.seek(SeekFrom::Start(self.pos))?;
        }
        Ok(self.pos)
    }
}

impl MediaSource for Online {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}
