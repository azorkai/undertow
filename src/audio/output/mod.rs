//! Audio output. The engine thread writes interleaved `f32` frames into a lock-free ring buffer;
//! a device thread (cpal, WASAPI exclusive, or a test sink) drains it.
//!
//! Every backend lives on its own thread that owns the device handles, so nothing that is
//! `!Send` (CoreAudio streams, COM objects) ever crosses threads.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};

mod cpal_out;
#[cfg(windows)]
pub mod exclusive;

pub use cpal_out::{DeviceInfo, list_devices};

/// How the stream reaches the speakers; drives the "bit-perfect" badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    /// Test sink, no device.
    Null,
    /// Exclusive device access: nothing but us touches the samples.
    Exclusive,
    /// Shared device opened at the file's own rate: the OS mixer is still in the path.
    SharedNative,
    /// Shared device at its own rate; we resampled.
    SharedResampled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputFormat {
    pub rate: u32,
    pub channels: usize,
    /// Bits the device is fed with (16/24/32; 32 is also used for float).
    pub device_bits: u32,
    pub float: bool,
    pub path: Path,
    pub device_name: String,
}

impl OutputFormat {
    /// Where the samples go, in a few words: "WASAPI exclusive", "Shared", ...
    pub fn route_label(&self) -> String {
        match self.path {
            Path::Null => "Test output".into(),
            Path::Exclusive => "WASAPI exclusive".into(),
            Path::SharedNative => "Shared".into(),
            Path::SharedResampled => format!("Shared, resampled to {} kHz", trim_khz(self.rate)),
        }
    }

    pub fn label(&self) -> String {
        let fmt = format!(
            "{} {} kHz",
            if self.float {
                "32-bit float".to_string()
            } else {
                format!("{}-bit", self.device_bits)
            },
            trim_khz(self.rate)
        );
        let mode = match self.path {
            Path::Null => "Test output",
            Path::Exclusive => "Exclusive",
            Path::SharedNative => "Shared",
            Path::SharedResampled => "Shared, resampled",
        };
        format!("{mode} · {fmt}")
    }
}

fn trim_khz(rate: u32) -> String {
    let k = rate as f64 / 1000.0;
    if (k - k.round()).abs() < 1e-9 {
        format!("{}", k as u32)
    } else {
        format!("{k:.1}")
    }
}

/// What the user asked for.
#[derive(Debug, Clone, Default)]
pub struct OutputRequest {
    /// Device name from [`list_devices`]; `None` is the system default.
    pub device: Option<String>,
    pub exclusive: bool,
    /// Try to open at the source's own rate; otherwise use the device's default format.
    pub native_rate: bool,
    /// Source sample bits (picks the exclusive sample format).
    pub source_bits: Option<u32>,
    pub rate: u32,
    pub channels: usize,
    /// Test sink instead of a real device.
    pub null: Option<NullMode>,
    /// Test sink only: every real sample the "device" receives is appended here.
    pub capture: Option<Arc<Mutex<Vec<f32>>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NullMode {
    Realtime,
    Fast,
}

/// State shared by the engine and the device thread.
pub struct Shared {
    /// Frames the device has taken from the ring (real audio only, not underrun silence).
    pub played: AtomicU64,
    pub paused: AtomicBool,
    gain_bits: AtomicU32,
    flush_epoch: AtomicU64,
    flush_ack: AtomicU64,
    pub underruns: AtomicU64,
    /// Set by the device thread when the device disappeared or failed.
    pub failed: Mutex<Option<String>>,
}

impl Shared {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            played: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            gain_bits: AtomicU32::new(1.0f32.to_bits()),
            flush_epoch: AtomicU64::new(0),
            flush_ack: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
            failed: Mutex::new(None),
        })
    }

    pub fn set_gain(&self, g: f32) {
        self.gain_bits.store(g.to_bits(), Ordering::Relaxed);
    }

    pub fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Relaxed))
    }

    pub fn fail(&self, msg: impl Into<String>) {
        if let Ok(mut f) = self.failed.lock() {
            f.get_or_insert(msg.into());
        }
    }

    pub fn take_failure(&self) -> Option<String> {
        self.failed.lock().ok().and_then(|mut f| f.take())
    }
}

/// The device-side half of the ring: turns ring contents into device buffers.
pub struct Renderer {
    cons: HeapCons<f32>,
    shared: Arc<Shared>,
    seen_epoch: u64,
    channels: usize,
}

impl Renderer {
    /// Fill `out` with audio (or silence). Real-time safe: no allocation, no locks.
    /// Returns how many samples at the start of `out` are real audio.
    pub fn fill(&mut self, out: &mut [f32]) -> usize {
        let epoch = self.shared.flush_epoch.load(Ordering::Acquire);
        if epoch != self.seen_epoch {
            self.cons.clear();
            self.seen_epoch = epoch;
            self.shared.flush_ack.store(epoch, Ordering::Release);
        }
        if self.shared.paused.load(Ordering::Relaxed) {
            out.fill(0.0);
            return 0;
        }
        let n = self.cons.pop_slice(out);
        let gain = self.shared.gain();
        if gain != 1.0 {
            for s in &mut out[..n] {
                *s *= gain;
            }
        }
        if n < out.len() {
            out[n..].fill(0.0);
            if n == 0 {
                self.shared.underruns.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.shared
            .played
            .fetch_add((n / self.channels.max(1)) as u64, Ordering::Release);
        n
    }
}

/// An open output. Dropping it stops the device thread and releases the device.
pub struct Output {
    pub shared: Arc<Shared>,
    pub producer: HeapProd<f32>,
    pub format: OutputFormat,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Output {
    /// Drop everything queued and wait (briefly) until the device thread has noticed.
    pub fn flush(&mut self) {
        let epoch = self.shared.flush_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        for _ in 0..200 {
            if self.shared.flush_ack.load(Ordering::Acquire) >= epoch {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn vacant(&self) -> usize {
        self.producer.vacant_len()
    }

    pub fn queued(&self) -> usize {
        self.producer.occupied_len()
    }

    pub fn push(&mut self, samples: &[f32]) -> usize {
        self.producer.push_slice(samples)
    }

    /// Frames written to the ring but not yet played.
    pub fn queued_frames(&self) -> usize {
        self.queued() / self.format.channels.max(1)
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What a backend thread reports once it is running. The ring is created by the backend,
/// after it knows which format the device really accepted.
pub(crate) struct Ready {
    pub format: OutputFormat,
    pub producer: HeapProd<f32>,
}

/// Seconds of audio the ring holds.
pub const RING_SECS: f32 = 3.0;

pub(crate) fn ring_for(rate: u32, channels: usize) -> (HeapProd<f32>, HeapCons<f32>) {
    let cap = ((rate as f32 * RING_SECS) as usize).max(4096) * channels.max(1);
    HeapRb::<f32>::new(cap).split()
}

pub(crate) type ReadyTx = Sender<Result<Ready, String>>;

/// Open the output described by `req`. Blocks until the device is running (or failed).
pub fn open(req: &OutputRequest) -> Result<Output> {
    if req.rate == 0 || req.channels == 0 {
        bail!("invalid output format request");
    }
    let shared = Shared::new();
    let stop = Arc::new(AtomicBool::new(false));

    if let Some(mode) = req.null {
        let (tx, rx) = channel();
        let t = start_null(req, mode, shared.clone(), stop.clone(), tx)?;
        return finish(shared, rx, stop, t);
    }
    #[cfg(windows)]
    if req.exclusive {
        let (tx, rx) = channel();
        match exclusive::start(req, shared.clone(), stop.clone(), tx) {
            Ok(t) => match finish(shared.clone(), rx, stop.clone(), t) {
                Ok(o) => return Ok(o),
                Err(e) => log::warn!("exclusive mode unavailable: {e:#}"),
            },
            Err(e) => log::warn!("exclusive mode unavailable: {e:#}"),
        }
        // Fall through to shared mode; the UI shows the path that is really in use.
    }
    let (tx, rx) = channel();
    let t = cpal_out::start(req, shared.clone(), stop.clone(), tx)?;
    finish(shared, rx, stop, t)
}

fn finish(
    shared: Arc<Shared>,
    ready: std::sync::mpsc::Receiver<Result<Ready, String>>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
) -> Result<Output> {
    match ready.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(r)) => Ok(Output {
            shared,
            producer: r.producer,
            format: r.format,
            stop,
            thread: Some(thread),
        }),
        Ok(Err(e)) => {
            stop.store(true, Ordering::Release);
            let _ = thread.join();
            Err(anyhow!(e))
        }
        Err(_) => {
            stop.store(true, Ordering::Release);
            bail!("the audio device did not start in time")
        }
    }
}

pub(crate) fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .with_context(|| format!("start thread {name}"))
}

fn start_null(
    req: &OutputRequest,
    mode: NullMode,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    ready: ReadyTx,
) -> Result<JoinHandle<()>> {
    let (rate, channels) = (req.rate, req.channels);
    let capture = req.capture.clone();
    spawn("undertow-null-out", move || {
        let (producer, cons) = ring_for(rate, channels);
        let renderer = renderer(cons, shared, channels);
        let _ = ready.send(Ok(Ready {
            format: OutputFormat {
                rate,
                channels,
                device_bits: 32,
                float: true,
                path: Path::Null,
                device_name: "test sink".into(),
            },
            producer,
        }));
        null_loop(renderer, mode, rate, channels, stop, capture);
    })
}

fn null_loop(
    mut r: Renderer,
    mode: NullMode,
    rate: u32,
    channels: usize,
    stop: Arc<AtomicBool>,
    capture: Option<Arc<Mutex<Vec<f32>>>>,
) {
    let tick = Duration::from_millis(5);
    let per_tick = (rate as usize / 200).max(1) * channels;
    let mut buf = vec![0f32; per_tick];
    while !stop.load(Ordering::Acquire) {
        match mode {
            NullMode::Realtime => {
                let n = r.fill(&mut buf);
                if let Some(c) = &capture {
                    c.lock().unwrap().extend_from_slice(&buf[..n]);
                }
                std::thread::sleep(tick);
            }
            NullMode::Fast => {
                let n = r.fill(&mut buf);
                if let Some(c) = &capture {
                    c.lock().unwrap().extend_from_slice(&buf[..n]);
                }
                std::thread::sleep(Duration::from_micros(150));
            }
        }
    }
}

pub(crate) fn renderer(cons: HeapCons<f32>, shared: Arc<Shared>, channels: usize) -> Renderer {
    Renderer {
        cons,
        shared,
        seen_epoch: 0,
        channels,
    }
}

// ---------------------------------------------------------------------------------------------
// Sample conversion (device side). `f32` holds 16- and 24-bit integers exactly, so converting
// back with the same scale is lossless.

#[inline]
pub fn f32_to_i16(x: f32) -> i16 {
    (x * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

#[inline]
pub fn f32_to_i24(x: f32) -> i32 {
    (x * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32
}

#[inline]
pub fn f32_to_i32(x: f32) -> i32 {
    ((x as f64) * 2_147_483_648.0)
        .round()
        .clamp(-2_147_483_648.0, 2_147_483_647.0) as i32
}

/// Encode `samples` as little-endian PCM of `bits` (16, 24 packed in 3 bytes, 32) or float.
pub fn encode_pcm(samples: &[f32], bits: u32, float: bool, out: &mut Vec<u8>) {
    out.clear();
    if float {
        for s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        return;
    }
    match bits {
        16 => {
            for s in samples {
                out.extend_from_slice(&f32_to_i16(*s).to_le_bytes());
            }
        }
        24 => {
            for s in samples {
                out.extend_from_slice(&f32_to_i24(*s).to_le_bytes()[..3]);
            }
        }
        _ => {
            for s in samples {
                out.extend_from_slice(&f32_to_i32(*s).to_le_bytes());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sixteen_and_twenty_four_bit_round_trip_exactly() {
        for v in [-32768i32, -32767, -1, 0, 1, 12345, 32767] {
            let f = v as f32 / 32768.0;
            assert_eq!(f32_to_i16(f) as i32, v);
        }
        for v in [-8_388_608i32, -8_388_607, -1, 0, 1, 1_234_567, 8_388_607] {
            let f = v as f32 / 8_388_608.0;
            assert_eq!(f32_to_i24(f), v);
        }
        // A 16-bit file played through a 24-bit device is also exact.
        for v in [-32768i32, -3, 0, 7, 32767] {
            let f = v as f32 / 32768.0;
            assert_eq!(f32_to_i24(f), v * 256);
        }
    }

    #[test]
    fn clipping_is_clamped_not_wrapped() {
        assert_eq!(f32_to_i16(2.0), i16::MAX);
        assert_eq!(f32_to_i16(-2.0), i16::MIN);
        assert_eq!(f32_to_i24(5.0), 8_388_607);
    }

    #[test]
    fn pcm_encoding_layout() {
        let mut out = Vec::new();
        encode_pcm(&[1.0 / 256.0 * 0.0, -1.0], 24, false, &mut out);
        assert_eq!(out.len(), 6);
        assert_eq!(&out[3..], &[0x00, 0x00, 0x80]);
        encode_pcm(&[0.5], 16, false, &mut out);
        assert_eq!(out, 16384i16.to_le_bytes());
        encode_pcm(&[0.25], 0, true, &mut out);
        assert_eq!(out, 0.25f32.to_le_bytes());
    }

    #[test]
    fn null_output_consumes_what_is_written() {
        let mut o = open(&OutputRequest {
            rate: 48_000,
            channels: 2,
            null: Some(NullMode::Fast),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(o.format.path, Path::Null);
        let block = vec![0.25f32; 2 * 4800];
        assert_eq!(o.push(&block), block.len());
        for _ in 0..200 {
            if o.shared.played.load(Ordering::Acquire) >= 4800 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(o.shared.played.load(Ordering::Acquire), 4800);
    }

    #[test]
    fn flush_discards_queued_audio() {
        let mut o = open(&OutputRequest {
            rate: 48_000,
            channels: 2,
            null: Some(NullMode::Realtime),
            ..Default::default()
        })
        .unwrap();
        o.shared.paused.store(true, Ordering::Relaxed);
        o.push(&vec![0.1f32; 2 * 48_000]);
        assert!(o.queued() > 0);
        o.flush();
        assert_eq!(o.queued(), 0);
        assert_eq!(o.shared.played.load(Ordering::Acquire), 0);
    }

    #[test]
    fn labels_tell_the_path() {
        let f = OutputFormat {
            rate: 44_100,
            channels: 2,
            device_bits: 24,
            float: false,
            path: Path::Exclusive,
            device_name: "DAC".into(),
        };
        assert_eq!(f.label(), "Exclusive · 24-bit 44.1 kHz");
        let g = OutputFormat {
            path: Path::SharedResampled,
            float: true,
            rate: 48_000,
            ..f
        };
        assert_eq!(g.label(), "Shared, resampled · 32-bit float 48 kHz");
    }
}
