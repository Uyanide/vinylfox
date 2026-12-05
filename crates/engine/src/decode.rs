//! Decode thread: source -> symphonia -> downmix -> resample -> gain -> ring.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use provider::Source;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{SeekMode, SeekTo};
use symphonia::core::units::{Time, Timestamp};

use crate::consts::{OUTPUT_CHANNELS, RING_FULL_BACKOFF};
use crate::downmix::Downmix;
use crate::resample::Resampler;
use crate::shared::Shared;
use crate::source::{self, Track};
use crate::timeline::Mark;
use crate::{Error, Token};

pub enum Command {
    Load(Token, Box<Source>),
    Seek(Duration),
    Stop,
    Quit,
}

/// Why the packet loop of a track returned.
enum TrackEnd {
    Eof,
    /// A seek past the end; the seek command is still to be marked handled.
    SeekedPastEnd,
    Failed(Error),
    /// A command other than seek arrived; it waits in `pending`.
    Interrupted,
}

pub struct Decoder {
    shared: Arc<Shared>,
    producer: rtrb::Producer<f32>,
    commands: Receiver<Command>,
    /// A command taken from the channel but not handled yet.
    pending: Option<Command>,
    resampler: Option<Resampler>,
    /// Output frames pushed into the ring, counted like `Shared::consumed`.
    pushed: u64,
    /// Source frames to drop after an accurate seek landed early.
    skip_frames: usize,
    decoded: Vec<f32>,
    mixed: Vec<f32>,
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
            resampler: None,
            pushed: 0,
            skip_frames: 0,
            decoded: Vec::new(),
            mixed: Vec::new(),
            out: Vec::new(),
        }
    }

    pub fn run(mut self) {
        loop {
            let command = match self.pending.take() {
                Some(command) => command,
                None => match self.commands.recv() {
                    Ok(command) => command,
                    Err(_) => return,
                },
            };
            match command {
                Command::Load(token, source) => self.play(token, &source),
                Command::Stop => {
                    self.flush();
                    self.mark(Mark::Idle);
                    self.shared.playing.store(false, Ordering::SeqCst);
                    self.handled();
                }
                // Nothing is playing.
                Command::Seek(_) => self.handled(),
                Command::Quit => return,
            }
        }
    }

    fn handled(&self) {
        self.shared.backlog.fetch_sub(1, Ordering::SeqCst);
    }

    fn mark(&self, mark: Mark) {
        self.shared.timeline().push(self.pushed, mark);
    }

    /// Reports a track that never started, in order with the events of earlier ones.
    fn reject(&self, token: Token, error: Error) {
        self.mark(Mark::Rejected { token, error });
        self.shared.playing.store(false, Ordering::SeqCst);
        self.handled();
    }

    fn play(&mut self, token: Token, source: &Source) {
        self.flush();
        let mut track = match source::open(source) {
            Ok(track) => track,
            Err(error) => {
                tracing::warn!("cannot play {:?}: {error}", source.input);
                self.reject(token, error);
                return;
            }
        };
        if let Err(error) = self.prepare_resampler(track.rate) {
            self.reject(token, error);
            return;
        }
        self.mark(Mark::Start { token, info: track.info.clone() });
        self.shared.playing.store(true, Ordering::SeqCst);
        self.handled();
        loop {
            match self.decode(&mut track) {
                TrackEnd::Interrupted => return,
                TrackEnd::Failed(error) => {
                    tracing::warn!("playback of {:?} failed: {error}", source.input);
                    self.mark(Mark::Failed(error));
                    self.shared.playing.store(false, Ordering::SeqCst);
                    return;
                }
                end @ (TrackEnd::Eof | TrackEnd::SeekedPastEnd) => {
                    self.mark(Mark::End);
                    self.shared.playing.store(false, Ordering::SeqCst);
                    if matches!(end, TrackEnd::SeekedPastEnd) {
                        // After the end mark, so a test output never settles without it.
                        self.handled();
                    }
                }
            }
            if !self.await_tail_seek(&mut track) {
                return;
            }
        }
    }

    /// Keeps a fully decoded track open while its tail plays, so a seek can still reach it.
    ///
    /// Returns true when decoding resumes after a seek; any other command is left in `pending`.
    fn await_tail_seek(&mut self, track: &mut Track) -> bool {
        let end = self.pushed;
        loop {
            let command = match self.commands.recv() {
                Ok(command) => command,
                Err(_) => return false,
            };
            let Command::Seek(to) = command else {
                self.pending = Some(command);
                return false;
            };
            // Flushing also drops the end mark, unless the end was already heard.
            if self.flush() >= end {
                self.handled();
                continue;
            }
            self.shared.playing.store(true, Ordering::SeqCst);
            let landed = self.seek(track, to);
            if !landed {
                self.mark(Mark::End);
                self.shared.playing.store(false, Ordering::SeqCst);
            }
            self.handled();
            if landed {
                return true;
            }
        }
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

    fn decode(&mut self, track: &mut Track) -> TrackEnd {
        loop {
            match self.pending.take().or_else(|| self.commands.try_recv().ok()) {
                Some(Command::Seek(to)) => {
                    let landed = self.seek(track, to);
                    if !landed {
                        return TrackEnd::SeekedPastEnd;
                    }
                    self.handled();
                    continue;
                }
                Some(command) => {
                    self.pending = Some(command);
                    return TrackEnd::Interrupted;
                }
                None => {}
            }
            let packet = match track.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => {
                    if let Some(resampler) = &mut self.resampler {
                        resampler.flush(&mut self.out);
                    }
                    // Interrupted while emitting the tail: the command decides.
                    if self.emit() {
                        return TrackEnd::Eof;
                    }
                    continue;
                }
                Err(err) => return TrackEnd::Failed(err.into()),
            };
            if packet.track_id != track.id {
                continue;
            }
            let buffer = match track.decoder.decode(&packet) {
                Ok(buffer) => buffer,
                Err(SymphoniaError::DecodeError(err)) => {
                    tracing::debug!("skipping a corrupt packet: {err}");
                    continue;
                }
                Err(err) => return TrackEnd::Failed(err.into()),
            };
            let layout = buffer.spec().channels();
            if track.downmix.as_ref().is_none_or(|d| d.layout() != layout) {
                match Downmix::new(layout) {
                    Ok(downmix) => track.downmix = Some(downmix),
                    Err(error) => return TrackEnd::Failed(error),
                }
            }
            let channels = layout.count();
            self.decoded.resize(buffer.samples_interleaved(), 0.0);
            buffer.copy_to_slice_interleaved(&mut self.decoded);
            let skip = self.skip_frames.min(self.decoded.len() / channels);
            self.skip_frames -= skip;
            let downmix = track.downmix.as_ref().expect("set above");
            downmix.apply(&self.decoded[skip * channels..], &mut self.mixed);
            match &mut self.resampler {
                Some(resampler) => resampler.push(&self.mixed, &mut self.out),
                None => self.out.extend_from_slice(&self.mixed),
            }
            if self.emit() {
                let bytes = packet.data.len() as u64;
                self.shared.timeline().push_bytes(self.pushed, bytes);
            }
        }
    }

    /// Returns false when the seek failed, e.g. past the end.
    fn seek(&mut self, track: &mut Track, to: Duration) -> bool {
        self.flush();
        let Some(time) = Time::try_from_nanos_u128(to.as_nanos()) else { return false };
        let target = SeekTo::Time { time, track_id: Some(track.id) };
        match track.format.seek(SeekMode::Accurate, target) {
            Ok(seeked) => {
                track.decoder.reset();
                let secs = |ts: Timestamp| {
                    track.time_base.map_or(0.0, |base| base.calc_time_saturating(ts).as_secs_f64())
                };
                let early = secs(seeked.required_ts) - secs(seeked.actual_ts);
                self.skip_frames = (early.max(0.0) * f64::from(track.rate)).round() as usize;
                self.mark(Mark::Seek { at: to });
                true
            }
            Err(err) => {
                tracing::debug!("seek to {to:?} failed: {err}");
                false
            }
        }
    }

    /// Drops all queued audio, its timeline marks and resampler state.
    ///
    /// Returns the output frame heard last, i.e. where the flushed audio would have started.
    fn flush(&mut self) -> u64 {
        let mut consumer =
            self.shared.consumer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // The output cannot consume while the lock is held.
        let heard = self.shared.consumed.load(Ordering::Acquire);
        self.shared.timeline().discard_after(heard);
        let slots = consumer.slots();
        if let Ok(chunk) = consumer.read_chunk(slots) {
            chunk.commit_all();
        }
        self.shared.consumed.fetch_add((slots / OUTPUT_CHANNELS) as u64, Ordering::Release);
        drop(consumer);
        if let Some(resampler) = &mut self.resampler {
            resampler.reset();
        }
        self.skip_frames = 0;
        self.out.clear();
        heard
    }

    /// Pushes `out` into the ring and drains it, waiting while the ring is full.
    ///
    /// Returns false when a command arrived meanwhile: it waits in `pending` and the rest
    /// of `out` is dropped, since every command but seek replaces playback and seek flushes.
    fn emit(&mut self) -> bool {
        let mut written = 0;
        while written < self.out.len() {
            let free = self.producer.slots().min(self.out.len() - written);
            let n = free - free % OUTPUT_CHANNELS;
            if n == 0 {
                if let Ok(command) = self.commands.try_recv() {
                    self.pending = Some(command);
                    self.out.clear();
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
            chunk.commit_all();
            written += n;
            self.pushed += (n / OUTPUT_CHANNELS) as u64;
        }
        self.out.clear();
        true
    }
}
