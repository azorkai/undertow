//! WASAPI exclusive mode (Windows): the device is opened directly at the file's own sample rate
//! and bit depth, bypassing the Windows mixer. This is what "bit-perfect" means on Windows.
//!
//! Event-driven: the device signals every period and we fill its buffer straight from the ring.
//! If anything about the exclusive path fails, the caller falls back to shared mode and the UI
//! shows the path that is really in use.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use anyhow::{Context as _, Result, anyhow, bail};
use wasapi::{
    AudioClient, DeviceEnumerator, Direction, SampleType, ShareMode, StreamMode, WasapiError,
    WaveFormat, initialize_mta,
};

use super::{
    OutputFormat, OutputRequest, Path, Ready, ReadyTx, Shared, encode_pcm, renderer, ring_for,
    spawn,
};

const E_BUFFER_NOT_ALIGNED: i32 = 0x8889_0019u32 as i32;
const E_DEVICE_IN_USE: i32 = 0x8889_000Au32 as i32;
const E_EXCLUSIVE_NOT_ALLOWED: i32 = 0x8889_000Eu32 as i32;
const E_UNSUPPORTED_FORMAT: i32 = 0x8889_0008u32 as i32;

/// Sample formats to try, best first: the file's own depth, then wider containers.
/// (store bits, valid bits, float)
pub fn candidate_formats(source_bits: Option<u32>) -> Vec<(usize, usize, bool)> {
    match source_bits.unwrap_or(24) {
        0..=16 => vec![
            (16, 16, false),
            (24, 24, false),
            (32, 32, false),
            (32, 24, false),
            (32, 32, true),
        ],
        17..=24 => vec![
            (24, 24, false),
            (32, 24, false),
            (32, 32, false),
            (32, 32, true),
        ],
        _ => vec![(32, 32, false), (32, 32, true), (24, 24, false)],
    }
}

fn explain(e: &WasapiError) -> String {
    if let WasapiError::Windows(w) = e {
        return match w.code().0 {
            E_DEVICE_IN_USE => {
                "the device is in use by another application (exclusive mode needs it free)".into()
            }
            E_EXCLUSIVE_NOT_ALLOWED => {
                "exclusive mode is switched off for this device in the Windows sound settings"
                    .into()
            }
            E_UNSUPPORTED_FORMAT => "the device does not support this format".into(),
            code => format!("{} (0x{:08X})", w.message(), code as u32),
        };
    }
    e.to_string()
}

fn pick_device(enumerator: &DeviceEnumerator, name: &Option<String>) -> Result<wasapi::Device> {
    if let Some(wanted) = name
        && let Ok(collection) = enumerator.get_device_collection(Direction::Render)
    {
        for d in &collection {
            let Ok(d) = d else { continue };
            if d.get_friendlyname().ok().as_deref() == Some(wanted.as_str()) {
                return Ok(d);
            }
        }
    }
    enumerator
        .get_default_device(Direction::Render)
        .map_err(|e| anyhow!("no audio output device found ({})", explain(&e)))
}

struct Negotiated {
    client: AudioClient,
    format: WaveFormat,
    store_bits: u32,
    valid_bits: u32,
    float: bool,
}

fn negotiate(
    device: &wasapi::Device,
    rate: u32,
    channels: usize,
    source_bits: Option<u32>,
) -> Result<Negotiated> {
    let mut last = String::from("no format tried");
    for (store, valid, float) in candidate_formats(source_bits) {
        let client = device
            .get_iaudioclient()
            .map_err(|e| anyhow!("cannot open the device ({})", explain(&e)))?;
        let ty = if float {
            SampleType::Float
        } else {
            SampleType::Int
        };
        let wanted = WaveFormat::new(store, valid, ty, rate as usize, channels, None);
        match client.is_supported_exclusive_with_quirks(&wanted) {
            Ok(fmt) => {
                let float = fmt
                    .get_subformat()
                    .map(|t| t == SampleType::Float)
                    .unwrap_or(float);
                return Ok(Negotiated {
                    store_bits: fmt.get_bitspersample() as u32,
                    valid_bits: fmt.get_validbitspersample() as u32,
                    float,
                    format: fmt,
                    client,
                });
            }
            Err(e) => last = explain(&e),
        }
    }
    bail!("the device cannot run exclusively at {rate} Hz / {channels} ch ({last})")
}

fn init_client(device: &wasapi::Device, n: &mut Negotiated) -> Result<()> {
    let (_def, min) = n
        .client
        .get_device_period()
        .map_err(|e| anyhow!("{}", explain(&e)))?;
    let period = n
        .client
        .calculate_aligned_period_near(3 * min / 2, Some(128), &n.format)
        .unwrap_or(min.max(100_000));
    let mode = StreamMode::EventsExclusive { period_hns: period };
    match n
        .client
        .initialize_client(&n.format, Direction::Render, mode, None)
    {
        Ok(()) => Ok(()),
        Err(WasapiError::Windows(w)) if w.code().0 == E_BUFFER_NOT_ALIGNED => {
            // Documented recovery: ask for the aligned buffer size, then initialise again on a
            // fresh client with a period that matches it.
            let frames = n
                .client
                .get_buffer_size()
                .map_err(|e| anyhow!("{}", explain(&e)))?;
            let aligned =
                wasapi::calculate_period_100ns(frames as i64, n.format.get_samplespersec() as i64);
            n.client = device
                .get_iaudioclient()
                .map_err(|e| anyhow!("{}", explain(&e)))?;
            n.client
                .initialize_client(
                    &n.format,
                    Direction::Render,
                    StreamMode::EventsExclusive {
                        period_hns: aligned,
                    },
                    None,
                )
                .map_err(|e| anyhow!("{}", explain(&e)))
        }
        Err(e) => Err(anyhow!("{}", explain(&e))),
    }
}

pub(super) fn start(
    req: &OutputRequest,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    ready: ReadyTx,
) -> Result<JoinHandle<()>> {
    let req = req.clone();
    spawn("undertow-wasapi", move || {
        if let Err(e) = run(&req, &shared, &stop, &ready) {
            // Before `Ready` this is the open error; afterwards it is a runtime failure.
            if ready.send(Err(format!("{e:#}"))).is_err() {
                shared.fail(format!("{e:#}"));
            }
        }
    })
}

fn run(
    req: &OutputRequest,
    shared: &Arc<Shared>,
    stop: &Arc<AtomicBool>,
    ready: &ReadyTx,
) -> Result<()> {
    let _ = initialize_mta();
    let enumerator = DeviceEnumerator::new().map_err(|e| anyhow!("{}", explain(&e)))?;
    let device = pick_device(&enumerator, &req.device)?;
    let name = device
        .get_friendlyname()
        .unwrap_or_else(|_| "Audio device".into());
    let mut n = negotiate(&device, req.rate, req.channels, req.source_bits)?;
    init_client(&device, &mut n)?;

    let event = n
        .client
        .set_get_eventhandle()
        .map_err(|e| anyhow!("{}", explain(&e)))?;
    let render = n
        .client
        .get_audiorenderclient()
        .map_err(|e| anyhow!("{}", explain(&e)))?;
    let channels = req.channels;
    let (producer, cons) = ring_for(req.rate, channels);
    let mut renderer = renderer(cons, shared.clone(), channels);

    let mut samples: Vec<f32> = Vec::new();
    let mut bytes: Vec<u8> = Vec::new();
    let (store, float) = (n.store_bits, n.float);
    let mut write = |frames: usize| -> Result<()> {
        samples.resize(frames * channels, 0.0);
        renderer.fill(&mut samples);
        encode_pcm(&samples, store, float, &mut bytes);
        render
            .write_to_device(&bytes, None)
            .map_err(|e| anyhow!("{}", explain(&e)))
    };

    // Start with a full buffer of silence/audio, as the WASAPI docs require.
    let first = n
        .client
        .get_available_space_in_frames()
        .map_err(|e| anyhow!("{}", explain(&e)))? as usize;
    write(first)?;

    let _ = ready.send(Ok(Ready {
        format: OutputFormat {
            rate: req.rate,
            channels,
            device_bits: n.valid_bits.max(if float { 32 } else { 0 }),
            float,
            path: Path::Exclusive,
            device_name: name,
        },
        producer,
    }));

    n.client
        .start_stream()
        .map_err(|e| anyhow!("{}", explain(&e)))?;
    let result = (|| -> Result<()> {
        while !stop.load(Ordering::Acquire) {
            if event.wait_for_event(1000).is_err() {
                // A device that stops signalling is gone (unplugged, driver reset).
                bail!("the audio device stopped responding");
            }
            let frames = n
                .client
                .get_available_space_in_frames()
                .map_err(|e| anyhow!("{}", explain(&e)))? as usize;
            if frames > 0 {
                write(frames)?;
            }
        }
        Ok(())
    })();
    let _ = n.client.stop_stream();
    result.context("exclusive output stopped")
}

/// Which exclusive formats the device accepts (query only: nothing is opened for playback).
pub fn query_formats(device: Option<&str>) -> Result<Vec<String>> {
    let _ = initialize_mta();
    let enumerator = DeviceEnumerator::new().map_err(|e| anyhow!("{}", explain(&e)))?;
    let device = pick_device(&enumerator, &device.map(str::to_string))?;
    let name = device.get_friendlyname().unwrap_or_default();
    let mut lines = vec![format!("device: {name}")];
    for rate in [
        44_100usize,
        48_000,
        88_200,
        96_000,
        176_400,
        192_000,
        352_800,
        384_000,
    ] {
        let mut ok = Vec::new();
        for (store, valid, float) in [
            (16, 16, false),
            (24, 24, false),
            (32, 24, false),
            (32, 32, false),
            (32, 32, true),
        ] {
            let client = device
                .get_iaudioclient()
                .map_err(|e| anyhow!("{}", explain(&e)))?;
            let ty = if float {
                SampleType::Float
            } else {
                SampleType::Int
            };
            let wf = WaveFormat::new(store, valid, ty, rate, 2, None);
            if client.is_supported(&wf, ShareMode::Exclusive).is_ok() {
                ok.push(if float {
                    "32f".to_string()
                } else if store != valid {
                    format!("{valid}/{store}")
                } else {
                    format!("{valid}")
                });
            }
        }
        lines.push(format!(
            "{rate:>6} Hz: {}",
            if ok.is_empty() {
                "-".into()
            } else {
                ok.join(", ")
            }
        ));
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_start_with_the_source_depth() {
        assert_eq!(candidate_formats(Some(16))[0], (16, 16, false));
        assert_eq!(candidate_formats(Some(24))[0], (24, 24, false));
        assert_eq!(candidate_formats(Some(32))[0], (32, 32, false));
        assert_eq!(candidate_formats(None)[0], (24, 24, false));
        // A 24-bit file is never offered a 16-bit container (that would lose bits).
        assert!(candidate_formats(Some(24)).iter().all(|c| c.1 >= 24));
    }
}
