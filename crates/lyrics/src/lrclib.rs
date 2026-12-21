//! Metadata-only lyric source.

use provider::{
    BoxFuture, Error, LyricAnswer, LyricCandidate, LyricDocument, LyricsSearch, TrackInfo,
};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use std::time::Duration;

const API: &str = "https://lrclib.net/api";
const MAX_BODY: usize = 4 * 1024 * 1024;
pub const ID: &str = "lrclib";
pub const NAME: &str = "LRCLIB";

pub struct Lrclib {
    client: Client,
    base: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    id: u64,
    track_name: String,
    artist_name: String,
    album_name: Option<String>,
    duration: Option<f64>,
    instrumental: bool,
    synced_lyrics: Option<String>,
}

impl Record {
    fn candidate(self, matched: bool) -> LyricCandidate {
        let id = self.id.to_string();
        let info = TrackInfo {
            title: Some(self.track_name),
            artists: vec![self.artist_name],
            album: self.album_name,
            duration: self.duration.and_then(|s| Duration::try_from_secs_f64(s).ok()),
        };
        let answer = if self.instrumental {
            LyricAnswer::Instrumental
        } else {
            LyricAnswer::Documents(
                self.synced_lyrics
                    .into_iter()
                    .map(|original| LyricDocument {
                        id: id.clone(),
                        info: info.clone(),
                        original,
                        ..Default::default()
                    })
                    .collect(),
            )
        };
        LyricCandidate { id, info, matched, inline: Some(answer) }
    }
}

fn transport(err: reqwest::Error) -> Error {
    Error::Transient(err.without_url().into())
}

impl Lrclib {
    pub fn new(client: Client) -> Self {
        Self { client, base: API.into() }
    }

    async fn request<T: serde::de::DeserializeOwned>(
        &self,
        endpoint: &str,
        query: &[(&str, &str)],
    ) -> Result<Option<T>, Error> {
        let mut response = self
            .client
            .get(format!("{}/{endpoint}", self.base))
            .query(query)
            .send()
            .await
            .map_err(transport)?;
        if response.status() == StatusCode::NOT_FOUND && endpoint != "search" {
            return Ok(None);
        }
        let status = response.status();
        if !status.is_success() {
            return Err(Error::Transient(format!("lrclib HTTP {status}").into()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport)? {
            if chunk.len() > MAX_BODY - body.len() {
                return Err(Error::Other("lrclib response exceeds limit".into()));
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body)
            .map(Some)
            .map_err(|_| Error::Other("invalid lrclib response".into()))
    }

    async fn list(&self, query: &[(&str, &str)]) -> Result<Vec<LyricCandidate>, Error> {
        let records = self.request::<Vec<Record>>("search", query).await?.unwrap_or_default();
        Ok(records.into_iter().map(|record| record.candidate(false)).collect())
    }

    async fn find(&self, info: &TrackInfo) -> Result<Vec<LyricCandidate>, Error> {
        if !crate::queryable(info) {
            return Ok(Vec::new());
        }
        let title = info.title.as_deref().unwrap();
        if let Some(album) = info.album.as_deref().filter(|s| !s.trim().is_empty()) {
            let artist = info.artists.join(", ");
            let duration = info.duration.unwrap().as_secs_f64().to_string();
            let query = [
                ("track_name", title),
                ("artist_name", &artist),
                ("album_name", album),
                ("duration", &duration),
            ];
            if let Some(record) = self.request::<Record>("get", &query).await? {
                let direct = vec![record.candidate(true)];
                if crate::automatic(info, &direct).is_some() {
                    return Ok(direct);
                }
            }
        }
        self.list(&[("track_name", title), ("artist_name", &info.artists[0])]).await
    }
}

impl LyricsSearch for Lrclib {
    fn access(&self) -> provider::LyricAccess {
        provider::LyricAccess { network: true, cache: true }
    }

    fn lookup<'a>(
        &'a self,
        info: &'a TrackInfo,
    ) -> BoxFuture<'a, Result<Vec<LyricCandidate>, Error>> {
        Box::pin(self.find(info))
    }
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<LyricCandidate>, Error>> {
        Box::pin(async move { self.list(&[("q", query)]).await })
    }
    fn fetch<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<LyricAnswer, Error>> {
        Box::pin(async move {
            let id = id.parse::<u64>().map_err(|e| Error::Other(e.into()))?;
            let record = self.request::<Record>(&format!("get/{id}"), &[]).await?;
            Ok(record
                .and_then(|r| r.candidate(true).inline)
                .unwrap_or_else(|| LyricAnswer::Documents(Vec::new())))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    /// A client for the plain-HTTP test server; building one still needs a crypto provider.
    fn client(timeout: Option<Duration>) -> Client {
        #[expect(deprecated, reason = "ring keeps release binaries independent of system AWS-LC")]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut builder = Client::builder().no_proxy();
        if let Some(timeout) = timeout {
            builder = builder.timeout(timeout);
        }
        builder.build().unwrap()
    }

    fn serve(replies: Vec<(u16, String)>) -> (Lrclib, thread::JoinHandle<Vec<String>>) {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let client = client(Some(Duration::from_secs(3)));
        let worker = thread::spawn(move || {
            let mut requests = Vec::new();
            for (status, body) in replies {
                let (mut stream, _) = socket.accept().unwrap();
                let mut lines = BufReader::new(&stream).lines();
                requests.push(lines.next().unwrap().unwrap());
                for line in lines {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} Reply\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
            requests
        });
        (Lrclib { client, base }, worker)
    }

    #[tokio::test]
    async fn get_falls_back_to_first_artist_and_manual_query_is_encoded() {
        let record = r#"{"id":7,"trackName":"A & B","artistName":"C, D","duration":12.5,"instrumental":true}"#;
        let synced = r#"[{"id":8,"trackName":"A","artistName":"C","instrumental":false,"syncedLyrics":"[0:00]a<0:01>b"}]"#;
        let (source, worker) =
            serve(vec![(404, String::new()), (200, format!("[{record}]")), (200, synced.into())]);
        let track = TrackInfo {
            title: Some("A & B".into()),
            artists: vec!["C".into(), "D".into()],
            album: Some("X".into()),
            duration: Some(Duration::from_millis(12500)),
        };
        let found = source.lookup(&track).await.unwrap();
        assert!(matches!(
            crate::automatic(&track, &found).unwrap().inline,
            Some(LyricAnswer::Instrumental)
        ));
        let manual = source.search("a+b &").await.unwrap();
        let Some(LyricAnswer::Documents(docs)) = &manual[0].inline else { panic!() };
        let t = crate::timeline(&docs[0]).unwrap();
        assert_eq!(t.groups()[0].highlighted(0, t.cursor(Some(Duration::ZERO), 0).unwrap()), 1);
        let requests = worker.join().unwrap();
        assert!(
            requests[0]
                .contains("track_name=A+%26+B&artist_name=C%2C+D&album_name=X&duration=12.5")
        );
        assert!(requests[1].contains("/search?track_name=A+%26+B&artist_name=C "));
        assert!(requests[2].contains("q=a%2Bb+%26"));
    }

    #[tokio::test]
    async fn failures_do_not_expose_queries_or_bodies() {
        let (source, worker) = serve(vec![
            (429, "private".into()),
            (200, "private".into()),
            (200, " ".repeat(MAX_BODY + 1)),
        ]);
        for _ in 0..3 {
            let err = source.search("private").await.unwrap_err();
            assert!(!format!("{err:?}").contains("private"));
        }
        worker.join().unwrap();
    }

    #[tokio::test]
    async fn cancellation_drops_a_stalled_request() {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let source = Lrclib { client: client(None), base };
        let (tx, rx) = tokio::sync::oneshot::channel();
        let worker = thread::spawn(move || {
            let (stream, _) = socket.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 && line != "\r\n" {
                line.clear();
            }
            tx.send(()).unwrap();
            assert_eq!(reader.read_line(&mut line).unwrap(), 0);
        });
        let task = tokio::spawn(async move { source.search("test").await });
        rx.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        worker.join().unwrap();
    }
}
