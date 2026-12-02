//! Sample-rate conversion, used only when the output device cannot run at the file's own rate
//! (typically a shared-mode device with a fixed mixer rate). In the bit-perfect path this module
//! is never touched.
//!
//! Synchronous FFT resampling (rubato): fixed ratio, linear phase, very low distortion.

use anyhow::{Result, anyhow};
use audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Fft, FixedSync, Indexing, Resampler as _};

pub struct StreamResampler {
    rs: Fft<f32>,
    ch: usize,
    rate_in: u64,
    rate_out: u64,
    /// Input frames waiting for a full chunk (interleaved).
    pending: Vec<f32>,
    chunk_out: Vec<f32>,
    /// Frames of start-up delay still to drop from the output.
    skip: usize,
    total_in: u64,
    total_out: u64,
}

impl StreamResampler {
    pub fn new(rate_in: u32, rate_out: u32, channels: usize) -> Result<Self> {
        let rs = Fft::<f32>::new(
            rate_in as usize,
            rate_out as usize,
            1024,
            channels,
            FixedSync::Both,
        )
        .map_err(|e| anyhow!("cannot set up the resampler: {e}"))?;
        let out_cap = rs.output_frames_max();
        Ok(Self {
            skip: rs.output_delay(),
            rate_in: rate_in as u64,
            rate_out: rate_out as u64,
            ch: channels,
            pending: Vec::new(),
            chunk_out: vec![0.0; out_cap * channels],
            rs,
            total_in: 0,
            total_out: 0,
        })
    }

    fn run_chunk(&mut self, out: &mut Vec<f32>, partial: Option<usize>) -> Result<()> {
        let need = self.rs.input_frames_next();
        let mut buf;
        let src: &[f32] = if partial.is_some() {
            buf = std::mem::take(&mut self.pending);
            buf.resize(need * self.ch, 0.0);
            &buf
        } else {
            &self.pending[..need * self.ch]
        };
        let input = InterleavedSlice::new(src, self.ch, need).map_err(|e| anyhow!("{e}"))?;
        let cap = self.chunk_out.len() / self.ch;
        let mut output = InterleavedSlice::new_mut(&mut self.chunk_out, self.ch, cap)
            .map_err(|e| anyhow!("{e}"))?;
        let idx = partial.map(|n| Indexing {
            input_offset: 0,
            output_offset: 0,
            partial_len: Some(n),
            active_channels_mask: None,
        });
        let (_used, produced) = self
            .rs
            .process_into_buffer(&input, &mut output, idx.as_ref())
            .map_err(|e| anyhow!("resampling failed: {e}"))?;
        let drop = self.skip.min(produced);
        self.skip -= drop;
        out.extend_from_slice(&self.chunk_out[drop * self.ch..produced * self.ch]);
        self.total_out += (produced - drop) as u64;
        if partial.is_none() {
            self.pending.drain(..need * self.ch);
        }
        Ok(())
    }

    /// Feed interleaved frames; converted frames are appended to `out`.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) -> Result<()> {
        self.pending.extend_from_slice(input);
        self.total_in += (input.len() / self.ch) as u64;
        while self.pending.len() >= self.rs.input_frames_next() * self.ch {
            self.run_chunk(out, None)?;
        }
        Ok(())
    }

    /// End of stream: flush what is left, so the output has exactly `ceil(in * ratio)` frames.
    pub fn finish(&mut self, out: &mut Vec<f32>) -> Result<()> {
        let want = (self.total_in * self.rate_out).div_ceil(self.rate_in);
        let start = out.len();
        let mut produced_here = 0u64;
        let left = self.pending.len() / self.ch;
        if left > 0 {
            self.run_chunk(out, Some(left))?;
        }
        // Push zeros through until the delayed tail has come out.
        let mut guard = 0;
        while self.total_out < want && guard < 8 {
            self.pending.clear();
            self.run_chunk(out, Some(0))?;
            guard += 1;
        }
        let have = (out.len() - start) / self.ch;
        produced_here += have as u64;
        let _ = produced_here;
        // Trim any overshoot so the length is exact.
        if self.total_out > want {
            let extra = (self.total_out - want) as usize;
            let new_len = out.len().saturating_sub(extra * self.ch);
            out.truncate(new_len.max(start));
            self.total_out = want;
        }
        Ok(())
    }

    pub fn reset(&mut self) {
        self.rs.reset();
        self.pending.clear();
        self.skip = self.rs.output_delay();
        self.total_in = 0;
        self.total_out = 0;
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    use super::*;

    fn tone(rate: u32, frames: usize, hz: f32) -> Vec<f32> {
        let mut v = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let s = (i as f32 / rate as f32 * hz * TAU).sin() * 0.5;
            v.push(s);
            v.push(s);
        }
        v
    }

    #[test]
    fn length_is_exact_and_tone_keeps_its_pitch() {
        let input = tone(44_100, 44_100, 1000.0);
        let mut rs = StreamResampler::new(44_100, 48_000, 2).unwrap();
        let mut out = Vec::new();
        for c in input.chunks(2000) {
            rs.push(c, &mut out).unwrap();
        }
        rs.finish(&mut out).unwrap();
        assert_eq!(out.len() / 2, 48_000);
        // The tone must stay a 1 kHz tone of the same level (a sub-sample delay is not an error):
        // fit sine and cosine at 1 kHz and check what is left over.
        let (mut si, mut co, mut n) = (0f64, 0f64, 0f64);
        let w = TAU as f64 * 1000.0 / 48_000.0;
        for i in 4000..44_000 {
            let x = out[i * 2] as f64;
            si += x * (w * i as f64).sin();
            co += x * (w * i as f64).cos();
            n += 1.0;
        }
        let (a, b) = (2.0 * si / n, 2.0 * co / n);
        let amp = a.hypot(b);
        assert!((amp - 0.5).abs() < 0.002, "amplitude {amp}");
        let mut resid = 0f64;
        for i in 4000..44_000 {
            let x = out[i * 2] as f64;
            let fit = a * (w * i as f64).sin() + b * (w * i as f64).cos();
            resid += (x - fit).powi(2);
        }
        let rms = (resid / n).sqrt();
        assert!(rms < 0.001, "residual rms {rms}");
    }

    #[test]
    fn equal_rates_are_not_needed_but_downsampling_works() {
        let input = tone(96_000, 96_000, 440.0);
        let mut rs = StreamResampler::new(96_000, 48_000, 2).unwrap();
        let mut out = Vec::new();
        rs.push(&input, &mut out).unwrap();
        rs.finish(&mut out).unwrap();
        assert_eq!(out.len() / 2, 48_000);
    }
}
