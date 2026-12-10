//! Streaming wrapper around rubato's synchronous FFT resampler.
//!
//! Trims the startup delay and flushes the tail, so N input frames become exactly
//! round(N * out / in) output frames; that keeps track joins gapless.
//!
//! Tracks of one rate run through one resampler without a flush between them, so the
//! filter sees one continuous signal and the join cannot click.

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler as _};

use crate::Error;
use crate::consts::OUTPUT_CHANNELS;

/// Fixed input chunk of the synchronous FFT resampler, in frames.
const RESAMPLE_CHUNK_FRAMES: usize = 1024;

const CHANNELS: usize = OUTPUT_CHANNELS;

pub struct Resampler {
    inner: Fft<f32>,
    in_rate: u32,
    out_rate: u32,
    pending: Vec<f32>,
    scratch: Vec<f32>,
    /// Output frames still to drop from the start (the filter delay).
    skip: usize,
    in_frames: u64,
    out_frames: u64,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Result<Self, Error> {
        let inner = Fft::<f32>::new(
            in_rate as usize,
            out_rate as usize,
            RESAMPLE_CHUNK_FRAMES,
            CHANNELS,
            FixedSync::Input,
        )
        .map_err(|err| Error::Unsupported(format!("resampling {in_rate} Hz: {err}")))?;
        let scratch = vec![0.0; inner.output_frames_max() * CHANNELS];
        let skip = inner.output_delay();
        Ok(Self {
            inner,
            in_rate,
            out_rate,
            pending: Vec::new(),
            scratch,
            skip,
            in_frames: 0,
            out_frames: 0,
        })
    }

    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }

    /// Resamples interleaved stereo `input`, appending to `out`.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.pending.extend_from_slice(input);
        self.in_frames += (input.len() / CHANNELS) as u64;
        while self.pending.len() / CHANNELS >= self.inner.input_frames_next() {
            self.run_chunk(None, out);
        }
    }

    /// Output frames still to come for the input pushed so far.
    pub fn backlog(&self) -> u64 {
        self.expected().saturating_sub(self.out_frames)
    }

    /// Output frames the input pushed so far maps to, rounded.
    fn expected(&self) -> u64 {
        let rates = (u128::from(self.out_rate), u128::from(self.in_rate));
        ((u128::from(self.in_frames) * rates.0 + rates.1 / 2) / rates.1) as u64
    }

    /// Emits the remaining tail and resets, ready for the next input.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        let expected = self.expected();
        while self.out_frames < expected {
            let available = self.pending.len() / CHANNELS;
            self.run_chunk(Some(available), out);
        }
        let extra = (self.out_frames - expected) as usize;
        out.truncate(out.len() - extra * CHANNELS);
        self.reset();
    }

    /// Drops all state, e.g. after a seek.
    pub fn reset(&mut self) {
        self.inner.reset();
        self.pending.clear();
        self.skip = self.inner.output_delay();
        self.in_frames = 0;
        self.out_frames = 0;
    }

    fn run_chunk(&mut self, partial: Option<usize>, out: &mut Vec<f32>) {
        let available = self.pending.len() / CHANNELS;
        let mut indexing = Indexing::new();
        indexing.partial_len = partial;
        let capacity = self.scratch.len() / CHANNELS;
        let (taken, produced) = {
            let input = InterleavedSlice::new(&self.pending, CHANNELS, available)
                .expect("pending holds whole frames");
            let mut output = InterleavedSlice::new_mut(&mut self.scratch, CHANNELS, capacity)
                .expect("scratch holds whole frames");
            self.inner
                .process_into_buffer(&input, &mut output, Some(&indexing))
                .expect("buffers are sized by the resampler")
        };
        self.pending.drain(..taken.min(available) * CHANNELS);
        let dropped = self.skip.min(produced);
        self.skip -= dropped;
        out.extend_from_slice(&self.scratch[dropped * CHANNELS..produced * CHANNELS]);
        self.out_frames += (produced - dropped) as u64;
    }
}
