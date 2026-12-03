//! Streaming wrapper around rubato's synchronous FFT resampler.
//!
//! Trims the startup delay and flushes the tail, so N input frames map to
//! exactly round(N * out / in) output frames; that keeps track joins gapless.

use anyhow::Result;
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler as _};

use crate::consts::resample as k;

pub struct Resampler {
    inner: Fft<f32>,
    channels: usize,
    pub in_rate: u32,
    out_rate: u32,
    pending: Vec<f32>,
    scratch: Vec<f32>,
    skip: usize,
    in_frames: u64,
    out_frames: u64,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32, channels: usize) -> Result<Self> {
        let inner = Fft::<f32>::new(
            in_rate as usize,
            out_rate as usize,
            k::CHUNK_FRAMES,
            channels,
            FixedSync::Input,
        )?;
        let scratch = vec![0.0; inner.output_frames_max() * channels];
        let skip = inner.output_delay();
        Ok(Self {
            inner,
            channels,
            in_rate,
            out_rate,
            pending: Vec::new(),
            scratch,
            skip,
            in_frames: 0,
            out_frames: 0,
        })
    }

    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.pending.extend_from_slice(input);
        self.in_frames += (input.len() / self.channels) as u64;
        while self.pending.len() / self.channels >= self.inner.input_frames_next() {
            self.run_chunk(None, out);
        }
    }

    /// Emits the remaining tail; the resampler must be reset before reuse.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        let expected = (self.in_frames as u128 * self.out_rate as u128
            + self.in_rate as u128 / 2)
            / self.in_rate as u128;
        let expected = expected as u64;
        while self.out_frames < expected {
            let avail = self.pending.len() / self.channels;
            self.run_chunk(Some(avail), out);
        }
        let extra = (self.out_frames - expected) as usize;
        out.truncate(out.len() - extra * self.channels);
        self.out_frames = expected;
    }

    pub fn reset(&mut self) {
        self.inner.reset();
        self.pending.clear();
        self.skip = self.inner.output_delay();
        self.in_frames = 0;
        self.out_frames = 0;
    }

    fn run_chunk(&mut self, partial: Option<usize>, out: &mut Vec<f32>) {
        let ch = self.channels;
        let in_avail = self.pending.len() / ch;
        let mut indexing = Indexing::new();
        indexing.partial_len = partial;
        let out_cap = self.scratch.len() / ch;
        let (n_in, n_out) = {
            let input = InterleavedSlice::new(&self.pending, ch, in_avail).unwrap();
            let mut output = InterleavedSlice::new_mut(&mut self.scratch, ch, out_cap).unwrap();
            self.inner.process_into_buffer(&input, &mut output, Some(&indexing)).unwrap()
        };
        let consumed = n_in.min(in_avail);
        self.pending.drain(..consumed * ch);
        let drop = self.skip.min(n_out);
        self.skip -= drop;
        out.extend_from_slice(&self.scratch[drop * ch..n_out * ch]);
        self.out_frames += (n_out - drop) as u64;
    }
}
