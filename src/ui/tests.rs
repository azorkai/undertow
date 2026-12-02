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
use crate::audio::decode::fixtures;
use crate::audio::engine::{PlayState, TestSink};
use crate::audio::output::NullMode;
use crate::backend::{Secret, ServerConfig};
use crate::http::{Http, Request, Response};
use crate::model::ServerKind;
use crate::secrets::MemoryStore;
use crate::store::Paths;

const ARTISTS: [(&str, &str); 3] = [
    ("ar-1", "Joni Mitchell"),
    ("ar-2", "Miles Davis"),
    ("ar-3", "Nina Simone"),
];

const ALBUMS: [(&str, &str, usize, u32, &str); 8] = [
    ("al-1", "Blue", 0, 1971, "Folk"),
    ("al-2", "Kind of Blue", 1, 1959, "Jazz"),
    ("al-3", "Court and Spark", 0, 1974, "Folk"),
    ("al-4", "Bitches Brew", 1, 1970, "Jazz"),
    ("al-5", "I Put a Spell on You", 2, 1965, "Soul"),
    ("al-6", "Hejira", 0, 1976, "Folk"),
    ("al-7", "Sketches of Spain", 1, 1960, "Jazz"),
    ("al-8", "Pastel Blues", 2, 1965, "Soul"),
];

const TRACK_NAMES: [&str; 6] = [
    "So What",
    "Freddie Freeloader",
    "Blue in Green",
    "All Blues",
    "Flamenco Sketches",
    "Blue in Green (alt)",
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
        "duration": 200 + n * 13, "suffix": "flac", "bitRate": 1000, "samplingRate": 44100,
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
                { "name": "J", "artist": [{ "id": "ar-1", "name": "Joni Mitchell", "albumCount": 3 }] },
                { "name": "M", "artist": [{ "id": "ar-2", "name": "Miles Davis", "albumCount": 3 }] },
                { "name": "N", "artist": [{ "id": "ar-3", "name": "Nina Simone", "albumCount": 2 }] }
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
                "artist": [{ "id": "ar-2", "name": "Miles Davis", "albumCount": 3 }],
                "album": [album_json(1)],
                "song": [track_json(1, 0)]
            } }),
            "getLyricsBySongId" => json!({ "lyricsList": { "structuredLyrics": [{
                "synced": true, "offset": 0, "line": [
                    { "start": 0, "value": "Mapping the streets in a quiet town" },
                    { "start": 4000, "value": "Every light is turning down" },
                    { "start": 8000, "value": "Somewhere a record spins around" }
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
    assert!(r.h.query_by_label("Kind of Blue").is_some());
    r.open(View::Artists);
    r.wait("artists", |a| a.lib.artists.ready().is_some());
    assert!(r.h.query_by_label("Nina Simone").is_some());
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
    assert!(r.h.query_by_label("So What").is_some());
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
    assert_eq!(names[2], "So What");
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
    let shot = |r: &mut Rig, name: &str| {
        for _ in 0..4 {
            r.h.step();
        }
        r.h.render()
            .unwrap()
            .save(dir.join(format!("{name}.png")))
            .unwrap();
    };
    shot(&mut r, "library");
    r.open(View::Album("al-2".into()));
    r.wait("the album", |a| a.lib.album.1.ready().is_some());
    shot(&mut r, "album");
    let tracks = r.app().lib.album.1.ready().unwrap().1.clone();
    r.app().play_tracks(tracks, 0);
    r.wait("playback", |a| {
        a.snap.state == PlayState::Playing && a.snap.position > 0.5
    });
    r.open(View::Playing);
    r.wait("lyrics", |a| a.now.lyrics.ready().is_some());
    shot(&mut r, "now-playing");
    r.open(View::Queue);
    shot(&mut r, "queue");
    r.open(View::Settings);
    shot(&mut r, "settings");
}
