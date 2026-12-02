//! Decoding: a container + codec behind one small interface that yields interleaved `f32`
//! frames. Symphonia handles FLAC, ALAC, MP3, AAC, Vorbis, PCM/WAV/AIFF; Opus (which symphonia
//! does not decode) goes through the pure-Rust `opus-decoder` fed with symphonia's Ogg packets.
//!
//! `f32` holds every 16- and 24-bit sample exactly, so the pipeline is lossless for CD and
//! hi-res files as long as nothing (volume, ReplayGain, resampling) touches the samples.

use anyhow::{Context as _, Result, anyhow, bail};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::codecs::audio::well_known::CODEC_ID_OPUS;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, Timestamp};

/// What the file says about its audio. This is the *source* format, before any conversion.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamInfo {
    pub sample_rate: u32,
    pub channels: usize,
    /// Bits per sample of the encoded audio (lossless formats only).
    pub bits: Option<u32>,
    /// Short codec name, e.g. "flac", "mp3", "opus".
    pub codec: String,
    pub lossless: bool,
    pub duration: Option<f64>,
}

impl StreamInfo {
    /// Compact badge text: "FLAC 24/96" for lossless files, "MP3 44.1 kHz" otherwise.
    pub fn short_label(&self) -> String {
        let codec = self.codec.to_ascii_uppercase().replace("PCM_", "PCM ");
        let khz = self.sample_rate as f64 / 1000.0;
        let rate = if (khz - khz.round()).abs() < 1e-9 {
            format!("{}", khz as u32)
        } else {
            format!("{khz:.1}")
        };
        match self.bits {
            Some(b) if self.lossless => format!("{codec} {b}/{rate}"),
            _ => format!("{codec} {rate} kHz"),
        }
    }

    /// "FLAC 24-bit / 96 kHz" style label.
    pub fn label(&self) -> String {
        let codec = self.codec.to_ascii_uppercase().replace("PCM_", "PCM ");
        let khz = self.sample_rate as f64 / 1000.0;
        let rate = if (khz - khz.round()).abs() < 1e-9 {
            format!("{} kHz", khz as u32)
        } else {
            format!("{khz:.1} kHz")
        };
        match self.bits {
            Some(b) if self.lossless => format!("{codec} {b}-bit / {rate}"),
            _ => format!("{codec} / {rate}"),
        }
    }
}

enum Kind {
    Plain(Box<dyn AudioDecoder>),
    Opus {
        dec: Box<opus_decoder::OpusDecoder>,
        /// Frames still to drop from the start (encoder pre-skip).
        skip: usize,
    },
}

pub struct Decoder {
    format: Box<dyn FormatReader>,
    kind: Kind,
    track_id: u32,
    pub info: StreamInfo,
    /// Seconds per time-base tick helpers.
    pre_skip: usize,
    /// Frames to discard to land exactly on a requested seek position.
    discard: u64,
    out: Vec<f32>,
}

fn lossless_name(name: &str) -> bool {
    matches!(name, "flac" | "alac") || name.starts_with("pcm")
}

impl Decoder {
    /// Open `source`. `ext` (file suffix, e.g. "flac") is only a hint for format detection.
    pub fn open(source: Box<dyn MediaSource>, ext: &str) -> Result<Self> {
        let mss = MediaSourceStream::new(source, MediaSourceStreamOptions::default());
        let mut hint = Hint::new();
        if !ext.is_empty() {
            hint.with_extension(ext);
        }
        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| anyhow!("this audio format is not supported ({e})"))?;
        let track = format
            .default_track(TrackType::Audio)
            .context("the file has no audio track")?;
        let track_id = track.id;
        let params = match track.codec_params.as_ref() {
            Some(CodecParameters::Audio(a)) => a.clone(),
            _ => bail!("the audio track has no usable codec parameters"),
        };
        let pre_skip = track.delay.unwrap_or(0) as usize;
        let sample_rate = params
            .sample_rate
            .context("the file does not state its sample rate")?;
        let channels = params.channels.as_ref().map_or(0, |c| c.count());
        if channels == 0 {
            bail!("the file does not state its channel layout");
        }
        let duration = track
            .num_frames
            .map(|f| f as f64 / sample_rate as f64)
            .or_else(|| {
                let tb = track.time_base?;
                tb.calc_duration(track.duration?).map(|t| t.as_secs_f64())
            });

        let (kind, codec, lossless) = if params.codec == CODEC_ID_OPUS {
            if channels > 2 {
                bail!("Opus with more than two channels is not supported");
            }
            let dec = Box::new(
                opus_decoder::OpusDecoder::new(48_000, channels)
                    .map_err(|e| anyhow!("cannot start the Opus decoder: {e:?}"))?,
            );
            (
                Kind::Opus {
                    dec,
                    skip: pre_skip,
                },
                "opus".to_string(),
                false,
            )
        } else {
            let dec = symphonia::default::get_codecs()
                .make_audio_decoder(&params, &AudioDecoderOptions::default().gapless(true))
                .map_err(|e| anyhow!("no decoder for this codec ({e})"))?;
            let name = dec.codec_info().short_name.to_string();
            let lossless = lossless_name(&name);
            (Kind::Plain(dec), name, lossless)
        };
        Ok(Self {
            info: StreamInfo {
                sample_rate: if matches!(kind, Kind::Opus { .. }) {
                    48_000
                } else {
                    sample_rate
                },
                channels,
                bits: params.bits_per_sample.filter(|_| lossless),
                codec,
                lossless,
                duration,
            },
            format,
            kind,
            track_id,
            pre_skip,
            discard: 0,
            out: Vec::new(),
        })
    }

    /// Next block of interleaved frames, `None` at the end of the stream. Packets that fail to
    /// decode are skipped (a corrupt frame must not stop a song).
    pub fn next_block(&mut self) -> Result<Option<&[f32]>> {
        let ch = self.info.channels;
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(p)) => p,
                Ok(None) => return Ok(None),
                Err(SymError::ResetRequired) => return Ok(None),
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(None);
                }
                Err(e) => return Err(anyhow!("reading the stream failed: {e}")),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            self.out.clear();
            match &mut self.kind {
                Kind::Plain(dec) => match dec.decode(&packet) {
                    Ok(buf) => {
                        let n = buf.samples_interleaved();
                        self.out.resize(n, 0.0);
                        buf.copy_to_slice_interleaved::<f32, _>(&mut self.out[..]);
                    }
                    Err(SymError::DecodeError(m)) => {
                        log::debug!("skipped a packet: {m}");
                        continue;
                    }
                    Err(SymError::IoError(_)) => continue,
                    Err(e) => return Err(anyhow!("decoding failed: {e}")),
                },
                Kind::Opus { dec, skip } => {
                    let cap = dec.max_frame_size_per_channel() * ch;
                    self.out.resize(cap, 0.0);
                    match dec.decode_float(&packet.data, &mut self.out, false) {
                        Ok(frames) => {
                            self.out.truncate(frames * ch);
                            if *skip > 0 {
                                let drop = (*skip).min(frames);
                                self.out.drain(..drop * ch);
                                *skip -= drop;
                            }
                            // Trailing padding of the final packet.
                            let trim_end = packet.trim_end.get() as usize;
                            if trim_end > 0 {
                                let keep = (self.out.len() / ch).saturating_sub(trim_end);
                                self.out.truncate(keep * ch);
                            }
                        }
                        Err(e) => {
                            log::debug!("skipped an Opus packet: {e:?}");
                            continue;
                        }
                    }
                }
            }
            // Land exactly on a seek target.
            if self.discard > 0 {
                let frames = self.out.len() / ch;
                let drop = (self.discard as usize).min(frames);
                self.out.drain(..drop * ch);
                self.discard -= drop as u64;
            }
            if self.out.is_empty() {
                continue;
            }
            return Ok(Some(&self.out));
        }
    }

    /// Seek to `secs`; the next block starts at (very nearly) that position. Returns the
    /// position that was actually reached, in seconds.
    pub fn seek(&mut self, secs: f64) -> Result<f64> {
        let secs = secs.max(0.0);
        let time = Time::try_from_secs_f64(secs).context("seek position out of range")?;
        let seeked = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time,
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|e| anyhow!("this stream cannot seek ({e})"))?;
        match &mut self.kind {
            Kind::Plain(d) => d.reset(),
            Kind::Opus { dec, skip } => {
                dec.reset();
                // Opus needs ~80 ms of pre-roll after a seek; the container seeks a bit early
                // for exactly that reason, and the skip below drops the pre-roll.
                *skip = if seeked.required_ts.get() <= 0 {
                    self.pre_skip
                } else {
                    0
                };
            }
        }
        let tb = self
            .format
            .tracks()
            .iter()
            .find(|t| t.id == self.track_id)
            .and_then(|t| t.time_base);
        let gap = |a: Timestamp, b: Timestamp| -> f64 {
            let d = b.get().saturating_sub(a.get());
            match tb {
                Some(tb) => tb
                    .calc_time(Timestamp::new(d))
                    .map_or(0.0, |t| t.as_secs_f64()),
                None => d as f64 / self.info.sample_rate as f64,
            }
        };
        let behind = gap(seeked.actual_ts, seeked.required_ts).max(0.0);
        self.discard = (behind * self.info.sample_rate as f64).round() as u64;
        Ok((secs - behind + self.discard as f64 / self.info.sample_rate as f64).max(0.0))
    }
}

#[cfg(test)]
pub mod fixtures {
    //! Test audio generated on the fly: a sine wave encoded as WAV or FLAC.

    use std::f32::consts::TAU;

    /// `secs` seconds of a sine at `hz`, 16/24-bit stereo, as interleaved i32 samples.
    pub fn sine(rate: u32, secs: f32, hz: f32, bits: u32) -> Vec<i32> {
        let n = (rate as f32 * secs) as usize;
        let amp = ((1i64 << (bits - 1)) - 1) as f32 * 0.5;
        let mut out = Vec::with_capacity(n * 2);
        for i in 0..n {
            let v = ((i as f32 / rate as f32) * hz * TAU).sin() * amp;
            let s = v.round() as i32;
            out.push(s);
            out.push(s);
        }
        out
    }

    pub fn wav(rate: u32, bits: u32, samples: &[i32]) -> Vec<u8> {
        let bytes = (bits / 8) as usize;
        let data_len = samples.len() * bytes;
        let mut v = Vec::with_capacity(44 + data_len);
        v.extend(b"RIFF");
        v.extend(((36 + data_len) as u32).to_le_bytes());
        v.extend(b"WAVEfmt ");
        v.extend(16u32.to_le_bytes());
        v.extend(1u16.to_le_bytes());
        v.extend(2u16.to_le_bytes());
        v.extend(rate.to_le_bytes());
        v.extend((rate * 2 * bytes as u32).to_le_bytes());
        v.extend((2 * bytes as u16).to_le_bytes());
        v.extend((bits as u16).to_le_bytes());
        v.extend(b"data");
        v.extend((data_len as u32).to_le_bytes());
        for s in samples {
            v.extend(&s.to_le_bytes()[..bytes]);
        }
        v
    }

    pub fn flac(rate: u32, bits: u32, samples: &[i32]) -> Vec<u8> {
        use flacenc::component::BitRepr;
        use flacenc::error::Verify;
        let cfg = flacenc::config::Encoder::default().into_verified().unwrap();
        let src =
            flacenc::source::MemSource::from_samples(samples, 2, bits as usize, rate as usize);
        let stream = flacenc::encode_with_fixed_block_size(&cfg, src, cfg.block_size).unwrap();
        let mut sink = flacenc::bitsink::ByteSink::new();
        stream.write(&mut sink).unwrap();
        let mut bytes = sink.as_slice().to_vec();
        // The encoder records the short last block as the minimum block size, which makes the
        // stream look variable-block to strict readers. Fixed-size streams state min == max.
        bytes[8] = bytes[10];
        bytes[9] = bytes[11];
        bytes
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::fixtures::*;
    use super::*;

    struct Mem(Cursor<Vec<u8>>);

    impl std::io::Read for Mem {
        fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(b)
        }
    }

    impl std::io::Seek for Mem {
        fn seek(&mut self, p: std::io::SeekFrom) -> std::io::Result<u64> {
            self.0.seek(p)
        }
    }

    impl MediaSource for Mem {
        fn is_seekable(&self) -> bool {
            true
        }

        fn byte_len(&self) -> Option<u64> {
            Some(self.0.get_ref().len() as u64)
        }
    }

    fn open(bytes: Vec<u8>, ext: &str) -> Decoder {
        Decoder::open(Box::new(Mem(Cursor::new(bytes))), ext).unwrap()
    }

    fn drain(d: &mut Decoder) -> Vec<f32> {
        let mut all = Vec::new();
        while let Some(b) = d.next_block().unwrap() {
            all.extend_from_slice(b);
        }
        all
    }

    #[test]
    fn flac_is_decoded_bit_exactly_at_24_bit() {
        let pcm = sine(96_000, 0.5, 440.0, 24);
        let mut d = open(flac(96_000, 24, &pcm), "flac");
        assert_eq!(d.info.sample_rate, 96_000);
        assert_eq!(d.info.bits, Some(24));
        assert!(d.info.lossless);
        assert_eq!(d.info.label(), "FLAC 24-bit / 96 kHz");
        let out = drain(&mut d);
        assert_eq!(out.len(), pcm.len());
        let scale = (1i64 << 23) as f32;
        for (i, (a, b)) in pcm.iter().zip(&out).enumerate() {
            assert_eq!(*b * scale, *a as f32, "sample {i} differs");
        }
    }

    #[test]
    fn wav_16_bit_round_trips() {
        let pcm = sine(44_100, 0.2, 1000.0, 16);
        let mut d = open(wav(44_100, 16, &pcm), "wav");
        assert_eq!(d.info.sample_rate, 44_100);
        assert_eq!(d.info.channels, 2);
        let out = drain(&mut d);
        assert_eq!(out.len(), pcm.len());
        for (a, b) in pcm.iter().zip(&out) {
            assert_eq!((*b * 32768.0).round() as i32, *a);
        }
    }

    #[test]
    fn seek_lands_on_the_requested_frame() {
        let pcm = sine(44_100, 2.0, 220.0, 16);
        let mut d = open(flac(44_100, 16, &pcm), "flac");
        let reached = d.seek(1.0).unwrap();
        assert!((reached - 1.0).abs() < 0.001, "reached {reached}");
        let block = d.next_block().unwrap().unwrap();
        let (first, first_len) = (block[0], block.len());
        let want = pcm[44_100 * 2] as f32 / 32768.0;
        assert!((first - want).abs() < 1e-6, "{first} vs {want}");
        // And the rest of the file follows without a gap.
        let rest = drain(&mut d);
        assert_eq!(first_len + rest.len(), pcm.len() - 44_100 * 2);
    }

    #[test]
    fn garbage_is_rejected_with_a_message() {
        let e = Decoder::open(Box::new(Mem(Cursor::new(vec![1, 2, 3, 4, 5, 6, 7, 8]))), "")
            .err()
            .unwrap();
        assert!(e.to_string().contains("not supported"), "{e}");
    }

    #[test]
    fn labels() {
        let i = StreamInfo {
            sample_rate: 44_100,
            channels: 2,
            bits: Some(16),
            codec: "flac".into(),
            lossless: true,
            duration: None,
        };
        assert_eq!(i.label(), "FLAC 16-bit / 44.1 kHz");
        let m = StreamInfo {
            codec: "mp3".into(),
            bits: None,
            lossless: false,
            sample_rate: 48_000,
            ..i
        };
        assert_eq!(m.label(), "MP3 / 48 kHz");
    }
}
