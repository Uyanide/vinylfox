//! Own HTTP downloader: one request at a time into a cache file, plus a
//! blocking reader for the decode thread.
//!
//! - Seeking never blocks; only `read` waits, and only for its own position.
//! - A read returns what is contiguous at its position (short reads).
//! - A read in a hole becomes the download's new target.
//! - A waiting read can be interrupted without stopping the download.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use futures_util::StreamExt;
use reqwest::StatusCode;
use symphonia::core::io::MediaSource;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::consts::download as k;
use crate::log;
use crate::stream::Resolver;

pub struct Params {
    pub client: reqwest::Client,
    pub resolver: Resolver,
    /// Final cache path; data goes to `<path>.part` until complete.
    pub cache: PathBuf,
}

/// Error message of a read cut short by [`Interrupter`].
pub const INTERRUPTED: &str = "read interrupted";

#[derive(Default)]
struct State {
    len: Option<u64>,
    /// Sorted, disjoint, non-touching downloaded ranges.
    ranges: Vec<Range<u64>>,
    /// Position a blocked reader waits for.
    demand: Option<u64>,
    waiting: bool,
    interrupt: bool,
    failed: Option<String>,
}

impl State {
    fn range_at(&self, pos: u64) -> Option<Range<u64>> {
        self.ranges.iter().find(|r| r.contains(&pos)).cloned()
    }

    fn add(&mut self, mut r: Range<u64>) {
        self.ranges.retain(|x| {
            let touch = x.start <= r.end && r.start <= x.end;
            if touch {
                r = r.start.min(x.start)..r.end.max(x.end);
            }
            !touch
        });
        let i = self.ranges.partition_point(|x| x.start < r.start);
        self.ranges.insert(i, r);
    }

    /// Start of the first hole at or after `from`, wrapping to 0.
    fn next_gap(&self, from: u64) -> Option<u64> {
        let len = self.len?;
        let gap_from = |mut p: u64| {
            for r in &self.ranges {
                if r.contains(&p) {
                    p = r.end;
                }
            }
            (p < len).then_some(p)
        };
        gap_from(from.min(len)).or_else(|| gap_from(0))
    }
}

struct Shared {
    state: Mutex<State>,
    cv: Condvar,
    wake: Notify,
}

impl Shared {
    fn fail(&self, msg: String) {
        log!("download: failed: {msg}");
        self.state.lock().unwrap().failed = Some(msg);
        self.cv.notify_all();
    }
}

/// Wakes a blocked read with an error, so the decode thread can take a command.
#[derive(Clone)]
pub struct Interrupter(Arc<Shared>);

impl Interrupter {
    pub fn interrupt(&self) {
        let mut st = self.0.state.lock().unwrap();
        // Only a waiting read is cut; a running one returns on its own.
        if st.waiting {
            st.interrupt = true;
            self.0.cv.notify_all();
        }
    }
}

pub struct Download {
    shared: Arc<Shared>,
    file: File,
    pos: u64,
    seekable: bool,
    task: JoinHandle<()>,
}

impl Drop for Download {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Download {
    pub async fn open(params: Params) -> anyhow::Result<(Self, Interrupter)> {
        let mut url = (params.resolver)().await?;
        let resp = request(&params, &mut url, 0).await?;
        let seekable = resp.status() == StatusCode::PARTIAL_CONTENT;
        let len = total_len(&resp);
        let part = part_path(&params.cache);
        if let Some(dir) = part.parent() {
            fs::create_dir_all(dir)?;
        }
        let writer = OpenOptions::new().create(true).write(true).truncate(true).open(&part)?;
        if let Some(len) = len {
            writer.set_len(len)?;
        }
        let file = File::open(&part)?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State { len, ..Default::default() }),
            cv: Condvar::new(),
            wake: Notify::new(),
        });
        let task = tokio::spawn(run(shared.clone(), params, url, writer, resp, seekable));
        let interrupter = Interrupter(shared.clone());
        Ok((Self { shared, file, pos: 0, seekable, task }, interrupter))
    }
}

impl Read for Download {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut st = self.shared.state.lock().unwrap();
        loop {
            if let Some(e) = &st.failed {
                return Err(io::Error::other(e.clone()));
            }
            if st.len.is_some_and(|len| self.pos >= len) {
                return Ok(0);
            }
            if let Some(r) = st.range_at(self.pos) {
                st.interrupt = false;
                drop(st);
                let n = ((r.end - self.pos) as usize).min(buf.len());
                let n = self.file.read_at(&mut buf[..n], self.pos)?;
                self.pos += n as u64;
                return Ok(n);
            }
            if st.interrupt {
                st.interrupt = false;
                // Not ErrorKind::Interrupted: std's read_exact would retry it.
                return Err(io::Error::other(INTERRUPTED));
            }
            st.demand = Some(self.pos);
            self.shared.wake.notify_one();
            st.waiting = true;
            st = self.shared.cv.wait(st).unwrap();
            st.waiting = false;
        }
    }
}

impl Seek for Download {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let len = self.shared.state.lock().unwrap().len;
        let target = match pos {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::Current(d) => self.pos as i64 + d,
            SeekFrom::End(d) => match len {
                Some(len) => len as i64 + d,
                None => return Err(io::Error::new(io::ErrorKind::Unsupported, "unknown length")),
            },
        };
        if target < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = target as u64;
        Ok(self.pos)
    }
}

impl MediaSource for Download {
    fn is_seekable(&self) -> bool {
        self.seekable
    }

    fn byte_len(&self) -> Option<u64> {
        self.shared.state.lock().unwrap().len
    }
}

pub fn part_path(cache: &Path) -> PathBuf {
    let mut p = cache.as_os_str().to_owned();
    p.push(".part");
    p.into()
}

fn total_len(resp: &reqwest::Response) -> Option<u64> {
    let range = resp.headers().get(reqwest::header::CONTENT_RANGE);
    match range.and_then(|v| v.to_str().ok()) {
        Some(v) => v.rsplit('/').next().and_then(|t| t.parse().ok()),
        None => resp.content_length(),
    }
}

/// GETs `start..` and re-resolves the URL when the server rejects it.
async fn request(p: &Params, url: &mut String, start: u64) -> io::Result<reqwest::Response> {
    for attempt in 0..=k::RESOLVE_ATTEMPTS {
        log!("download: GET {start}..");
        let req = p.client.get(url.as_str()).header(reqwest::header::RANGE, format!("bytes={start}-"));
        let resp = req.send().await.map_err(io::Error::other)?;
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let rejected = status == StatusCode::FORBIDDEN || status == StatusCode::GONE;
        if !rejected || attempt == k::RESOLVE_ATTEMPTS {
            return Err(io::Error::other(format!("HTTP {status}")));
        }
        log!("download: HTTP {status} at byte {start}, re-resolving URL");
        *url = (p.resolver)().await?;
    }
    unreachable!()
}

type Body = futures_util::stream::BoxStream<'static, reqwest::Result<bytes::Bytes>>;

/// The download task: picks where to read next, writes, wakes the reader.
async fn run(
    shared: Arc<Shared>,
    params: Params,
    mut url: String,
    writer: File,
    first: reqwest::Response,
    seekable: bool,
) {
    // (body, next write position)
    let mut body: Option<(Body, u64)> = Some((first.bytes_stream().boxed(), 0));
    let mut start: Option<u64> = None;
    let mut focus = 0;
    let mut failures = 0;
    loop {
        // A blocked reader outside the in-flight request's near future moves the download.
        let demand = {
            let st = shared.state.lock().unwrap();
            st.demand.filter(|d| st.range_at(*d).is_none())
        };
        if let Some(d) = demand.filter(|_| seekable) {
            let served = body.as_ref().is_some_and(|(_, w)| d >= *w && d - *w <= k::AHEAD_TOLERANCE);
            if !served {
                focus = d;
                body = None;
                start = Some(d);
            }
        }

        if body.is_none() {
            let next = start.take().or_else(|| shared.state.lock().unwrap().next_gap(focus));
            let Some(s) = next else {
                finish(&shared, &params.cache);
                return;
            };
            match request(&params, &mut url, s).await {
                // A server ignoring Range restarts from 0.
                Ok(resp) if resp.status() == StatusCode::OK => body = Some((resp.bytes_stream().boxed(), 0)),
                Ok(resp) => body = Some((resp.bytes_stream().boxed(), s)),
                Err(e) => {
                    failures += 1;
                    if failures > k::MAX_FAILURES {
                        shared.fail(e.to_string());
                        return;
                    }
                    log!("download: request failed ({e}), retry {failures}");
                    tokio::time::sleep(k::RETRY_BACKOFF).await;
                    start = Some(s);
                }
            }
            continue;
        }

        let (stream, write_pos) = body.as_mut().unwrap();
        let pos = *write_pos;
        tokio::select! {
            () = shared.wake.notified() => {}
            chunk = tokio::time::timeout(k::STALL_TIMEOUT, stream.next()) => match chunk {
                Ok(Some(Ok(bytes))) => {
                    failures = 0;
                    if let Err(e) = writer.write_all_at(&bytes, pos) {
                        shared.fail(e.to_string());
                        return;
                    }
                    let end = pos + bytes.len() as u64;
                    *write_pos = end;
                    let mut st = shared.state.lock().unwrap();
                    st.add(pos..end);
                    // Skip a large range that is already here; overwrite a small one.
                    let ahead = st.range_at(end).map_or(0, |r| r.end - end);
                    drop(st);
                    shared.cv.notify_all();
                    if ahead >= k::SKIP_THRESHOLD {
                        body = None;
                        focus = end;
                    }
                }
                Ok(None) => {
                    let len = shared.state.lock().unwrap().len;
                    if len.is_some_and(|len| pos < len) {
                        log!("download: body ended early at {pos}, resuming");
                        start = Some(pos);
                    } else if len.is_none() {
                        shared.state.lock().unwrap().len = Some(pos);
                        shared.cv.notify_all();
                    }
                    body = None;
                }
                Ok(Some(Err(e))) => {
                    log!("download: connection error at {pos} ({e}), resuming");
                    body = None;
                    start = Some(pos);
                }
                Err(_) => {
                    log!("download: stalled at {pos}, reconnecting");
                    body = None;
                    start = Some(pos);
                }
            }
        }
    }
}

fn finish(shared: &Shared, cache: &Path) {
    // Renaming an open file works on Unix; Windows would need another scheme.
    match fs::rename(part_path(cache), cache) {
        Ok(()) => log!("download: complete, cached as {}", cache.display()),
        Err(e) => log!("download: complete, cache rename failed: {e}"),
    }
    shared.cv.notify_all();
}
