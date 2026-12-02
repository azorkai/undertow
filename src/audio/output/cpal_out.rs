//! Shared-mode output through cpal: WASAPI shared on Windows, CoreAudio on macOS, ALSA/Pulse/
//! PipeWire on Linux. On Windows, exclusive mode lives in `exclusive.rs`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    Device, ErrorKind, FromSample, I24, SampleFormat, SizedSample, Stream, StreamConfig,
    SupportedStreamConfig,
};

use super::{
    OutputFormat, OutputRequest, Path, Ready, ReadyTx, Renderer, Shared, renderer, ring_for, spawn,
};

/// One output device as the user sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub name: String,
    pub is_default: bool,
}

fn device_name(d: &Device) -> String {
    d.description()
        .map(|desc| desc.name().to_string())
        .unwrap_or_else(|_| "Unknown device".into())
}

/// Output devices of the default audio host. Listing opens nothing and makes no sound.
pub fn list_devices() -> Vec<DeviceInfo> {
    let host = cpal::default_host();
    let default = host.default_output_device().map(|d| device_name(&d));
    let mut out: Vec<DeviceInfo> = host
        .output_devices()
        .map(|it| {
            it.map(|d| {
                let name = device_name(&d);
                DeviceInfo {
                    is_default: default.as_deref() == Some(name.as_str()),
                    name,
                }
            })
            .collect()
        })
        .unwrap_or_default();
    out.dedup_by(|a, b| a.name == b.name);
    out
}

fn find_device(name: &Option<String>) -> Result<Device> {
    let host = cpal::default_host();
    if let Some(wanted) = name
        && let Ok(devices) = host.output_devices()
    {
        for d in devices {
            if &device_name(&d) == wanted {
                return Ok(d);
            }
        }
        log::warn!("output device {wanted:?} not found; using the default device");
    }
    host.default_output_device()
        .ok_or_else(|| anyhow!("no audio output device found"))
}

fn rank(f: SampleFormat) -> u8 {
    match f {
        SampleFormat::F32 => 0,
        SampleFormat::I32 => 1,
        SampleFormat::I24 => 2,
        SampleFormat::I16 => 3,
        _ => 9,
    }
}

/// A device config at exactly `rate` and `channels`, if there is one.
fn exact_config(d: &Device, rate: u32, channels: usize) -> Option<SupportedStreamConfig> {
    let mut best: Option<SupportedStreamConfig> = None;
    for range in d.supported_output_configs().ok()? {
        if range.channels() as usize != channels
            || !range.contains_rate(rate)
            || rank(range.sample_format()) > 5
        {
            continue;
        }
        let cfg = range.with_sample_rate(rate);
        if best
            .as_ref()
            .is_none_or(|b| rank(cfg.sample_format()) < rank(b.sample_format()))
        {
            best = Some(cfg);
        }
    }
    best
}

fn choose(d: &Device, req: &OutputRequest) -> Result<(SupportedStreamConfig, Path)> {
    if req.native_rate
        && let Some(cfg) = exact_config(d, req.rate, req.channels)
    {
        return Ok((cfg, Path::SharedNative));
    }
    let default = d
        .default_output_config()
        .map_err(|e| anyhow!("the device reports no usable format ({e})"))?;
    // Keep the stream stereo when the device default is a surround layout.
    if default.channels() as usize != req.channels.min(2)
        && let Some(cfg) = exact_config(d, default.sample_rate(), req.channels.min(2))
    {
        return Ok((cfg, Path::SharedResampled));
    }
    Ok((default, Path::SharedResampled))
}

fn build<T>(
    device: &Device,
    config: StreamConfig,
    mut renderer: Renderer,
    shared: Arc<Shared>,
) -> Result<Stream>
where
    T: SizedSample + FromSample<f32> + Send + 'static,
{
    let mut scratch: Vec<f32> = vec![0.0; 16_384];
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                if scratch.len() < data.len() {
                    scratch.resize(data.len(), 0.0);
                }
                let s = &mut scratch[..data.len()];
                renderer.fill(s);
                for (o, v) in data.iter_mut().zip(s.iter()) {
                    *o = T::from_sample(*v);
                }
            },
            move |err| {
                if !matches!(err.kind(), ErrorKind::Xrun | ErrorKind::RealtimeDenied) {
                    shared.fail(format!("audio device error: {err}"));
                }
            },
            None,
        )
        .map_err(|e| anyhow!("cannot open the audio device ({e})"))
}

pub(super) fn start(
    req: &OutputRequest,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    ready: ReadyTx,
) -> Result<JoinHandle<()>> {
    let req = req.clone();
    spawn("undertow-audio", move || {
        let setup = (|| -> Result<(Stream, OutputFormat, ringbuf::HeapProd<f32>)> {
            let device = find_device(&req.device)?;
            let (cfg, path) = choose(&device, &req)?;
            let format = cfg.sample_format();
            let config = cfg.config();
            let channels = config.channels as usize;
            let rate = config.sample_rate;
            let (producer, cons) = ring_for(rate, channels);
            let r = renderer(cons, shared.clone(), channels);
            let stream = match format {
                SampleFormat::F32 => build::<f32>(&device, config, r, shared.clone())?,
                SampleFormat::I32 => build::<i32>(&device, config, r, shared.clone())?,
                SampleFormat::I24 => build::<I24>(&device, config, r, shared.clone())?,
                SampleFormat::I16 => build::<i16>(&device, config, r, shared.clone())?,
                other => return Err(anyhow!("unsupported device sample format {other}")),
            };
            stream
                .play()
                .map_err(|e| anyhow!("cannot start the audio device ({e})"))?;
            let (bits, float) = match format {
                SampleFormat::F32 => (32, true),
                SampleFormat::I32 => (32, false),
                SampleFormat::I24 => (24, false),
                _ => (16, false),
            };
            Ok((
                stream,
                OutputFormat {
                    rate,
                    channels,
                    device_bits: bits,
                    float,
                    path,
                    device_name: device_name(&device),
                },
                producer,
            ))
        })();
        match setup {
            Ok((stream, format, producer)) => {
                let _ = ready.send(Ok(Ready { format, producer }));
                while !stop.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                drop(stream);
            }
            Err(e) => {
                let _ = ready.send(Err(format!("{e:#}")));
            }
        }
    })
}
