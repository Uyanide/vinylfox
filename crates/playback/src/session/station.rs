use super::*;
use crate::player::RequestId;

const STATION_LOW_WATER: usize = 2;
const STATION_HISTORY: usize = 100;
const RETRY: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct Feed {
    // The playing source keeps its own refill until the first new batch succeeds.
    start: Option<(RequestId, Source)>,
    pending: Option<RequestId>,
    retry: Option<(Instant, u64)>,
    warned: Option<u64>,
}

impl Session {
    pub fn shuffle(&self) -> bool {
        match self.source() {
            Some(Source::Station { shuffle, .. }) => *shuffle,
            _ => self.player.queue().shuffle(),
        }
    }

    pub fn play_station(&mut self, provider: String, id: String, name: String) {
        let request = self.player.batch(&provider, id.clone(), None);
        self.station.start = Some((
            request,
            Source::Station { provider, id, name, shuffle: self.shuffle(), seed: None },
        ));
    }

    pub fn cancel_station_start(&mut self) {
        self.station.start = None;
    }

    pub(super) fn detach(&mut self) {
        self.station = Feed::default();
        if let Some(Source::Station { shuffle, .. }) = self.source {
            self.player.end_stream(shuffle);
        }
    }

    pub fn leave_station(&mut self) {
        self.detach();
        if let Some(Source::Station { name, .. }) = &self.source {
            self.player.line_up();
            self.source = Some(Source::Collection { name: name.clone() });
            self.write(&Snapshots::new(), None);
        }
    }

    pub(super) fn retry_station(&mut self, now: Instant) {
        if let Some((due, epoch)) = self.station.retry
            && let Some(Source::Station { provider, .. }) = &self.source
            && (now >= due || epoch != self.player.epoch(provider))
            && self.player.heard_token().is_some()
        {
            self.station.retry = None;
            self.refill();
        }
    }

    pub(super) fn check_tail(&mut self) {
        if self.player.heard_token().is_some() && self.station.retry.is_none() {
            self.refill();
        }
    }

    fn refill(&mut self) {
        let Some(Source::Station { provider, id, seed, .. }) = &self.source else { return };
        let q = self.player.queue();
        let drop = q.play_order().played.saturating_sub(STATION_HISTORY + 1);
        if drop > 0 {
            for entry in &q.entries()[..drop] {
                self.unavailable.remove(&entry.track);
            }
            self.player.update_source(q.entries()[drop..].to_vec());
        }
        let q = self.player.queue();
        if self.station.pending.is_some()
            || q.ahead(STATION_LOW_WATER + 1).this_pass.len() > STATION_LOW_WATER
        {
            return;
        }
        let seed = seed.clone().or_else(|| q.entries().last().map(|e| e.track.clone()));
        self.station.pending = Some(self.player.batch(provider, id.clone(), seed));
        self.player.refilling = true;
    }

    pub(super) fn receive_batch(
        &mut self,
        request: RequestId,
        epoch: u64,
        result: Result<Vec<provider::SearchTrack>, provider::Error>,
    ) -> Vec<Notice> {
        let mut start =
            self.station.start.take_if(|(r, _)| *r == request).map(|(_, source)| source);
        let waiting = self.player.waiting();
        if start.is_none() {
            if self.station.pending != Some(request) {
                return vec![];
            }
            self.station.pending = None;
            self.player.refilling = false;
        }
        let Some(Source::Station { provider, .. }) = start.as_ref().or(self.source.as_ref()) else {
            return vec![];
        };
        let epoch = provider::response_epoch(epoch, &result);
        if self.player.epoch(provider) != epoch {
            if start.is_none() {
                self.refill();
            }
            return vec![];
        }
        let mut entries =
            if start.is_some() { Vec::new() } else { self.player.queue().entries().to_vec() };
        let mut seen: HashSet<_> = entries
            .iter()
            .map(|e| e.track.clone())
            .chain(self.player.queue().stack().iter().map(|e| e.track.clone()))
            .collect();
        let first = entries.last().map_or(1, |e| e.id.0 + 1);
        let mut notice = Notice::StationUnavailable;
        let tracks = result.unwrap_or_else(|err| {
            tracing::warn!("station batch failed: {err}");
            notice = match err {
                provider::Error::PersonalizationDisabled => {
                    Notice::PersonalizationDisabled { provider: provider.clone() }
                }
                provider::Error::SignInRequired | provider::Error::Expired(_) => {
                    Notice::SignInRequired { provider: provider.clone(), epoch }
                }
                provider::Error::Transient(_) => Notice::Unreachable,
                _ => Notice::StationUnavailable,
            };
            Vec::new()
        });
        let delivered = tracks.last().map(|t| t.track.clone());
        let mut hints = Vec::new();
        let (batch, snapshots) = split(
            (first..)
                .zip(tracks.into_iter().filter(|t| seen.insert(t.track.clone())))
                .map(|(id, t)| {
                    if !t.playable {
                        hints.push(t.track.clone());
                    }
                    Entry { id: EntryId(id), track: t.track, info: t.info }
                })
                .collect(),
        );
        if let Some(track) = delivered
            && (!batch.is_empty() || start.is_none())
            && let Some(Source::Station { seed, .. }) = start.as_mut().or(self.source.as_mut())
        {
            // A duplicate-only refill still moves the provider cursor.
            let tail = batch.last().or_else(|| entries.last());
            *seed = Some(track).filter(|t| tail.is_none_or(|e| e.track != *t));
            if batch.is_empty() {
                self.write(&snapshots, None);
            }
        }
        if batch.is_empty() {
            if start.is_none() {
                if waiting {
                    self.player.stop();
                }
                self.station.retry = Some((Instant::now() + RETRY, epoch));
                if self.station.warned.replace(epoch) == Some(epoch) {
                    return vec![];
                }
            }
            return vec![notice];
        }
        if let Some(mut source) = start {
            if let Source::Station { shuffle, .. } = &mut source {
                *shuffle = self.shuffle();
            }
            self.station = Feed::default();
            self.unavailable.clear();
            self.source = Some(source);
            self.player.streaming(true);
            self.player.play_source(batch, None);
        } else {
            self.station.retry = None;
            self.station.warned = None;
            entries.extend(batch);
            self.player.update_source(entries);
            if waiting {
                self.player.resume_stream();
            }
        }
        self.unavailable.extend(hints);
        self.write(&snapshots, None);
        vec![]
    }
}
