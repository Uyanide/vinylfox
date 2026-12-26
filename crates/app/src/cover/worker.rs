//! Decode and encode the newest request's artwork.

use super::*;

pub(super) fn start(
    front: FrontId,
    caps: Capabilities,
    runtime: Handle,
    tx: Sender<AppEvent>,
) -> std::io::Result<(watch::Sender<Request>, Worker)> {
    let (jobs, requests) = watch::channel(Request::default());
    let worker = Worker::spawn("cover", move || {
        Artist {
            front,
            requests,
            caps,
            tx,
            current: Cache::default(),
            next: Cache::default(),
            slots: Vec::new(),
        }
        .run(&runtime);
    })?;
    Ok((jobs, worker))
}

struct Artist {
    front: FrontId,
    requests: watch::Receiver<Request>,
    caps: Capabilities,
    tx: Sender<AppEvent>,
    current: Cache,
    next: Cache,
    /// Slots asked for, most recent first, at most `KEPT_SLOTS`.
    slots: Vec<Size>,
}

impl Artist {
    fn resize(&mut self, cell: FontSize) {
        if cell == self.caps.picker.font_size() {
            return;
        }
        self.caps.picker.set_font_size(cell);
        self.current.refit(&self.caps);
        self.next.refit(&self.caps);
    }

    /// `false` once the main thread is gone.
    fn send(&self, event: FrontEvent) -> bool {
        self.tx.send(AppEvent::Front(self.front, event)).is_ok()
    }

    /// Returns once the main thread or its cover is gone.
    fn run(mut self, runtime: &Handle) {
        let mut seq = 0;
        loop {
            let newer = runtime.block_on(self.requests.wait_for(|r| r.seq != seq));
            let Ok(request) = newer.map(|r| r.clone()) else { return };
            seq = request.seq;
            if let Some(cell) = request.cell {
                self.resize(cell);
            }
            if let Some(size) = request.size {
                self.slots.retain(|slot| *slot != size);
                self.slots.insert(0, size);
                self.slots.truncate(KEPT_SLOTS);
            }
            if !self.publish(&request) || !self.prepare(&request) {
                return;
            }
        }
    }

    /// `false` once the main thread is gone.
    fn publish(&mut self, request: &Request) -> bool {
        let Some(art) = &request.current else { return true };
        if self.current.generation != art.loaded.generation {
            if self.next.generation == art.loaded.generation {
                self.current = self.next.clone();
            } else {
                self.current = Cache::load(&art.loaded, &self.caps);
            }
        }
        let image = request.size.and_then(|size| self.current.encode(size, &self.caps));
        let (source, accent) = (self.current.generation, self.current.accent);
        self.send(FrontEvent::Cover(Reply { seq: request.seq, source, image, accent }))
    }

    /// Encodes the next track's artwork for the slots in use and hands it over, giving way to a
    /// newer request. `false` once the main thread is gone.
    fn prepare(&mut self, request: &Request) -> bool {
        let Some(art) = &request.next else { return true };
        let newer = || self.requests.borrow().seq != request.seq;
        if newer() {
            return true;
        }
        if self.current.generation == art.loaded.generation {
            self.next = self.current.clone();
        } else if self.next.generation != art.loaded.generation {
            self.next = Cache::load(&art.loaded, &self.caps);
        }
        for slot in self.slots.iter().rev() {
            if newer() {
                return true;
            }
            self.next.encode(*slot, &self.caps);
        }
        let ready = Ready {
            target: art.target.clone(),
            source: self.next.generation,
            images: self.next.encoded.clone(),
            accent: self.next.accent,
        };
        self.send(FrontEvent::NextCover(ready))
    }
}
