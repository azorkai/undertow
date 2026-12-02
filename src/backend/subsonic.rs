//! OpenSubsonic / Subsonic backend (Navidrome, Gonic, Airsonic-Advanced, ...).
//!
//! Authentication is the salted-token scheme (`t = md5(password + salt)`), so the password never
//! travels. When the server implements the OpenSubsonic `apiKeyAuthentication` extension and the
//! user supplies an API key, that is used instead and no password is stored at all.

use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use md5::{Digest, Md5};
use rand::Rng as _;
use serde_json::Value;

use super::{MusicBackend, PlayReport, non_empty};
use crate::http::{Http, Request, Response, url_with};
use crate::model::*;

pub const API_VERSION: &str = "1.16.1";
pub const CLIENT: &str = "undertow";

#[derive(Clone)]
pub enum Auth {
    Password { user: String, password: String },
    ApiKey(String),
}

/// An error answer from the server (`status: "failed"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub code: i64,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.code {
            40 | 41 => write!(f, "Wrong username or password ({})", self.message),
            44 => write!(f, "The API key was rejected ({})", self.message),
            50 => write!(
                f,
                "This account is not allowed to do that ({})",
                self.message
            ),
            70 => write!(f, "Not found on the server ({})", self.message),
            _ => write!(f, "The server said: {} (code {})", self.message, self.code),
        }
    }
}

impl std::error::Error for ApiError {}

pub struct SubsonicBackend {
    http: Arc<dyn Http>,
    base: String,
    auth: Auth,
    /// Salt reused for cover URLs, so one cover is always the same URL (the image cache is keyed
    /// by URL; a fresh salt per call made every frame a cache miss and a new download).
    cover_salt: String,
}

fn md5_hex(s: &str) -> String {
    Md5::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn random_salt() -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut rng = rand::rng();
    (0..12)
        .map(|_| CHARS[rng.random_range(0..CHARS.len())] as char)
        .collect()
}

// ---- JSON helpers: Subsonic servers differ in small ways (single object vs array, numbers
// as strings), so nothing here uses strict deserialization.

fn s(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn os(v: &Value, key: &str) -> Option<String> {
    non_empty(Some(&s(v, key)))
}

fn num(v: &Value, key: &str) -> Option<f64> {
    match v.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn u32_of(v: &Value, key: &str) -> Option<u32> {
    num(v, key).filter(|n| *n >= 0.0).map(|n| n as u32)
}

fn list<'a>(v: &'a Value, key: &str) -> Vec<&'a Value> {
    match v.get(key) {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(o @ Value::Object(_)) => vec![o],
        _ => Vec::new(),
    }
}

fn track_of(v: &Value) -> Track {
    let rg = v.get("replayGain");
    let gain = |k: &str| rg.and_then(|r| num(r, k)).map(|n| n as f32);
    Track {
        id: s(v, "id"),
        title: s(v, "title"),
        album: s(v, "album"),
        album_id: os(v, "albumId"),
        artist: s(v, "artist"),
        artist_id: os(v, "artistId"),
        album_artist: os(v, "albumArtist"),
        track_no: u32_of(v, "track"),
        disc_no: u32_of(v, "discNumber"),
        year: u32_of(v, "year"),
        duration: num(v, "duration").unwrap_or(0.0),
        cover: os(v, "coverArt"),
        suffix: s(v, "suffix").to_ascii_lowercase(),
        bit_rate: u32_of(v, "bitRate"),
        sample_rate: u32_of(v, "samplingRate"),
        bit_depth: u32_of(v, "bitDepth"),
        channels: u32_of(v, "channelCount"),
        size: num(v, "size").map(|n| n as u64),
        genre: os(v, "genre"),
        starred: v.get("starred").is_some(),
        play_count: num(v, "playCount").map(|n| n as u64),
        replay_gain: ReplayGainInfo {
            track_gain: gain("trackGain"),
            album_gain: gain("albumGain"),
            track_peak: gain("trackPeak"),
            album_peak: gain("albumPeak"),
        },
        entry_id: None,
    }
}

fn album_of(v: &Value) -> Album {
    Album {
        id: s(v, "id"),
        name: if v.get("name").is_some() {
            s(v, "name")
        } else {
            s(v, "title")
        },
        artist: s(v, "artist"),
        artist_id: os(v, "artistId"),
        year: u32_of(v, "year"),
        cover: os(v, "coverArt"),
        track_count: u32_of(v, "songCount").unwrap_or(0),
        duration: num(v, "duration").unwrap_or(0.0),
        genre: os(v, "genre"),
        starred: v.get("starred").is_some(),
        play_count: num(v, "playCount").map(|n| n as u64),
    }
}

fn artist_of(v: &Value) -> Artist {
    Artist {
        id: s(v, "id"),
        name: s(v, "name"),
        album_count: u32_of(v, "albumCount").unwrap_or(0),
        cover: os(v, "coverArt"),
        starred: v.get("starred").is_some(),
    }
}

fn playlist_of(v: &Value) -> Playlist {
    Playlist {
        id: s(v, "id"),
        name: s(v, "name"),
        owner: os(v, "owner"),
        track_count: u32_of(v, "songCount").unwrap_or(0),
        duration: num(v, "duration").unwrap_or(0.0),
        cover: os(v, "coverArt"),
        public: v.get("public").and_then(Value::as_bool).unwrap_or(false),
    }
}

/// `{"subsonic-response": {...}}` of a reply that is the standard envelope, in any status.
fn envelope(body: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(body).ok()?;
    let inner = v.get("subsonic-response")?.clone();
    inner.is_object().then_some(inner)
}

/// Used by server detection: does `body` look like a Subsonic reply? Returns what it says.
pub fn parse_ping_envelope(body: &str) -> Option<ServerInfo> {
    let e = envelope(body)?;
    // A real server always sends `status`.
    e.get("status")?;
    let product = os(&e, "type").unwrap_or_else(|| "Subsonic".into());
    Some(ServerInfo {
        kind: Some(ServerKind::Subsonic),
        product,
        version: os(&e, "serverVersion").unwrap_or_else(|| s(&e, "version")),
        open_subsonic: e
            .get("openSubsonic")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        api_key_auth: false,
        quick_connect: false,
    })
}

pub fn has_extension(body: &str, name: &str) -> bool {
    envelope(body)
        .map(|e| {
            list(&e, "openSubsonicExtensions")
                .iter()
                .any(|x| s(x, "name") == name)
        })
        .unwrap_or(false)
}

impl SubsonicBackend {
    pub fn new(http: Arc<dyn Http>, base: &str, auth: Auth) -> Self {
        Self {
            http,
            base: base.trim_end_matches('/').to_string(),
            auth,
            cover_salt: random_salt(),
        }
    }

    fn auth_params(&self) -> Vec<(String, String)> {
        self.auth_params_salted(random_salt())
    }

    fn auth_params_salted(&self, salt: String) -> Vec<(String, String)> {
        let mut p = Vec::with_capacity(6);
        match &self.auth {
            Auth::ApiKey(k) => p.push(("apiKey".into(), k.clone())),
            Auth::Password { user, password } => {
                p.push(("u".into(), user.clone()));
                p.push(("t".into(), md5_hex(&format!("{password}{salt}"))));
                p.push(("s".into(), salt));
            }
        }
        p.push(("v".into(), API_VERSION.into()));
        p.push(("c".into(), CLIENT.into()));
        p.push(("f".into(), "json".into()));
        p
    }

    fn url(&self, endpoint: &str, params: &[(&str, String)]) -> String {
        let mut all = self.auth_params();
        all.extend(params.iter().map(|(k, v)| (k.to_string(), v.clone())));
        url_with(&self.base, &format!("/rest/{endpoint}"), &all)
    }

    fn call_raw(&self, endpoint: &str, params: &[(&str, String)]) -> Result<Response> {
        self.http.send(&Request::get(self.url(endpoint, params)))
    }

    /// Call an endpoint and return the `subsonic-response` object.
    fn call(&self, endpoint: &str, params: &[(&str, String)]) -> Result<Value> {
        let resp = self.call_raw(endpoint, params)?;
        if !resp.ok() {
            bail!(
                "The server answered {} to {endpoint} (is the address right? a reverse proxy may be blocking /rest)",
                resp.status
            );
        }
        let e = envelope(&resp.body)
            .ok_or_else(|| anyhow!("The server did not answer like a Subsonic server"))?;
        match e.get("status").and_then(Value::as_str) {
            Some("ok") => Ok(e),
            _ => {
                let err = e.get("error").cloned().unwrap_or_default();
                Err(ApiError {
                    code: num(&err, "code").unwrap_or(0.0) as i64,
                    message: s(&err, "message"),
                }
                .into())
            }
        }
    }

    fn songs_of(v: &Value, key: &str) -> Vec<Track> {
        v.get(key)
            .map(|o| list(o, "song").into_iter().map(track_of).collect())
            .unwrap_or_default()
    }
}

impl MusicBackend for SubsonicBackend {
    fn kind(&self) -> ServerKind {
        ServerKind::Subsonic
    }

    fn base_url(&self) -> &str {
        &self.base
    }

    fn ping(&self) -> Result<ServerInfo> {
        let e = self.call("ping", &[])?;
        let mut info =
            parse_ping_envelope(&serde_json::json!({"subsonic-response": e}).to_string())
                .context("unexpected ping reply")?;
        if info.open_subsonic
            && let Ok(ext) = self.call_raw("getOpenSubsonicExtensions", &[])
        {
            info.api_key_auth = has_extension(&ext.body, "apiKeyAuthentication");
        }
        Ok(info)
    }

    fn albums(&self, list_kind: &AlbumList, offset: usize, count: usize) -> Result<Vec<Album>> {
        let (ty, extra) = match list_kind {
            AlbumList::Newest => ("newest", None),
            AlbumList::Frequent => ("frequent", None),
            AlbumList::Recent => ("recent", None),
            AlbumList::Random => ("random", None),
            AlbumList::AlphaByName => ("alphabeticalByName", None),
            AlbumList::Starred => ("starred", None),
            AlbumList::ByGenre(g) => ("byGenre", Some(("genre", g.clone()))),
        };
        let mut params = vec![
            ("type", ty.to_string()),
            ("size", count.min(500).to_string()),
            ("offset", offset.to_string()),
        ];
        params.extend(extra);
        let e = self.call("getAlbumList2", &params)?;
        Ok(e.get("albumList2")
            .map(|a| list(a, "album").into_iter().map(album_of).collect())
            .unwrap_or_default())
    }

    fn album(&self, id: &str) -> Result<(Album, Vec<Track>)> {
        let e = self.call("getAlbum", &[("id", id.to_string())])?;
        let a = e.get("album").context("the server sent no album")?;
        let mut album = album_of(a);
        let mut tracks: Vec<Track> = list(a, "song").into_iter().map(track_of).collect();
        // Some servers omit the album id on the songs; the album knows it.
        for t in &mut tracks {
            if t.album_id.is_none() {
                t.album_id = Some(album.id.clone());
            }
        }
        if album.track_count == 0 {
            album.track_count = tracks.len() as u32;
        }
        if album.duration == 0.0 {
            album.duration = tracks.iter().map(|t| t.duration).sum();
        }
        Ok((album, tracks))
    }

    fn artists(&self) -> Result<Vec<Artist>> {
        let e = self.call("getArtists", &[])?;
        let mut out = Vec::new();
        if let Some(a) = e.get("artists") {
            for index in list(a, "index") {
                out.extend(list(index, "artist").into_iter().map(artist_of));
            }
        }
        Ok(out)
    }

    fn artist(&self, id: &str) -> Result<(Artist, Vec<Album>)> {
        let e = self.call("getArtist", &[("id", id.to_string())])?;
        let a = e.get("artist").context("the server sent no artist")?;
        Ok((
            artist_of(a),
            list(a, "album").into_iter().map(album_of).collect(),
        ))
    }

    fn genres(&self) -> Result<Vec<Genre>> {
        let e = self.call("getGenres", &[])?;
        Ok(e.get("genres")
            .map(|g| {
                list(g, "genre")
                    .into_iter()
                    .map(|v| Genre {
                        name: s(v, "value"),
                        album_count: u32_of(v, "albumCount").unwrap_or(0),
                        track_count: u32_of(v, "songCount").unwrap_or(0),
                    })
                    .filter(|g| !g.name.is_empty())
                    .collect()
            })
            .unwrap_or_default())
    }

    fn tracks(&self, kind: &TrackList, offset: usize, count: usize) -> Result<Vec<Track>> {
        match kind {
            TrackList::All => {
                // An empty search query lists the library on Navidrome; other servers may
                // answer with nothing, which the UI reports as an empty library.
                let e = self.call(
                    "search3",
                    &[
                        ("query", String::new()),
                        ("artistCount", "0".into()),
                        ("albumCount", "0".into()),
                        ("songCount", count.to_string()),
                        ("songOffset", offset.to_string()),
                    ],
                )?;
                Ok(Self::songs_of(&e, "searchResult3"))
            }
            TrackList::Random => {
                let e = self.call("getRandomSongs", &[("size", count.min(500).to_string())])?;
                Ok(Self::songs_of(&e, "randomSongs"))
            }
            TrackList::Starred => {
                let e = self.call("getStarred2", &[])?;
                Ok(Self::songs_of(&e, "starred2")
                    .into_iter()
                    .skip(offset)
                    .take(count)
                    .collect())
            }
            TrackList::ByGenre(g) => {
                let e = self.call(
                    "getSongsByGenre",
                    &[
                        ("genre", g.clone()),
                        ("count", count.min(500).to_string()),
                        ("offset", offset.to_string()),
                    ],
                )?;
                Ok(Self::songs_of(&e, "songsByGenre"))
            }
        }
    }

    fn search(&self, query: &str) -> Result<SearchResults> {
        let e = self.call(
            "search3",
            &[
                ("query", query.to_string()),
                ("artistCount", "20".into()),
                ("albumCount", "40".into()),
                ("songCount", "60".into()),
            ],
        )?;
        let r = e.get("searchResult3");
        Ok(SearchResults {
            artists: r
                .map(|r| list(r, "artist").into_iter().map(artist_of).collect())
                .unwrap_or_default(),
            albums: r
                .map(|r| list(r, "album").into_iter().map(album_of).collect())
                .unwrap_or_default(),
            tracks: r
                .map(|r| list(r, "song").into_iter().map(track_of).collect())
                .unwrap_or_default(),
        })
    }

    fn playlists(&self) -> Result<Vec<Playlist>> {
        let e = self.call("getPlaylists", &[])?;
        Ok(e.get("playlists")
            .map(|p| list(p, "playlist").into_iter().map(playlist_of).collect())
            .unwrap_or_default())
    }

    fn playlist(&self, id: &str) -> Result<(Playlist, Vec<Track>)> {
        let e = self.call("getPlaylist", &[("id", id.to_string())])?;
        let p = e.get("playlist").context("the server sent no playlist")?;
        let tracks: Vec<Track> = list(p, "entry").into_iter().map(track_of).collect();
        let mut pl = playlist_of(p);
        if pl.track_count == 0 {
            pl.track_count = tracks.len() as u32;
        }
        Ok((pl, tracks))
    }

    fn create_playlist(&self, name: &str, track_ids: &[String]) -> Result<Playlist> {
        let mut params = vec![("name", name.to_string())];
        params.extend(track_ids.iter().map(|id| ("songId", id.clone())));
        let e = self.call("createPlaylist", &params)?;
        if let Some(p) = e.get("playlist") {
            return Ok(playlist_of(p));
        }
        // Subsonic < 1.14 answers with an empty ok: find the playlist by name.
        self.playlists()?
            .into_iter()
            .rev()
            .find(|p| p.name == name)
            .context("the playlist was created but the server did not report it")
    }

    fn edit_playlist(&self, id: &str, edit: &PlaylistEdit) -> Result<()> {
        let mut params = vec![("playlistId", id.to_string())];
        if let Some(n) = &edit.rename {
            params.push(("name", n.clone()));
        }
        params.extend(edit.add.iter().map(|t| ("songIdToAdd", t.clone())));
        params.extend(
            edit.remove
                .iter()
                .map(|i| ("songIndexToRemove", i.to_string())),
        );
        self.call("updatePlaylist", &params).map(|_| ())
    }

    fn delete_playlist(&self, id: &str) -> Result<()> {
        self.call("deletePlaylist", &[("id", id.to_string())])
            .map(|_| ())
    }

    fn favorites(&self) -> Result<Favorites> {
        let e = self.call("getStarred2", &[])?;
        let r = e.get("starred2");
        Ok(Favorites {
            artists: r
                .map(|r| list(r, "artist").into_iter().map(artist_of).collect())
                .unwrap_or_default(),
            albums: r
                .map(|r| list(r, "album").into_iter().map(album_of).collect())
                .unwrap_or_default(),
            tracks: r
                .map(|r| list(r, "song").into_iter().map(track_of).collect())
                .unwrap_or_default(),
        })
    }

    fn set_favorite(&self, kind: ItemKind, id: &str, on: bool) -> Result<()> {
        let key = match kind {
            ItemKind::Track => "id",
            ItemKind::Album => "albumId",
            ItemKind::Artist => "artistId",
        };
        self.call(if on { "star" } else { "unstar" }, &[(key, id.to_string())])
            .map(|_| ())
    }

    fn stream(&self, track: &Track, transcode: Transcode) -> Result<StreamSpec> {
        let (params, transcoded, suffix) = match transcode {
            Transcode::Original => (
                vec![("id", track.id.clone()), ("format", "raw".to_string())],
                false,
                track.suffix.clone(),
            ),
            Transcode::Opus(k) => (
                vec![
                    ("id", track.id.clone()),
                    ("format", "opus".to_string()),
                    ("maxBitRate", k.to_string()),
                    ("estimateContentLength", "true".to_string()),
                ],
                true,
                "opus".to_string(),
            ),
            Transcode::Mp3(k) => (
                vec![
                    ("id", track.id.clone()),
                    ("format", "mp3".to_string()),
                    ("maxBitRate", k.to_string()),
                    ("estimateContentLength", "true".to_string()),
                ],
                true,
                "mp3".to_string(),
            ),
        };
        Ok(StreamSpec {
            url: self.url("stream", &params),
            headers: Vec::new(),
            transcoded,
            suffix,
        })
    }

    fn cover_url(&self, cover_id: &str, size: u32) -> String {
        let mut all = self.auth_params_salted(self.cover_salt.clone());
        all.push(("id".into(), cover_id.to_string()));
        all.push(("size".into(), size.to_string()));
        url_with(&self.base, "/rest/getCoverArt", &all)
    }

    fn report(&self, track: &Track, _position: f64, what: PlayReport) -> Result<()> {
        match what {
            PlayReport::Started => self
                .call(
                    "scrobble",
                    &[("id", track.id.clone()), ("submission", "false".into())],
                )
                .map(|_| ()),
            PlayReport::Completed => {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                self.call(
                    "scrobble",
                    &[
                        ("id", track.id.clone()),
                        ("submission", "true".into()),
                        ("time", now_ms.to_string()),
                    ],
                )
                .map(|_| ())
            }
            // Subsonic has no progress or stop reports.
            PlayReport::Progress | PlayReport::Stopped => Ok(()),
        }
    }

    fn lyrics(&self, track: &Track) -> Result<Option<Lyrics>> {
        match self.call("getLyricsBySongId", &[("id", track.id.clone())]) {
            Ok(e) => {
                if let Some(l) = e.get("lyricsList").map(|l| list(l, "structuredLyrics")) {
                    // Prefer synced lyrics.
                    let best = l
                        .iter()
                        .find(|x| x.get("synced").and_then(Value::as_bool) == Some(true))
                        .or_else(|| l.first());
                    if let Some(b) = best {
                        let synced = b.get("synced").and_then(Value::as_bool) == Some(true);
                        let offset = num(b, "offset").unwrap_or(0.0) / 1000.0;
                        let lines: Vec<LyricLine> = list(b, "line")
                            .into_iter()
                            .map(|ln| LyricLine {
                                start: synced
                                    .then(|| {
                                        num(ln, "start").map(|ms| (ms / 1000.0 + offset).max(0.0))
                                    })
                                    .flatten(),
                                text: s(ln, "value"),
                            })
                            .collect();
                        if !lines.is_empty() {
                            return Ok(Some(Lyrics { synced, lines }));
                        }
                    }
                }
            }
            // Not an OpenSubsonic server, or no lyrics: try the classic call below.
            Err(e) if e.downcast_ref::<ApiError>().is_some() => {}
            Err(e) => return Err(e),
        }
        match self.call(
            "getLyrics",
            &[
                ("artist", track.artist.clone()),
                ("title", track.title.clone()),
            ],
        ) {
            Ok(e) => {
                let text = e.get("lyrics").map(|l| s(l, "value")).unwrap_or_default();
                let lines: Vec<LyricLine> = text
                    .lines()
                    .map(|l| LyricLine {
                        start: None,
                        text: l.trim_end().to_string(),
                    })
                    .collect();
                Ok((!text.trim().is_empty()).then_some(Lyrics {
                    synced: false,
                    lines,
                }))
            }
            Err(e) if e.downcast_ref::<ApiError>().is_some() => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::mock::MockHttp;

    fn backend(http: &Arc<MockHttp>, auth: Auth) -> SubsonicBackend {
        SubsonicBackend::new(http.clone(), "https://m.example.com/", auth)
    }

    fn pw() -> Auth {
        Auth::Password {
            user: "bob".into(),
            password: "sesame".into(),
        }
    }

    fn ok(inner: &str) -> String {
        format!(r#"{{"subsonic-response":{{"status":"ok","version":"1.16.1",{inner}}}}}"#)
    }

    #[test]
    fn token_auth_uses_md5_of_password_and_salt() {
        let http = Arc::new(MockHttp::new());
        http.reply(200, &ok(r#""type":"navidrome","openSubsonic":false"#));
        backend(&http, pw()).ping().unwrap();
        let r = http.last();
        assert_eq!(r.path(), "/rest/ping");
        let salt = r.query("s").unwrap();
        assert!(salt.len() >= 6);
        assert_eq!(r.query("t").unwrap(), md5_hex(&format!("sesame{salt}")));
        assert_eq!(r.query("u").unwrap(), "bob");
        assert_eq!(r.query("v").unwrap(), API_VERSION);
        assert_eq!(r.query("f").unwrap(), "json");
        // The password itself is never sent.
        assert!(!r.url.contains("sesame"));
        assert!(r.query("p").is_none());
    }

    #[test]
    fn md5_known_vector() {
        // RFC 1321 test vector.
        assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn salts_differ_between_requests() {
        let http = Arc::new(MockHttp::new());
        http.reply(200, &ok(r#""x":1"#)).reply(200, &ok(r#""x":1"#));
        let b = backend(&http, pw());
        b.ping().unwrap();
        b.ping().unwrap();
        let reqs = http.requests();
        assert_ne!(reqs[0].query("s"), reqs[1].query("s"));
    }

    #[test]
    fn api_key_auth_sends_only_the_key() {
        let http = Arc::new(MockHttp::new());
        http.reply(200, &ok(r#""openSubsonic":true"#)).reply(
            200,
            &ok(r#""openSubsonicExtensions":[{"name":"apiKeyAuthentication","versions":[1]}]"#),
        );
        let info = backend(&http, Auth::ApiKey("k-123".into())).ping().unwrap();
        let r = &http.requests()[0];
        assert_eq!(r.query("apiKey").unwrap(), "k-123");
        assert!(r.query("u").is_none() && r.query("t").is_none() && r.query("s").is_none());
        assert!(info.api_key_auth);
    }

    #[test]
    fn wrong_password_is_explained() {
        let http = Arc::new(MockHttp::new());
        http.reply(
            200,
            r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":40,"message":"Wrong username or password"}}}"#,
        );
        let e = backend(&http, pw()).ping().unwrap_err();
        assert!(
            e.to_string().starts_with("Wrong username or password"),
            "{e}"
        );
        assert_eq!(e.downcast_ref::<ApiError>().unwrap().code, 40);
    }

    #[test]
    fn html_reply_is_a_clear_error() {
        let http = Arc::new(MockHttp::new());
        http.reply(200, "<html>login</html>");
        let e = backend(&http, pw()).ping().unwrap_err().to_string();
        assert!(e.contains("did not answer like a Subsonic server"), "{e}");
        http.reply(502, "bad gateway");
        let e = backend(&http, pw()).ping().unwrap_err().to_string();
        assert!(e.contains("502"), "{e}");
    }

    #[test]
    fn album_list_and_album_detail() {
        let http = Arc::new(MockHttp::new());
        http.reply(
            200,
            &ok(r#""albumList2":{"album":[{"id":"al-1","name":"Blue","artist":"Joni","artistId":"ar-1","coverArt":"al-1","songCount":10,"duration":2400,"year":1971,"genre":"Folk","playCount":5,"starred":"2024-01-01T00:00:00Z"},{"id":"al-2","name":"Court","artist":"Joni","songCount":"9"}]}"#),
        );
        let b = backend(&http, pw());
        let albums = b.albums(&AlbumList::Newest, 20, 40).unwrap();
        assert_eq!(albums.len(), 2);
        assert_eq!(albums[0].name, "Blue");
        assert!(albums[0].starred && !albums[1].starred);
        assert_eq!(albums[1].track_count, 9);
        let r = http.last();
        assert_eq!(r.query("type").unwrap(), "newest");
        assert_eq!(r.query("offset").unwrap(), "20");
        assert_eq!(r.query("size").unwrap(), "40");

        http.reply(
            200,
            &ok(r#""album":{"id":"al-1","name":"Blue","artist":"Joni","songCount":2,"song":[{"id":"t1","title":"All I Want","track":1,"discNumber":1,"duration":211,"suffix":"FLAC","bitRate":900,"samplingRate":96000,"bitDepth":24,"channelCount":2,"replayGain":{"trackGain":-6.5,"albumGain":-7.0,"trackPeak":0.98,"albumPeak":1.0}},{"id":"t2","title":"My Old Man","track":2,"duration":"170"}]}"#),
        );
        let (album, tracks) = b.album("al-1").unwrap();
        assert_eq!(album.id, "al-1");
        assert_eq!(tracks.len(), 2);
        let t = &tracks[0];
        assert_eq!(t.suffix, "flac");
        assert_eq!(
            (t.sample_rate, t.bit_depth, t.channels),
            (Some(96000), Some(24), Some(2))
        );
        assert_eq!(t.replay_gain.track_gain, Some(-6.5));
        assert_eq!(t.replay_gain.album_peak, Some(1.0));
        assert_eq!(tracks[1].duration, 170.0);
        assert_eq!(tracks[1].album_id.as_deref(), Some("al-1"));
    }

    #[test]
    fn single_object_instead_of_array_is_accepted() {
        let http = Arc::new(MockHttp::new());
        http.reply(
            200,
            &ok(r#""albumList2":{"album":{"id":"only","name":"One"}}"#),
        );
        let a = backend(&http, pw())
            .albums(&AlbumList::Random, 0, 10)
            .unwrap();
        assert_eq!(a.len(), 1);
    }

    #[test]
    fn artists_flatten_the_index() {
        let http = Arc::new(MockHttp::new());
        http.reply(
            200,
            &ok(r#""artists":{"index":[{"name":"A","artist":[{"id":"1","name":"Abba","albumCount":3}]},{"name":"B","artist":[{"id":"2","name":"Bjork"},{"id":"3","name":"Blur"}]}]}"#),
        );
        let a = backend(&http, pw()).artists().unwrap();
        assert_eq!(
            a.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
            ["Abba", "Bjork", "Blur"]
        );
        assert_eq!(a[0].album_count, 3);
    }

    #[test]
    fn stream_urls_for_original_and_transcoded() {
        let http = Arc::new(MockHttp::new());
        let b = backend(&http, pw());
        let t = Track {
            id: "t 1".into(),
            suffix: "flac".into(),
            ..Default::default()
        };
        let o = b.stream(&t, Transcode::Original).unwrap();
        assert!(!o.transcoded);
        assert_eq!(o.suffix, "flac");
        assert_eq!(crate::http::query_param(&o.url, "id").unwrap(), "t 1");
        assert_eq!(crate::http::query_param(&o.url, "format").unwrap(), "raw");
        let x = b.stream(&t, Transcode::Opus(128)).unwrap();
        assert!(x.transcoded);
        assert_eq!(crate::http::query_param(&x.url, "format").unwrap(), "opus");
        assert_eq!(
            crate::http::query_param(&x.url, "maxBitRate").unwrap(),
            "128"
        );
    }

    #[test]
    fn scrobble_and_now_playing() {
        let http = Arc::new(MockHttp::new());
        http.reply(200, &ok(r#""x":1"#)).reply(200, &ok(r#""x":1"#));
        let b = backend(&http, pw());
        let t = Track {
            id: "t1".into(),
            ..Default::default()
        };
        b.report(&t, 0.0, PlayReport::Started).unwrap();
        b.report(&t, 200.0, PlayReport::Completed).unwrap();
        b.report(&t, 10.0, PlayReport::Progress).unwrap();
        let r = http.requests();
        assert_eq!(r.len(), 2, "progress is not sent to Subsonic");
        assert_eq!(r[0].path(), "/rest/scrobble");
        assert_eq!(r[0].query("submission").unwrap(), "false");
        assert_eq!(r[1].query("submission").unwrap(), "true");
        assert!(r[1].query("time").unwrap().parse::<u64>().unwrap() > 1_600_000_000_000);
    }

    #[test]
    fn playlist_edit_sends_repeated_params() {
        let http = Arc::new(MockHttp::new());
        http.reply(200, &ok(r#""x":1"#));
        backend(&http, pw())
            .edit_playlist(
                "p1",
                &PlaylistEdit {
                    rename: Some("New".into()),
                    add: vec!["a".into(), "b".into()],
                    remove: vec![3, 1],
                },
            )
            .unwrap();
        let url = http.last().url;
        assert_eq!(url.matches("songIdToAdd=").count(), 2);
        assert_eq!(url.matches("songIndexToRemove=").count(), 2);
        assert!(url.contains("name=New"));
    }

    #[test]
    fn created_playlist_is_found_on_old_servers() {
        let http = Arc::new(MockHttp::new());
        http.reply(200, &ok(r#""x":1"#));
        http.reply(
            200,
            &ok(r#""playlists":{"playlist":[{"id":"9","name":"Mix","songCount":2}]}"#),
        );
        let p = backend(&http, pw())
            .create_playlist("Mix", &["a".into(), "b".into()])
            .unwrap();
        assert_eq!(p.id, "9");
    }

    #[test]
    fn favorites_use_the_right_parameter() {
        let http = Arc::new(MockHttp::new());
        http.reply(200, &ok(r#""x":1"#)).reply(200, &ok(r#""x":1"#));
        let b = backend(&http, pw());
        b.set_favorite(ItemKind::Album, "al", true).unwrap();
        b.set_favorite(ItemKind::Track, "tr", false).unwrap();
        let r = http.requests();
        assert_eq!(r[0].path(), "/rest/star");
        assert_eq!(r[0].query("albumId").unwrap(), "al");
        assert_eq!(r[1].path(), "/rest/unstar");
        assert_eq!(r[1].query("id").unwrap(), "tr");
    }

    #[test]
    fn synced_lyrics_are_parsed_with_offset() {
        let http = Arc::new(MockHttp::new());
        http.reply(
            200,
            &ok(r#""lyricsList":{"structuredLyrics":[{"lang":"en","synced":false,"line":[{"value":"plain"}]},{"lang":"en","synced":true,"offset":500,"line":[{"start":1000,"value":"one"},{"start":4000,"value":"two"}]}]}"#),
        );
        let l = backend(&http, pw())
            .lyrics(&Track {
                id: "t".into(),
                ..Default::default()
            })
            .unwrap()
            .unwrap();
        assert!(l.synced);
        assert_eq!(l.lines[0].start, Some(1.5));
        assert_eq!(l.lines[1].text, "two");
    }

    #[test]
    fn lyrics_fall_back_to_the_classic_call_then_none() {
        let http = Arc::new(MockHttp::new());
        let err = r#"{"subsonic-response":{"status":"failed","error":{"code":70,"message":"x"}}}"#;
        http.reply(200, err);
        http.reply(200, &ok(r#""lyrics":{"value":"line one\nline two"}"#));
        let b = backend(&http, pw());
        let t = Track {
            id: "t".into(),
            artist: "A".into(),
            title: "T".into(),
            ..Default::default()
        };
        let l = b.lyrics(&t).unwrap().unwrap();
        assert!(!l.synced);
        assert_eq!(l.lines.len(), 2);
        http.reply(200, err).reply(200, err);
        assert!(b.lyrics(&t).unwrap().is_none());
    }

    #[test]
    fn cover_url_is_stable_so_the_image_cache_can_hit() {
        let http = Arc::new(MockHttp::new());
        let b = backend(&http, pw());
        assert_eq!(b.cover_url("al-1", 300), b.cover_url("al-1", 300));
        assert_ne!(b.url("ping", &[]), b.url("ping", &[]));
    }

    #[test]
    fn cover_url_carries_id_and_size() {
        let http = Arc::new(MockHttp::new());
        let u = backend(&http, pw()).cover_url("al-1", 300);
        assert_eq!(crate::http::query_param(&u, "id").unwrap(), "al-1");
        assert_eq!(crate::http::query_param(&u, "size").unwrap(), "300");
    }
}
