//! One range request feeds a seekable reader. Only reads in holes wait.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use provider::{BoxFuture, HttpInput};
use reqwest::{Client, StatusCode, header};
use symphonia::core::io::MediaSource;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

const AHEAD: u64 = 256 * 1024;
const SKIP: u64 = 512 * 1024;
const STALL: Duration = Duration::from_secs(5);
const BACKOFF: Duration = Duration::from_millis(200);
const MAX_FAILURES: usize = 5;
const STARVED_AFTER: Duration = Duration::from_millis(250);
const COMMAND_POLL: Duration = Duration::from_millis(10);

pub type Refresh =
    Box<dyn Fn() -> BoxFuture<'static, Result<HttpInput, provider::Error>> + Send + Sync>;

#[derive(Default)]
struct State {
    len: Option<u64>,
    ranges: Vec<Range<u64>>,
    demand: Option<u64>,
    waiting: Option<Instant>,
    failed: bool,
    unplayable: bool,
    commands: Option<Arc<AtomicU64>>,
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

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    cv: Condvar,
    wake: Notify,
}

#[derive(Clone, Default)]
pub struct Monitor(Arc<Shared>);

impl Monitor {
    pub fn buffering(&self) -> bool {
        self.0.state.lock().unwrap().waiting.is_some_and(|at| at.elapsed() >= STARVED_AFTER)
    }

    pub fn failed(&self) -> bool {
        self.0.state.lock().unwrap().failed
    }

    pub fn transient(&self) -> bool {
        let state = self.0.state.lock().unwrap();
        state.failed && !state.unplayable
    }

    pub(crate) fn attach(&self, commands: Arc<AtomicU64>) {
        self.0.state.lock().unwrap().commands = Some(commands);
    }

    pub fn cancel(&self) {
        self.0.state.lock().unwrap().failed = true;
        self.0.cv.notify_all();
    }
}

pub struct Download {
    monitor: Monitor,
    file: File,
    pos: u64,
    task: JoinHandle<()>,
}

impl Drop for Download {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Download {
    pub(crate) fn monitor(&self) -> Monitor {
        self.monitor.clone()
    }

    /// Reader and writer must have independent file cursors over the same empty file.
    pub fn start(
        client: Client,
        input: HttpInput,
        refresh: Refresh,
        file: File,
        writer: File,
        complete: impl FnOnce(u64) + Send + 'static,
        monitor: Monitor,
    ) -> Self {
        monitor.0.state.lock().unwrap().len = input.size;
        // Runtime shutdown can cancel the task while a blocking probe still owns the reader.
        struct Guard(Option<Monitor>);
        impl Drop for Guard {
            fn drop(&mut self) {
                if let Some(monitor) = self.0.take() {
                    monitor.cancel();
                }
            }
        }
        let mut guard = Guard(Some(monitor.clone()));
        let handle = monitor.clone();
        let task = tokio::spawn(async move {
            if let Some(size) = run(&handle.0, client, input, refresh, writer).await {
                guard.0.take();
                tokio::task::spawn_blocking(move || complete(size));
            }
        });
        Self { monitor, file, pos: 0, task }
    }
}

impl Read for Download {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let shared = &self.monitor.0;
        let mut st = shared.state.lock().unwrap();
        let count = loop {
            if st.failed {
                break Err(io::Error::other("download failed"));
            }
            if st.len.is_some_and(|len| self.pos >= len) {
                break Ok(0);
            }
            if let Some(r) = st.range_at(self.pos) {
                break Ok((r.end - self.pos).min(buf.len() as u64) as usize);
            }
            if st.commands.as_ref().is_some_and(|n| n.load(Ordering::Acquire) != 0) {
                // read_exact retries ErrorKind::Interrupted.
                break Err(io::Error::other("playback command pending"));
            }
            if st.demand != Some(self.pos) {
                st.demand = Some(self.pos);
                shared.wake.notify_one();
            }
            st.waiting.get_or_insert_with(Instant::now);
            st = shared.cv.wait_timeout(st, COMMAND_POLL).unwrap().0;
        };
        st.waiting = None;
        st.demand = None;
        drop(st);
        let count = count?;
        if count == 0 {
            return Ok(0);
        }
        self.file.seek(SeekFrom::Start(self.pos))?;
        let n = self.file.read(&mut buf[..count])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Download {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => {
                self.byte_len().ok_or(io::ErrorKind::Unsupported)?.checked_add_signed(d)
            }
        };
        self.pos = target.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.pos)
    }
}
impl MediaSource for Download {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        self.monitor.0.state.lock().unwrap().len
    }
}

fn range_length(resp: &reqwest::Response, start: u64) -> Option<(u64, u64)> {
    let value = resp.headers().get(header::CONTENT_RANGE)?.to_str().ok()?;
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    let total = total.parse::<u64>().ok()?;
    let last = last.parse::<u64>().ok()?;
    (first.parse::<u64>().ok()? == start && start <= last && last < total)
        .then(|| (total, last + 1))
}

async fn run(
    shared: &Shared,
    client: Client,
    mut input: HttpInput,
    refresh: Refresh,
    mut writer: File,
) -> Option<u64> {
    let mut pos = 0;
    let mut focus = 0;
    let mut linear = false;
    let mut failures = 0;
    let mut refreshed = false;
    let mut len = input.size;
    'request: loop {
        if failures >= MAX_FAILURES {
            return None;
        }
        if failures > 0 && !refreshed {
            tokio::time::sleep(BACKOFF).await;
        }
        refreshed = false;
        if shared.state.lock().unwrap().failed {
            return None;
        }
        failures += 1;
        let mut req = client.get(&input.url);
        for (k, v) in &input.headers {
            req = req.header(k, v);
        }
        let req = req.header(header::RANGE, format!("bytes={pos}-"));
        let Ok(Ok(mut resp)) = tokio::time::timeout(STALL, req.send()).await else { continue };
        let (size, limit) = match resp.status() {
            StatusCode::FORBIDDEN | StatusCode::GONE => {
                let fresh = match refresh().await {
                    Ok(input) => input,
                    Err(provider::Error::Unplayable(_)) => {
                        shared.state.lock().unwrap().unplayable = true;
                        return None;
                    }
                    Err(_) => return None,
                };
                if fresh.quality_key != input.quality_key
                    || fresh.format != input.format
                    || fresh.size.zip(len).is_some_and(|(a, b)| a != b)
                {
                    return None;
                }
                len = len.or(fresh.size);
                refreshed = failures == 1;
                input = fresh;
                continue;
            }
            StatusCode::OK if resp.content_length() == Some(0) => return None,
            StatusCode::OK => {
                linear = true;
                pos = 0;
                (resp.content_length(), resp.content_length())
            }
            StatusCode::PARTIAL_CONTENT => {
                let (total, limit) = range_length(&resp, pos)?;
                (Some(total), Some(limit))
            }
            _ => continue,
        };
        if size.zip(len).is_some_and(|(a, b)| a != b) {
            return None;
        }
        len = len.or(size);
        shared.state.lock().unwrap().len = len;
        shared.cv.notify_all();
        loop {
            {
                let st = shared.state.lock().unwrap();
                if let Some(d) = st
                    .demand
                    .filter(|&d| !linear && st.range_at(d).is_none() && len.is_none_or(|n| d < n))
                    && !(pos..=pos.saturating_add(AHEAD)).contains(&d)
                {
                    focus = d;
                    pos = d;
                    failures = 0;
                    continue 'request;
                }
            }
            let chunk = tokio::select! {
                () = shared.wake.notified() => continue,
                result = tokio::time::timeout(STALL, resp.chunk()) => result,
            };
            let bytes = match chunk {
                Ok(Ok(Some(bytes))) => bytes,
                Ok(Ok(None)) if pos == 0 && len.is_none() => return None,
                Ok(Ok(None)) if len.is_none() => {
                    shared.state.lock().unwrap().len = Some(pos);
                    shared.cv.notify_all();
                    return Some(pos);
                }
                _ => continue 'request,
            };
            let end = pos.checked_add(bytes.len() as u64)?;
            if limit.or(len).is_some_and(|n| end > n) {
                return None;
            }
            writer = tokio::task::spawn_blocking(move || {
                writer.seek(SeekFrom::Start(pos)).ok()?;
                writer.write_all(&bytes).ok()?;
                Some(writer)
            })
            .await
            .ok()??;
            let mut st = shared.state.lock().unwrap();
            // Replaying the same prefix after a server ignored Range is not progress.
            if st.range_at(pos).is_none_or(|r| r.end < end) {
                failures = 0;
            }
            st.add(pos..end);
            shared.cv.notify_all();
            pos = end;
            if let Some(total) = len {
                let gap = st.next_gap(focus);
                if gap.is_none() {
                    return Some(total);
                }
                if end == total
                    || (!linear && st.range_at(end).is_some_and(|r| r.end - end >= SKIP))
                {
                    pos = gap?;
                    continue 'request;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        sync::mpsc,
    };

    use tempfile::NamedTempFile;

    fn setup() -> (TcpListener, Client, HttpInput, NamedTempFile) {
        #[expect(deprecated, reason = "ring keeps release binaries independent of system AWS-LC")]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Client::builder().no_proxy().build().unwrap();
        let input = HttpInput {
            url: format!("http://{}/", listener.local_addr().unwrap()),
            headers: Vec::new(),
            format: None,
            size: None,
            quality_key: String::new(),
        };
        (listener, client, input, NamedTempFile::new().unwrap())
    }

    fn accept(listener: &TcpListener, start: u64) -> std::net::TcpStream {
        listener.set_nonblocking(true).unwrap();
        let at = Instant::now();
        let mut socket = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock && at.elapsed() < STALL => {
                    std::thread::sleep(COMMAND_POLL)
                }
                Err(err) => panic!("waiting for range {start}: {err}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        let mut lines = BufReader::new(&mut socket)
            .lines()
            .map(|line| line.unwrap().to_lowercase())
            .take_while(|line| !line.is_empty());
        assert!(lines.any(|line| line == format!("range: bytes={start}-")));
        socket
    }

    fn request(listener: &TcpListener, start: u64, size: u64) -> std::net::TcpStream {
        let mut socket = accept(listener, start);
        let last = size - 1;
        let len = size - start;
        write!(
            socket,
            "HTTP/1.1 206 Partial Content\r\n\
            Content-Range: bytes {start}-{last}/{size}\r\nContent-Length: {len}\r\n\r\n"
        )
        .unwrap();
        socket
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn seek_reads_the_tail_then_backfills_the_hole() {
        let (listener, client, input, temp) = setup();
        let size = AHEAD * 2;
        let (done, complete) = mpsc::channel();
        let mut reader = Download::start(
            client,
            input,
            Box::new(|| unreachable!()),
            temp.reopen().unwrap(),
            temp.reopen().unwrap(),
            move |size| done.send(size).unwrap(),
            Monitor::default(),
        );
        let mut first = request(&listener, 0, size);
        first.write_all(b"abc").unwrap();
        let mut buf = [0; 16];
        assert_eq!(reader.read(&mut buf).unwrap(), 3);
        assert_eq!(reader.seek(SeekFrom::End(-3)).unwrap(), size - 3);
        let tail = std::thread::spawn(move || {
            reader.read_exact(&mut buf[..3]).unwrap();
            assert_eq!(&buf[..3], b"xyz");
            reader
        });
        request(&listener, size - 3, size).write_all(b"xyz").unwrap();
        let mut reader = tail.join().unwrap();
        assert!(complete.try_recv().is_err());
        let mut fill = request(&listener, 3, size);
        fill.write_all(&vec![1; size as usize - 6]).unwrap();
        fill.write_all(b"xyz").unwrap();
        assert_eq!(complete.recv_timeout(STALL).unwrap(), size);
        reader.rewind().unwrap();
        reader.read_exact(&mut buf).unwrap();
        assert_eq!(&buf[..4], b"abc\x01");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_command_interrupts_a_starved_read_without_stopping_the_request() {
        let (listener, client, input, temp) = setup();
        let monitor = Monitor::default();
        let pending = Arc::new(AtomicU64::new(0));
        monitor.attach(pending.clone());
        let mut reader = Download::start(
            client,
            input,
            Box::new(|| unreachable!()),
            temp.reopen().unwrap(),
            temp.reopen().unwrap(),
            |_| {},
            monitor.clone(),
        );
        let mut socket = request(&listener, 0, 1);
        let waiting = std::thread::spawn(move || {
            assert!(reader.read_exact(&mut [0]).is_err());
            reader
        });
        let start = Instant::now();
        while !monitor.buffering() {
            assert!(start.elapsed() < STALL);
            std::thread::sleep(COMMAND_POLL);
        }
        pending.store(1, Ordering::Release);
        let mut reader = waiting.join().unwrap();
        assert!(!monitor.buffering());
        pending.store(0, Ordering::Release);
        socket.write_all(b"x").unwrap();
        reader.read_exact(&mut [0]).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn consecutive_seeks_keep_the_streamed_successor() {
        let (listener, client, input, temp) = setup();
        let data = include_bytes!("../tests/fixtures/ramp-48000.flac");
        let reader = Download::start(
            client,
            input.clone(),
            Box::new(|| unreachable!()),
            temp.reopen().unwrap(),
            temp.reopen().unwrap(),
            |_| {},
            Monitor::default(),
        );
        request(&listener, 0, data.len() as u64).write_all(data).unwrap();
        let source = provider::Source {
            input: provider::Input::Http(input),
            segment: None,
            gain: Default::default(),
        };
        crate::tests::rewind_prepared(crate::Prepared::stream(source, reader).unwrap());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn skips_a_downloaded_run_before_the_last_gap() {
        let (listener, client, input, temp) = setup();
        let size = AHEAD + SKIP + 2;
        let monitor = Monitor::default();
        // Start backfill with a large island already in place.
        monitor.0.state.lock().unwrap().add(AHEAD..AHEAD + SKIP);
        let (tx, rx) = mpsc::channel();
        let _reader = Download::start(
            client,
            input,
            Box::new(|| unreachable!()),
            temp.reopen().unwrap(),
            temp.reopen().unwrap(),
            move |size| tx.send(size).unwrap(),
            monitor,
        );
        let mut first = request(&listener, 0, size);
        first.write_all(&vec![0; AHEAD as usize]).unwrap();
        request(&listener, AHEAD + SKIP, size).write_all(b"ab").unwrap();
        assert_eq!(rx.recv_timeout(STALL).unwrap(), size);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bounds_retries_and_preserves_refresh_refusals() {
        for (status, attempts, transient) in
            [(503, MAX_FAILURES, true), (403, 1, false), (410, 1, true), (200, 1, true)]
        {
            let (listener, client, input, temp) = setup();
            let monitor = Monitor::default();
            let refresh: Refresh = Box::new(move || {
                Box::pin(async move {
                    Err(if transient {
                        provider::Error::Transient("offline".into())
                    } else {
                        provider::Error::Unplayable("gone".into())
                    })
                })
            });
            let mut reader = Download::start(
                client,
                input,
                refresh,
                temp.reopen().unwrap(),
                temp.reopen().unwrap(),
                |_| panic!("published failed response"),
                monitor.clone(),
            );
            for _ in 0..attempts {
                write!(accept(&listener, 0), "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\n\r\n")
                    .unwrap();
            }
            drop(listener);
            assert!(reader.read(&mut [0]).is_err());
            assert_eq!(monitor.transient(), transient, "{status}");
        }
    }
}
