use provider::Credentials;
use std::io;
use std::sync::Arc;

use reqwest::header::{COOKIE, USER_AGENT};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use super::*;

const SONGS: &str = include_str!("../tests/fixtures/song_detail.json");
const CHART: &str = include_str!("../tests/fixtures/playlist.json");
const READ: Endpoint = Endpoint::web("sample", "/api/sample");

#[derive(Default, Clone)]
struct Memory(Arc<Mutex<Option<Vec<u8>>>>);
impl Credentials for Memory {
    fn read(&self) -> io::Result<Option<Vec<u8>>> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn write(&self, data: &[u8]) -> io::Result<()> {
        *self.0.lock().unwrap() = Some(data.into());
        Ok(())
    }
}

// Socket readiness follows real time; a paused clock can expire HTTP deadlines before I/O runs.
struct Server(TcpListener);
impl Server {
    async fn start() -> (Ncm, Self) {
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut api = Ncm::new().unwrap();
        api.http =
            reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(3)).build().unwrap();
        api.server = Some(format!("http://{}/", socket.local_addr().unwrap()).parse().unwrap());
        (api, Self(socket))
    }

    async fn receive(&self) -> (TcpStream, String) {
        let (stream, _) =
            tokio::time::timeout(Duration::from_secs(4), self.0.accept()).await.unwrap().unwrap();
        let mut reader = BufReader::new(stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut headers).await.unwrap() > 0);
        }
        let len = headers
            .lines()
            .find_map(|s| s.strip_prefix("content-length: "))
            .map_or(0, |v| v.parse().unwrap());
        reader.read_exact(&mut vec![0; len]).await.unwrap();
        (reader.into_inner(), headers)
    }

    async fn reply(&self, headers: &str, body: &str) -> String {
        let (mut stream, request) = self.receive().await;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
        request
    }
}

#[test]
fn desktop_and_web_requests() {
    let api = Ncm::new().unwrap();
    let mut identity = api.session.lock().unwrap().identity.clone();
    identity.cookies.insert("MUSIC_U".into(), "sentinel=".into());
    let path = "/api/sample";
    let params = json!({"id":42});
    let web = wire::build(&api.http, Transport::Api, path, &params, &identity, None).unwrap();
    assert!(
        web.method() == "GET" && web.url().as_str() == "https://music.163.com/api/sample?id=42"
    );
    assert!(web.headers()[COOKIE] == "MUSIC_U=sentinel=");
    let post = wire::build(&api.http, Transport::Eapi, path, &params, &identity, None).unwrap();
    assert!(
        post.method() == "POST"
            && post.url().as_str() == "https://interfacepc.music.163.com/eapi/sample"
    );
    let cookies = post.headers()[COOKIE].to_str().unwrap();
    assert!(
        cookies.contains("os=pc")
            && cookies.contains("MUSIC_U=sentinel%3D")
            && cookies.contains(&identity.device)
    );
    assert!(
        post.headers()[USER_AGENT].to_str().unwrap().contains("NeteaseMusicDesktop/3.1.17.204416")
    );
    let bytes = post.body().unwrap().as_bytes().unwrap().strip_prefix(b"params=").unwrap();
    assert!(bytes.len().is_multiple_of(32) && bytes.iter().all(u8::is_ascii_hexdigit));
}

#[tokio::test]
async fn catalogue_keeps_missing_and_repeated_positions() {
    let (api, server) = Server::start().await;
    let (result, _) =
        tokio::join!(api.song_details(&[186016, 1, 347230, 186016]), server.reply("", SONGS));
    let tracks = result.unwrap();
    assert_eq!(tracks.len(), 4);
    assert!(tracks[0].info.as_ref().unwrap().title.as_deref() == Some("晴天"));
    assert!(tracks[1].track.id == "1" && tracks[1].info.is_none() && !tracks[1].playable);
    assert!(tracks[2].info.as_ref().unwrap().artists == ["Beyond"] && !tracks[2].playable);
    assert!(tracks[0] == tracks[3]);
    let (result, _) = tokio::join!(api.playlist(3778678), async {
        server.reply("", CHART).await;
        server.reply("", r#"{"code":200,"songs":[]}"#).await;
    });
    let tracks = result.unwrap();
    assert_eq!(tracks.len(), 200);
    assert!(tracks[0].track.id == "2163210456" && tracks[199].track.id == "3347295437");
}

#[tokio::test]
async fn full_playlist_is_batched_without_a_cap() {
    let (api, server) = Server::start().await;
    let ids: Vec<_> = (1..=1001).map(|id| json!({"id":id})).collect();
    let (tracks, _) = tokio::join!(api.playlist(7), async {
        server.reply("", &json!({"code":200,"playlist":{"id":7,"trackIds":ids}}).to_string()).await;
        for _ in 0..3 {
            server.reply("", r#"{"code":200,"songs":[]}"#).await;
        }
    });
    let tracks = tracks.unwrap();
    live::verify_batches(&api, &(1..=1001).collect::<Vec<_>>(), &tracks);
}

#[tokio::test]
async fn refusal_renews_identity_before_one_retry() {
    let (api, server) = Server::start().await;
    let file = Memory::default();
    *api.session.lock().unwrap() = Session::open(Box::new(file.clone())).unwrap();
    let device = api.session.lock().unwrap().identity.device.clone();
    let start = tokio::time::Instant::now();
    let (result, _) = tokio::join!(api.song_details(&[347230]), async {
        let first = server
            .reply(
                "Set-Cookie: NMTID=renewed; Path=/\r\nSet-Cookie: __csrf=token\r\n",
                r#"{"code":-460}"#,
            )
            .await;
        let second = server.reply("", SONGS).await;
        assert!(
            first.contains(&device)
                && second.contains(&device)
                && second.contains("NMTID=renewed")
                && second.contains("__csrf=token")
        );
    });
    assert!(result.is_ok() && start.elapsed() >= RETRY_DELAY);
    let restored = Session::open(Box::new(file)).unwrap().identity;
    assert!(
        restored.device.len() == 52
            && restored.device == device
            && restored.cookies["NMTID"] == "renewed"
    );
}

#[tokio::test]
async fn refusals_stop_and_actions_never_retry() {
    let (api, server) = Server::start().await;
    for operation in [Operation::Read, Operation::Action, Operation::LoginPoll] {
        let mut attempts = 0;
        let request =
            api.request::<Value>(0, Endpoint { account: true, operation, ..READ }, json!({}));
        tokio::pin!(request);
        let result = loop {
            tokio::select! {
                result = &mut request => break result,
                _ = server.reply("", r#"{"code":-460}"#) => {
                    attempts += 1;
                    assert!(attempts <= 2);
                }
            }
        };
        assert!(matches!(result, Err(Error::Transient(_))));
        assert_eq!(attempts, if operation == Operation::Read { 2 } else { 1 });
    }
}

#[tokio::test]
async fn account_expiry_and_content_denial() {
    let (api, server) = Server::start().await;
    for (account, code, headers, expires) in [
        (false, 401, "", false),
        (false, 301, "", true),
        (false, 302, "", true),
        (true, 301, "", true),
        (true, 302, "", true),
        (true, 401, "", true),
        (false, 200, "Set-Cookie: MUSIC_U=gone; Max-Age=0\r\n", true),
        (false, 200, "Set-Cookie: MUSIC_U=gone; Expires=Thu, 01 Jan 1970 00:00:00 GMT\r\n", true),
    ] {
        api.session.lock().unwrap().identity.cookies.insert("MUSIC_U".into(), "sentinel".into());
        let epoch = api.epoch();
        let body = json!({"code":code}).to_string();
        let (result, _) = tokio::join!(
            api.request::<Value>(epoch, Endpoint { account, ..READ }, json!({})),
            server.reply(headers, &body)
        );
        if expires {
            assert!(matches!(result, Err(Error::Expired(e)) if e==api.epoch()))
        } else {
            assert!(matches!(result, Err(Error::Unplayable(_))))
        }
        assert_eq!(api.epoch() != epoch, expires);
        assert_eq!(api.session.lock().unwrap().identity.cookies.is_empty(), expires);
    }
}

#[tokio::test]
async fn logout_rejects_late_cookie_and_body() {
    let (api, server) = Server::start().await;
    let (result, _) = tokio::join!(api.song_details(&[347230]), async {
        let (mut stream, _) = server.receive().await;
        api.session.lock().unwrap().clear();
        let reply = format!(
            "HTTP/1.1 200 OK\r\nSet-Cookie: MUSIC_U=late\r\nContent-Length: {}\r\n\r\n{SONGS}",
            SONGS.len()
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
    });
    assert!(matches!(result, Err(Error::Other(_))));
    assert!(api.session.lock().unwrap().identity.cookies.is_empty());
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);
impl io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn diagnostics_include_safe_context_only() {
    use std::error::Error as _;
    let (mut api, server) = Server::start().await;
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || writer.clone())
        .finish();
    // With only one dispatcher, a parallel test can register our callsite on a
    // thread with no subscriber and cache it as disabled for the whole process.
    let _other = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    api.session.lock().unwrap().identity.cookies.insert("MUSIC_U".into(), "COOKIE_SENTINEL".into());
    let mut errors = String::new();
    for body in [
        r#"{"code":200,"playlist":{"id":1,"trackIds":[{"id":"https://host.invalid/file?signature=SIGNED_SENTINEL"}]}}"#,
        r#"{"code":405,"message":"BODY_SENTINEL"}"#,
        "BODY_SENTINEL",
    ] {
        let (result, _) = tokio::join!(
            api.playlist(1),
            server.reply("Set-Cookie: NMTID=HEADER_SENTINEL\r\n", body)
        );
        let err = result.unwrap_err();
        assert_eq!(matches!(err, Error::Transient(_)), body.contains("405"));
        errors.push_str(&format!("{err:?} {err} {:?}", err.source()));
    }
    api.http =
        reqwest::Client::builder().no_proxy().timeout(Duration::from_millis(100)).build().unwrap();
    api.server.as_mut().unwrap().set_query(Some("secret=URL_SENTINEL"));
    let err = api.request::<Value>(0, READ, json!({"key":"REQUEST_SENTINEL"})).await.unwrap_err();
    assert!(matches!(err, Error::Transient(_)));
    errors.push_str(&format!("{err:?} {err} {:?}", err.source()));
    let output = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    for field in [
        "WARN",
        "endpoint=\"playlist_detail\"",
        "transport=\"api\"",
        "attempt=1",
        "elapsed_ms=",
        "status=200",
        "code=405",
        "failure=\"service\"",
        "failure=\"timeout\"",
        "failure=\"decode\"",
        "field=\"playlist.trackIds[0].id\"",
    ] {
        assert!(output.contains(field), "missing diagnostic {field}");
    }
    assert!(!output.contains("SENTINEL") && !errors.contains("SENTINEL"));
}

const PROFILE: &str = r#"{"code":200,"profile":{"userId":42,"nickname":"Listener"}}"#;
const KEY: &str = r#"{"code":200,"unikey":"synthetic"}"#;

#[tokio::test]
async fn scan_verifies_profile_before_publishing_session() {
    use provider::{Account, Auth, AuthAction, Prompt};
    let (api, server) = Server::start().await;
    let file = Memory::default();
    api.restore(Box::new(file.clone())).unwrap();
    assert!(matches!(api.playlist(3136952023).await, Err(Error::SignInRequired)));
    let login = api.act(AuthAction::Start);
    assert!(matches!(api.account(), Account::SigningIn(Prompt::Waiting)));
    let (result, _) = tokio::join!(login, async {
        server.reply("Set-Cookie: NMTID=qr\r\n", KEY).await;
        for code in [801, 802, 803] {
            let cookie = if code == 803 { "Set-Cookie: MUSIC_U=synthetic\r\n" } else { "" };
            let request = server.reply(cookie, &json!({"code":code}).to_string()).await;
            assert!(request.contains("NMTID=qr"));
            let Account::SigningIn(Prompt::Qr { modules, scanned, paste }) = api.account() else {
                panic!()
            };
            assert!(paste && scanned == (code == 803));
            assert!(modules[4][4] && modules[..4].iter().flatten().all(|v| !v));
        }
        assert!(api.session.lock().unwrap().identity.cookies.is_empty());
        assert!(server.reply("", PROFILE).await.contains("MUSIC_U=synthetic"));
    });
    result.unwrap();
    assert!(api.account() == Account::SignedIn("Listener".into()));
    assert_eq!(api.epoch(), 1);
    assert!(api.observed.lock().unwrap().is_empty());
    let restored = Ncm::new().unwrap();
    restored.restore(Box::new(file.clone())).unwrap();
    assert!(restored.account() == api.account());
    restored.act(AuthAction::SignOut).await.unwrap();
    assert!(restored.account() == Account::SignedOut);
    assert!(Session::open(Box::new(file)).unwrap().identity.cookies.is_empty());
}

#[tokio::test]
async fn paste_supersedes_pending_profile_and_cancel_discards_it() {
    use provider::{Account, Auth, AuthAction::*};
    let (api, server) = Server::start().await;
    for action in [Cancel, Paste("new".into())] {
        let (result, _) = tokio::join!(api.act(Paste("old".into())), async {
            let (mut stream, _) = server.receive().await;
            let next = api.act(action);
            if matches!(api.account(), Account::SigningIn(_)) {
                let (result, request) = tokio::join!(next, server.reply("", PROFILE));
                result.unwrap();
                assert!(request.contains("MUSIC_U=new"));
            } else {
                next.await.unwrap();
            }
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{PROFILE}",
                        PROFILE.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        result.unwrap();
        assert!(api.session.lock().unwrap().identity.cookies.values().all(|value| value == "new"));
    }
    assert!(api.account() == Account::SignedIn("Listener".into()));
    assert_eq!(api.epoch(), 1);
}

#[tokio::test]
async fn failed_login_never_installs_a_cookie() {
    use provider::{Account, Auth, AuthAction::*, Prompt};
    let (api, server) = Server::start().await;
    let (result, _) = tokio::join!(api.act(Start), server.reply("", r#"{"code":405}"#));
    assert!(result.is_err() && api.account() == Account::SigningIn(Prompt::Paste));
    let (result, _) = tokio::join!(
        api.act(Paste("invalid".into())),
        server.reply("", r#"{"code":200,"profile":null}"#)
    );
    assert!(result.is_err());
    for code in [800, 803] {
        let (result, _) = tokio::join!(api.act(Start), async {
            server.reply("", KEY).await;
            server.reply("", &json!({"code":code}).to_string()).await;
        });
        assert!(result.is_err() && api.account() == Account::SignedOut);
        assert!(api.session.lock().unwrap().identity.cookies.is_empty());
    }
    assert_eq!(api.epoch(), 0);
}

#[tokio::test]
async fn stream_caps_once_and_caches_the_delivered_level() {
    use provider::{Input, Source};
    let (mut api, server) = Server::start().await;
    api.region = Some("192.0.2.1".parse().unwrap());
    let (play, headers) = tokio::join!(api.resolve("42"), async {
        server.reply("",r#"{"code":200,"songs":[],"privileges":[{"id":42,"st":0,"pl":320000,"plLevel":"exhigh"}]}"#).await;
        server.reply("", include_str!("../tests/fixtures/full.json")).await
    });
    let Playback::Engine(Source { input: Input::Http(input), gain, .. }) = play.unwrap() else {
        panic!()
    };
    assert!(
        headers.contains("x-real-ip: 192.0.2.1") && headers.contains("x-forwarded-for: 192.0.2.1")
    );
    assert_eq!(
        api.observed.lock().unwrap()[1].1,
        json!({"ids":"[42]","level":"exhigh","encodeType":"mp3"})
    );
    assert_eq!(input.url, "https://m12c.music.126.net/audio?file=m12.music.126.net");
    assert_eq!(input.headers.last().unwrap().1, "no-cache");
    assert_eq!(input.quality_key, "standard");
    assert_eq!(
        api.audio_reuse("42"),
        provider::AudioReuse::Disk(
            ["hires", "lossless", "exhigh", "higher", "standard", "unrated"]
                .map(String::from)
                .to_vec()
        )
    );
    assert_eq!(input.size, Some(2300000));
    assert_eq!(gain.track, Some(provider::Gain { db: -8.7978, peak: Some(1.0) }));
}

#[tokio::test]
async fn absent_catalogue_entry_still_requests_full_audio() {
    let (api, server) = Server::start().await;
    let denied = include_str!("../tests/fixtures/unavailable.json");
    for (id, body) in
        [("42", denied), ("43", denied), ("42", include_str!("../tests/fixtures/preview.json"))]
    {
        let (play, headers) = tokio::join!(api.resolve(id), async {
            server.reply("", r#"{"code":200,"songs":[]}"#).await;
            server.reply("", body).await
        });
        assert!(!headers.contains("x-real-ip") && !headers.contains("x-forwarded-for"));
        assert_eq!(api.observed.lock().unwrap().last().unwrap().1["level"], "lossless");
        assert!(matches!(play, Err(Error::Unplayable(_))));
    }
}

fn sign_in(api: &Ncm) {
    let mut session = api.session.lock().unwrap();
    session.identity.profile = Some(session::Profile { id: 42, nickname: "Listener".into() });
    session.identity.cookies.insert("MUSIC_U".into(), "synthetic".into());
}

#[tokio::test]
async fn search_keeps_non_liked_playlist_types_and_short_pages() {
    use provider::{Search, SearchItems, SearchKind};
    let (api, server) = Server::start().await;
    let body = r#"{"code":200,"result":{"playlistCount":8,"playlists":[
        {"id":7,"name":"list","trackCount":1,"specialType":300}
    ]}}"#;
    let (result, _) =
        tokio::join!(api.page("sample", SearchKind::Playlists, 3, 30), server.reply("", body));
    let page = result.unwrap();
    assert!(page.more && page.total == 8);
    assert!(matches!(page.items, SearchItems::Playlists(v) if v[0].id == "7"));
    assert_eq!(api.observed.lock().unwrap()[0].1["offset"], 3);
}

#[tokio::test]
async fn personal_lists_and_cloud_keep_their_own_paging_and_identity() {
    use provider::{Collection, Library, LyricAnswer, Lyrics};
    let (api, server) = Server::start().await;
    assert!(matches!(api.collections().await, Err(Error::SignInRequired)));
    sign_in(&api);
    let (result, _) = tokio::join!(api.collections(), async {
        for body in [
            r#"{"code":200,"playlist":[{"id":1,"name":"mine","trackCount":2,"specialType":5}],"more":true}"#,
            r#"{"code":200,"playlist":[{"id":2,"name":"subscription","trackCount":12}],"more":false}"#,
            r#"{"code":200,"data":[{"id":3,"name":"album","size":9}],"count":1}"#,
        ] {
            server.reply("", body).await;
        }
    });
    let lists = result.unwrap();
    assert!(lists[0].liked && !lists[1].liked);
    assert_eq!(lists[3].collection, Collection::Album("3".into()));
    let (result, _) = tokio::join!(Library::tracks(&api, &lists[2].collection), async {
        server
            .reply("", r#"{"code":200,"data":[{"songId":14,"songName":"demo"}],"hasMore":true}"#)
            .await;
        let last = r#"{"code":200,"data":[
            {"songId":15,"simpleSong":{"id":7,"name":"other"}}
        ],"hasMore":false}"#;
        server.reply("", last).await;
    });
    let songs = result.unwrap();
    assert!(songs[0].playable);
    assert_eq!(content::song_id(&songs[1].track.id).unwrap(), 15);
    let (text, request) = tokio::join!(
        Lyrics::get(&api, &songs[1].track.id),
        server.reply("", r#"{"code":200,"lrc":"[00:02]demo"}"#)
    );
    assert!(request.starts_with("POST"));
    assert!(matches!(text, Ok(LyricAnswer::Documents(v)) if v[0].original == "[00:02]demo"));
}

#[tokio::test]
async fn radio_diagnoses_only_empty_batches() {
    use provider::Stations;
    let (api, server) = Server::start().await;
    assert!(matches!(api.batch("DEFAULT", None).await, Err(Error::SignInRequired)));
    sign_in(&api);
    for disabled in [true, false] {
        let (batch, _) = tokio::join!(api.batch("EXPLORE", None), async {
            server.reply("", r#"{"code":200,"data":[]}"#).await;
            server
                .reply(
                    "",
                    if disabled {
                        r#"{"code":200,"setting":{"personalServiceSetting":2}}"#
                    } else {
                        r#"{"code":500}"#
                    },
                )
                .await;
        });
        if disabled {
            assert!(matches!(batch, Err(Error::PersonalizationDisabled)))
        } else {
            assert!(batch.unwrap().is_empty())
        }
    }
}

#[test]
fn oversized_word_tags_keep_the_line_text() {
    let row = format!("[0,1]{}", "(0,1,0)a".repeat(provider::MAX_LYRIC_DOCUMENT / 8 - 1));
    assert!(row.len() <= provider::MAX_LYRIC_DOCUMENT);
    let text = crate::media::enhanced_lrc(&row).unwrap();
    assert!(text.starts_with("[00:00.000]aaa"));
}

#[tokio::test]
async fn desktop_word_timing_and_web_fallback() {
    use provider::{LyricAnswer, Lyrics};
    let (api, server) = Server::start().await;
    sign_in(&api);
    let body = r#"{"code":200,
        "yrc":{"lyric":"metadata\n[62234,800](62234,400,0)one (62634,400,0)two (echo)"},
        "ytlrc":{"lyric":"[01:02.6]translation"},"tlyric":{"lyric":"other"}
    }"#;
    let (answer, _) = tokio::join!(Lyrics::get(&api, "1"), server.reply("", body));
    let LyricAnswer::Documents(docs) = answer.unwrap() else { panic!() };
    let t = lrc::timeline(&docs[0]).unwrap();
    let g = &t.groups()[0];
    assert_eq!(&*g.lines[0], "one two (echo)");
    for (ms, prefix) in [(62234, "one "), (62633, "one "), (62634, "one two (echo)")] {
        let c = t.cursor(Some(std::time::Duration::from_millis(ms)), 0).unwrap();
        assert_eq!(&g.lines[0][..g.highlighted(0, c)], prefix);
    }
    assert_eq!(docs[0].translation.as_deref(), Some("[01:02.6]translation"));
    let (answer, _) = tokio::join!(Lyrics::get(&api, "1"), async {
        server.reply("", r#"{"code":500}"#).await;
        let web = server.reply("", r#"{"code":200,"lrc":{"lyric":"[00:03]web"}}"#).await;
        assert!(web.starts_with("GET"));
    });
    assert!(matches!(answer, Ok(LyricAnswer::Documents(v)) if v[0].original == "[00:03]web"));
}

#[tokio::test]
async fn incomplete_metadata_keeps_the_batch_and_upload_fallbacks() {
    use provider::{Collection, Library};
    let (api, server) = Server::start().await;
    let (tracks, _) = tokio::join!(
        api.song_details(&[1, 2]),
        server.reply(
            "",
            r#"{"code":200,"privileges":null,"songs":[
        {"id":1,"name":"old","ar":null,"al":null,"dt":null},
        {"id":2,"name":"new","ar":[{"name":null},{"name":"A"}],"dt":42}]}"#
        )
    );
    let tracks = tracks.unwrap();
    assert!(tracks[0].info.as_ref().unwrap().duration.is_none());
    assert_eq!(tracks[1].info.as_ref().unwrap().artists, ["A"]);
    let (tracks, _) = tokio::join!(
        api.playlist(7),
        server.reply("", r#"{"code":200,"playlist":{"id":7,"trackIds":null}}"#)
    );
    assert!(tracks.unwrap().is_empty());
    sign_in(&api);
    let drive = Collection::Custom("cloud".into());
    let (tracks, _) = tokio::join!(Library::tracks(&api, &drive),server.reply("",r#"{"code":200,"hasMore":false,"data":[
        {"songId":1,"artist":"A","album":"B","simpleSong":{"ar":[{"name":null}],"al":{"name":null}}},
        {"songId":2,"artist":"","album":" "}]}"#));
    let tracks = tracks.unwrap();
    let first = tracks[0].info.as_ref().unwrap();
    assert_eq!(first.artists, ["A"]);
    assert_eq!(first.album.as_deref(), Some("B"));
    let second = tracks[1].info.as_ref().unwrap();
    assert!(second.artists.is_empty() && second.album.is_none());
}

#[tokio::test]
async fn paging_rejects_stalled_continuations() {
    use provider::Library;
    let (api, server) = Server::start().await;
    sign_in(&api);
    let page = r#"{"code":200,"playlist":[{"id":7,"name":"list"}],"more":true}"#;
    let (lists, _) = tokio::join!(api.collections(), async {
        server.reply("", page).await;
        server.reply("", page).await;
    });
    assert!(lists.is_err());
    let (lists, _) = tokio::join!(
        api.collections(),
        server.reply("", r#"{"code":200,"playlist":null,"more":true}"#)
    );
    assert!(lists.is_err());
    let (lists, _) = tokio::join!(api.collections(), async {
        server.reply("", r#"{"code":200,"playlist":null,"more":false}"#).await;
        server.reply("", r#"{"code":200,"data":null,"count":0}"#).await;
    });
    let lists = lists.unwrap();
    let (tracks, _) = tokio::join!(
        Library::tracks(&api, &lists[0].collection),
        server.reply("", r#"{"code":200,"data":null,"hasMore":false}"#)
    );
    assert!(tracks.unwrap().is_empty());
}

#[tokio::test]
async fn browse_continues_albums_and_checks_the_radar_session() {
    use provider::{Account, Auth, Browse, Collection, Content};
    let (api, server) = Server::start().await;
    let sections = api.sections(None).await.unwrap();
    for page in ["daily", "personal"] {
        assert!(sections.iter().any(|s| s.page == page));
        assert!(matches!(api.section(page).await, Err(Error::SignInRequired)));
    }
    assert!(
        matches!(api.section("stations").await.unwrap().items, Content::Stations(v) if !v.is_empty())
    );
    for (page, body) in [
        ("charts", include_str!("../tests/fixtures/charts.json")),
        ("recommended", include_str!("../tests/fixtures/recommended.json")),
    ] {
        let (r, _) = tokio::join!(api.section(page), server.reply("", body));
        assert!(matches!(r.unwrap().items, Content::Playlists(v) if v[0].track_count > 0));
    }
    let (r, _) = tokio::join!(
        api.section("albums"),
        server.reply("", include_str!("../tests/fixtures/new_albums.json"))
    );
    let next = r.unwrap().next.unwrap();
    let (r, _) =
        tokio::join!(api.section(&next), server.reply("", r#"{"code":200,"albums":[],"total":2}"#));
    assert!(r.unwrap().next.is_none());
    assert_eq!(api.observed.lock().unwrap().last().unwrap().1["offset"], 1);
    sign_in(&api);
    let body = r#"{"code":200,"recommend":[
        {"id":1,"name":"list","trackcount":3},{"id":2,"name":"other"}
    ]}"#;
    let (r, _) = tokio::join!(api.section("personal"), server.reply("", body));
    assert!(
        matches!(r.unwrap().items, Content::Playlists(v) if v[0].track_count == 3 && v[1].track_count == 0)
    );
    let radar = Collection::Playlist("3136952023".into());
    let (r, _) = tokio::join!(Browse::tracks(&api, &radar), async {
        server.reply("", PROFILE).await;
        server.reply("", r#"{"code":401}"#).await;
    });
    assert!(matches!(r, Err(Error::Expired(_))));
    assert!(api.account() == Account::SignedOut);
}

#[tokio::test]
async fn collection_ids_drive_song_requests() {
    use provider::{Browse, Collection, Content, Search};
    let (api, server) = Server::start().await;
    for (list, body, id) in [
        (
            Some(Collection::Album("1".into())),
            include_str!("../tests/fixtures/album.json"),
            "2116996",
        ),
        (
            Some(Collection::ArtistHotTracks("2".into())),
            include_str!("../tests/fixtures/artist.json"),
            "16435051",
        ),
        (None, include_str!("../tests/fixtures/new_songs.json"), "3469218224"),
    ] {
        let (tracks, _) = tokio::join!(
            async {
                if let Some(list) = list {
                    return Search::tracks(&api, &list).await.unwrap();
                }
                let Content::Tracks(tracks) = api.section("songs").await.unwrap().items else {
                    panic!()
                };
                tracks
            },
            async {
                server.reply("", body).await;
                server.reply("", r#"{"code":200,"songs":[]}"#).await;
            }
        );
        assert_eq!(tracks[0].track.id, id);
    }
}

#[tokio::test]
async fn cloud_artwork_preserves_query_and_uses_song_id() {
    use provider::{Artwork, ArtworkSource};
    let (api, server) = Server::start().await;
    let (image, _) = tokio::join!(
        Artwork::get(&api, "cloud:42", 320),
        server.reply(
            "",
            r#"{"code":200,"songs":[{"id":42,"al":{"picUrl":"http://p1.music.126.net:80/a?x=1"}}]}"#
        )
    );
    assert!(
        matches!(image.unwrap(),Some(ArtworkSource::Url(url)) if url == "https://p1.music.126.net/a?x=1&param=320y320")
    );
    let (image, _) = tokio::join!(
        Artwork::get(&api, "42", 320),
        server.reply("", r#"{"code":200,"songs":[{"id":42,"al":{}}]}"#)
    );
    assert!(image.unwrap().is_none());
}

#[tokio::test]
async fn metadata_lookup_only_needs_web_search() {
    use provider::{LyricAnswer, LyricsSearch, TrackInfo};
    let (api, server) = Server::start().await;
    assert!(LyricsSearch::search(&api, " ").await.unwrap().is_empty());
    let info = TrackInfo {
        title: Some("Someone Like You".into()),
        artists: vec!["Adele".into()],
        album: Some("Someone Like You".into()),
        duration: Some(Duration::from_millis(285240)),
    };
    let (hits, _) = tokio::join!(
        api.lookup(&info),
        server.reply("", include_str!("../tests/fixtures/search.json"))
    );
    let hits = hits.unwrap();
    assert_eq!(hits[0].info, info);
    assert_eq!(api.observed.lock().unwrap()[0].1["s"], "Someone Like You Adele");
    let (answer, _) = tokio::join!(
        api.fetch(&hits[0].id),
        server.reply("", include_str!("../tests/fixtures/lyrics.json"))
    );
    assert!(matches!(answer, Ok(LyricAnswer::Documents(d)) if lrc::timeline(&d[0]).is_some()));
    let (answer, _) =
        tokio::join!(api.fetch(&hits[0].id), server.reply("", r#"{"code":200,"nolyric":true}"#));
    assert!(matches!(answer, Ok(LyricAnswer::Instrumental)));
    assert_eq!(api.observed.lock().unwrap()[1].1["lv"], -1);
}

#[tokio::test]
async fn untimed_lyrics_fall_through_and_literal_parentheses_survive() {
    use provider::{LyricAnswer, Lyrics};
    let (api, server) = Server::start().await;
    sign_in(&api);
    let (answer, _) = tokio::join!(Lyrics::get(&api, "cloud:1"), async {
        server.reply("", r#"{"code":200,"lrc":"plain"}"#).await;
        let body = r#"{"code":200,
            "yrc":{"lyric":"[1000,200](1000,200,0)one (1,2,text)"},
            "ytlrc":{"lyric":"[ar:a]"},"tlyric":{"lyric":"[00:01]two"}
        }"#;
        server.reply("", body).await;
    });
    let LyricAnswer::Documents(docs) = answer.unwrap() else { panic!() };
    assert_eq!(docs[0].original, "[00:01.000]<00:01.000>one (1,2,text)\n");
    assert_eq!(docs[0].translation.as_deref(), Some("[00:01]two"));
    let (answer, _) = tokio::join!(Lyrics::get(&api, "1"), async {
        server.reply("", r#"{"code":200,"lrc":{"lyric":"[ar:a]"}}"#).await;
        server.reply("", r#"{"code":200,"lrc":{"lyric":"[00:03]web"}}"#).await;
    });
    assert!(matches!(answer,Ok(LyricAnswer::Documents(d)) if d[0].original=="[00:03]web"));
}

#[tokio::test]
async fn cloud_audio_with_non_configurable_levels_is_reusable() {
    let (api, server) = Server::start().await;
    for level in ["jymaster", "sky", "jyeffect"] {
        assert_eq!(catalog::quality(level), Some(crate::NcmQuality::Hires));
    }
    for level in [Value::Null, json!("higher")] {
        let body = json!({"code":200,"data":[{
            "id":1,"code":200,"level":level,"type":"wav","url":"https://m1.music.126.net/a"
        }]})
        .to_string();
        let (play, _) = tokio::join!(api.resolve("cloud:1"), async {
            let rights = r#"{"code":200,"privileges":[
                {"id":1,"plLevel":"jymaster","st":0,"pl":999000}
            ]}"#;
            server.reply("", rights).await;
            server.reply("", &body).await;
        });
        let Playback::Engine(source) = play.unwrap() else { panic!() };
        let provider::Input::Http(input) = source.input else { panic!() };
        assert!(
            matches!(api.audio_reuse("cloud:1"), provider::AudioReuse::Disk(keys) if keys.contains(&input.quality_key))
        );
    }
}

#[tokio::test]
async fn invalid_credentials_never_replace_a_verified_account() {
    use provider::{Account, Auth, AuthAction::Paste};
    let (api, server) = Server::start().await;
    let file = Memory::default();
    file.write(b"{").unwrap();
    api.restore(Box::new(file.clone())).unwrap();
    assert!(api.account() == Account::SignedOut);
    let (login, _) = tokio::join!(api.act(Paste("valid".into())), server.reply("", PROFILE));
    login.unwrap();
    let saved = file.read().unwrap();
    assert!(api.act(Paste("MUSIC_U=bad".into())).await.is_err());
    let (login, _) = tokio::join!(
        api.act(Paste("bad".into())),
        server.reply("", r#"{"code":200,"profile":{"userId":1,"nickname":"a\nb"}}"#)
    );
    assert!(login.is_err());
    assert!(api.account() == Account::SignedIn("Listener".into()));
    assert!(saved == file.read().unwrap());
}

#[tokio::test]
async fn cancellation_during_credential_write_restores_the_original_file() {
    use provider::{Account, Auth, AuthAction};
    struct CancelOnLogin(std::sync::Weak<Mutex<Session>>, Memory);
    impl Credentials for CancelOnLogin {
        fn read(&self) -> io::Result<Option<Vec<u8>>> {
            self.1.read()
        }

        fn write(&self, bytes: &[u8]) -> io::Result<()> {
            let identity: session::Identity = serde_json::from_slice(bytes)?;
            if identity.profile.is_some() {
                let shared = self.0.upgrade().unwrap();
                let mut session = shared.try_lock().expect("session locked during file write");
                session.attempt += 1;
                session.prompt = None;
            }
            self.1.write(bytes)
        }
    }

    let (api, server) = Server::start().await;
    let file = Memory::default();
    api.restore(Box::new(CancelOnLogin(Arc::downgrade(&api.session), file.clone()))).unwrap();
    let original = file.read().unwrap();
    let (login, _) =
        tokio::join!(api.act(AuthAction::Paste("token".into())), server.reply("", PROFILE));
    login.unwrap();
    assert!(api.account() == Account::SignedOut && api.epoch() == 0);
    assert!(file.read().unwrap() == original);
}

#[tokio::test]
async fn response_limit_checks_declared_and_streamed_sizes() {
    let (api, server) = Server::start().await;
    for declared in [true, false] {
        let mut meta = Response::default();
        let params = json!({});
        let (result, _) = tokio::join!(api.send::<Value>(0, READ, &params, &mut meta), async {
            let (mut stream, _) = server.receive().await;
            if declared {
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                    MAX_RESPONSE_BYTES + 1
                );
                stream.write_all(headers.as_bytes()).await.unwrap();
            } else {
                let headers = format!(
                    "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{MAX_RESPONSE_BYTES:x}\r\n"
                );
                stream.write_all(headers.as_bytes()).await.unwrap();
                stream.write_all(&vec![b' '; MAX_RESPONSE_BYTES]).await.unwrap();
                stream.write_all(b"\r\n1\r\n0\r\n0\r\n\r\n").await.unwrap();
            }
        });
        assert_eq!(result, Err(Failure::TooLarge));
    }
}

#[tokio::test]
async fn only_a_successful_poll_can_install_a_login_cookie() {
    let (api, server) = Server::start().await;
    let poll = Endpoint { operation: Operation::LoginPoll, ..READ };
    for (endpoint, code, accepted) in [(READ, 803, false), (poll, 802, false), (poll, 803, true)] {
        let body = json!({"code":code}).to_string();
        let (result, _) = tokio::join!(
            api.request::<Value>(0, endpoint, json!({})),
            server.reply("Set-Cookie: MUSIC_U=synthetic\r\n", &body)
        );
        assert_eq!(result.is_ok(), endpoint.operation == Operation::LoginPoll);
        assert_eq!(
            api.session.lock().unwrap().identity.cookies.contains_key(session::LOGIN),
            accepted
        );
    }
}

#[tokio::test]
async fn discovery_uses_each_endpoints_own_list_field() {
    use provider::{Browse, Content};
    let (api, server) = Server::start().await;
    sign_in(&api);
    let (daily, _) = tokio::join!(
        api.section("daily"),
        server.reply("", r#"{"code":200,"data":{"dailySongs":null,"songs":false}}"#)
    );
    assert!(matches!(daily.unwrap().items, Content::Tracks(v) if v.is_empty()));
    let (charts, _) =
        tokio::join!(api.section("charts"), server.reply("", r#"{"code":200,"result":[]}"#));
    assert!(matches!(charts, Err(Error::Other(_))));
}

#[tokio::test]
async fn cloud_lyric_probe_skips_missing_and_untimed_uploads() {
    let (api, server) = Server::start().await;
    sign_in(&api);
    let tracks = ["cloud:1", "cloud:2", "cloud:3"].into_iter();
    tokio::join!(live::verify_cloud_lyrics(&api, tracks), async {
        server.reply("", r#"{"code":200,"lrc":null}"#).await;
        server.reply("", r#"{"code":200,"lrc":"plain text"}"#).await;
        for _ in 0..2 {
            server.reply("", r#"{"code":200,"lrc":"[00:02]demo"}"#).await;
        }
    });
}

#[tokio::test]
async fn guarded_resolve_distinguishes_expiry_from_content_denial() {
    let (api, server) = Server::start().await;
    sign_in(&api);
    for code in [401, 301] {
        let body = json!({"code":code}).to_string();
        let (result, _) = tokio::join!(
            provider::for_account(&api, api.resolve("347230")),
            server.reply("", &body)
        );
        if code == 401 {
            assert!(matches!(result, Err(Error::Unplayable(_))));
        } else {
            assert!(matches!(result,Err(Error::Expired(e)) if e==api.epoch()));
        }
    }
}
