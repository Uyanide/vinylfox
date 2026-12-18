//! Automatic lookup in source priority order. A lookup owns its cache writes.

use crate::{Timeline, matcher, timeline};
use provider::{LyricAnswer, LyricCandidate, LyricsSearch, Provider, TrackInfo, TrackRef};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use store::{
    StoreHandle,
    lyrics::{self as db, Cached, Override, Pin},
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
    pub fn search(&self) -> Option<&dyn LyricsSearch> {
        match self {
            Self::Audio(p) => p.lyrics_search(),
            Self::Service { search, .. } => Some(search.as_ref()),
        }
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

#[derive(Debug, Default)]
pub struct ResultSet {
    pub status: Status,
    pub timeline: Option<Timeline>,
    pub source: Option<String>,
    pub settings: Override,
    pub info: TrackInfo,
}

impl ResultSet {
    fn show(&mut self, pin: &Pin) -> bool {
        self.timeline = pin.document().as_ref().and_then(timeline);
        if pin.text.is_some() && self.timeline.is_none() {
            return false;
        }
        self.source = Some(pin.source.clone());
        self.status = if self.timeline.is_some() { Status::Found } else { Status::Instrumental };
        true
    }
}

#[derive(Clone)]
pub struct Chain {
    pub sources: Vec<Source>,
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

fn key(source: &str, track: &TrackRef, info: &TrackInfo, own: bool) -> Vec<u8> {
    if own {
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
            source
                .search()
                .ok_or_else(|| provider::Error::Other("missing lyric source".into()))?
                .fetch(&candidate.id)
                .await
        }
    }
}

impl Chain {
    pub fn new(store: StoreHandle, sources: Vec<Source>) -> Self {
        Self { sources, store, local: Arc::new(Semaphore::new(1)) }
    }

    pub fn configured(&self, ids: Option<&[String]>) -> Self {
        let Some(ids) = ids else { return self.clone() };
        let sources = ids
            .iter()
            .filter_map(|id| self.sources.iter().find(|s| s.id() == id))
            .cloned()
            .collect();
        Self { sources, local: self.local.clone(), store: self.store.clone() }
    }

    pub fn steps<'a>(
        &'a self,
        track: &TrackRef,
        info: &TrackInfo,
    ) -> impl Iterator<Item = (&'a Source, bool)> + 'a {
        let queryable = crate::queryable(info);
        let provider = track.provider.clone();
        self.sources.iter().flat_map(move |s| {
            let own = s.id() == provider && matches!(s, Source::Audio(p) if p.lyrics().is_some());
            let search = queryable && s.search().is_some();
            own.then_some((s, true)).into_iter().chain(search.then_some((s, false)))
        })
    }

    pub async fn own(
        &self,
        provider: Arc<dyn Provider>,
        id: String,
    ) -> Result<LyricAnswer, provider::Error> {
        let local = provider.id() == store::LOCAL_PROVIDER;
        let get = async move {
            match provider.lyrics() {
                Some(api) => api.get(&id).await,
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

    pub async fn run(
        &self,
        track: &TrackRef,
        online: bool,
        reload: bool,
        cancel: Cancellation,
    ) -> ResultSet {
        self.run_with(track, online, reload, cancel, |_, _| {}).await
    }

    /// Publish metadata and the saved offset before a slow service can delay
    /// the editor or the first adjustment of an existing offset.
    pub async fn run_with(
        &self,
        track: &TrackRef,
        online: bool,
        reload: bool,
        cancel: Cancellation,
        ready: impl FnOnce(&TrackInfo, i64),
    ) -> ResultSet {
        let mut result = ResultSet::default();
        let (tx, rx) = oneshot::channel();
        let target = track.clone();
        let _ = self.store.submit(move |conn| {
            let _ = tx.send((db::load(conn, &target), store::refs::tags(conn, &target)));
        });
        if let Ok((settings, info)) = rx.await {
            result.info = info.unwrap_or_default().unwrap_or_default();
            match settings {
                Ok(settings) => {
                    let pinned = match &settings.pin {
                        Some(db::Choice::Pinned(pin)) => result.show(pin),
                        Some(db::Choice::Hidden) => {
                            result.status = Status::Hidden;
                            true
                        }
                        None => false,
                    };
                    result.settings = settings;
                    if pinned {
                        return result;
                    }
                }
                Err(err) => tracing::warn!(%err,"cannot load lyric preferences"),
            }
        }
        ready(&result.info, result.settings.offset);
        let mut failed = false;
        let mut offline = false;
        let steps: Vec<_> = self.steps(track, &result.info).collect();
        // Clear all matching requests before the first hit can short-circuit lookup.
        if reload {
            let keys: Vec<_> = steps
                .iter()
                .filter(|(s, own)| !own || s.id() != store::LOCAL_PROVIDER)
                .map(|(s, own)| key(s.id(), track, &result.info, *own))
                .collect();
            let (tx, rx) = oneshot::channel();
            let _ = self.store.submit(move |conn| {
                let _ = tx.send(keys.iter().try_for_each(|k| db::forget(conn, k)));
            });
            let cleared = rx.await;
            if !matches!(cleared, Ok(Ok(()))) {
                tracing::warn!(?cleared, "cannot clear lyric cache");
                result.status = Status::Failed;
                return result;
            }
        }
        for (source, own) in steps {
            if !cancel.active() {
                break;
            }
            let remote = !own || source.id() != store::LOCAL_PROVIDER;
            let key = key(source.id(), track, &result.info, own);
            if remote && !reload {
                let (tx, rx) = oneshot::channel();
                let k = key.clone();
                let _ = self.store.submit(move |conn| {
                    let _ = tx.send(db::cached(conn, &k, now()));
                });
                match rx.await {
                    Ok(Ok(Some(Cached::Miss))) => continue,
                    Ok(Ok(Some(Cached::Found(pin)))) => {
                        if result.show(&pin) {
                            return result;
                        }
                        let k = key.clone();
                        let _ = self.store.submit(move |conn| {
                            let _ = db::forget(conn, &k);
                        });
                    }
                    Ok(Err(err)) => tracing::warn!(%err,"cannot read lyric cache"),
                    _ => {}
                }
            }
            if remote && !online {
                offline = true;
                continue;
            }
            let answer = if own {
                let Source::Audio(p) = source else { unreachable!() };
                self.own(p.clone(), track.id.clone())
                    .await
                    .map(|a| pin(source.id(), "", source.name().into(), a))
            } else {
                match source.search().unwrap().lookup(&result.info).await {
                    Err(e) => Err(e),
                    Ok(list) => match matcher::select(&result.info, &list) {
                        Err(_) => continue,
                        Ok(None) => Ok(None),
                        Ok(Some(c)) => resolve(source, c)
                            .await
                            .map(|a| pin(source.id(), &c.id, source.name().into(), a)),
                    },
                }
            };
            let answer = match answer {
                Ok(value) => value,
                Err(err) => {
                    tracing::warn!(%err,source=source.id(),"lyric lookup failed");
                    failed = true;
                    continue;
                }
            };
            if !cancel.active() {
                break;
            }
            let found = answer.as_ref().is_some_and(|p| result.show(p));
            if remote {
                let token = cancel.clone();
                let _ = self.store.submit(move |conn| {
                    if token.active()
                        && let Err(err) = db::cache(conn, &key, answer.as_ref(), now())
                    {
                        tracing::warn!(%err,"cannot cache lyrics");
                    }
                });
            }
            if found {
                return result;
            }
        }
        result.status = if failed {
            Status::Failed
        } else if offline {
            Status::Offline
        } else {
            Status::Missing
        };
        result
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
        chain.run(&track, true, true, cancel).await;
        assert_eq!(
            chain.run(&track, false, false, Cancellation::default()).await.status,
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
                Source::Audio(fake.clone()),
                Source::Service { id: "other", name: "Other", search: fake.clone() },
            ],
        );
        let track = store::refs::local(1);
        let preferred = chain.configured(Some(&["other".into(), "local".into()]));
        fake.local.store(true, Ordering::Relaxed);
        assert_eq!(
            preferred.run(&track, true, false, Cancellation::default()).await.source.as_deref(),
            Some("other")
        );
        let disabled = chain.configured(Some(&[]));
        assert_eq!(
            disabled.run(&track, true, false, Cancellation::default()).await.status,
            Status::Missing
        );
        assert_eq!(
            chain.run(&track, true, true, Cancellation::default()).await.source.as_deref(),
            Some("local")
        );
        let remote = chain.configured(Some(&["other".into()]));
        assert_eq!(
            remote.run(&track, false, false, Cancellation::default()).await.status,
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
        let run = |online| chain.run(&track, online, false, Cancellation::default());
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
