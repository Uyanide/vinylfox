//! Resolve, promote and retire loads. Only the matching request or engine token may advance a load.

use super::*;

impl Player {
    pub fn handle(&mut self, event: PlayerEvent) -> Vec<Notice> {
        let mut notices = Vec::new();
        match event {
            PlayerEvent::Resolved { request, result } => {
                self.in_flight = self.in_flight.saturating_sub(1);
                self.completed(Completion::Resolved(request, result), &mut notices);
            }
            PlayerEvent::Batch { .. } => {}
            PlayerEvent::Engine(event) => self.engine_event(event, &mut notices),
        }
        notices.retain(
            |n| !matches!(n,Notice::SignInRequired{provider,epoch} if self.epoch(provider)!=*epoch),
        );
        notices
    }

    /// A user's choice: a fresh run of failures; it plays, also when paused.
    pub(super) fn navigate(&mut self, pick: Pick, direction: Direction) {
        self.failures = 0;
        self.begin(pick, direction, None, Start::Play);
    }

    /// Makes `pick` current at once: the queue commits it and what played stops, so
    /// everything showing the current track moves with the choice, before it is heard.
    pub(super) fn begin(
        &mut self,
        pick: Pick,
        direction: Direction,
        start_at: Option<Duration>,
        start: Start,
    ) {
        let lined = matches!(start, Start::Play).then(|| self.take_lined(&pick.track)).flatten();
        self.cancel_pending();
        if self.failures == 0 {
            self.unreachable = false;
            self.login_notices.clear();
        }
        self.queue.advance_to(&pick);
        let Some(engine) = &self.engine else {
            self.current = Current::Stopped;
            return;
        };
        match &lined {
            Some(Load { stage: Stage::Opening(token), .. }) => {
                engine.skip_to(*token);
                if let Some(at) = start_at {
                    engine.seek(at);
                }
            }
            _ => engine.stop_for_load(),
        }
        if !matches!(start, Start::Paused) {
            engine.play();
        }
        let load = match lined {
            Some(load) => Load { pick, ..load },
            None => self.resolve(pick, matches!(start, Start::Reload)),
        };
        self.current = Current::Loading(Loading { load, direction, start_at });
    }

    /// Takes over the lined-up track when it is `track`, with the download it runs.
    fn take_lined(&mut self, track: &TrackRef) -> Option<Load> {
        let Current::Running(running) = &mut self.current else { return None };
        running.lined.take_if(|lined| lined.pick.track == *track)
    }

    fn resolve(&mut self, pick: Pick, reload: bool) -> Load {
        let request = RequestId(self.next_request);
        self.next_request += 1;
        self.in_flight += 1;
        let provider = self.providers.get(pick.track.provider.as_str()).cloned();
        let track = pick.track.clone();
        let cache = self.cache.clone();
        let resolution = Arc::new(Resolution::new(reload, self.epoch(&track.provider)));
        let handle = resolution.clone();
        let feed = Arc::clone(&self.feed);
        self.runtime.spawn(async move {
            let result = match provider {
                Some(provider) => crate::cache::resolve(cache, provider, track, resolution).await,
                None => Err(provider::Error::Unplayable("unknown provider".into())),
            };
            feed(PlayerEvent::Resolved { request, result });
        });
        Load { stage: Stage::Resolving(request), pick, resolution: handle }
    }

    /// Match the request or engine token before taking a refresh error from its resolution.
    fn completed(&mut self, completion: Completion, notices: &mut Vec<Notice>) {
        let Some(Load { pick, resolution, stage }) = self.current.pending() else { return };
        let result = match (*stage, completion) {
            (Stage::Resolving(id), Completion::Resolved(request, result)) if id == request => {
                result
            }
            (Stage::Opening(id), Completion::Failed(token, error)) if id == token => {
                Err(resolution.failure(error))
            }
            _ => return,
        };
        let epoch = provider::response_epoch(resolution.epoch, &result);
        if self.epoch(&pick.track.provider) != epoch {
            resolution.cancel();
            let load = self.resolve(pick.clone(), resolution.reload);
            match &mut self.current {
                Current::Loading(l) => l.load = load,
                Current::Running(r) => r.lined = Some(load),
                _ => unreachable!(),
            }
            return;
        }
        let Some(engine) = &mut self.engine else { return };
        match &mut self.current {
            Current::Loading(loading) => match result {
                Ok(source) => {
                    let token = engine.load(source);
                    if let Some(at) = loading.start_at {
                        engine.seek(at);
                    }
                    loading.load.stage = Stage::Opening(token);
                }
                Err(error) => self.load_failed(error, epoch, notices),
            },
            Current::Running(running) => {
                let lined = running.lined.as_mut().unwrap();
                match result {
                    Ok(source) => lined.stage = Stage::Opening(engine.set_next(source)),
                    Err(error) => {
                        let lined = running.lined.take().expect("checked");
                        self.next_failed(lined.pick, error, epoch, notices);
                    }
                }
            }
            _ => unreachable!(),
        }
    }

    fn engine_event(&mut self, event: Event, notices: &mut Vec<Notice>) {
        match event {
            Event::Started { token, info } => self.started(token, info),
            Event::Ended { token } => {
                if let Current::Running(running) = &mut self.current
                    && running.heard.as_ref().is_some_and(|heard| heard.token == token)
                {
                    running.heard = None;
                    notices.append(&mut running.held);
                }
            }
            Event::Failed { token, error } => self.failed(token, error, notices),
            Event::DeviceFallback { requested } => {
                notices.push(Notice::DeviceMissing { requested });
            }
            Event::DeviceLost { reason } => notices.push(Notice::DeviceLost { reason }),
        }
    }

    fn failed(&mut self, token: Token, error: engine::Error, notices: &mut Vec<Notice>) {
        if let Current::Running(running) = &mut self.current
            && let Some(heard) = running.heard.take_if(|h| h.token == token)
        {
            // The engine goes on into the next track, if one is lined up.
            notices.append(&mut running.held);
            self.queue.current_failed();
            let error = heard.resolution.failure(error);
            let epoch = match &error {
                provider::Error::Expired(epoch) => *epoch,
                _ => heard.resolution.epoch,
            };
            if self.epoch(&heard.track.provider) == epoch {
                notices.extend(self.failure_notice(heard.track, error, epoch));
            }
            return;
        }
        self.completed(Completion::Failed(token, error), notices);
    }

    /// The current load, or a track the engine moved on to by itself, became heard; anything
    /// else starting is stale and ignored.
    ///
    /// Only a track the engine moved on to commits here: a choice was committed when made.
    fn started(&mut self, token: Token, info: TrackInfo) {
        match &mut self.current {
            Current::Loading(loading) if matches!(loading.load.stage, Stage::Opening(t) if t == token) =>
            {
                let heard = Some(Heard {
                    resolution: loading.load.resolution.clone(),
                    token,
                    info,
                    track: loading.load.pick.track.clone(),
                });
                self.current = Current::Running(Running { heard, ..Running::default() });
            }
            Current::Running(running) => {
                let Some((pick, resolution)) = running.started(token) else { return };
                running.heard = Some(Heard { resolution, token, info, track: pick.track.clone() });
                self.queue.advance_to(&pick);
            }
            Current::Stopped | Current::Parked(_) | Current::Loading(_) => return,
        }
        if let Current::Running(Running { heard: Some(heard), .. }) = &self.current {
            heard.resolution.started(&self.runtime);
        }
        self.unreachable = false;
        self.login_notices.clear();
        self.queue.current_plays();
        self.failures = 0;
        self.line_up();
    }

    /// Lines up what follows the heard track, replacing a stale choice; a pending load lines
    /// up once it starts.
    ///
    /// Under repeat-one that is the same track again, and a manual next loads afresh: readying
    /// a second track would mostly download what is never heard.
    pub(crate) fn line_up(&mut self) {
        let Current::Running(Running { heard: Some(_), .. }) = self.current else { return };
        let want = self.queue.upcoming();
        self.line_up_pick(want);
    }

    /// Only while running: nothing is lined up during a load.
    fn line_up_pick(&mut self, want: Option<Pick>) {
        let Current::Running(running) = &self.current else { return };
        if running.lined.as_ref().map(|lined| &lined.pick) == want.as_ref() {
            return;
        }
        self.cancel_pending();
        let lined = want.map(|pick| self.resolve(pick, false));
        let Current::Running(running) = &mut self.current else { return };
        // Taken back at once, so a slow replacement cannot let it play.
        if let Some(Load { resolution, pick, stage: Stage::Opening(token), .. }) =
            std::mem::replace(&mut running.lined, lined)
        {
            if let Some(engine) = &self.engine {
                engine.clear_next();
            }
            running.withdrawn.push((token, pick, resolution));
        }
    }

    fn failure_notice(
        &mut self,
        track: TrackRef,
        error: provider::Error,
        epoch: u64,
    ) -> Option<Notice> {
        if matches!(error, provider::Error::SignInRequired | provider::Error::Expired(_)) {
            let provider = track.provider;
            if self.epoch(&provider) != epoch
                || self.login_notices.insert(provider.clone(), epoch) == Some(epoch)
            {
                return None;
            }
            return Some(Notice::SignInRequired { provider, epoch });
        }
        if matches!(error, provider::Error::Transient(_)) {
            tracing::warn!(?track, "provider unavailable");
            return (!std::mem::replace(&mut self.unreachable, true))
                .then_some(Notice::Unreachable);
        }
        Some(Notice::Unplayable { track, reason: error.to_string() })
    }

    /// Counts a failure; `false` once a whole pass over the queue failed in a row.
    fn count_failure(&mut self) -> bool {
        if self.failures == 0 {
            self.failure_limit = self.queue.len().max(1);
        }
        self.failures += 1;
        self.failures < self.failure_limit
    }

    /// The pick lined up next cannot play: it counts as passed at once, so the one after it is
    /// lined up in its place and the skip stays gapless.
    ///
    /// It never becomes current: the track before it is still heard.
    ///
    /// Its notice waits for the heard track's end, or goes out now when nothing is heard.
    fn next_failed(
        &mut self,
        pick: Pick,
        error: provider::Error,
        epoch: u64,
        notices: &mut Vec<Notice>,
    ) {
        let mut told: Vec<_> =
            self.failure_notice(pick.track.clone(), error, epoch).into_iter().collect();
        self.queue.pass_over(&pick);
        let more = self.count_failure();
        if !more {
            if !self.unreachable && self.login_notices.is_empty() {
                told.push(Notice::NothingPlayable);
            }
            // Otherwise a next pass whose every entry failed is left with nothing to play.
            self.queue.retry_next_pass();
        }
        match &mut self.current {
            Current::Running(running) if running.heard.is_some() => &mut running.held,
            _ => notices,
        }
        .append(&mut told);
        if !more {
            return;
        }
        // Manual next also under repeat-one: a failing track moves on instead of retrying.
        let want = self.queue.manual_next();
        self.line_up_pick(want);
    }

    /// The current load cannot play: a direct choice stays and parks, anything else skips on
    /// in its direction.
    fn load_failed(&mut self, error: provider::Error, epoch: u64, notices: &mut Vec<Notice>) {
        let Current::Loading(Loading { load: Load { pick, .. }, direction, start_at }) =
            std::mem::replace(&mut self.current, Current::Stopped)
        else {
            return;
        };
        self.queue.current_failed();
        notices.extend(self.failure_notice(pick.track, error, epoch));
        if direction == Direction::Stay {
            self.stop();
            if let Some(at) = start_at {
                self.current = Current::Parked(at);
            }
            return;
        }
        if !self.count_failure() {
            if !self.unreachable && self.login_notices.is_empty() {
                notices.push(Notice::NothingPlayable);
            }
            self.stop();
            return;
        }
        let skip = match direction {
            Direction::Forward => self.queue.manual_next(),
            Direction::Backward | Direction::Stay => self.queue.prev(),
        };
        match skip {
            Some(next) if next.origin != Origin::Again => {
                self.begin(next, direction, None, Start::Play)
            }
            _ => self.stop(),
        }
    }
}
