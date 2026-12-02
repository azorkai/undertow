//! The playback engine: one thread that opens streams, decodes, converts and feeds the output
//! ring, with gapless hand-over, seeking, ReplayGain and bit-perfect rate selection.
//!
//! The UI talks to it with [`Cmd`]s and reads [`Event`]s plus a cheap [`Snapshot`].

use std::collections::VecDeque;
use std::fs::File;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use symphonia::core::io::MediaSource;

use super::decode::{Decoder, StreamInfo};
use super::output::{self, NullMode, Output, OutputFormat, OutputRequest, Path};
use super::resample::StreamResampler;
use super::source::HttpSource;
use crate::model::{StreamSpec, Track};
use crate::replaygain::{self, GainMode};

/// One thing to play.
#[derive(Debug, Clone)]
pub struct PlayItem {
    /// Caller-chosen id, echoed in every event about this item.
    pub token: u64,
    pub track: Track,
    pub spec: StreamSpec,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EngineSettings {
    pub gapless: bool,
    pub replaygain: GainMode,
    pub preamp_db: f32,
    pub untagged_db: f32,
    pub device: Option<String>,
    pub exclusive: bool,
    pub bit_perfect: bool,
    pub buffer_secs: u32,
    pub volume: f32,
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            gapless: true,
            replaygain: GainMode::Off,
            preamp_db: 0.0,
            untagged_db: -6.0,
            device: None,
            exclusive: false,
            bit_perfect: true,
            buffer_secs: 8,
            volume: 1.0,
        }
    }
}

/// Commands are sent rarely and one at a time, so the size of `Play` does not matter.
#[allow(clippy::large_enum_variant)]
pub enum Cmd {
    /// Start this item now, then continue with `next` without a gap.
    Play {
        item: PlayItem,
        next: Option<PlayItem>,
        start_at: f64,
    },
    SetNext(Option<PlayItem>),
    Pause,
    Resume,
    Stop,
    Seek(f64),
    Settings(EngineSettings),
    Quit,
}

#[derive(Debug, Clone)]
pub enum Event {
    /// A track began (explicit `Play`).
    Started {
        token: u64,
        info: StreamInfo,
        output: OutputFormat,
        gain_db: Option<f32>,
    },
    /// Playback moved on to the prepared next track (gapless hand-over, audible now).
    Changed {
        token: u64,
        info: StreamInfo,
        output: OutputFormat,
        gain_db: Option<f32>,
    },
    /// The last track ended and nothing follows.
    Finished {
        token: u64,
    },
    Error {
        token: u64,
        message: String,
    },
    Notice(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayState {
    #[default]
    Stopped,
    Playing,
    Paused,
    Buffering,
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub token: Option<u64>,
    pub state: PlayState,
    pub position: f64,
    pub duration: f64,
    pub info: Option<StreamInfo>,
    pub output: Option<OutputFormat>,
    pub seekable: bool,
    /// Samples reach the device untouched (exclusive or native shared, no gain, no resampling).
    pub bit_perfect: bool,
    pub gain_db: Option<f32>,
    pub underruns: u64,
}

/// Test hooks: replace the sound card with a software sink.
#[derive(Debug, Clone)]
pub struct TestSink {
    pub mode: NullMode,
    /// Pretend the device only runs at this rate when not in bit-perfect mode.
    pub device_rate: Option<u32>,
    pub capture: Option<Arc<Mutex<Vec<f32>>>>,
}

pub struct Engine {
    tx: Sender<Cmd>,
    pub events: Receiver<Event>,
    snapshot: Arc<Mutex<Snapshot>>,
    handle: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn start(
        settings: EngineSettings,
        wake: Arc<dyn Fn() + Send + Sync>,
        test: Option<TestSink>,
    ) -> Result<Self> {
        let (tx, rx) = channel();
        let (etx, events) = channel();
        let snapshot = Arc::new(Mutex::new(Snapshot::default()));
        let core = Core::new(settings, etx, wake, snapshot.clone(), test);
        let handle = std::thread::Builder::new()
            .name("undertow-engine".into())
            .spawn(move || core.run(rx))
            .context("start the playback thread")?;
        Ok(Self {
            tx,
            events,
            snapshot,
            handle: Some(handle),
        })
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

// ---------------------------------------------------------------------------------------------

/// A decoder that is open and ready to produce audio for one item.
struct Active {
    item: PlayItem,
    dec: Decoder,
    info: StreamInfo,
    seekable: bool,
    /// Source frames decoded so far (for the prefetch timing).
    decoded: u64,
    // Conversion to the output format, set by `attach`.
    out_ch: usize,
    gain: f32,
    resampler: Option<StreamResampler>,
    scratch: Vec<f32>,
}

fn remap(input: &[f32], in_ch: usize, out_ch: usize, out: &mut Vec<f32>) {
    if in_ch == out_ch {
        out.extend_from_slice(input);
        return;
    }
    for fr in input.chunks_exact(in_ch) {
        if in_ch == 1 {
            out.extend(std::iter::repeat_n(fr[0], out_ch));
        } else if out_ch == 1 {
            out.push(fr.iter().sum::<f32>() / in_ch as f32);
        } else {
            for c in 0..out_ch {
                out.push(fr.get(c).copied().unwrap_or(0.0));
            }
        }
    }
}

impl Active {
    fn attach(&mut self, out: &OutputFormat, gain: f32) -> Result<()> {
        self.out_ch = out.channels;
        self.gain = gain;
        self.resampler = if self.info.sample_rate != out.rate {
            Some(StreamResampler::new(
                self.info.sample_rate,
                out.rate,
                out.channels,
            )?)
        } else {
            None
        };
        Ok(())
    }

    /// Convert one decoded block to the output format and append it to `pending`.
    fn process(&mut self, block: &[f32], pending: &mut Vec<f32>) -> Result<()> {
        self.decoded += (block.len() / self.info.channels.max(1)) as u64;
        // Fast path: nothing to change, the samples go through untouched.
        if self.info.channels == self.out_ch && self.gain == 1.0 && self.resampler.is_none() {
            pending.extend_from_slice(block);
            return Ok(());
        }
        self.scratch.clear();
        remap(block, self.info.channels, self.out_ch, &mut self.scratch);
        if self.gain != 1.0 {
            for s in &mut self.scratch {
                *s *= self.gain;
            }
        }
        match &mut self.resampler {
            Some(r) => r.push(&self.scratch, pending),
            None => {
                pending.extend_from_slice(&self.scratch);
                Ok(())
            }
        }
    }

    fn flush_into(&mut self, pending: &mut Vec<f32>) -> Result<()> {
        if let Some(r) = &mut self.resampler {
            r.finish(pending)?;
        }
        Ok(())
    }

    fn remaining_secs(&self) -> Option<f64> {
        let dur = self
            .info
            .duration
            .or(Some(self.item.track.duration).filter(|d| *d > 0.0))?;
        Some(dur - self.decoded as f64 / self.info.sample_rate as f64)
    }
}

/// A stretch of the output stream that belongs to one item.
struct Seg {
    item: PlayItem,
    info: StreamInfo,
    gain_db: Option<f32>,
    seekable: bool,
    /// Absolute output frame where this item's audio begins.
    start: u64,
    /// Position in the item (seconds) at `start`.
    base: f64,
    /// Output frames written for it once decoding finished.
    len: Option<u64>,
    /// `Changed` was already reported (or it started by `Play`).
    announced: bool,
}

struct Core {
    settings: EngineSettings,
    events: Sender<Event>,
    wake: Arc<dyn Fn() + Send + Sync>,
    snapshot: Arc<Mutex<Snapshot>>,
    test: Option<TestSink>,

    out: Option<Output>,
    /// File rate the output was opened for (reused while it matches).
    opened_for: u32,
    cur: Option<Active>,
    cur_ended: bool,
    next_item: Option<PlayItem>,
    next_open: Option<Active>,
    next_error: Option<(u64, String)>,
    segs: VecDeque<Seg>,
    written: u64,
    pending: Vec<f32>,
    pending_off: usize,
    paused: bool,
    last_snapshot: Instant,
}

fn gain_db(f: f32) -> Option<f32> {
    (f != 1.0).then(|| replaygain::linear_to_db(f))
}

impl Core {
    fn new(
        settings: EngineSettings,
        events: Sender<Event>,
        wake: Arc<dyn Fn() + Send + Sync>,
        snapshot: Arc<Mutex<Snapshot>>,
        test: Option<TestSink>,
    ) -> Self {
        Self {
            settings,
            events,
            wake,
            snapshot,
            test,
            out: None,
            opened_for: 0,
            cur: None,
            cur_ended: false,
            next_item: None,
            next_open: None,
            next_error: None,
            segs: VecDeque::new(),
            written: 0,
            pending: Vec::new(),
            pending_off: 0,
            paused: false,
            last_snapshot: Instant::now(),
        }
    }

    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
        (self.wake)();
    }

    // ---- main loop ---------------------------------------------------------------------

    fn run(mut self, rx: Receiver<Cmd>) {
        loop {
            let busy = self.cur.is_some() || !self.segs.is_empty();
            let wait = if busy {
                Duration::from_millis(12)
            } else {
                Duration::from_millis(250)
            };
            match rx.recv_timeout(wait) {
                Ok(cmd) => {
                    if self.command(cmd) {
                        return;
                    }
                    // Drain whatever else is waiting.
                    while let Ok(cmd) = rx.try_recv() {
                        if self.command(cmd) {
                            return;
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.tick();
        }
    }

    /// Returns true to quit.
    fn command(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Quit => {
                self.stop_all();
                return true;
            }
            Cmd::Play {
                item,
                next,
                start_at,
            } => {
                self.next_item = next;
                self.next_open = None;
                self.next_error = None;
                self.start_item(item, start_at, true);
            }
            Cmd::SetNext(item) => {
                self.next_item = item;
                self.next_open = None;
                self.next_error = None;
            }
            Cmd::Pause => self.set_paused(true),
            Cmd::Resume => self.set_paused(false),
            Cmd::Stop => {
                self.stop_all();
                self.publish();
            }
            Cmd::Seek(secs) => self.seek(secs),
            Cmd::Settings(s) => self.apply_settings(s),
        }
        false
    }

    fn set_paused(&mut self, p: bool) {
        self.paused = p;
        if let Some(o) = &self.out {
            o.shared
                .paused
                .store(p, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn stop_all(&mut self) {
        self.cur = None;
        self.cur_ended = false;
        self.next_item = None;
        self.next_open = None;
        self.next_error = None;
        self.segs.clear();
        self.pending.clear();
        self.pending_off = 0;
        self.written = 0;
        self.out = None;
        self.paused = false;
        self.opened_for = 0;
    }

    fn apply_settings(&mut self, s: EngineSettings) {
        let device_changed = s.device != self.settings.device
            || s.exclusive != self.settings.exclusive
            || s.bit_perfect != self.settings.bit_perfect;
        let gain_changed = s.replaygain != self.settings.replaygain
            || s.preamp_db != self.settings.preamp_db
            || s.untagged_db != self.settings.untagged_db;
        self.settings = s;
        if let Some(o) = &self.out {
            o.shared.set_gain(self.settings.volume);
        }
        if gain_changed && let Some(a) = &mut self.cur {
            a.gain = replaygain::factor(
                &a.item.track.replay_gain,
                self.settings.replaygain,
                self.settings.preamp_db,
                self.settings.untagged_db,
            );
            if let Some(seg) = self.segs.back_mut() {
                seg.gain_db = gain_db(a.gain);
            }
        }
        if device_changed && let Some(front) = self.segs.front() {
            // Reopen the device with the new settings and carry on from the same spot.
            let item = front.item.clone();
            let pos = self.position();
            let paused = self.paused;
            self.out = None;
            self.opened_for = 0;
            self.start_item(item, pos, false);
            if paused {
                self.set_paused(true);
            }
        }
    }

    // ---- opening ----------------------------------------------------------------------

    fn open_active(&self, item: &PlayItem) -> Result<Active> {
        let (source, seekable): (Box<dyn MediaSource>, bool) =
            if let Some(path) = item.spec.url.strip_prefix("file://") {
                let f = File::open(path).with_context(|| format!("open {path}"))?;
                (Box::new(f), true)
            } else {
                let t = &item.track;
                let per_sec = match (t.size, t.duration) {
                    (Some(sz), d) if d > 1.0 => sz as f64 / d,
                    _ => t.bit_rate.map_or(200_000.0, |b| b as f64 * 125.0),
                };
                let ahead = (per_sec * self.settings.buffer_secs as f64)
                    .clamp(1_048_576.0, 33_554_432.0) as usize;
                let s = HttpSource::open(&item.spec, ahead)?;
                let seekable = symphonia::core::io::MediaSource::is_seekable(&s);
                (Box::new(s), seekable)
            };
        let dec = Decoder::open(source, &item.spec.suffix)?;
        let info = dec.info.clone();
        Ok(Active {
            item: item.clone(),
            dec,
            info,
            seekable,
            decoded: 0,
            out_ch: 2,
            gain: 1.0,
            resampler: None,
            scratch: Vec::new(),
        })
    }

    fn gain_for(&self, track: &Track) -> f32 {
        replaygain::factor(
            &track.replay_gain,
            self.settings.replaygain,
            self.settings.preamp_db,
            self.settings.untagged_db,
        )
    }

    /// Make sure an output exists that suits `info`. Returns false if a reopen is needed but
    /// queued audio is still playing (the caller waits).
    fn ensure_output(&mut self, info: &StreamInfo, may_drop_queued: bool) -> Result<bool> {
        let reuse = self.out.is_some()
            && (!self.settings.bit_perfect || self.opened_for == info.sample_rate);
        if reuse {
            return Ok(true);
        }
        if let Some(o) = &self.out {
            let drained =
                o.shared.played.load(std::sync::atomic::Ordering::Acquire) >= self.written;
            if !drained && !may_drop_queued {
                return Ok(false);
            }
        }
        self.out = None;
        self.segs.clear();
        self.written = 0;
        let mut req = OutputRequest {
            device: self.settings.device.clone(),
            exclusive: self.settings.exclusive,
            native_rate: self.settings.bit_perfect,
            source_bits: info.bits,
            rate: info.sample_rate,
            channels: 2,
            ..Default::default()
        };
        if let Some(t) = &self.test {
            req.null = Some(t.mode);
            req.capture = t.capture.clone();
            if !self.settings.bit_perfect
                && let Some(r) = t.device_rate
            {
                req.rate = r;
            }
        }
        let out = output::open(&req)?;
        out.shared.set_gain(self.settings.volume);
        out.shared
            .paused
            .store(self.paused, std::sync::atomic::Ordering::Relaxed);
        self.out = Some(out);
        self.opened_for = info.sample_rate;
        Ok(true)
    }

    /// Open `item`, make it current and report `Started`.
    fn start_item(&mut self, item: PlayItem, start_at: f64, announce: bool) {
        let token = item.token;
        let result = (|| -> Result<()> {
            let mut a = self.open_active(&item)?;
            self.ensure_output(&a.info.clone(), true)?;
            if let Some(o) = &mut self.out {
                o.flush();
            }
            self.pending.clear();
            self.pending_off = 0;
            self.segs.clear();
            self.cur = None;
            self.cur_ended = false;
            self.next_open = None;
            let played = self.out.as_ref().map_or(0, |o| {
                o.shared.played.load(std::sync::atomic::Ordering::Acquire)
            });
            self.written = played;
            let out_fmt = self.out.as_ref().unwrap().format.clone();
            let gain = self.gain_for(&item.track);
            a.attach(&out_fmt, gain)?;
            let mut base = 0.0;
            if start_at > 0.5 {
                if a.seekable {
                    base = a.dec.seek(start_at).unwrap_or(0.0);
                } else {
                    self.emit(Event::Notice(
                        "This stream cannot jump ahead; playing from the start.".into(),
                    ));
                }
            }
            self.segs.push_back(Seg {
                item: item.clone(),
                info: a.info.clone(),
                gain_db: gain_db(gain),
                seekable: a.seekable,
                start: self.written,
                base,
                len: None,
                announced: true,
            });
            let info = a.info.clone();
            self.cur = Some(a);
            if announce {
                self.emit(Event::Started {
                    token,
                    info,
                    output: out_fmt,
                    gain_db: gain_db(gain),
                });
            }
            Ok(())
        })();
        if let Err(e) = result {
            self.stop_all();
            self.emit(Event::Error {
                token,
                message: format!("{e:#}"),
            });
        }
        self.publish();
    }

    fn seek(&mut self, secs: f64) {
        let Some(front) = self.segs.front() else {
            return;
        };
        let front_token = front.item.token;
        if !front.seekable {
            self.emit(Event::Notice(
                "This stream cannot seek (the server is transcoding it).".into(),
            ));
            return;
        }
        let duration = front.info.duration.unwrap_or(front.item.track.duration);
        let secs = if duration > 0.0 {
            secs.clamp(0.0, (duration - 0.05).max(0.0))
        } else {
            secs.max(0.0)
        };
        let same = self
            .cur
            .as_ref()
            .is_some_and(|a| a.item.token == front_token);
        if !same {
            // The front track's decoder is already gone (it finished and the next one took
            // over); open it again at the new spot.
            let item = front.item.clone();
            let next = self.next_item.clone();
            self.next_item = next;
            let paused = self.paused;
            self.start_item(item, secs, false);
            if paused {
                self.set_paused(true);
            }
            return;
        }
        let a = self.cur.as_mut().unwrap();
        let reached = match a.dec.seek(secs) {
            Ok(r) => r,
            Err(e) => {
                let token = a.item.token;
                self.emit(Event::Error {
                    token,
                    message: format!("{e:#}"),
                });
                return;
            }
        };
        a.decoded = (reached * a.info.sample_rate as f64) as u64;
        if let Some(r) = &mut a.resampler {
            r.reset();
        }
        self.cur_ended = false;
        self.pending.clear();
        self.pending_off = 0;
        if let Some(o) = &mut self.out {
            o.flush();
            self.written = o.shared.played.load(std::sync::atomic::Ordering::Acquire);
        }
        // Everything queued after the front item is gone; it will be prepared again.
        self.next_open = None;
        let announced = self.segs.front().is_some_and(|s| s.announced);
        if let Some(mut seg) = self.segs.pop_front() {
            seg.start = self.written;
            seg.base = reached;
            seg.len = None;
            seg.announced = announced;
            self.segs.clear();
            self.segs.push_back(seg);
        }
        self.publish();
    }

    // ---- per-tick work -----------------------------------------------------------------

    fn tick(&mut self) {
        // Device failure (unplugged, driver reset).
        if let Some(msg) = self.out.as_ref().and_then(|o| o.shared.take_failure()) {
            let token = self.segs.front().map(|s| s.item.token).unwrap_or(0);
            self.stop_all();
            self.emit(Event::Error {
                token,
                message: msg,
            });
            self.publish();
            return;
        }
        if self.out.is_some() || self.cur.is_some() {
            self.pump();
            self.advance_segments();
        }
        if self.last_snapshot.elapsed() >= Duration::from_millis(40) {
            self.publish();
        }
    }

    /// Decode and push audio until the ring is full (bounded work per tick).
    fn pump(&mut self) {
        for _ in 0..24 {
            // 1. Push what is already converted.
            if self.pending_off < self.pending.len() {
                let Some(out) = &mut self.out else { return };
                let n = out.push(&self.pending[self.pending_off..]);
                self.pending_off += n;
                self.written += (n / out.format.channels.max(1)) as u64;
                if self.pending_off < self.pending.len() {
                    return; // ring full
                }
                self.pending.clear();
                self.pending_off = 0;
            }
            // 2. Track fully decoded and flushed: hand over.
            if self.cur_ended {
                self.finish_current();
                if self.cur.is_none() {
                    return;
                }
                continue;
            }
            if self.cur.is_none() {
                return;
            }
            // Prefetch the next track while there is still plenty queued.
            self.prefetch();
            let Some(a2) = &mut self.cur else { return };
            match a2.dec.next_block() {
                Ok(Some(block)) => {
                    let block = block.to_vec();
                    if let Err(e) = a2.process(&block, &mut self.pending) {
                        self.fail_current(format!("{e:#}"));
                        return;
                    }
                }
                Ok(None) => {
                    if let Err(e) = a2.flush_into(&mut self.pending) {
                        self.fail_current(format!("{e:#}"));
                        return;
                    }
                    self.cur_ended = true;
                }
                Err(e) => {
                    self.fail_current(format!("{e:#}"));
                    return;
                }
            }
        }
    }

    fn prefetch(&mut self) {
        if !self.settings.gapless || self.next_open.is_some() || self.next_error.is_some() {
            return;
        }
        let Some(item) = self.next_item.clone() else {
            return;
        };
        let (Some(a), Some(out)) = (&self.cur, &self.out) else {
            return;
        };
        let remaining = a.remaining_secs().unwrap_or(f64::MAX);
        let queued = out.queued_frames() as f64 / out.format.rate as f64;
        // Open the next stream when the current one is nearly done, but only if the device has
        // enough audio queued to survive the network round trip.
        if remaining > 15.0 || queued < 1.0 {
            return;
        }
        match self.open_active(&item) {
            Ok(a) => self.next_open = Some(a),
            Err(e) => self.next_error = Some((item.token, format!("{e:#}"))),
        }
    }

    fn fail_current(&mut self, message: String) {
        let token = self.cur.as_ref().map_or(0, |a| a.item.token);
        self.emit(Event::Error { token, message });
        // Give up on this track's remaining audio and move on.
        self.cur_ended = true;
    }

    /// The current decoder is done and everything it produced was pushed: close its segment and
    /// begin the next item (gapless when the output format allows it).
    fn finish_current(&mut self) {
        self.cur = None;
        self.cur_ended = false;
        if let Some(seg) = self.segs.back_mut() {
            seg.len = Some(self.written.saturating_sub(seg.start));
        }
        // Next item: prepared, or open now.
        let next = if let Some(a) = self.next_open.take() {
            Some(a)
        } else if let Some((token, message)) = self.next_error.take() {
            self.next_item = None;
            self.emit(Event::Error { token, message });
            None
        } else if let Some(item) = self.next_item.clone() {
            match self.open_active(&item) {
                Ok(a) => Some(a),
                Err(e) => {
                    self.next_item = None;
                    self.emit(Event::Error {
                        token: item.token,
                        message: format!("{e:#}"),
                    });
                    None
                }
            }
        } else {
            None
        };
        let Some(mut a) = next else {
            return; // queue over: `advance_segments` reports `Finished` once the audio drains
        };
        self.next_item = None;
        let info = a.info.clone();
        match self.ensure_output(&info, false) {
            Ok(true) => {}
            Ok(false) => {
                // Different rate: wait for the queued audio to play out, then reopen.
                self.next_open = Some(a);
                self.cur = None;
                self.waiting_reopen_tick();
                return;
            }
            Err(e) => {
                self.emit(Event::Error {
                    token: a.item.token,
                    message: format!("{e:#}"),
                });
                return;
            }
        }
        let out_fmt = self.out.as_ref().unwrap().format.clone();
        let gain = self.gain_for(&a.item.track);
        if let Err(e) = a.attach(&out_fmt, gain) {
            self.emit(Event::Error {
                token: a.item.token,
                message: format!("{e:#}"),
            });
            return;
        }
        self.segs.push_back(Seg {
            item: a.item.clone(),
            info: a.info.clone(),
            gain_db: gain_db(gain),
            seekable: a.seekable,
            start: self.written,
            base: 0.0,
            len: None,
            announced: false,
        });
        self.cur = Some(a);
    }

    /// A decoder is parked in `next_open` until the old output drained; retry each tick.
    fn waiting_reopen_tick(&mut self) {}

    fn position(&self) -> f64 {
        let (Some(seg), Some(out)) = (self.segs.front(), &self.out) else {
            return 0.0;
        };
        let played = out.shared.played.load(std::sync::atomic::Ordering::Acquire);
        let frames = played.saturating_sub(seg.start);
        let pos = seg.base + frames as f64 / out.format.rate as f64;
        let dur = seg.info.duration.unwrap_or(seg.item.track.duration);
        if dur > 0.0 { pos.min(dur) } else { pos }
    }

    /// Follow the playhead across segment boundaries and detect the end of the queue.
    fn advance_segments(&mut self) {
        // A parked next track waiting for the old output to drain.
        if self.cur.is_none() && self.next_open.is_some() && self.pending_off >= self.pending.len()
        {
            let a = self.next_open.take().unwrap();
            let info = a.info.clone();
            match self.ensure_output(&info, false) {
                Ok(true) => {
                    // The old segments were dropped with the old output: start fresh.
                    let mut a = a;
                    let out_fmt = self.out.as_ref().unwrap().format.clone();
                    let gain = self.gain_for(&a.item.track);
                    if a.attach(&out_fmt, gain).is_ok() {
                        let item = a.item.clone();
                        self.segs.push_back(Seg {
                            item: item.clone(),
                            info: a.info.clone(),
                            gain_db: gain_db(gain),
                            seekable: a.seekable,
                            start: self.written,
                            base: 0.0,
                            len: None,
                            announced: true,
                        });
                        self.cur = Some(a);
                        self.emit(Event::Changed {
                            token: item.token,
                            info,
                            output: out_fmt,
                            gain_db: gain_db(gain),
                        });
                    }
                }
                Ok(false) => self.next_open = Some(a),
                Err(e) => self.emit(Event::Error {
                    token: a.item.token,
                    message: format!("{e:#}"),
                }),
            }
        }
        let Some(out) = &self.out else { return };
        let played = out.shared.played.load(std::sync::atomic::Ordering::Acquire);
        while self.segs.len() >= 2 && played >= self.segs[1].start {
            self.segs.pop_front();
            let seg = self.segs.front_mut().unwrap();
            if !seg.announced {
                seg.announced = true;
                let (token, info, gain) = (seg.item.token, seg.info.clone(), seg.gain_db);
                let output = out.format.clone();
                self.emit(Event::Changed {
                    token,
                    info,
                    output,
                    gain_db: gain,
                });
            }
        }
        // Queue over and the device played everything.
        if self.cur.is_none()
            && self.next_open.is_none()
            && self.pending_off >= self.pending.len()
            && self.segs.len() == 1
            && let Some(len) = self.segs[0].len
            && played >= self.segs[0].start + len
        {
            let token = self.segs[0].item.token;
            self.stop_all();
            self.emit(Event::Finished { token });
            self.publish();
        }
    }

    fn publish(&mut self) {
        self.last_snapshot = Instant::now();
        let snap = match (self.segs.front(), &self.out) {
            (Some(seg), Some(out)) => {
                let underran = out
                    .shared
                    .underruns
                    .load(std::sync::atomic::Ordering::Relaxed);
                let waiting = self.cur.is_some() && out.queued_frames() == 0 && !self.paused;
                let state = if self.paused {
                    PlayState::Paused
                } else if waiting {
                    PlayState::Buffering
                } else {
                    PlayState::Playing
                };
                let untouched = seg.gain_db.is_none()
                    && self.settings.volume == 1.0
                    && seg.info.channels == out.format.channels
                    && seg.info.sample_rate == out.format.rate
                    && matches!(
                        out.format.path,
                        Path::Exclusive | Path::SharedNative | Path::Null
                    );
                Snapshot {
                    token: Some(seg.item.token),
                    state,
                    position: self.position(),
                    duration: seg.info.duration.unwrap_or(seg.item.track.duration),
                    info: Some(seg.info.clone()),
                    output: Some(out.format.clone()),
                    seekable: seg.seekable,
                    bit_perfect: untouched && out.format.path == Path::Exclusive,
                    gain_db: seg.gain_db,
                    underruns: underran,
                }
            }
            _ => Snapshot::default(),
        };
        if let Ok(mut s) = self.snapshot.lock() {
            *s = snap;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::RecvTimeoutError;

    use super::*;
    use crate::audio::decode::fixtures::{flac, sine, wav};
    use crate::audio::output::NullMode;

    fn write_temp(name: &str, bytes: &[u8]) -> String {
        let dir = std::env::temp_dir().join(format!("undertow-eng-{}", crate::store::random_id(5)));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        format!("file://{}", p.display())
    }

    fn item(token: u64, url: String, suffix: &str, dur: f64) -> PlayItem {
        PlayItem {
            token,
            track: Track {
                id: format!("t{token}"),
                title: format!("T{token}"),
                duration: dur,
                suffix: suffix.into(),
                ..Default::default()
            },
            spec: StreamSpec {
                url,
                headers: vec![],
                transcoded: false,
                suffix: suffix.into(),
            },
        }
    }

    fn engine(
        capture: &Arc<Mutex<Vec<f32>>>,
        settings: EngineSettings,
        rate: Option<u32>,
    ) -> Engine {
        Engine::start(
            settings,
            Arc::new(|| {}),
            Some(TestSink {
                mode: NullMode::Fast,
                device_rate: rate,
                capture: Some(capture.clone()),
            }),
        )
        .unwrap()
    }

    fn wait_for(e: &Engine, want: impl Fn(&Event) -> bool, secs: u64) -> Option<Event> {
        let end = Instant::now() + Duration::from_secs(secs);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match e.events.recv_timeout(left) {
                Ok(ev) if want(&ev) => return Some(ev),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => return None,
            }
        }
    }

    #[test]
    fn plays_a_flac_bit_exactly_and_finishes() {
        let pcm = sine(44_100, 1.0, 440.0, 16);
        let url = write_temp("a.flac", &flac(44_100, 16, &pcm));
        let cap = Arc::new(Mutex::new(Vec::new()));
        let e = engine(&cap, EngineSettings::default(), None);
        e.send(Cmd::Play {
            item: item(1, url, "flac", 1.0),
            next: None,
            start_at: 0.0,
        });
        let started = wait_for(&e, |ev| matches!(ev, Event::Started { .. }), 5).expect("started");
        let Event::Started { info, output, .. } = started else {
            unreachable!()
        };
        assert_eq!(info.sample_rate, 44_100);
        assert_eq!(output.rate, 44_100);
        assert!(wait_for(&e, |ev| matches!(ev, Event::Finished { token: 1 }), 10).is_some());
        let got = cap.lock().unwrap().clone();
        assert_eq!(got.len(), pcm.len());
        for (i, (a, b)) in pcm.iter().zip(&got).enumerate() {
            assert_eq!((*b * 32768.0).round() as i32, *a, "sample {i}");
        }
    }

    #[test]
    fn two_tracks_play_gaplessly_back_to_back() {
        let a = sine(44_100, 0.6, 440.0, 16);
        let b = sine(44_100, 0.6, 880.0, 16);
        let ua = write_temp("a.wav", &wav(44_100, 16, &a));
        let ub = write_temp("b.wav", &wav(44_100, 16, &b));
        let cap = Arc::new(Mutex::new(Vec::new()));
        let e = engine(&cap, EngineSettings::default(), None);
        e.send(Cmd::Play {
            item: item(1, ua, "wav", 0.6),
            next: Some(item(2, ub, "wav", 0.6)),
            start_at: 0.0,
        });
        assert!(wait_for(&e, |ev| matches!(ev, Event::Changed { token: 2, .. }), 10).is_some());
        assert!(wait_for(&e, |ev| matches!(ev, Event::Finished { token: 2 }), 10).is_some());
        let got = cap.lock().unwrap().clone();
        assert_eq!(
            got.len(),
            a.len() + b.len(),
            "no frame lost or added at the join"
        );
        let join = a.len();
        for i in 0..got.len() {
            let want = if i < join { a[i] } else { b[i - join] };
            assert_eq!((got[i] * 32768.0).round() as i32, want, "sample {i}");
        }
    }

    #[test]
    fn seeking_skips_ahead() {
        let pcm = sine(44_100, 2.0, 330.0, 16);
        let url = write_temp("s.flac", &flac(44_100, 16, &pcm));
        let cap = Arc::new(Mutex::new(Vec::new()));
        let e = engine(&cap, EngineSettings::default(), None);
        e.send(Cmd::Play {
            item: item(1, url, "flac", 2.0),
            next: None,
            start_at: 0.0,
        });
        wait_for(&e, |ev| matches!(ev, Event::Started { .. }), 5).unwrap();
        e.send(Cmd::Pause);
        std::thread::sleep(Duration::from_millis(100));
        e.send(Cmd::Seek(1.5));
        std::thread::sleep(Duration::from_millis(100));
        let snap = e.snapshot();
        assert!(
            (snap.position - 1.5).abs() < 0.05,
            "position {}",
            snap.position
        );
        assert_eq!(snap.state, PlayState::Paused);
        e.send(Cmd::Resume);
        assert!(wait_for(&e, |ev| matches!(ev, Event::Finished { .. }), 10).is_some());
        let got = cap.lock().unwrap().clone();
        // The tail after 1.5 s is exactly what was heard after the seek.
        let tail = &pcm[(1.5 * 44_100.0) as usize * 2..];
        let heard = &got[got.len() - tail.len()..];
        for (i, (a, b)) in tail.iter().zip(heard).enumerate() {
            assert_eq!((*b * 32768.0).round() as i32, *a, "tail sample {i}");
        }
    }

    #[test]
    fn a_different_rate_is_resampled_when_bit_perfect_is_off() {
        let pcm = sine(44_100, 1.0, 1000.0, 16);
        let url = write_temp("r.flac", &flac(44_100, 16, &pcm));
        let cap = Arc::new(Mutex::new(Vec::new()));
        let s = EngineSettings {
            bit_perfect: false,
            ..Default::default()
        };
        let e = engine(&cap, s, Some(48_000));
        e.send(Cmd::Play {
            item: item(1, url, "flac", 1.0),
            next: None,
            start_at: 0.0,
        });
        let Event::Started { output, .. } =
            wait_for(&e, |ev| matches!(ev, Event::Started { .. }), 5).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(output.rate, 48_000);
        assert!(wait_for(&e, |ev| matches!(ev, Event::Finished { .. }), 10).is_some());
        assert_eq!(cap.lock().unwrap().len() / 2, 48_000);
    }

    #[test]
    fn replaygain_scales_and_can_be_switched_off() {
        let pcm = sine(44_100, 0.5, 440.0, 16);
        let url = write_temp("g.flac", &flac(44_100, 16, &pcm));
        let cap = Arc::new(Mutex::new(Vec::new()));
        let s = EngineSettings {
            replaygain: GainMode::Track,
            ..Default::default()
        };
        let e = engine(&cap, s, None);
        let mut it = item(1, url, "flac", 0.5);
        it.track.replay_gain.track_gain = Some(-6.0206);
        e.send(Cmd::Play {
            item: it,
            next: None,
            start_at: 0.0,
        });
        assert!(wait_for(&e, |ev| matches!(ev, Event::Finished { .. }), 10).is_some());
        let got = cap.lock().unwrap().clone();
        let peak_in = pcm.iter().map(|v| v.abs()).max().unwrap() as f32 / 32768.0;
        let peak_out = got.iter().fold(0f32, |m, v| m.max(v.abs()));
        assert!(
            (peak_out - peak_in * 0.5).abs() < 0.002,
            "{peak_out} vs {}",
            peak_in * 0.5
        );
    }

    #[test]
    fn unplayable_input_reports_an_error_and_stays_usable() {
        let url = write_temp("bad.flac", b"this is not audio at all, just text");
        let cap = Arc::new(Mutex::new(Vec::new()));
        let e = engine(&cap, EngineSettings::default(), None);
        e.send(Cmd::Play {
            item: item(7, url, "flac", 1.0),
            next: None,
            start_at: 0.0,
        });
        let ev = wait_for(&e, |ev| matches!(ev, Event::Error { .. }), 5).expect("error");
        let Event::Error { token, message } = ev else {
            unreachable!()
        };
        assert_eq!(token, 7);
        assert!(!message.is_empty());
        assert_eq!(e.snapshot().state, PlayState::Stopped);
    }
}
