//! Follow the newest artwork request while downloads run independently of encoding.

use super::*;

pub(super) fn start(
    export: Option<&Path>,
    disk: Option<playback::cache::Cache>,
    caps: Capabilities,
    providers: Providers,
    runtime: Handle,
    tx: Sender<AppEvent>,
) -> std::io::Result<(watch::Sender<Request>, Worker)> {
    let (jobs, requests) = watch::channel(Request::default());
    let pixels = cover_side(&caps);
    let export = export.map(Path::to_owned);
    let worker = Worker::spawn("cover", move || {
        Artist {
            requests,
            fetcher: Fetcher { providers, disk, pixels, runtime },
            caps,
            export: export.as_deref().map(Export::new),
            tx,
            current: Cache::default(),
            ahead: None,
            slots: Vec::new(),
        }
        .run();
    })?;
    Ok((jobs, worker))
}

/// Reads artwork bytes off the worker, so what it waits for can change meanwhile.
struct Fetcher {
    providers: Providers,
    disk: Option<playback::cache::Cache>,
    pixels: u32,
    runtime: Handle,
}

/// One running fetch, aborted on drop.
type Fetch = JoinSet<Option<Vec<u8>>>;

impl Fetcher {
    fn fetch(&self, track: &TrackRef) -> Fetch {
        let (providers, disk) = (self.providers.clone(), self.disk.clone());
        let (pixels, track) = (self.pixels, track.clone());
        let mut fetch = JoinSet::new();
        let load = async move { artwork(&providers, disk.as_ref(), &track, pixels).await };
        fetch.spawn_on(load, &self.runtime);
        fetch
    }
}

async fn fetched(fetch: &mut Fetch) -> Option<Vec<u8>> {
    fetch.join_next().await.and_then(Result::ok).flatten()
}

async fn artwork(
    providers: &Providers,
    disk: Option<&playback::cache::Cache>,
    track: &TrackRef,
    pixels: u32,
) -> Option<Vec<u8>> {
    let p = providers.get(track.provider.as_str())?;
    let art = p.artwork()?;
    let reuse = disk.filter(|_| art.disk_reuse(&track.id));
    if let Some(cache) = reuse {
        let cache = cache.clone();
        let id = track.clone();
        if let Ok(Some(bytes)) = tokio::task::spawn_blocking(move || cache.artwork(&id)).await {
            return Some(bytes);
        }
    }
    let bytes = match provider::for_account(p.as_ref(), art.get(&track.id, pixels)).await {
        Ok(Some(ArtworkSource::Bytes(bytes))) => Some(bytes),
        Ok(Some(ArtworkSource::Url(url))) => disk?.fetch_artwork(&url).await,
        Ok(None) => None,
        Err(err) => {
            tracing::warn!(?track, %err, "cannot read artwork");
            None
        }
    }?;
    match reuse {
        Some(cache) => cache.cache_artwork(track, bytes).await,
        None => Some(bytes),
    }
}

/// The next track's artwork on its way.
struct Ahead {
    target: Target,
    stage: Stage,
}

enum Stage {
    Fetching(Fetch),
    Loaded(Cache),
    /// Nothing came; asked again once the track is current.
    Missing,
}

impl Ahead {
    /// Never ends while there is nothing to wait for.
    async fn fetched(ahead: &mut Option<Self>) -> Option<Vec<u8>> {
        match ahead {
            Some(Self { stage: Stage::Fetching(fetch), .. }) => fetched(fetch).await,
            _ => std::future::pending().await,
        }
    }
}

struct Artist {
    requests: watch::Receiver<Request>,
    fetcher: Fetcher,
    caps: Capabilities,
    export: Option<Export>,
    tx: Sender<AppEvent>,
    current: Cache,
    ahead: Option<Ahead>,
    /// Slots asked for, most recent first, at most `KEPT_SLOTS`.
    slots: Vec<Size>,
}

enum Work {
    Request(Request),
    Download(Option<Vec<u8>>),
}

enum Control {
    Ready,
    Replaced,
    Closed,
}

impl Artist {
    fn load_current(&mut self, targets: &Targets, runtime: &Handle) -> Control {
        let ahead = self.ahead.take_if(|a| Some(&a.target) == targets.current.as_ref());
        let mut fetch = match ahead.map(|ahead| ahead.stage) {
            Some(Stage::Loaded(cache)) => {
                self.current = cache;
                return Control::Ready;
            }
            Some(Stage::Fetching(fetch)) => fetch,
            Some(Stage::Missing) | None => targets
                .current
                .as_ref()
                .map_or_else(Fetch::new, |target| self.fetcher.fetch(&target.track)),
        };
        runtime.block_on(async {
            tokio::select! {
                biased;
                newer = self.requests.wait_for(|r| r.targets.current != targets.current) => {
                    if newer.is_ok() { Control::Replaced } else { Control::Closed }
                }
                bytes = fetched(&mut fetch) => {
                    self.current.replace(bytes, &self.caps);
                    Control::Ready
                }
            }
        })
    }

    async fn wait(&mut self, seq: u64) -> Option<Work> {
        tokio::select! {
            biased;
            request = self.requests.wait_for(|r| r.seq != seq) => {
                request.ok().map(|r| Work::Request(r.clone()))
            }
            bytes = Ahead::fetched(&mut self.ahead) => Some(Work::Download(bytes)),
        }
    }

    fn resize(&mut self, cell: FontSize) {
        if cell == self.caps.picker.font_size() {
            return;
        }
        self.caps.picker.set_font_size(cell);
        self.fetcher.pixels = cover_side(&self.caps);
        self.current.refit(&self.caps);
        if let Some(Ahead { stage: Stage::Loaded(cache), .. }) = &mut self.ahead {
            cache.refit(&self.caps);
        }
    }

    /// Returns once the main thread is gone.
    fn run(mut self) {
        let runtime = self.fetcher.runtime.clone();
        let mut seq = 0;
        let mut current = None;
        let mut location = None;
        while let Some(work) = runtime.block_on(self.wait(seq)) {
            let request = match work {
                Work::Request(request) => request,
                Work::Download(bytes) => {
                    if let Some(ahead) = &mut self.ahead {
                        ahead.stage = match bytes {
                            Some(bytes) => Stage::Loaded(self.current.of(bytes, &self.caps)),
                            None => Stage::Missing,
                        };
                    }
                    if !self.prepare(seq) {
                        return;
                    }
                    continue;
                }
            };
            seq = request.seq;
            if let Some(cell) = request.cell {
                self.resize(cell);
            }
            if current != request.targets.current {
                match self.load_current(&request.targets, &runtime) {
                    Control::Ready => (),
                    Control::Replaced => continue,
                    Control::Closed => return,
                }
                current = request.targets.current.clone();
                if let Some(export) = &mut self.export {
                    export.clear();
                }
                location = self
                    .current
                    .bytes
                    .as_deref()
                    .and_then(|bytes| self.export.as_mut()?.write(bytes));
            }
            if !self.publish(request, location.clone()) {
                return;
            }
        }
    }

    fn publish(&mut self, request: Request, location: Option<Location>) -> bool {
        let seq = request.seq;
        if let Some(size) = request.size {
            self.slots.retain(|slot| *slot != size);
            self.slots.insert(0, size);
            self.slots.truncate(KEPT_SLOTS);
        }
        let reply = Reply {
            location,
            seq,
            source: self.current.generation,
            image: request.size.and_then(|size| self.current.encode(size, &self.caps)),
            accent: self.current.accent,
        };
        if self.tx.send(AppEvent::Cover(reply)).is_err() {
            return false;
        }
        if self.ahead.as_ref().map(|ahead| &ahead.target) != request.targets.next.as_ref() {
            self.ahead = request.targets.next.map(|target| {
                let stage = Stage::Fetching(self.fetcher.fetch(&target.track));
                Ahead { target, stage }
            });
        }
        self.prepare(seq)
    }

    /// Encodes the next track's loaded artwork for the slots in use and hands it over, giving
    /// way to a request newer than `seq`. `false` once the main thread is gone.
    fn prepare(&mut self, seq: u64) -> bool {
        let Some(Ahead { target, stage: Stage::Loaded(cache) }) = &mut self.ahead else {
            return true;
        };
        if cache.generation == self.current.generation {
            *cache = self.current.clone();
        }
        for slot in self.slots.iter().rev() {
            if self.requests.borrow().seq != seq {
                return true;
            }
            cache.encode(*slot, &self.caps);
        }
        let ready = Ready {
            target: target.clone(),
            source: cache.generation,
            images: cache.encoded.clone(),
            accent: cache.accent,
        };
        self.tx.send(AppEvent::NextCover(ready)).is_ok()
    }
}
