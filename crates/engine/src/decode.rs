//! Decode thread: source -> symphonia -> downmix -> ReplayGain -> resample -> ring.
//!
//! The decode chain holds, in play order: tracks whose decoding ended but whose end is not heard
//! yet (kept so a seek can reach them), the track being decoded, and the next track, open.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, MutexGuard, PoisonError};
use std::time::Duration;

use provider::Source;
use symphonia::core::errors::Error as SymphoniaError;

use crate::consts::OUTPUT_CHANNELS;
use crate::downmix::Downmix;
use crate::gain::{Level, ReplayGainSettings};
use crate::resample::Resampler;
use crate::shared::Shared;
use crate::source::{self, Track};
use crate::timeline::Mark;
use crate::{Error, Event, Prepared, Token};

/// Decode thread sleep while the ring is full; also bounds its command latency.
const RING_FULL_BACKOFF: Duration = Duration::from_millis(5);

pub enum Command {
    Load(Token, Box<Prepared>),
    SetNext(Token, Box<Prepared>),
    ClearNext,
    SkipTo(Token),
    Seek(Duration),
    SetReplayGain(ReplayGainSettings),
    Stop { replacing: bool },
    Quit,
}

impl Command {
    /// Whether a read under way is given up for it: only when it replaces the decode position,
    /// as the others go on with the demuxer, which a failed read can break.
    pub fn interrupts(&self) -> bool {
        matches!(
            self,
            Self::Load(..) | Self::SkipTo(_) | Self::Seek(_) | Self::Stop { .. } | Self::Quit
        )
    }
}

struct Loaded {
    token: Token,
    source: Source,
    track: Track,
    level: Level,
    preopened: bool,
    restart: bool,
}

/// A track whose decoding ended, until its end is heard.
struct Tail {
    loaded: Loaded,
    /// Output frame where its audio ends.
    end: u64,
}

pub struct Decoder {
    shared: Arc<Shared>,
    producer: rtrb::Producer<f32>,
    commands: Receiver<Command>,
    /// A command taken from the channel but not handled yet.
    pending: Option<Command>,
    tails: VecDeque<Tail>,
    current: Option<Loaded>,
    next: Option<Loaded>,
    /// Set by stop and before the first load; a next track is then ignored.
    stopped: bool,
    replaygain: ReplayGainSettings,
    resampler: Option<Resampler>,
    /// Output frames pushed into the ring, counted like `Shared::consumed`; a flush rewinds it.
    pushed: u64,
    decoded: Vec<f32>,
    mixed: Vec<f32>,
    /// Output not yet in the ring; it follows the pushed frames.
    out: Vec<f32>,
}

impl Decoder {
    pub fn new(
        shared: Arc<Shared>,
        producer: rtrb::Producer<f32>,
        commands: Receiver<Command>,
    ) -> Self {
        Self {
            shared,
            producer,
            commands,
            pending: None,
            tails: VecDeque::new(),
            current: None,
            next: None,
            stopped: true,
            replaygain: ReplayGainSettings::default(),
            resampler: None,
            pushed: 0,
            decoded: Vec::new(),
            mixed: Vec::new(),
            out: Vec::new(),
        }
    }

    pub fn run(mut self) {
        loop {
            let command = match self.pending.take() {
                Some(command) => Some(command),
                None if self.busy() => match self.commands.try_recv() {
                    Ok(command) => Some(command),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                },
                None => {
                    self.shared.playing.store(false, Ordering::SeqCst);
                    match self.commands.recv() {
                        Ok(command) => Some(command),
                        Err(_) => return,
                    }
                }
            };
            match command {
                Some(Command::Quit) => return,
                Some(command) => self.handle(command),
                None => self.step(),
            }
        }
    }

    /// More audio is to come without a further command.
    fn busy(&self) -> bool {
        self.current.is_some() || !self.out.is_empty()
    }

    fn handle(&mut self, command: Command) {
        if command.interrupts() {
            self.shared.interrupts.fetch_sub(1, Ordering::AcqRel);
        }
        match command {
            Command::Load(token, source) => self.load(token, *source),
            Command::SetNext(token, source) => self.set_next(token, *source),
            Command::ClearNext => self.replace_next(None),
            Command::SkipTo(token) => self.skip_to(token),
            Command::Seek(to) => self.seek_heard(to),
            Command::SetReplayGain(settings) => self.set_replaygain(settings),
            Command::Stop { replacing } => {
                self.flush();
                self.clear();
                self.stopped = true;
                self.mark(self.written(), if replacing { Mark::Waiting } else { Mark::Idle });
            }
            Command::Quit => unreachable!("handled by the loop"),
        }
        self.handled();
    }

    /// Marks the command taken last as handled, after the audio state it leads to is known.
    fn handled(&self) {
        self.shared.playing.store(self.busy(), Ordering::SeqCst);
        self.shared.backlog.fetch_sub(1, Ordering::SeqCst);
    }

    fn mark(&self, frame: u64, mark: Mark) {
        self.shared.timeline().push(frame, mark);
    }

    /// Output frames produced so far, in the ring or still in `out`.
    fn written(&self) -> u64 {
        self.pushed + (self.out.len() / OUTPUT_CHANNELS) as u64
    }

    /// Output frame where the input decoded so far ends, counting what the resampler holds.
    fn decoded_to(&self) -> u64 {
        self.written() + self.resampler.as_ref().map_or(0, Resampler::backlog)
    }

    fn clear(&mut self) {
        self.tails.clear();
        self.current = None;
        self.next = None;
    }

    fn open(&self, token: Token, source: Prepared) -> Result<Loaded, Error> {
        let Prepared { source, track } = source;
        let preopened = track.is_some();
        let track = match track {
            Some(track) => {
                if let Some(monitor) = &track.monitor {
                    monitor.attach(self.shared.interrupts.clone());
                }
                *track
            }
            None => source::open(&source)?,
        };
        let level = Level::new(factor(&self.replaygain, &source, &track), track.rate);
        Ok(Loaded { token, source, track, level, preopened, restart: false })
    }

    /// Opens a track that is not current yet; a failure is reported with the next report.
    ///
    /// Queued, not sent: a slow sink must not stall decoding.
    fn open_next(&self, token: Token, source: Prepared) -> Option<Loaded> {
        match self.open(token, source) {
            Ok(loaded) => Some(loaded),
            Err(error) => {
                self.shared.queue(Event::Failed { token, error });
                None
            }
        }
    }

    fn load(&mut self, token: Token, source: Prepared) {
        self.flush();
        self.clear();
        self.stopped = false;
        match self.open(token, source) {
            Ok(loaded) => self.begin(loaded, self.written()),
            Err(error) => self.mark(self.written(), Mark::Rejected { token, error }),
        }
    }

    /// Makes `loaded` the decoded track, its audio starting at output `frame`.
    fn begin(&mut self, loaded: Loaded, frame: u64) {
        if let Err(error) = self.prepare_resampler(loaded.track.rate) {
            self.mark(frame, Mark::Rejected { token: loaded.token, error });
            return;
        }
        self.mark(frame, Mark::Start { token: loaded.token, info: loaded.track.info.clone() });
        self.current = Some(loaded);
    }

    /// Keeps the resampler across tracks of the same rate.
    fn prepare_resampler(&mut self, rate: u32) -> Result<(), Error> {
        if rate == self.shared.rate {
            self.resampler = None;
        } else if self.resampler.as_ref().is_none_or(|r| r.in_rate() != rate) {
            self.resampler = Some(Resampler::new(rate, self.shared.rate)?);
        }
        Ok(())
    }

    fn set_next(&mut self, token: Token, source: Prepared) {
        if self.stopped {
            return;
        }
        // Replaces the old next track even when this one fails to open.
        let loaded = self.open_next(token, source);
        self.replace_next(loaded);
    }

    /// Sets what follows the heard track.
    ///
    /// When a later track is decoded already, the heard track is decoded again from where it
    /// is heard, which leaves a short dropout.
    fn replace_next(&mut self, next: Option<Loaded>) {
        let shared = Arc::clone(&self.shared);
        let consumer = shared.consumer.lock().unwrap_or_else(PoisonError::into_inner);
        let heard = self.locate(shared.consumed.load(Ordering::Acquire));
        match heard {
            Some((index, at)) if index + 1 < self.chain_len() => {
                self.rewind(consumer, index, at, Some(next));
            }
            _ => {
                drop(consumer);
                match next {
                    Some(next) if self.current.is_none() => self.begin(next, self.written()),
                    next => self.next = next,
                }
            }
        }
    }

    /// Drops the heard track and all output, and decodes the lined-up track `token` from its
    /// start.
    fn skip_to(&mut self, token: Token) {
        let shared = Arc::clone(&self.shared);
        let consumer = shared.consumer.lock().unwrap_or_else(PoisonError::into_inner);
        let heard = shared.consumed.load(Ordering::Acquire);
        // The output got there by itself.
        if shared.position_at(heard).is_some_and(|position| position.token == token) {
            return;
        }
        self.flush_locked(consumer);
        let tails = std::mem::take(&mut self.tails).into_iter().filter(|tail| tail.end > heard);
        let mut decoded = tails.map(|tail| tail.loaded).chain(self.current.take());
        let decoded = decoded.find(|loaded| loaded.token == token);
        let next = self.next.take().filter(|next| next.token == token);
        let track = match decoded {
            Some(loaded) => Some(self.reopen(loaded)),
            None => next.map(Ok),
        };
        match track {
            Some(Ok(loaded)) => self.begin(loaded, self.written()),
            Some(Err(error)) => self.mark(self.written(), Mark::Rejected { token, error }),
            // It could not be opened, which was reported, or its end was heard already.
            None => self.mark(self.written(), Mark::Idle),
        }
    }

    /// Readies a track decoding already entered to be decoded from its start again.
    fn reopen(&self, mut loaded: Loaded) -> Result<Loaded, Error> {
        if !loaded.preopened {
            return self.open(loaded.token, loaded.source.into());
        }
        // An evicted cache entry still has a live handle. Defer repositioning until decoding
        // resumes so queued seeks can supersede each other.
        loaded.level.settle();
        loaded.restart = true;
        Ok(loaded)
    }

    /// The track being decoded ramps to its new factor; it reaches the ear after the ring.
    fn set_replaygain(&mut self, settings: ReplayGainSettings) {
        self.replaygain = settings;
        // Their audio is decoded whole or not at all; a rewind decodes it afresh.
        for loaded in self.tails.iter_mut().map(|tail| &mut tail.loaded).chain(&mut self.next) {
            loaded.level.jump_to(factor(&settings, &loaded.source, &loaded.track));
        }
        if let Some(current) = &mut self.current {
            current.level.ramp_to(factor(&settings, &current.source, &current.track));
        }
    }

    fn seek_heard(&mut self, to: Duration) {
        let shared = Arc::clone(&self.shared);
        let consumer = shared.consumer.lock().unwrap_or_else(PoisonError::into_inner);
        // A seek after the end was heard finds nothing.
        if let Some((index, _)) = self.locate(shared.consumed.load(Ordering::Acquire))
            && self.rewind(consumer, index, to, None)
        {
            return;
        }
        shared.timeline().pending_seeks -= 1;
    }

    /// Tails, then the current track.
    fn chain_len(&self) -> usize {
        self.tails.len() + usize::from(self.current.is_some())
    }

    /// Finds the track heard at output frame `heard`: its index in the chain and its position.
    ///
    /// Call with the output locked, so `heard` stays the frame heard last.
    fn locate(&mut self, heard: u64) -> Option<(usize, Duration)> {
        while self.tails.front().is_some_and(|tail| tail.end <= heard) {
            self.tails.pop_front();
        }
        let position = self.shared.position_at(heard)?;
        let mut tokens =
            self.tails.iter().map(|t| t.loaded.token).chain(self.current.as_ref().map(|c| c.token));
        tokens.position(|token| token == position.token).map(|index| (index, position.at))
    }

    /// Drops all output after what was heard and decodes chain track `index` again from `to`.
    ///
    /// `next` replaces the next track; when `None`, the track that followed `index` is next.
    fn rewind(
        &mut self,
        consumer: MutexGuard<'_, rtrb::Consumer<f32>>,
        index: usize,
        to: Duration,
        next: Option<Option<Loaded>>,
    ) -> bool {
        let explicit = next.is_none();
        self.flush_locked(consumer);
        let mut chain: Vec<Loaded> =
            self.tails.drain(..).map(|tail| tail.loaded).chain(self.current.take()).collect();
        let later = chain.split_off(index + 1);
        let mut heard = chain.pop().expect("index lies in the chain");
        // A ramp in progress was flushed with the rest; decode afresh at its target.
        heard.level.settle();
        match next {
            Some(next) => self.next = next,
            // Decoding already moved past it: open it again from its start.
            None => {
                if let Some(following) = later.into_iter().next() {
                    let token = following.token;
                    self.next = match self.reopen(following) {
                        Ok(loaded) => Some(loaded),
                        Err(error) => {
                            self.shared.queue(Event::Failed { token, error });
                            None
                        }
                    };
                }
            }
        }
        if let Err(error) = self.prepare_resampler(heard.track.rate) {
            self.current = Some(heard);
            self.fail(error);
            return false;
        }
        self.current = Some(heard);
        let landed = self.seek(to, explicit);
        if !landed && self.shared.interrupts.load(Ordering::Acquire) == 0 {
            self.end_input();
        }
        landed
    }

    /// Decodes one packet of the current track, or emits output left from the last one.
    fn step(&mut self) {
        if !self.out.is_empty() {
            self.emit();
            return;
        }
        let result = self.decode_packet();
        if self.shared.interrupts.load(Ordering::Acquire) != 0
            && self.current.as_ref().is_some_and(|c| c.track.monitor.is_some())
        {
            return;
        }
        match result {
            Ok(true) => {
                self.emit();
            }
            Ok(false) => self.end_input(),
            Err(error) => self.fail(error),
        }
    }

    /// Returns false at the end of the track; output decoded up to there is in `out`.
    fn decode_packet(&mut self) -> Result<bool, Error> {
        let current = self.current.as_mut().expect("decoding");
        let track = &mut current.track;
        if current.restart {
            track.seek(Duration::ZERO)?;
            current.restart = false;
        }
        let packet = match track.format.next_packet()? {
            Some(packet) => packet,
            None => return Ok(false),
        };
        if packet.track_id != track.id {
            return Ok(true);
        }
        let buffer = match track.decoder.decode(&packet) {
            Ok(buffer) => buffer,
            Err(SymphoniaError::DecodeError(err)) => {
                tracing::debug!("skipping a corrupt packet: {err}");
                return Ok(true);
            }
            Err(err) => return Err(err.into()),
        };
        let spec = buffer.spec();
        if spec.rate() != track.rate {
            return Err(Error::Unsupported(format!(
                "sample rate change ({} -> {} Hz)",
                track.rate,
                spec.rate()
            )));
        }
        let layout = spec.channels();
        if track.downmix.as_ref().is_none_or(|d| d.layout() != layout) {
            track.downmix = Some(Downmix::new(layout)?);
        }
        let (keep, ended) = track.window.keep(&packet, buffer.frames());
        if keep.is_empty() {
            return Ok(!ended);
        }
        let channels = layout.count();
        self.decoded.resize(buffer.samples_interleaved(), 0.0);
        buffer.copy_to_slice_interleaved(&mut self.decoded);
        let downmix = track.downmix.as_ref().expect("set above");
        downmix.apply(&self.decoded[keep.start * channels..keep.end * channels], &mut self.mixed);
        // Before the resampler: after it, samples near a join mix both tracks.
        current.level.apply(&mut self.mixed);
        match &mut self.resampler {
            Some(resampler) => resampler.push(&self.mixed, &mut self.out),
            None => self.out.extend_from_slice(&self.mixed),
        }
        let bytes = packet.data.len() as u64;
        self.shared.timeline().push_bytes(self.decoded_to(), bytes);
        Ok(!ended)
    }

    fn end_input(&mut self) {
        // A demuxer can turn a failed read into an apparent end of stream.
        if self
            .current
            .as_ref()
            .and_then(|c| c.track.monitor.as_ref())
            .is_some_and(crate::download::Monitor::failed)
        {
            self.fail(Error::Decode("download failed".into()));
        } else {
            self.finish();
        }
    }

    /// The current track was decoded to its end; the next one, if any, follows without a gap.
    fn finish(&mut self) {
        let ended = self.current.take().expect("decoding");
        let rate = ended.track.rate;
        // Same rate: the resampler runs on, so the join is as smooth as within a track.
        let end = match &self.next {
            Some(next) if next.track.rate == rate => self.decoded_to(),
            _ => self.cut(),
        };
        self.mark(end, Mark::End);
        self.tails.push_back(Tail { loaded: ended, end });
        if let Some(next) = self.next.take() {
            self.begin(next, end);
        }
    }

    /// The current track stopped on an error; the next one, if any, follows.
    fn fail(&mut self, error: Error) {
        let failed = self.current.take().expect("decoding");
        tracing::warn!("playback failed: {error}");
        let end = self.cut();
        self.mark(end, Mark::Failed(error));
        // Kept like an ended track: a seek may still recover it.
        self.tails.push_back(Tail { loaded: failed, end });
        if let Some(next) = self.next.take() {
            self.begin(next, end);
        }
    }

    /// Ends the resampled stream here; returns the output frame where it ends.
    fn cut(&mut self) -> u64 {
        if let Some(resampler) = &mut self.resampler {
            resampler.flush(&mut self.out);
        }
        self.written()
    }

    /// Seeks the current track; returns false when the seek failed, e.g. past the end.
    fn seek(&mut self, to: Duration, explicit: bool) -> bool {
        let current = self.current.as_mut().expect("seeking the current track");
        current.restart = false;
        match current.track.seek(to) {
            Ok(()) => {
                self.mark(self.written(), Mark::Seek { at: to, explicit });
                true
            }
            Err(err) => {
                tracing::debug!("seek to {to:?} failed: {err}");
                false
            }
        }
    }

    /// Drops all queued audio, its timeline marks and resampler state.
    fn flush(&mut self) {
        let shared = Arc::clone(&self.shared);
        self.flush_locked(shared.consumer.lock().unwrap_or_else(PoisonError::into_inner));
    }

    fn flush_locked(&mut self, mut consumer: MutexGuard<'_, rtrb::Consumer<f32>>) {
        // The output cannot consume while the lock is held.
        let heard = self.shared.consumed.load(Ordering::Acquire);
        self.shared.timeline().discard_after(heard);
        let slots = consumer.slots();
        if let Ok(chunk) = consumer.read_chunk(slots) {
            chunk.commit_all();
        }
        drop(consumer);
        // Frames after `heard` are numbered again, so the position holds until the next mark.
        self.pushed = heard;
        if let Some(resampler) = &mut self.resampler {
            resampler.reset();
        }
        self.out.clear();
    }

    /// Pushes `out` into the ring, waiting while the ring is full.
    ///
    /// Returns false when a command arrived meanwhile: it waits in `pending` and the rest of
    /// `out` stays for later, unless the command flushes it.
    fn emit(&mut self) -> bool {
        let mut written = 0;
        while written < self.out.len() {
            let free = self.producer.slots().min(self.out.len() - written);
            let n = free - free % OUTPUT_CHANNELS;
            if n == 0 {
                if let Ok(command) = self.commands.try_recv() {
                    self.pending = Some(command);
                    self.out.drain(..written);
                    return false;
                }
                std::thread::sleep(RING_FULL_BACKOFF);
                continue;
            }
            let mut chunk = self.producer.write_chunk(n).expect("n free slots");
            let (a, b) = chunk.as_mut_slices();
            let (la, lb) = (a.len(), b.len());
            a.copy_from_slice(&self.out[written..written + la]);
            b.copy_from_slice(&self.out[written + la..written + la + lb]);
            // Before the commit: once committed, the output may hear these frames and a
            // reader asks the tap for them. The ring's free slots keep them off the heard window.
            self.shared.tap().write(self.pushed, &self.out[written..written + n]);
            chunk.commit_all();
            written += n;
            self.pushed += (n / OUTPUT_CHANNELS) as u64;
        }
        self.out.clear();
        true
    }
}

/// Linear factor `track` plays at under `settings`.
fn factor(settings: &ReplayGainSettings, source: &Source, track: &Track) -> f32 {
    settings.factor(&source.gain) * track.header_gain
}
