//! Headless checks used by `--probe*` and the live tests: play a stream into a software sink and
//! report what came out. Nothing here opens a sound device or a window.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::audio::decode::StreamInfo;
use crate::audio::engine::{Cmd, Engine, EngineSettings, Event, PlayItem, TestSink};
use crate::audio::output::{NullMode, OutputFormat};
use crate::backend::{self, MusicBackend};
use crate::http::UreqHttp;
use crate::model::*;
use crate::store::random_id;

#[derive(Debug, Clone)]
pub struct PlayReport {
    pub info: StreamInfo,
    pub output: OutputFormat,
    /// Frames the sink received.
    pub frames: u64,
    pub peak: f32,
    pub rms: f32,
    pub elapsed: Duration,
}

impl PlayReport {
    pub fn seconds(&self) -> f64 {
        self.frames as f64 / self.output.rate as f64
    }

    pub fn summary(&self) -> String {
        format!(
            "{} -> {}; {:.2} s decoded in {:.2} s; peak {:.3}, rms {:.3}",
            self.info.label(),
            self.output.label(),
            self.seconds(),
            self.elapsed.as_secs_f64(),
            self.peak,
            self.rms
        )
    }
}

#[derive(Default)]
struct Stats {
    samples: u64,
    peak: f32,
    sum_sq: f64,
}

impl Stats {
    /// Move what the sink captured so far into the running figures.
    fn take(&mut self, capture: &Mutex<Vec<f32>>) {
        let chunk = match capture.lock() {
            Ok(mut c) => std::mem::take(&mut *c),
            Err(_) => return,
        };
        for s in &chunk {
            self.peak = self.peak.max(s.abs());
            self.sum_sq += (*s as f64).powi(2);
        }
        self.samples += chunk.len() as u64;
    }
}

/// Play up to `secs` seconds of `item` into a null sink.
pub fn play_into_sink(item: PlayItem, secs: f64, settings: EngineSettings) -> Result<PlayReport> {
    let capture = Arc::new(Mutex::new(Vec::<f32>::new()));
    let engine = Engine::start(
        settings,
        Arc::new(|| {}),
        Some(TestSink {
            mode: NullMode::Fast,
            device_rate: None,
            capture: Some(capture.clone()),
        }),
    )?;
    let started = Instant::now();
    let token = item.token;
    let mut stats = Stats::default();
    engine.send(Cmd::Play {
        item,
        next: None,
        start_at: 0.0,
    });
    let mut info = None;
    let mut output = None;
    let deadline = started + Duration::from_secs(60);
    loop {
        match engine.events.recv_timeout(Duration::from_millis(100)) {
            Ok(Event::Started {
                info: i, output: o, ..
            }) => {
                info = Some(i);
                output = Some(o);
            }
            Ok(Event::Error { message, .. }) => bail!("{message}"),
            Ok(Event::Finished { token: t }) if t == token => break,
            Ok(_) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break,
        }
        // Fold the captured samples into running figures so memory stays flat on long runs.
        stats.take(&capture);
        if let Some(o) = &output
            && stats.samples as f64 / o.channels.max(1) as f64 >= secs * o.rate as f64
        {
            break;
        }
        if Instant::now() > deadline {
            bail!("timed out waiting for audio");
        }
    }
    let elapsed = started.elapsed();
    engine.send(Cmd::Stop);
    drop(engine);
    stats.take(&capture);
    let (Some(info), Some(output)) = (info, output) else {
        bail!("playback never started");
    };
    let channels = output.channels.max(1);
    Ok(PlayReport {
        info,
        output,
        frames: stats.samples / channels as u64,
        peak: stats.peak,
        rms: (stats.sum_sq / stats.samples.max(1) as f64).sqrt() as f32,
        elapsed,
    })
}

fn config_for(base: String, info: &ServerInfo, user: &str) -> backend::ServerConfig {
    backend::ServerConfig {
        id: random_id(4),
        name: "probe".into(),
        url: base,
        kind: info.kind.unwrap_or(ServerKind::Subsonic),
        username: user.into(),
        insecure_tls: false,
    }
}

/// Detect the server and sign in. For live tests and the CLI.
pub fn connect_for_probe(
    url: &str,
    user: &str,
    password: &str,
) -> Result<(ServerInfo, Arc<dyn MusicBackend>)> {
    let http: Arc<dyn crate::http::Http> = Arc::new(UreqHttp);
    let (base, info) = backend::detect(http.as_ref(), url)?;
    let cfg = config_for(base, &info, user);
    let (_secret, b) = backend::sign_in(http, &cfg, password, None, "undertow-probe")?;
    Ok((info, b))
}

/// Detect, sign in, list albums and play a few seconds of the first track. Prints progress.
pub fn probe_server(url: &str, user: &str, password: &str, secs: f64) -> Result<PlayReport> {
    let (info, b) = connect_for_probe(url, user, password)?;
    println!("server: {} {}", info.product, info.version);
    let albums = b.albums(&AlbumList::Newest, 0, 10)?;
    println!("albums: {}", albums.len());
    let Some(first) = albums.first() else {
        bail!("the library has no albums");
    };
    let (album, tracks) = b.album(&first.id)?;
    println!(
        "album: {} - {} ({} tracks)",
        album.artist,
        album.name,
        tracks.len()
    );
    let Some(track) = tracks.first().cloned() else {
        bail!("the first album has no tracks");
    };
    let spec = b.stream(&track, Transcode::Original)?;
    let item = PlayItem {
        token: 1,
        track,
        spec,
    };
    play_into_sink(item, secs, EngineSettings::default())
}

/// Play a local file into the sink.
pub fn probe_file(path: &str, secs: f64) -> Result<PlayReport> {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let item = PlayItem {
        token: 1,
        track: Track {
            id: "local".into(),
            title: path.into(),
            suffix: ext.clone(),
            ..Default::default()
        },
        spec: StreamSpec {
            url: format!("file://{path}"),
            headers: vec![],
            transcoded: false,
            suffix: ext,
        },
    };
    play_into_sink(item, secs, EngineSettings::default())
}
