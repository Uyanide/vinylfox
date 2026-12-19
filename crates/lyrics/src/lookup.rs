//! Automatic lookup in source priority order. A lookup owns its cache writes.

use crate::{Timeline, matcher, timeline};
use provider::{LyricAnswer, LyricCandidate, LyricsSearch, Provider, TrackInfo, TrackRef};
use rusqlite::Connection;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use store::{
    StoreHandle,
    lyrics::{self as db, Cached, Choice, Override, Pin},
};
use tokio::sync::{Semaphore, oneshot};

const MATCHER_VERSION: u32 = 1;

#[derive(Clone)]
pub enum Source {
    Audio(Arc<dyn Provider>),
    Service { id: &'static str, name: &'static str, search: Arc<dyn LyricsSearch> },
}

impl Source {
    pub fn id(&self) -> &'static str {
        match self {
            Self::Audio(p) => p.id(),
            Self::Service { id, .. } => id,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            Self::Audio(p) => p.name(),
            Self::Service { name, .. } => name,
        }
    }
    pub async fn for_account<T>(
        &self,
        request: impl std::future::Future<Output = Result<T, provider::Error>>,
    ) -> Result<T, provider::Error> {
        match self {
            Self::Audio(p) => provider::for_account(p.as_ref(), request).await,
            Self::Service { .. } => request.await,
        }
    }

    pub fn search(&self) -> Option<&dyn LyricsSearch> {
        match self {
            Self::Audio(p) => p.lyrics_search(),
            Self::Service { search, .. } => Some(search.as_ref()),
        }
    }
}

/// One source asked one way: for the track's own documents, or by its metadata.
#[derive(Clone, Copy)]
pub struct Step<'a> {
    pub source: &'a Source,
    pub own: bool,
}

impl Step<'_> {
    /// Every step but the local provider's own files asks a service, so only those are
    /// cached and only those run while online lyrics are off.
    pub fn remote(self) -> bool {
        !self.own || self.source.id() != store::LOCAL_PROVIDER
    }

    fn key(self, track: &TrackRef, info: &TrackInfo) -> Vec<u8> {
        let source = self.source.id();
        if self.own {
            serde_json::to_vec(&(MATCHER_VERSION, source, "get", &track.id))
        } else {
            serde_json::to_vec(&(
                MATCHER_VERSION,
                source,
                "lookup",
                &info.title,
                &info.artists,
                &info.album,
                info.duration.map(|d| d.as_millis()),
            ))
        }
        .expect("serializable lyric query")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Preparing,
    Loading,
    Found,
    Instrumental,
    Hidden,
    Missing,
    Offline,
    Failed,
}

/// What the store holds for a track before any source is asked.
#[derive(Clone, Debug, Default)]
pub struct Prepared {
    /// Tags or snapshot, never a display fallback.
    pub info: TrackInfo,
    pub settings: Override,
}

#[derive(Debug, Default)]
pub struct ResultSet {
    pub status: Status,
    pub timeline: Option<Timeline>,
    pub source: Option<String>,
}

impl ResultSet {
    fn of(status: Status) -> Self {
        Self { status, ..Default::default() }
    }

    /// `None` for stored text the parser rejects.
    fn shown(pin: &Pin) -> Option<Self> {
        let timeline = pin.document().as_ref().and_then(timeline);
        if pin.text.is_some() && timeline.is_none() {
            return None;
        }
        let status = if timeline.is_some() { Status::Found } else { Status::Instrumental };
        Some(Self { status, timeline, source: Some(pin.source.clone()) })
    }
}

/// The current track's lyrics as the views read them.
#[derive(Clone, Copy, Debug)]
pub struct State<'a> {
    pub result: &'a ResultSet,
    /// `None` until the store has answered.
    pub prepared: Option<&'a Prepared>,
    /// The offset in effect, including edits not yet stored.
    pub offset: i64,
}

impl State<'_> {
    pub fn choice(&self) -> Option<&Choice> {
        self.prepared.and_then(|p| p.settings.pin.as_ref())
    }
}

#[derive(Clone)]
pub struct Chain {
    pub sources: Vec<Source>,
    own_first: bool,
    store: StoreHandle,
    local: Arc<Semaphore>,
}

#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
    fn active(&self) -> bool {
        !self.0.load(Ordering::Acquire)
    }
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64
}

/// Runs `job` on the store thread; `None` once the store has stopped.
async fn ask<R: Send + 'static>(
    store: &StoreHandle,
    job: impl FnOnce(&mut Connection) -> R + Send + 'static,
) -> Option<R> {
    let (tx, rx) = oneshot::channel();
    store
        .submit(move |conn| {
            let _ = tx.send(job(conn));
        })
        .ok()?;
    rx.await.ok()
}

pub fn pin(source: &str, id: &str, label: String, answer: LyricAnswer) -> Option<Pin> {
    let (id, text) = match answer {
        LyricAnswer::Instrumental => (id.to_owned(), None),
        LyricAnswer::Documents(docs) => {
            let doc = docs.into_iter().find(|doc| timeline(doc).is_some())?;
            let id = if id.is_empty() { doc.id.clone() } else { id.to_owned() };
            (id, Some(doc.into()))
        }
    };
    Some(Pin { source: source.into(), id, label, text })
}

pub async fn resolve(
    source: &Source,
    candidate: &LyricCandidate,
) -> Result<LyricAnswer, provider::Error> {
    match &candidate.inline {
        Some(answer) => Ok(answer.clone()),
        None => {
            let search = source
                .search()
                .ok_or_else(|| provider::Error::Other("missing lyric source".into()))?;
            source.for_account(search.fetch(&candidate.id)).await
        }
    }
}

enum Reply {
    /// Several candidates qualify; left to the user and never cached.
    Ambiguous,
    Answer(Option<Pin>),
}

impl Chain {
    pub fn new(store: StoreHandle, sources: Vec<Source>) -> Self {
        Self { sources, store, own_first: true, local: Arc::new(Semaphore::new(1)) }
    }

    pub fn configured(&self, ids: Option<&[String]>) -> Self {
        let Some(ids) = ids else { return self.clone() };
        let sources = ids
            .iter()
            .filter_map(|id| self.sources.iter().find(|s| s.id() == id))
            .cloned()
            .collect();
        Self { sources, own_first: false, local: self.local.clone(), store: self.store.clone() }
    }

    pub fn steps<'a>(
        &'a self,
        track: &TrackRef,
        info: &TrackInfo,
    ) -> impl Iterator<Item = Step<'a>> + 'a {
        let queryable = crate::queryable(info);
        let provider = track.provider.clone();
        let first =
            self.own_first.then(|| self.sources.iter().find(|s| s.id() == provider)).flatten();
        first
            .into_iter()
            .chain(self.sources.iter().filter(move |s| first.is_none_or(|f| f.id() != s.id())))
            .flat_map(move |source| {
                let own = source.id() == provider
                    && matches!(source, Source::Audio(p) if p.lyrics().is_some());
                let search = queryable && source.search().is_some();
                [(own, true), (search, false)]
                    .into_iter()
                    .filter_map(move |(take, own)| take.then_some(Step { source, own }))
            })
    }

    /// The documents of an own step's provider for `track_id`.
    pub async fn own(&self, source: &Source, id: String) -> Result<LyricAnswer, provider::Error> {
        let Source::Audio(provider) = source else {
            return Ok(LyricAnswer::Documents(Vec::new()));
        };
        let provider = provider.clone();
        let local = provider.id() == store::LOCAL_PROVIDER;
        let get = async move {
            match provider.lyrics() {
                Some(api) => provider::for_account(provider.as_ref(), api.get(&id)).await,
                None => Ok(LyricAnswer::Documents(Vec::new())),
            }
        };
        // Aborting a task cannot stop a blocking file read. Keep its permit
        // inside a detached task so only the latest waiter can follow it.
        if local {
            let permit = self.local.clone().acquire_owned().await.unwrap();
            tokio::spawn(async move {
                let _permit = permit;
                get.await
            })
            .await
            .map_err(|e| provider::Error::Other(e.into()))?
        } else {
            get.await
        }
    }

    async fn prepare(&self, track: &TrackRef) -> Prepared {
        let target = track.clone();
        let read = ask(&self.store, move |conn| {
            (db::load(conn, &target), store::refs::tags(conn, &target))
        })
        .await;
        let Some((settings, info)) = read else { return Prepared::default() };
        let settings = settings
            .inspect_err(|err| tracing::warn!(%err, "cannot load lyric preferences"))
            .unwrap_or_default();
        let info = info
            .inspect_err(|err| tracing::warn!(%err, "cannot read lyric query tags"))
            .ok()
            .flatten()
            .unwrap_or_default();
        Prepared { info, settings }
    }

    async fn cached(&self, key: &[u8]) -> Option<Cached> {
        let key = key.to_vec();
        match ask(&self.store, move |conn| db::cached(conn, &key, now())).await? {
            Ok(found) => found,
            Err(err) => {
                tracing::warn!(%err, "cannot read lyric cache");
                None
            }
        }
    }

    async fn forget(&self, keys: Vec<Vec<u8>>) -> bool {
        let cleared =
            ask(&self.store, move |conn| keys.iter().try_for_each(|k| db::forget(conn, k))).await;
        let ok = matches!(cleared, Some(Ok(())));
        if !ok {
            tracing::warn!(?cleared, "cannot clear lyric cache");
        }
        ok
    }

    /// The store thread checks `cancel` itself: a queued job can outlive its request.
    fn remember(&self, key: Vec<u8>, pin: Option<Pin>, cancel: Cancellation) {
        let _ = self.store.submit(move |conn| {
            if cancel.active()
                && let Err(err) = db::cache(conn, &key, pin.as_ref(), now())
            {
                tracing::warn!(%err, "cannot cache lyrics");
            }
        });
    }

    async fn query(
        &self,
        step: Step<'_>,
        track: &TrackRef,
        info: &TrackInfo,
    ) -> Result<Reply, provider::Error> {
        let source = step.source;
        if step.own {
            let answer = self.own(source, track.id.clone()).await?;
            return Ok(Reply::Answer(pin(source.id(), "", source.name().into(), answer)));
        }
        let Some(search) = source.search() else { return Ok(Reply::Answer(None)) };
        let list = source.for_account(search.lookup(info)).await?;
        match matcher::select(info, &list) {
            Err(matcher::Ambiguous) => Ok(Reply::Ambiguous),
            Ok(None) => Ok(Reply::Answer(None)),
            Ok(Some(c)) => {
                let answer = resolve(source, c).await?;
                Ok(Reply::Answer(pin(source.id(), &c.id, source.name().into(), answer)))
            }
        }
    }

    /// `progress` gets the stored metadata and choice before any source is asked, so the
    /// offset can be adjusted while a slow service answers.
    pub async fn run(
        &self,
        track: &TrackRef,
        online: bool,
        reload: bool,
        cancel: Cancellation,
        progress: impl FnOnce(&Prepared),
    ) -> ResultSet {
        let prepared = self.prepare(track).await;
        progress(&prepared);
        match &prepared.settings.pin {
            Some(Choice::Pinned(pin)) => {
                if let Some(shown) = ResultSet::shown(pin) {
                    return shown;
                }
            }
            Some(Choice::Hidden) => return ResultSet::of(Status::Hidden),
            None => {}
        }
        let info = &prepared.info;
        let steps: Vec<_> = self.steps(track, info).collect();
        // Clear all matching requests before the first hit can short-circuit lookup.
        let stale = steps.iter().filter(|s| s.remote()).map(|s| s.key(track, info)).collect();
        if reload && !self.forget(stale).await {
            return ResultSet::of(Status::Failed);
        }
        let (mut failed, mut offline) = (false, false);
        for step in steps {
            if !cancel.active() {
                break;
            }
            let key = step.key(track, info);
            if step.remote() && !reload {
                match self.cached(&key).await {
                    Some(Cached::Miss) => continue,
                    Some(Cached::Found(pin)) => {
                        if let Some(shown) = ResultSet::shown(&pin) {
                            return shown;
                        }
                        let _ = self.forget(vec![key.clone()]).await;
                    }
                    None => {}
                }
            }
            if step.remote() && !online {
                offline = true;
                continue;
            }
            let pin = match self.query(step, track, info).await {
                Ok(Reply::Answer(pin)) => pin,
                Ok(Reply::Ambiguous) => continue,
                Err(err) => {
                    tracing::warn!(%err, source = step.source.id(), "lyric lookup failed");
                    failed = true;
                    continue;
                }
            };
            if !cancel.active() {
                break;
            }
            let shown = pin.as_ref().and_then(ResultSet::shown);
            if step.remote() {
                self.remember(key, pin, cancel.clone());
            }
            if let Some(shown) = shown {
                return shown;
            }
        }
        ResultSet::of(if failed {
            Status::Failed
        } else if offline {
            Status::Offline
        } else {
            Status::Missing
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use provider::{BoxFuture, Error, LyricDocument, Lyrics, Playback};
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Fake {
        local: AtomicBool,
        calls: AtomicUsize,
        cancel: Option<Cancellation>,
    }

    fn document(text: &str) -> LyricAnswer {
        LyricAnswer::Documents(vec![LyricDocument {
            original: format!("[0:00]{text}"),
            ..Default::default()
        }])
    }

    impl Provider for Fake {
        fn id(&self) -> &'static str {
            store::LOCAL_PROVIDER
        }
        fn name(&self) -> &'static str {
            "local"
        }
        fn lyrics(&self) -> Option<&dyn Lyrics> {
            Some(self)
        }
        fn lyrics_search(&self) -> Option<&dyn LyricsSearch> {
            Some(self)
        }
        fn resolve<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Playback, Error>> {
            unreachable!()
        }
    }

    impl Lyrics for Fake {
        fn get<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<LyricAnswer, Error>> {
            Box::pin(async move {
                Ok(if self.local.load(Ordering::Relaxed) {
                    document("local")
                } else {
                    LyricAnswer::Documents(Vec::new())
                })
            })
        }
    }

    impl LyricsSearch for Fake {
        fn lookup<'a>(
            &'a self,
            info: &'a TrackInfo,
        ) -> BoxFuture<'a, Result<Vec<LyricCandidate>, Error>> {
            Box::pin(async move {
                if let Some(cancel) = &self.cancel {
                    cancel.cancel();
                }
                self.calls.fetch_add(1, Ordering::Relaxed);
                Ok(vec![LyricCandidate {
                    id: "a".into(),
                    info: info.clone(),
                    matched: true,
                    inline: Some(document("remote")),
                }])
            })
        }
        fn search<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Vec<LyricCandidate>, Error>> {
            unreachable!()
        }
        fn fetch<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<LyricAnswer, Error>> {
            unreachable!()
        }
    }

    #[tokio::test]
    async fn cancelled_reply_cannot_populate_the_cache() {
        let conn = store::fixture::library(&[]);
        conn.execute("UPDATE tracks SET title='song'", []).unwrap();
        let store = store::Store::spawn(conn).unwrap();
        let cancel = Cancellation::default();
        let fake = Fake { cancel: Some(cancel.clone()), ..Default::default() };
        let chain = Chain::new(store.handle(), vec![Source::Audio(Arc::new(fake))]);
        let track = store::refs::local(1);
        chain.run(&track, true, true, cancel, |_| {}).await;
        assert_eq!(
            chain.run(&track, false, false, Cancellation::default(), |_| {}).await.status,
            Status::Offline
        );
        store.close();
    }

    #[tokio::test]
    async fn source_priority_and_reload_apply_before_cache_hits() {
        let conn = store::fixture::library(&[]);
        conn.execute("UPDATE tracks SET title='song'", []).unwrap();
        let store = store::Store::spawn(conn).unwrap();
        let fake = Arc::new(Fake::default());
        let chain = Chain::new(
            store.handle(),
            vec![
                Source::Service { id: "other", name: "Other", search: fake.clone() },
                Source::Audio(fake.clone()),
            ],
        );
        let track = store::refs::local(1);
        let preferred = chain.configured(Some(&["other".into(), "local".into()]));
        fake.local.store(true, Ordering::Relaxed);
        assert_eq!(
            preferred
                .run(&track, true, false, Cancellation::default(), |_| {})
                .await
                .source
                .as_deref(),
            Some("other")
        );
        let disabled = chain.configured(Some(&[]));
        assert_eq!(
            disabled.run(&track, true, false, Cancellation::default(), |_| {}).await.status,
            Status::Missing
        );
        assert_eq!(
            chain.run(&track, true, true, Cancellation::default(), |_| {}).await.source.as_deref(),
            Some("local")
        );
        let remote = chain.configured(Some(&["other".into()]));
        assert_eq!(
            remote.run(&track, false, false, Cancellation::default(), |_| {}).await.status,
            Status::Offline
        );
        assert_eq!(fake.calls.load(Ordering::Relaxed), 1);
        store.close();
    }

    #[tokio::test]
    async fn local_precedes_cache_and_changed_tags_miss_offline() {
        let conn = store::fixture::library(&[]);
        conn.execute("UPDATE tracks SET title='song'", []).unwrap();
        let store = store::Store::spawn(conn).unwrap();
        let fake = Arc::new(Fake::default());
        let chain = Chain::new(store.handle(), vec![Source::Audio(fake.clone())]);
        let track = store::refs::local(1);
        let run = |online| chain.run(&track, online, false, Cancellation::default(), |_| {});
        assert_eq!(run(false).await.status, Status::Offline);
        assert_eq!(run(true).await.status, Status::Found);
        assert_eq!(run(false).await.status, Status::Found);
        fake.local.store(true, Ordering::Relaxed);
        let found = run(true).await.timeline.unwrap();
        assert_eq!(&*found.groups()[0].lines[0], "local");
        fake.local.store(false, Ordering::Relaxed);
        store
            .handle()
            .call(|db| db.execute("UPDATE tracks SET title='other'", []).unwrap())
            .unwrap();
        assert_eq!(run(false).await.status, Status::Offline);
        assert_eq!(fake.calls.load(Ordering::Relaxed), 1);
        store.close();
    }
}
