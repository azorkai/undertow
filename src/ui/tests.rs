//! Offline UI tests: the whole window is driven headless against a scripted OpenSubsonic server
//! and a local TCP stream, with a software sink instead of a sound card. No window opens and no
//! device is touched. With `UNDERTOW_WRITE_SCREENS=1` the same flow writes `docs/screens/*.png`.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;
use serde_json::{Value, json};

use crate::app::{Act, App, Options, View};
use crate::audio::decode::StreamInfo;
use crate::audio::decode::fixtures;
use crate::audio::engine::{PlayState, Snapshot, TestSink};
use crate::audio::output::{NullMode, OutputFormat, Path};
use crate::backend::{Secret, ServerConfig};
use crate::http::{Http, Request, Response};
use crate::model::ServerKind;
use crate::secrets::MemoryStore;
use crate::store::Paths;

// All names are invented; the covers are generated (see `demo_art`).
const ARTISTS: [(&str, &str); 3] = [
    ("ar-1", "Ingrid Valmont"),
    ("ar-2", "Oriel Brandt Quintet"),
    ("ar-3", "Sable Okonkwo"),
];

const ALBUMS: [(&str, &str, usize, u32, &str); 8] = [
    ("al-1", "Salt Meridian", 0, 2019, "Folk"),
    ("al-2", "Harbor After Midnight", 1, 2016, "Jazz"),
    ("al-3", "Lowlight Letters", 0, 2021, "Folk"),
    ("al-4", "Copper Weather", 1, 2018, "Jazz"),
    ("al-5", "Velvet Static", 2, 2022, "Soul"),
    ("al-6", "Orchard Hours", 0, 2023, "Folk"),
    ("al-7", "Seven Doors", 1, 2020, "Jazz"),
    ("al-8", "Daylight Ledger", 2, 2024, "Soul"),
];

const TRACK_NAMES: [&str; 6] = [
    "Lantern Season",
    "Paper Harbor",
    "Slow Orbit",
    "Salt and Static",
    "Afterglow Room",
    "Low Tide Telegram",
];

fn album_json(i: usize) -> Value {
    let (id, name, ar, year, genre) = ALBUMS[i];
    json!({
        "id": id, "name": name, "artist": ARTISTS[ar].1, "artistId": ARTISTS[ar].0,
        "coverArt": id, "songCount": 6, "duration": 1800, "year": year, "genre": genre
    })
}

fn track_json(album: usize, n: usize) -> Value {
    let (id, name, ar, year, genre) = ALBUMS[album];
    json!({
        "id": format!("{id}-t{n}"), "title": TRACK_NAMES[n], "album": name, "albumId": id,
        "artist": ARTISTS[ar].1, "artistId": ARTISTS[ar].0, "track": n + 1, "discNumber": 1,
        "duration": 236 + n * 11, "suffix": "flac", "bitRate": 1000, "samplingRate": 44100,
        "bitDepth": 16, "channelCount": 2, "year": year, "genre": genre, "coverArt": id
    })
}

/// A scripted OpenSubsonic server: every endpoint the player calls, with generated data.
struct Demo {
    base: String,
}

impl Demo {
    fn envelope(inner: Value) -> Response {
        let mut obj = json!({ "status": "ok", "version": "1.16.1", "type": "navidrome", "serverVersion": "0.53.0", "openSubsonic": true });
        if let (Some(o), Some(i)) = (obj.as_object_mut(), inner.as_object()) {
            o.extend(i.clone());
        }
        Response {
            status: 200,
            body: json!({ "subsonic-response": obj }).to_string(),
        }
    }
}

impl Http for Demo {
    fn send(&self, req: &Request) -> Result<Response> {
        let path = req.path();
        let inner = match path.trim_start_matches("/rest/") {
            "ping" | "getOpenSubsonicExtensions" | "scrobble" | "star" | "unstar" => json!({
                "openSubsonicExtensions": [{ "name": "apiKeyAuthentication", "versions": [1] }]
            }),
            "getAlbumList2" => {
                let off: usize = req
                    .query("offset")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let albums: Vec<Value> = (0..ALBUMS.len()).skip(off).map(album_json).collect();
                json!({ "albumList2": { "album": albums } })
            }
            "getAlbum" => {
                let id = req.query("id").unwrap_or_default();
                let i = ALBUMS.iter().position(|a| a.0 == id).unwrap_or(0);
                let mut a = album_json(i);
                a["song"] = Value::Array((0..6).map(|n| track_json(i, n)).collect());
                json!({ "album": a })
            }
            "getArtists" => json!({ "artists": { "index": [
                { "name": "J", "artist": [{ "id": "ar-1", "name": "Ingrid Valmont", "albumCount": 3 }] },
                { "name": "M", "artist": [{ "id": "ar-2", "name": "Oriel Brandt Quintet", "albumCount": 3 }] },
                { "name": "N", "artist": [{ "id": "ar-3", "name": "Sable Okonkwo", "albumCount": 2 }] }
            ] } }),
            "getArtist" => {
                let id = req.query("id").unwrap_or_default();
                let n = ARTISTS.iter().position(|a| a.0 == id).unwrap_or(0);
                let albums: Vec<Value> = (0..ALBUMS.len())
                    .filter(|i| ALBUMS[*i].2 == n)
                    .map(album_json)
                    .collect();
                json!({ "artist": { "id": ARTISTS[n].0, "name": ARTISTS[n].1, "albumCount": albums.len(), "album": albums } })
            }
            "getGenres" => json!({ "genres": { "genre": [
                { "value": "Folk", "songCount": 18, "albumCount": 3 },
                { "value": "Jazz", "songCount": 18, "albumCount": 3 },
                { "value": "Soul", "songCount": 12, "albumCount": 2 }
            ] } }),
            "getStarred2" => {
                json!({ "starred2": { "album": [album_json(0)], "song": [track_json(1, 0)] } })
            }
            "getPlaylists" => json!({ "playlists": { "playlist": [
                { "id": "pl-1", "name": "Late night", "songCount": 4, "duration": 900, "owner": "demo" }
            ] } }),
            "getPlaylist" => json!({ "playlist": {
                "id": "pl-1", "name": "Late night", "songCount": 2, "duration": 420,
                "entry": [track_json(1, 2), track_json(0, 4)]
            } }),
            "search3" => json!({ "searchResult3": {
                "artist": [{ "id": "ar-2", "name": "Oriel Brandt Quintet", "albumCount": 3 }],
                "album": [album_json(1)],
                "song": [track_json(1, 0)]
            } }),
            "getLyricsBySongId" => json!({ "lyricsList": { "structuredLyrics": [{
                "synced": true, "offset": 0, "line": [
                    { "start": 0, "value": "Mapping the streets in a quiet town" },
                    { "start": 9000, "value": "Every light is turning down" },
                    { "start": 18000, "value": "Somewhere a record spins around" },
                    { "start": 27000, "value": "And the harbor keeps its time" },
                    { "start": 36000, "value": "Lantern season, slow and kind" },
                    { "start": 45000, "value": "Leave the window open wide" },
                    { "start": 54000, "value": "Let the salt come in with the tide" },
                    { "start": 63000, "value": "We were never going anywhere" },
                    { "start": 72000, "value": "Only here, only here" },
                    { "start": 81000, "value": "Only here" }
                ] }] } }),
            other => {
                return Ok(Response {
                    status: 404,
                    body: format!("demo server has no {other}"),
                });
            }
        };
        let _ = &self.base;
        Ok(Self::envelope(inner))
    }
}

/// Serves one FLAC file (with Range support) for every GET, on a random local port.
fn serve(flac: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let flac = Arc::new(flac);
        for conn in listener.incoming().flatten() {
            let flac = flac.clone();
            std::thread::spawn(move || handle(conn, &flac));
        }
    });
    format!("http://127.0.0.1:{port}")
}

/// The generated cover for a `getCoverArt` request line, if that is what `head` asks for.
fn cover_for(head: &str) -> Option<Vec<u8>> {
    let target = head.lines().next()?.split(' ').nth(1)?;
    if !target.contains("/getCoverArt") {
        return None;
    }
    let id = crate::http::query_param(&format!("http://x{target}"), "id")?;
    let size: u32 = crate::http::query_param(&format!("http://x{target}"), "size")
        .and_then(|s| s.parse().ok())
        .unwrap_or(256);
    let i = ALBUMS.iter().position(|a| a.0 == id)?;
    // Walk through every style, with palettes that do not repeat, so the grid shows variety.
    Some(super::demo_art::cover_png_as(
        ALBUMS[i].1,
        i as u64,
        i * 5 + 1,
        size.clamp(32, 512),
    ))
}

fn handle(mut conn: TcpStream, data: &[u8]) {
    let mut buf = [0u8; 4096];
    let Ok(n) = conn.read(&mut buf) else { return };
    let head = String::from_utf8_lossy(&buf[..n]).to_string();
    let start = head
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("range: bytes=")
                .map(str::to_string)
        })
        .and_then(|r| {
            r.trim_end_matches('-')
                .split('-')
                .next()
                .and_then(|v| v.parse::<usize>().ok())
        });
    if let Some(png) = cover_for(&head) {
        let resp = format!(
            "HTTP/1.1 200 OK
Content-Type: image/png
Content-Length: {}
Connection: close

",
            png.len()
        );
        let _ = conn.write_all(resp.as_bytes());
        let _ = conn.write_all(&png);
        return;
    }
    let (status, body, extra) = match start {
        Some(s) if s < data.len() => (
            "206 Partial Content",
            &data[s..],
            format!(
                "Content-Range: bytes {s}-{}/{}\r\n",
                data.len() - 1,
                data.len()
            ),
        ),
        _ => ("200 OK", data, String::new()),
    };
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: audio/flac\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
        body.len()
    );
    let _ = conn.write_all(resp.as_bytes());
    let _ = conn.write_all(body);
}

struct Rig {
    h: Harness<'static, Option<App>>,
    base: String,
}

impl Rig {
    fn new(size: (f32, f32)) -> Self {
        let base = serve(fixtures::flac(
            44_100,
            16,
            &fixtures::sine(44_100, 12.0, 440.0, 16),
        ));
        let dir = std::env::temp_dir().join(format!("undertow-ui-{}", crate::store::random_id(6)));
        let mut h = Harness::builder()
            .with_size(egui::vec2(size.0, size.1))
            .wgpu()
            .build_ui_state(
                |ui, app: &mut Option<App>| {
                    if let Some(app) = app {
                        crate::ui::draw(app, ui);
                    }
                },
                None,
            );
        let app = App::new(
            &h.ctx,
            Options {
                paths: Paths {
                    config_dir: dir.join("config"),
                    cache_dir: dir.join("cache"),
                },
                secrets: Arc::new(MemoryStore::default()),
                http: Arc::new(Demo { base: base.clone() }),
                test_sink: Some(TestSink {
                    mode: NullMode::Realtime,
                    device_rate: None,
                    capture: None,
                }),
                hwnd: None,
                persist: false,
            },
        );
        *h.state_mut() = Some(app);
        Self { h, base }
    }

    fn app(&mut self) -> &mut App {
        self.h.state_mut().as_mut().unwrap()
    }

    /// Step frames until `done` is true (background work needs real time).
    fn wait(&mut self, what: &str, done: impl Fn(&mut App) -> bool) {
        let t = Instant::now();
        loop {
            self.h.step();
            if done(self.app()) {
                return;
            }
            assert!(
                t.elapsed() < Duration::from_secs(20),
                "timed out waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn connect(&mut self) {
        let base = self.base.clone();
        let cfg = ServerConfig {
            id: "demo".into(),
            name: "Demo".into(),
            url: base,
            kind: ServerKind::Subsonic,
            username: "demo".into(),
            insecure_tls: false,
        };
        self.app()
            .add_server(
                cfg,
                Secret::Password {
                    password: "demo".into(),
                },
            )
            .unwrap();
        self.wait("the server to answer", |a| a.server_info.ready().is_some());
    }

    fn open(&mut self, v: View) {
        self.app().go(v);
        self.h.step();
    }
}

#[test]
fn first_run_asks_for_a_server() {
    let mut r = Rig::new((1100.0, 720.0));
    r.h.run();
    assert!(r.h.query_by_label("Add a server").is_some());
    assert!(r.h.query_by_label("Server address").is_some());
}

#[test]
fn library_lists_albums_artists_and_genres() {
    let mut r = Rig::new((1100.0, 720.0));
    r.connect();
    r.wait("albums", |a| a.lib.albums.len() == ALBUMS.len());
    assert!(r.h.query_by_label("Harbor After Midnight").is_some());
    r.open(View::Artists);
    r.wait("artists", |a| a.lib.artists.ready().is_some());
    assert!(r.h.query_by_label("Sable Okonkwo").is_some());
    r.open(View::Genres);
    r.wait("genres", |a| a.lib.genres.ready().is_some());
    assert!(r.h.query_by_label("Jazz").is_some());
}

#[test]
fn an_album_opens_and_plays_gaplessly_into_the_sink() {
    let mut r = Rig::new((1100.0, 720.0));
    r.connect();
    r.open(View::Album("al-2".into()));
    r.wait("the album", |a| a.lib.album.1.ready().is_some());
    assert!(r.h.query_by_label("Lantern Season").is_some());
    let tracks = r.app().lib.album.1.ready().unwrap().1.clone();
    r.app().play_tracks(tracks, 0);
    r.wait("playback", |a| {
        a.snap.state == PlayState::Playing && a.snap.position > 0.3
    });
    assert_eq!(r.app().queue.len(), 6);
    r.open(View::Playing);
    r.wait("lyrics", |a| a.now.lyrics.ready().is_some());
    assert!(r.h.query_by_label("SIGNAL PATH").is_some());
    assert!(
        r.h.query_by_label("Mapping the streets in a quiet town")
            .is_some()
    );
}

#[test]
fn the_queue_can_be_reordered_and_trimmed() {
    let mut r = Rig::new((1100.0, 720.0));
    r.connect();
    r.open(View::Album("al-2".into()));
    r.wait("the album", |a| a.lib.album.1.ready().is_some());
    let tracks = r.app().lib.album.1.ready().unwrap().1.clone();
    r.app().queue.set(tracks, Some(0));
    r.app().apply(Act::MoveQueue(0, 2));
    r.app().apply(Act::RemoveQueue(4));
    let names: Vec<String> = r
        .app()
        .queue
        .tracks()
        .iter()
        .map(|t| t.title.clone())
        .collect();
    assert_eq!(names.len(), 5);
    assert_eq!(names[2], "Lantern Season");
    r.open(View::Queue);
    assert!(r.h.query_by_label("Clear queue").is_some());
}

#[test]
fn settings_page_shows_audio_options() {
    let mut r = Rig::new((1100.0, 720.0));
    r.connect();
    r.open(View::Settings);
    assert!(r.h.query_by_label("Gapless playback").is_some());
    assert!(r.h.query_by_label("ReplayGain").is_some());
}

/// A fixed, good-looking moment for the screenshots: 24/96 FLAC over WASAPI exclusive, 41 s in.
fn showcase(s: &mut Snapshot) {
    s.state = PlayState::Playing;
    s.position = 41.0;
    s.duration = 236.0;
    s.seekable = true;
    s.bit_perfect = true;
    s.gain_db = None;
    s.info = Some(StreamInfo {
        sample_rate: 96_000,
        channels: 2,
        bits: Some(24),
        codec: "flac".into(),
        lossless: true,
        duration: Some(236.0),
    });
    s.output = Some(OutputFormat {
        rate: 96_000,
        channels: 2,
        device_bits: 24,
        float: false,
        path: Path::Exclusive,
        device_name: "Topping D90 (WASAPI exclusive)".into(),
    });
}

#[test]
fn covers_load_from_the_server_and_reach_the_screen() {
    let mut r = Rig::new((1100.0, 720.0));
    r.connect();
    r.wait("albums", |a| a.lib.albums.len() == ALBUMS.len());
    r.wait("covers", |a| a.images.loaded() >= ALBUMS.len());
    r.h.step();
    let shot = r.h.render().unwrap();
    // A placeholder card is a flat graphite square; a cover has plenty of distinct colours.
    let mut colours = std::collections::HashSet::new();
    for p in shot.pixels() {
        colours.insert(p.0);
    }
    assert!(
        colours.len() > 2_000,
        "only {} colours drawn",
        colours.len()
    );
}

/// Writes `docs/screens/*.png` from the scripted demo library.
#[test]
fn screens() {
    let Some(out) = std::env::var_os("UNDERTOW_WRITE_SCREENS") else {
        return;
    };
    let dir = if out == "1" {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/screens")
    } else {
        std::path::PathBuf::from(out)
    };
    std::fs::create_dir_all(&dir).unwrap();
    let mut r = Rig::new((1280.0, 800.0));
    r.connect();
    r.wait("albums", |a| a.lib.albums.len() == ALBUMS.len());
    r.open(View::Album("al-2".into()));
    r.wait("the album", |a| a.lib.album.1.ready().is_some());
    let tracks = r.app().lib.album.1.ready().unwrap().1.clone();
    r.app().play_tracks(tracks, 0);
    r.wait("playback", |a| {
        a.snap.state == PlayState::Playing && a.snap.position > 0.5
    });
    // Hold the engine and show a fixed moment instead of a few hundred milliseconds in.
    r.app().apply(Act::TogglePause);
    r.app().snap_patch = Some(showcase);
    r.open(View::Playing);
    r.wait("lyrics", |a| a.now.lyrics.ready().is_some());
    let shot = |r: &mut Rig, name: &str| {
        for _ in 0..3 {
            r.h.step();
        }
        r.wait("covers", |a| a.images.pending() == 0);
        for _ in 0..3 {
            r.h.step();
        }
        r.h.render()
            .unwrap()
            .save(dir.join(format!("{name}.png")))
            .unwrap();
    };
    r.open(View::Albums);
    shot(&mut r, "library");
    r.open(View::Album("al-2".into()));
    r.wait("the album", |a| a.lib.album.1.ready().is_some());
    shot(&mut r, "album");
    r.open(View::Playing);
    shot(&mut r, "now-playing");
    r.open(View::Queue);
    shot(&mut r, "queue");
    r.open(View::Settings);
    shot(&mut r, "settings");
}
