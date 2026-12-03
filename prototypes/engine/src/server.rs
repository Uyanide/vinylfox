//! Local HTTP server that imitates a streaming CDN for repeatable tests.
//!
//! - `GET /resolve/<id>` returns a signed media URL that expires after a TTL.
//! - `GET /media/<id>?exp=<ms>` serves the file with Range support, throttled,
//!   and answers 403 once the URL expired.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::consts::server as k;
use crate::log;

pub struct ServerConfig {
    pub files: Vec<PathBuf>,
    /// Bytes per second; `None` means unthrottled.
    pub rate: Option<u64>,
    pub url_ttl: Duration,
    /// Cut the first response that reaches this many bytes.
    pub drop_after: Option<u64>,
    /// Delay before every response, imitating network round trips.
    pub latency: Duration,
}

pub struct Server {
    pub port: u16,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

impl Server {
    pub async fn start(cfg: ServerConfig) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let cfg = Arc::new(cfg);
        let drops = Arc::new(AtomicU64::new(0));
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let cfg = cfg.clone();
                let drops = drops.clone();
                tokio::spawn(async move {
                    if let Err(e) = handle(sock, &cfg, port, &drops).await {
                        log!("server: {e}");
                    }
                });
            }
        });
        Ok(Self { port })
    }

    pub fn resolve_url(&self, id: usize) -> String {
        format!("http://127.0.0.1:{}/resolve/{id}", self.port)
    }
}

async fn handle(mut sock: TcpStream, cfg: &ServerConfig, port: u16, drops: &AtomicU64) -> Result<()> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if sock.read(&mut byte).await? == 0 {
            return Ok(());
        }
        head.push(byte[0]);
    }
    tokio::time::sleep(cfg.latency).await;
    let head = String::from_utf8_lossy(&head);
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
    let range = head
        .lines()
        .find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(str::to_string));

    if let Some(id) = path.strip_prefix("/resolve/") {
        let exp = now_ms() + cfg.url_ttl.as_millis() as u64;
        let body = format!("http://127.0.0.1:{port}/media/{id}?exp={exp}");
        let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        sock.write_all(resp.as_bytes()).await?;
        return Ok(());
    }

    let Some(rest) = path.strip_prefix("/media/") else { return reply(&mut sock, "404 Not Found").await };
    let (id, query) = rest.split_once('?').unwrap_or((rest, ""));
    let exp: u64 = query.strip_prefix("exp=").and_then(|v| v.parse().ok()).unwrap_or(0);
    if now_ms() > exp {
        log!("server: 403 for expired URL");
        return reply(&mut sock, "403 Forbidden").await;
    }
    let Some(file) = id.parse::<usize>().ok().and_then(|i| cfg.files.get(i)) else {
        return reply(&mut sock, "404 Not Found").await;
    };
    let mut f = tokio::fs::File::open(file).await?;
    let size = f.metadata().await?.len();
    let (start, end) = match range.as_deref().and_then(|r| r.split_once('-')) {
        Some((s, e)) => {
            let s: u64 = s.trim().parse().unwrap_or(0);
            let e: u64 = e.trim().parse().map(|e: u64| e + 1).unwrap_or(size).min(size);
            (s, e)
        }
        None => (0, size),
    };
    let status = if range.is_some() { "206 Partial Content" } else { "200 OK" };
    let mut resp = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n",
        end - start
    );
    if range.is_some() {
        resp += &format!("Content-Range: bytes {start}-{}/{size}\r\n", end.saturating_sub(1));
    }
    resp += "\r\n";
    sock.write_all(resp.as_bytes()).await?;

    f.seek(std::io::SeekFrom::Start(start)).await?;
    let mut buf = vec![0u8; k::CHUNK_BYTES];
    let mut sent = 0u64;
    while start + sent < end {
        let want = (k::CHUNK_BYTES as u64).min(end - start - sent) as usize;
        let n = f.read(&mut buf[..want]).await?;
        if n == 0 {
            break;
        }
        sock.write_all(&buf[..n]).await?;
        sent += n as u64;
        if cfg.drop_after.is_some_and(|c| sent >= c)
            && drops.compare_exchange(0, 1, Ordering::Relaxed, Ordering::Relaxed).is_ok()
        {
            log!("server: dropping connection after {sent} bytes");
            return Ok(());
        }
        if let Some(rate) = cfg.rate {
            tokio::time::sleep(Duration::from_secs_f64(n as f64 / rate as f64)).await;
        }
    }
    Ok(())
}

async fn reply(sock: &mut TcpStream, status: &str) -> Result<()> {
    let resp = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    sock.write_all(resp.as_bytes()).await?;
    Ok(())
}
