//! Decode thread: source -> symphonia -> channel map -> rubato -> DSP -> ring.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use anyhow::{Context, Result};
use crossbeam_channel::Receiver;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase, Timestamp};
use symphonia_adapter_libopus::OpusDecoder;
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

use crate::consts::{dsp, ring};
use crate::log;
use crate::resample::Resampler;
use crate::shared::Shared;
use crate::stream::{self, Online, Resolver};
use crate::tap::WavTap;

pub enum SourceSpec {
    File(PathBuf),
    Online { label: String, resolver: Resolver, cache: PathBuf },
}

impl SourceSpec {
    fn label(&self) -> String {
        match self {
            Self::File(p) => p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into()),
            Self::Online { label, .. } => label.clone(),
        }
    }
}

pub enum DecodeCmd {
    Seek(f64, Instant),
    Next(Instant),
    Quit,
}

struct Opened {
    label: String,
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    rate: u32,
    time_base: Option<TimeBase>,
    cancel: Option<CancellationToken>,
}

fn codecs() -> &'static CodecRegistry {
    static REG: OnceLock<CodecRegistry> = OnceLock::new();
    REG.get_or_init(|| {
        let mut reg = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut reg);
        reg.register_audio_decoder::<OpusDecoder>();
        reg
    })
}

fn open(spec: &SourceSpec, rt: &Handle, client: &reqwest::Client) -> Result<Opened> {
    let started = Instant::now();
    let mut hint = Hint::new();
    let mut cancel = None;
    let source: Box<dyn MediaSource> = match spec {
        SourceSpec::File(p) => {
            if let Some(ext) = p.extension() {
                hint.with_extension(&ext.to_string_lossy());
            }
            Box::new(std::fs::File::open(p).with_context(|| p.display().to_string())?)
        }
        SourceSpec::Online { cache, .. } if cache.exists() => {
            log!("cache hit: {}", cache.display());
            Box::new(std::fs::File::open(cache)?)
        }
        SourceSpec::Online { resolver, cache, .. } => {
            let params = stream::Params { client: client.clone(), resolver: resolver.clone(), cache: cache.clone() };
            let (online, token) = rt.block_on(Online::open(params))?;
            cancel = Some(token);
            Box::new(online)
        }
    };
    let mss = MediaSourceStream::new(source, Default::default());
    let format = symphonia::default::get_probe().probe(
        &hint,
        mss,
        FormatOptions::default(),
        MetadataOptions::default(),
    )?;
    let track = format.default_track(TrackType::Audio).context("no audio track")?;
    let params = track.codec_params.as_ref().and_then(|p| p.audio()).context("not audio")?;
    let rate = params.sample_rate.context("unknown sample rate")?;
    let decoder = codecs().make_audio_decoder(params, &AudioDecoderOptions::default())?;
    let opened = Opened {
        label: spec.label(),
        track_id: track.id,
        time_base: track.time_base,
        rate,
        format,
        decoder,
        cancel,
    };
    log!("opened {} ({rate} Hz) in {:.1} ms", opened.label, started.elapsed().as_secs_f64() * 1e3);
    Ok(opened)
}

pub struct Engine {
    pub shared: Arc<Shared>,
    pub producer: rtrb::Producer<f32>,
    pub rx: Receiver<DecodeCmd>,
    pub queue: Vec<SourceSpec>,
    pub tap: Option<WavTap>,
    pub gain: f32,
    pub rt: Handle,
    pub client: reqwest::Client,
    /// Cancelled by the main thread to unblock a stalled online read.
    pub current_cancel: Arc<Mutex<Option<CancellationToken>>>,
    pushed: u64,
    volume: f32,
    resampler: Option<Resampler>,
    skip_frames: usize,
    /// A command that arrived while `emit` waited on a full ring.
    pending: Option<DecodeCmd>,
}

/// Why the packet loop of a track ended.
enum TrackEnd {
    Eof,
    Next,
    Quit,
}

impl Engine {
    pub fn new(
        shared: Arc<Shared>,
        producer: rtrb::Producer<f32>,
        rx: Receiver<DecodeCmd>,
        queue: Vec<SourceSpec>,
        tap: Option<WavTap>,
        gain: f32,
        rt: Handle,
        client: reqwest::Client,
    ) -> Self {
        let volume = shared.volume();
        Self {
            shared,
            producer,
            rx,
            queue,
            tap,
            gain,
            rt,
            client,
            current_cancel: Arc::new(Mutex::new(None)),
            pushed: 0,
            volume,
            resampler: None,
            skip_frames: 0,
            pending: None,
        }
    }

    pub fn run(mut self, exit_at_end: bool) {
        let queue = std::mem::take(&mut self.queue);
        let queue: Vec<Arc<SourceSpec>> = queue.into_iter().map(Arc::new).collect();
        let mut preload: Option<(usize, Receiver<Result<Opened>>)> = None;
        let mut out = Vec::new();
        let mut idx = 0;
        while idx < queue.len() {
            let opened = match preload.take() {
                Some((i, rx)) if i == idx => rx.recv().unwrap(),
                _ => open(&queue[idx], &self.rt, &self.client),
            };
            if let Some(next) = queue.get(idx + 1).cloned() {
                let (tx, rx) = crossbeam_channel::bounded(1);
                let (rt, client) = (self.rt.clone(), self.client.clone());
                std::thread::spawn(move || tx.send(open(&next, &rt, &client)));
                preload = Some((idx + 1, rx));
            }
            let mut cur = match opened {
                Ok(o) => o,
                Err(e) => {
                    log!("skipping track {idx}: {e:#}");
                    idx += 1;
                    continue;
                }
            };
            *self.current_cancel.lock().unwrap() = cur.cancel.clone();
            self.prepare_resampler(cur.rate, &mut out);
            let label = format!("track {idx}: {} ({} Hz)", cur.label, cur.rate);
            self.shared.push_marker(self.pushed, label, None);
            self.shared.active.store(true, Ordering::Relaxed);
            match self.play_track(&mut cur, &mut out) {
                TrackEnd::Eof => {}
                TrackEnd::Next => {}
                TrackEnd::Quit => return,
            }
            idx += 1;
        }
        if let Some(mut r) = self.resampler.take() {
            r.flush(&mut out);
            if self.emit(&mut out).is_some() {
                return;
            }
        }
        // Everything is queued; the ring draining to empty is not an underrun.
        self.shared.active.store(false, Ordering::Relaxed);
        while self.shared.consumed.load(Ordering::Acquire) < self.pushed {
            if matches!(self.rx.try_recv(), Ok(DecodeCmd::Quit)) {
                return;
            }
            std::thread::sleep(ring::FULL_BACKOFF);
        }
        log!("queue finished");
        if !exit_at_end {
            while !matches!(self.rx.recv(), Ok(DecodeCmd::Quit) | Err(_)) {}
        }
    }

    /// Keeps one resampler across tracks of the same rate; flushes it on a rate change.
    fn prepare_resampler(&mut self, rate: u32, out: &mut Vec<f32>) {
        let out_rate = self.shared.sample_rate;
        if self.resampler.as_ref().is_some_and(|r| r.in_rate == rate) {
            return;
        }
        if let Some(mut old) = self.resampler.take() {
            old.flush(out);
            self.pending = self.emit(out);
        }
        if rate != out_rate {
            self.resampler = Some(Resampler::new(rate, out_rate, self.shared.channels).unwrap());
        }
    }

    fn play_track(&mut self, cur: &mut Opened, out: &mut Vec<f32>) -> TrackEnd {
        let mut decoded: Vec<f32> = Vec::new();
        let mut mapped: Vec<f32> = Vec::new();
        loop {
            let cmd = self.pending.take().or_else(|| self.rx.try_recv().ok());
            match cmd {
                Some(DecodeCmd::Seek(t, at)) => {
                    self.seek(cur, t, at);
                    continue;
                }
                Some(DecodeCmd::Next(at)) => {
                    self.flush_ring();
                    if let Some(r) = &mut self.resampler {
                        r.reset();
                    }
                    self.shared.push_marker(self.pushed, "next".into(), Some(at));
                    return TrackEnd::Next;
                }
                Some(DecodeCmd::Quit) => return TrackEnd::Quit,
                None => {}
            }
            let packet = match cur.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return TrackEnd::Eof,
                Err(e) => {
                    // A cancelled download fails the read; its command comes first.
                    if let Ok(cmd) = self.rx.try_recv() {
                        self.pending = Some(cmd);
                        continue;
                    }
                    log!("{}: read error: {e}", cur.label);
                    return TrackEnd::Eof;
                }
            };
            if packet.track_id != cur.track_id {
                continue;
            }
            let buf = match cur.decoder.decode(&packet) {
                Ok(b) => b,
                Err(SymError::DecodeError(e)) => {
                    log!("{}: decode error: {e}", cur.label);
                    continue;
                }
                Err(e) => {
                    log!("{}: fatal decode error: {e}", cur.label);
                    return TrackEnd::Eof;
                }
            };
            let src_ch = buf.spec().channels().count();
            decoded.resize(buf.samples_interleaved(), 0.0);
            buf.copy_to_slice_interleaved(&mut decoded);
            let skip = self.skip_frames.min(decoded.len() / src_ch);
            self.skip_frames -= skip;
            map_channels(&decoded[skip * src_ch..], src_ch, self.shared.channels, &mut mapped);
            match &mut self.resampler {
                Some(r) => r.push(&mapped, out),
                None => out.extend_from_slice(&mapped),
            }
            self.pending = self.emit(out);
        }
    }

    fn seek(&mut self, cur: &mut Opened, secs: f64, at: Instant) {
        // Silence until the first new audio is expected, not an underrun.
        self.shared.active.store(false, Ordering::Relaxed);
        self.flush_ring();
        if let Some(r) = &mut self.resampler {
            r.reset();
        }
        let Some(time) = Time::try_from_secs_f64(secs) else { return };
        let to = SeekTo::Time { time, track_id: Some(cur.track_id) };
        let started = Instant::now();
        match cur.format.seek(SeekMode::Accurate, to) {
            Ok(s) => {
                cur.decoder.reset();
                let to_secs = |ts: Timestamp| {
                    cur.time_base.map_or(0.0, |tb| tb.calc_time_saturating(ts).as_nanos() as f64 / 1e9)
                };
                let ahead = to_secs(s.required_ts) - to_secs(s.actual_ts);
                self.skip_frames = (ahead.max(0.0) * cur.rate as f64).round() as usize;
                log!(
                    "seek to {secs:.2} s: format.seek took {:.1} ms, skipping {} frames",
                    started.elapsed().as_secs_f64() * 1e3,
                    self.skip_frames
                );
                self.shared.push_marker(self.pushed, format!("seek to {secs:.2} s"), Some(at));
            }
            Err(e) => log!("seek failed: {e}"),
        }
    }

    /// Drops everything queued in the ring.
    fn flush_ring(&mut self) {
        let mut consumer = self.shared.consumer.lock().unwrap();
        let n = consumer.slots();
        if let Ok(chunk) = consumer.read_chunk(n) {
            chunk.commit_all();
        }
        self.shared.consumed.fetch_add((n / self.shared.channels) as u64, Ordering::Release);
    }

    /// Applies DSP, taps, and pushes `out` into the ring; drains `out`.
    ///
    /// Returns early with a command that arrived while the ring was full; the
    /// rest of `out` is dropped since every such command flushes anyway.
    fn emit(&mut self, out: &mut Vec<f32>) -> Option<DecodeCmd> {
        let ch = self.shared.channels;
        for s in out.iter_mut() {
            *s *= self.gain;
        }
        if let Some(tap) = &mut self.tap {
            tap.write(out);
        }
        let target = self.shared.volume();
        let step = 1.0 / dsp::VOLUME_RAMP_FRAMES as f32;
        for frame in out.chunks_exact_mut(ch) {
            self.volume += (target - self.volume).clamp(-step, step);
            for s in frame {
                *s *= self.volume;
            }
        }
        let mut written = 0;
        while written < out.len() {
            let free = self.producer.slots();
            let n = free.min(out.len() - written);
            let n = n - n % ch;
            if n == 0 {
                if let Ok(cmd) = self.rx.try_recv() {
                    out.clear();
                    return Some(cmd);
                }
                std::thread::sleep(ring::FULL_BACKOFF);
                continue;
            }
            let mut chunk = self.producer.write_chunk(n).unwrap();
            let (a, b) = chunk.as_mut_slices();
            let (la, lb) = (a.len(), b.len());
            a.copy_from_slice(&out[written..written + la]);
            b.copy_from_slice(&out[written + la..written + la + lb]);
            chunk.commit_all();
            self.shared.active.store(true, Ordering::Relaxed);
            written += n;
            self.pushed += (n / ch) as u64;
        }
        out.clear();
        None
    }
}

fn map_channels(input: &[f32], src: usize, dst: usize, out: &mut Vec<f32>) {
    out.clear();
    if src == dst {
        out.extend_from_slice(input);
        return;
    }
    for frame in input.chunks_exact(src) {
        for c in 0..dst {
            out.push(frame[c.min(src - 1)]);
        }
    }
}
