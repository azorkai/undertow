//! Jellyfin backend (music libraries).
//!
//! Auth is the `Authorization: MediaBrowser ...` header. The access token travels in that header
//! only, never in URLs, so URLs can be logged and cached safely. Cover art is public in Jellyfin.

use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::{Value, json};

use super::{MusicBackend, PlayReport, Secret, non_empty};
use crate::http::{Http, Request, Response, url_with};
use crate::model::*;

pub const CLIENT: &str = "undertow";
const TICKS: f64 = 10_000_000.0;

/// An error answer from Jellyfin, with the status code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            401 => write!(f, "Not signed in or the session expired. Sign in again"),
            403 => write!(f, "This account is not allowed to do that"),
            404 => write!(f, "Not found on the server"),
            s => write!(f, "The server answered HTTP {s}{}", suffix(&self.message)),
        }
    }
}

fn suffix(m: &str) -> String {
    if m.is_empty() {
        String::new()
    } else {
        format!(": {m}")
    }
}

impl std::error::Error for ApiError {}

fn auth_header(device_id: &str, token: Option<&str>) -> String {
    let mut h = format!(
        "MediaBrowser Client=\"{CLIENT}\", Device=\"{CLIENT}\", DeviceId=\"{device_id}\", Version=\"{}\"",
        env!("CARGO_PKG_VERSION")
    );
    if let Some(t) = token {
        h.push_str(&format!(", Token=\"{t}\""));
    }
    h
}

fn check(resp: Response) -> Result<Response> {
    if resp.ok() {
        return Ok(resp);
    }
    let message = serde_json::from_str::<Value>(&resp.body)
        .ok()
        .and_then(|v| {
            v.get("Message")
                .or_else(|| v.get("title"))
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_default();
    Err(ApiError {
        status: resp.status,
        message,
    }
    .into())
}

/// Used by server detection: `GET /System/Info/Public`.
pub fn parse_public_info(body: &str) -> Option<ServerInfo> {
    let v: Value = serde_json::from_str(body).ok()?;
    let product = v.get("ProductName").and_then(Value::as_str);
    let is_jf = product.is_some_and(|p| p.to_ascii_lowercase().contains("jellyfin"))
        || (v.get("ServerName").is_some() && v.get("Version").is_some() && v.get("Id").is_some());
    if !is_jf {
        return None;
    }
    Some(ServerInfo {
        kind: Some(ServerKind::Jellyfin),
        product: product.unwrap_or("Jellyfin").to_string(),
        version: v
            .get("Version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        open_subsonic: false,
        api_key_auth: false,
        quick_connect: false,
    })
}

/// Sign in with a user name and password.
pub fn authenticate(
    http: &dyn Http,
    base: &str,
    device_id: &str,
    user: &str,
    password: &str,
) -> Result<Secret> {
    let req = Request::post_json(
        format!("{}/Users/AuthenticateByName", base.trim_end_matches('/')),
        &json!({"Username": user, "Pw": password}),
    )
    .header("Authorization", auth_header(device_id, None));
    let resp = http.send(&req)?;
    if resp.status == 401 || resp.status == 400 {
        bail!("Wrong user name or password");
    }
    token_from(check(resp)?)
}

fn token_from(resp: Response) -> Result<Secret> {
    let v: Value = resp.json()?;
    let token = v
        .get("AccessToken")
        .and_then(Value::as_str)
        .context("the server sent no access token")?;
    let user_id = v
        .pointer("/User/Id")
        .and_then(Value::as_str)
        .context("the server sent no user id")?;
    Ok(Secret::Token {
        token: token.to_string(),
        user_id: user_id.to_string(),
    })
}

/// Is Quick Connect switched on for this server?
pub fn quick_connect_enabled(http: &dyn Http, base: &str) -> bool {
    http.send(&Request::get(format!(
        "{}/QuickConnect/Enabled",
        base.trim_end_matches('/')
    )))
    .ok()
    .filter(Response::ok)
    .map(|r| r.body.trim().eq_ignore_ascii_case("true"))
    .unwrap_or(false)
}

/// Start a Quick Connect request: the user types `code` in another signed-in Jellyfin app.
pub struct QuickConnect {
    pub secret: String,
    pub code: String,
}

pub fn quick_connect_start(http: &dyn Http, base: &str, device_id: &str) -> Result<QuickConnect> {
    let req = Request::post(format!(
        "{}/QuickConnect/Initiate",
        base.trim_end_matches('/')
    ))
    .header("Authorization", auth_header(device_id, None));
    let v: Value = check(http.send(&req)?)?.json()?;
    Ok(QuickConnect {
        secret: v
            .get("Secret")
            .and_then(Value::as_str)
            .context("no secret in the Quick Connect reply")?
            .to_string(),
        code: v
            .get("Code")
            .and_then(Value::as_str)
            .context("no code in the Quick Connect reply")?
            .to_string(),
    })
}

/// `Ok(Some(secret))` once the user approved the code, `Ok(None)` while waiting.
pub fn quick_connect_poll(
    http: &dyn Http,
    base: &str,
    device_id: &str,
    qc: &QuickConnect,
) -> Result<Option<Secret>> {
    let base = base.trim_end_matches('/');
    let url = url_with(
        base,
        "/QuickConnect/Connect",
        &[("secret".into(), qc.secret.clone())],
    );
    let v: Value = check(http.send(&Request::get(url))?)?.json()?;
    if v.get("Authenticated").and_then(Value::as_bool) != Some(true) {
        return Ok(None);
    }
    let req = Request::post_json(
        format!("{base}/Users/AuthenticateWithQuickConnect"),
        &json!({"Secret": qc.secret}),
    )
    .header("Authorization", auth_header(device_id, None));
    token_from(check(http.send(&req)?)?).map(Some)
}

pub struct JellyfinBackend {
    http: Arc<dyn Http>,
    base: String,
    device_id: String,
    token: String,
    user_id: String,
}

fn s(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn os(v: &Value, key: &str) -> Option<String> {
    non_empty(v.get(key).and_then(Value::as_str))
}

fn u32_of(v: &Value, key: &str) -> Option<u32> {
    v.get(key).and_then(Value::as_u64).map(|n| n as u32)
}

fn items(v: &Value) -> Vec<&Value> {
    v.get("Items")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

fn ticks_to_secs(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.0) / TICKS
}

fn is_favorite(v: &Value) -> bool {
    v.pointer("/UserData/IsFavorite")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn cover_of(v: &Value) -> Option<String> {
    let id = v.get("Id").and_then(Value::as_str)?;
    if v.pointer("/ImageTags/Primary").is_some() {
        return Some(id.to_string());
    }
    if v.get("AlbumPrimaryImageTag").is_some()
        && let Some(a) = v.get("AlbumId").and_then(Value::as_str)
    {
        return Some(a.to_string());
    }
    // A track without art of its own shows its album's cover (the server falls back, too).
    v.get("AlbumId").and_then(Value::as_str).map(String::from)
}

fn track_of(v: &Value) -> Track {
    let source = v
        .get("MediaSources")
        .and_then(Value::as_array)
        .and_then(|a| a.first());
    let audio = source
        .and_then(|m| m.get("MediaStreams"))
        .and_then(Value::as_array)
        .and_then(|a| {
            a.iter()
                .find(|st| st.get("Type").and_then(Value::as_str) == Some("Audio"))
        });
    let gain = v
        .get("NormalizationGain")
        .and_then(Value::as_f64)
        .map(|g| g as f32);
    let artist = v
        .get("Artists")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|s| !s.is_empty())
        .or_else(|| os(v, "AlbumArtist"))
        .unwrap_or_default();
    Track {
        id: s(v, "Id"),
        title: s(v, "Name"),
        album: s(v, "Album"),
        album_id: os(v, "AlbumId"),
        artist,
        artist_id: v
            .pointer("/ArtistItems/0/Id")
            .and_then(Value::as_str)
            .map(String::from),
        album_artist: os(v, "AlbumArtist"),
        track_no: u32_of(v, "IndexNumber"),
        disc_no: u32_of(v, "ParentIndexNumber"),
        year: u32_of(v, "ProductionYear"),
        duration: ticks_to_secs(v, "RunTimeTicks"),
        cover: cover_of(v),
        suffix: os(v, "Container")
            .or_else(|| source.and_then(|m| os(m, "Container")))
            .unwrap_or_default()
            .to_ascii_lowercase(),
        bit_rate: audio
            .and_then(|a| u32_of(a, "BitRate"))
            .or_else(|| source.and_then(|m| u32_of(m, "Bitrate")))
            .map(|b| b / 1000),
        sample_rate: audio.and_then(|a| u32_of(a, "SampleRate")),
        bit_depth: audio.and_then(|a| u32_of(a, "BitDepth")),
        channels: audio.and_then(|a| u32_of(a, "Channels")),
        size: source.and_then(|m| m.get("Size")).and_then(Value::as_u64),
        genre: v
            .pointer("/Genres/0")
            .and_then(Value::as_str)
            .map(String::from),
        starred: is_favorite(v),
        play_count: v.pointer("/UserData/PlayCount").and_then(Value::as_u64),
        // Jellyfin stores one normalisation gain per track (and per album on the album item).
        replay_gain: ReplayGainInfo {
            track_gain: gain,
            album_gain: gain,
            track_peak: None,
            album_peak: None,
        },
        entry_id: os(v, "PlaylistItemId"),
    }
}

fn album_of(v: &Value) -> Album {
    Album {
        id: s(v, "Id"),
        name: s(v, "Name"),
        artist: os(v, "AlbumArtist")
            .or_else(|| {
                v.pointer("/Artists/0")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
            .unwrap_or_default(),
        artist_id: v
            .pointer("/AlbumArtists/0/Id")
            .and_then(Value::as_str)
            .map(String::from),
        year: u32_of(v, "ProductionYear"),
        cover: v.pointer("/ImageTags/Primary").map(|_| s(v, "Id")),
        track_count: u32_of(v, "ChildCount").unwrap_or(0),
        duration: ticks_to_secs(v, "RunTimeTicks"),
        genre: v
            .pointer("/Genres/0")
            .and_then(Value::as_str)
            .map(String::from),
        starred: is_favorite(v),
        play_count: v.pointer("/UserData/PlayCount").and_then(Value::as_u64),
    }
}

fn artist_of(v: &Value) -> Artist {
    Artist {
        id: s(v, "Id"),
        name: s(v, "Name"),
        album_count: u32_of(v, "AlbumCount").unwrap_or(0),
        cover: v.pointer("/ImageTags/Primary").map(|_| s(v, "Id")),
        starred: is_favorite(v),
    }
}

fn playlist_of(v: &Value) -> Playlist {
    Playlist {
        id: s(v, "Id"),
        name: s(v, "Name"),
        owner: None,
        track_count: u32_of(v, "ChildCount").unwrap_or(0),
        duration: ticks_to_secs(v, "RunTimeTicks"),
        cover: v.pointer("/ImageTags/Primary").map(|_| s(v, "Id")),
        public: false,
    }
}

impl JellyfinBackend {
    pub fn new(
        http: Arc<dyn Http>,
        base: &str,
        device_id: &str,
        token: String,
        user_id: String,
    ) -> Self {
        Self {
            http,
            base: base.trim_end_matches('/').to_string(),
            device_id: device_id.to_string(),
            token,
            user_id,
        }
    }

    fn headers(&self) -> Vec<(String, String)> {
        vec![(
            "Authorization".into(),
            auth_header(&self.device_id, Some(&self.token)),
        )]
    }

    fn url(&self, path: &str, params: &[(&str, String)]) -> String {
        let p: Vec<(String, String)> = params
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect();
        url_with(&self.base, path, &p)
    }

    fn send(&self, mut req: Request) -> Result<Response> {
        for (k, v) in self.headers() {
            req = req.header(&k, v);
        }
        check(self.http.send(&req)?)
    }

    fn get(&self, path: &str, params: &[(&str, String)]) -> Result<Value> {
        self.send(Request::get(self.url(path, params)))?.json()
    }

    /// `Items` query with the user id and `Recursive=true` filled in.
    fn query(&self, params: &[(&str, String)]) -> Result<Value> {
        let mut all = vec![
            ("userId", self.user_id.clone()),
            ("Recursive", "true".to_string()),
        ];
        all.extend(params.iter().map(|(k, v)| (*k, v.clone())));
        self.get("/Items", &all)
    }

    fn albums_from_items(&self, ids: &[String]) -> Result<Vec<Album>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let v = self.query(&[
            ("Ids", ids.join(",")),
            ("IncludeItemTypes", "MusicAlbum".into()),
            ("Fields", "Genres,ChildCount".into()),
        ])?;
        let mut found: Vec<Album> = items(&v).into_iter().map(album_of).collect();
        // Keep the order of `ids`.
        found.sort_by_key(|a| ids.iter().position(|i| *i == a.id).unwrap_or(usize::MAX));
        Ok(found)
    }

    /// Albums ordered by how their tracks were played (Jellyfin has no album play counts).
    fn albums_by_track_activity(
        &self,
        sort_by: &str,
        offset: usize,
        count: usize,
    ) -> Result<Vec<Album>> {
        let v = self.query(&[
            ("IncludeItemTypes", "Audio".into()),
            ("SortBy", sort_by.into()),
            ("SortOrder", "Descending".into()),
            ("Filters", "IsPlayed".into()),
            ("StartIndex", offset.to_string()),
            ("Limit", (count * 4).max(40).to_string()),
        ])?;
        let mut ids: Vec<String> = Vec::new();
        for it in items(&v) {
            if let Some(a) = it.get("AlbumId").and_then(Value::as_str)
                && !ids.iter().any(|i| i == a)
            {
                ids.push(a.to_string());
            }
        }
        ids.truncate(count);
        self.albums_from_items(&ids)
    }

    fn page(&self, offset: usize, count: usize) -> Vec<(&'static str, String)> {
        vec![
            ("StartIndex", offset.to_string()),
            ("Limit", count.to_string()),
        ]
    }

    fn tracks_query(&self, extra: &[(&str, String)]) -> Result<Vec<Track>> {
        let mut p = vec![
            ("IncludeItemTypes", "Audio".to_string()),
            ("Fields", "MediaSources,Genres".to_string()),
        ];
        p.extend(extra.iter().map(|(k, v)| (*k, v.clone())));
        let v = self.query(&p)?;
        Ok(items(&v).into_iter().map(track_of).collect())
    }
}

impl MusicBackend for JellyfinBackend {
    fn kind(&self) -> ServerKind {
        ServerKind::Jellyfin
    }

    fn base_url(&self) -> &str {
        &self.base
    }

    fn ping(&self) -> Result<ServerInfo> {
        // The public info answers without auth; `/Users/{id}` proves the token works.
        let public = self
            .http
            .send(&Request::get(format!("{}/System/Info/Public", self.base)))?;
        let mut info =
            parse_public_info(&public.body).context("this does not look like a Jellyfin server")?;
        self.send(Request::get(format!(
            "{}/Users/{}",
            self.base, self.user_id
        )))?;
        info.quick_connect = quick_connect_enabled(self.http.as_ref(), &self.base);
        Ok(info)
    }

    fn albums(&self, list: &AlbumList, offset: usize, count: usize) -> Result<Vec<Album>> {
        let mut p: Vec<(&str, String)> = vec![
            ("IncludeItemTypes", "MusicAlbum".into()),
            ("Fields", "Genres,ChildCount".into()),
        ];
        match list {
            AlbumList::Frequent => {
                return self.albums_by_track_activity("PlayCount", offset, count);
            }
            AlbumList::Recent => return self.albums_by_track_activity("DatePlayed", offset, count),
            AlbumList::Newest => {
                p.push(("SortBy", "DateCreated".into()));
                p.push(("SortOrder", "Descending".into()));
            }
            AlbumList::Random => p.push(("SortBy", "Random".into())),
            AlbumList::AlphaByName => p.push(("SortBy", "SortName".into())),
            AlbumList::Starred => {
                p.push(("Filters", "IsFavorite".into()));
                p.push(("SortBy", "SortName".into()));
            }
            AlbumList::ByGenre(g) => {
                p.push(("Genres", g.clone()));
                p.push(("SortBy", "SortName".into()));
            }
        }
        p.extend(self.page(offset, count));
        let v = self.query(&p)?;
        Ok(items(&v).into_iter().map(album_of).collect())
    }

    fn album(&self, id: &str) -> Result<(Album, Vec<Track>)> {
        let item = self.get(
            &format!("/Items/{id}"),
            &[
                ("userId", self.user_id.clone()),
                ("Fields", "Genres,ChildCount".into()),
            ],
        )?;
        let mut album = album_of(&item);
        let tracks = self.tracks_query(&[
            ("ParentId", id.to_string()),
            ("SortBy", "ParentIndexNumber,IndexNumber,SortName".into()),
        ])?;
        if album.track_count == 0 {
            album.track_count = tracks.len() as u32;
        }
        if album.duration == 0.0 {
            album.duration = tracks.iter().map(|t| t.duration).sum();
        }
        Ok((album, tracks))
    }

    fn artists(&self) -> Result<Vec<Artist>> {
        let v = self.get(
            "/Artists/AlbumArtists",
            &[
                ("userId", self.user_id.clone()),
                ("SortBy", "SortName".into()),
                ("Fields", "ChildCount".into()),
            ],
        )?;
        Ok(items(&v).into_iter().map(artist_of).collect())
    }

    fn artist(&self, id: &str) -> Result<(Artist, Vec<Album>)> {
        let item = self.get(&format!("/Items/{id}"), &[("userId", self.user_id.clone())])?;
        let v = self.query(&[
            ("IncludeItemTypes", "MusicAlbum".into()),
            ("ArtistIds", id.to_string()),
            ("Fields", "Genres,ChildCount".into()),
            ("SortBy", "ProductionYear,SortName".into()),
            ("SortOrder", "Descending".into()),
        ])?;
        let albums: Vec<Album> = items(&v).into_iter().map(album_of).collect();
        let mut artist = artist_of(&item);
        artist.album_count = albums.len() as u32;
        Ok((artist, albums))
    }

    fn genres(&self) -> Result<Vec<Genre>> {
        let v = self.get(
            "/MusicGenres",
            &[
                ("userId", self.user_id.clone()),
                ("SortBy", "SortName".into()),
            ],
        )?;
        Ok(items(&v)
            .into_iter()
            .map(|g| Genre {
                name: s(g, "Name"),
                album_count: 0,
                track_count: 0,
            })
            .filter(|g| !g.name.is_empty())
            .collect())
    }

    fn tracks(&self, kind: &TrackList, offset: usize, count: usize) -> Result<Vec<Track>> {
        let mut p: Vec<(&str, String)> = Vec::new();
        match kind {
            TrackList::All => p.push(("SortBy", "SortName".into())),
            TrackList::Random => p.push(("SortBy", "Random".into())),
            TrackList::Starred => {
                p.push(("Filters", "IsFavorite".into()));
                p.push(("SortBy", "SortName".into()));
            }
            TrackList::ByGenre(g) => {
                p.push(("Genres", g.clone()));
                p.push(("SortBy", "SortName".into()));
            }
        }
        p.extend(self.page(offset, count));
        self.tracks_query(&p)
    }

    fn search(&self, query: &str) -> Result<SearchResults> {
        let find = |types: &str, limit: usize| {
            self.query(&[
                ("SearchTerm", query.to_string()),
                ("IncludeItemTypes", types.to_string()),
                ("Limit", limit.to_string()),
                ("Fields", "MediaSources,Genres,ChildCount".into()),
            ])
        };
        let tracks = find("Audio", 60)?;
        let albums = find("MusicAlbum", 40)?;
        let artists = self.get(
            "/Artists",
            &[
                ("userId", self.user_id.clone()),
                ("SearchTerm", query.to_string()),
                ("Limit", "20".into()),
            ],
        )?;
        Ok(SearchResults {
            artists: items(&artists).into_iter().map(artist_of).collect(),
            albums: items(&albums).into_iter().map(album_of).collect(),
            tracks: items(&tracks).into_iter().map(track_of).collect(),
        })
    }

    fn playlists(&self) -> Result<Vec<Playlist>> {
        let v = self.query(&[
            ("IncludeItemTypes", "Playlist".into()),
            ("Fields", "ChildCount".into()),
            ("SortBy", "SortName".into()),
        ])?;
        Ok(items(&v).into_iter().map(playlist_of).collect())
    }

    fn playlist(&self, id: &str) -> Result<(Playlist, Vec<Track>)> {
        let item = self.get(&format!("/Items/{id}"), &[("userId", self.user_id.clone())])?;
        let v = self.get(
            &format!("/Playlists/{id}/Items"),
            &[
                ("userId", self.user_id.clone()),
                ("Fields", "MediaSources,Genres".into()),
            ],
        )?;
        let tracks: Vec<Track> = items(&v).into_iter().map(track_of).collect();
        let mut pl = playlist_of(&item);
        pl.track_count = tracks.len() as u32;
        if pl.duration == 0.0 {
            pl.duration = tracks.iter().map(|t| t.duration).sum();
        }
        Ok((pl, tracks))
    }

    fn create_playlist(&self, name: &str, track_ids: &[String]) -> Result<Playlist> {
        let req = Request::post_json(
            self.url("/Playlists", &[]),
            &json!({
                "Name": name,
                "Ids": track_ids,
                "UserId": self.user_id,
                "MediaType": "Audio",
            }),
        );
        let v: Value = self.send(req)?.json()?;
        let id = v
            .get("Id")
            .and_then(Value::as_str)
            .context("the server did not return the new playlist's id")?;
        Ok(Playlist {
            id: id.to_string(),
            name: name.to_string(),
            track_count: track_ids.len() as u32,
            ..Default::default()
        })
    }

    fn edit_playlist(&self, id: &str, edit: &PlaylistEdit) -> Result<()> {
        if !edit.remove.is_empty() {
            let (_, tracks) = self.playlist(id)?;
            let entries: Vec<String> = edit
                .remove
                .iter()
                .filter_map(|i| tracks.get(*i).and_then(|t| t.entry_id.clone()))
                .collect();
            if entries.len() != edit.remove.len() {
                bail!("the playlist changed on the server; reload it and try again");
            }
            self.send(Request::delete(self.url(
                &format!("/Playlists/{id}/Items"),
                &[("entryIds", entries.join(","))],
            )))?;
        }
        if !edit.add.is_empty() {
            self.send(Request::post(self.url(
                &format!("/Playlists/{id}/Items"),
                &[
                    ("ids", edit.add.join(",")),
                    ("userId", self.user_id.clone()),
                ],
            )))?;
        }
        if let Some(name) = &edit.rename {
            self.send(Request::post_json(
                self.url(&format!("/Playlists/{id}"), &[]),
                &json!({"Name": name}),
            ))?;
        }
        Ok(())
    }

    fn delete_playlist(&self, id: &str) -> Result<()> {
        self.send(Request::delete(self.url(&format!("/Items/{id}"), &[])))
            .map(|_| ())
    }

    fn favorites(&self) -> Result<Favorites> {
        let find = |types: &str| {
            self.query(&[
                ("IncludeItemTypes", types.to_string()),
                ("Filters", "IsFavorite".into()),
                ("SortBy", "SortName".into()),
                ("Fields", "MediaSources,Genres,ChildCount".into()),
            ])
        };
        let tracks = find("Audio")?;
        let albums = find("MusicAlbum")?;
        let artists = self.get(
            "/Artists",
            &[
                ("userId", self.user_id.clone()),
                ("Filters", "IsFavorite".into()),
            ],
        )?;
        Ok(Favorites {
            artists: items(&artists).into_iter().map(artist_of).collect(),
            albums: items(&albums).into_iter().map(album_of).collect(),
            tracks: items(&tracks).into_iter().map(track_of).collect(),
        })
    }

    fn set_favorite(&self, _kind: ItemKind, id: &str, on: bool) -> Result<()> {
        let url = self.url(
            &format!("/UserFavoriteItems/{id}"),
            &[("userId", self.user_id.clone())],
        );
        let req = if on {
            Request::post(url)
        } else {
            Request::delete(url)
        };
        self.send(req).map(|_| ())
    }

    fn stream(&self, track: &Track, transcode: Transcode) -> Result<StreamSpec> {
        let id = &track.id;
        let (params, transcoded, suffix): (Vec<(&str, String)>, bool, String) = match transcode {
            Transcode::Original => (
                vec![
                    ("static", "true".into()),
                    ("DeviceId", self.device_id.clone()),
                ],
                false,
                track.suffix.clone(),
            ),
            Transcode::Opus(k) => (
                vec![
                    ("Container", "opus".into()),
                    ("AudioCodec", "opus".into()),
                    ("AudioBitRate", (k * 1000).to_string()),
                    ("DeviceId", self.device_id.clone()),
                ],
                true,
                "opus".into(),
            ),
            Transcode::Mp3(k) => (
                vec![
                    ("Container", "mp3".into()),
                    ("AudioCodec", "mp3".into()),
                    ("AudioBitRate", (k * 1000).to_string()),
                    ("DeviceId", self.device_id.clone()),
                ],
                true,
                "mp3".into(),
            ),
        };
        Ok(StreamSpec {
            url: self.url(&format!("/Audio/{id}/stream"), &params),
            headers: self.headers(),
            transcoded,
            suffix,
        })
    }

    fn cover_url(&self, cover_id: &str, size: u32) -> String {
        self.url(
            &format!("/Items/{cover_id}/Images/Primary"),
            &[
                ("fillWidth", size.to_string()),
                ("fillHeight", size.to_string()),
                ("quality", "90".into()),
            ],
        )
    }

    fn report(&self, track: &Track, position: f64, what: PlayReport) -> Result<()> {
        let ticks = (position.max(0.0) * TICKS) as i64;
        let (path, body) = match what {
            PlayReport::Started => (
                "/Sessions/Playing",
                json!({"ItemId": track.id, "PositionTicks": ticks, "CanSeek": true, "IsPaused": false, "PlayMethod": "DirectPlay"}),
            ),
            PlayReport::Progress => (
                "/Sessions/Playing/Progress",
                json!({"ItemId": track.id, "PositionTicks": ticks, "CanSeek": true, "IsPaused": false, "PlayMethod": "DirectPlay"}),
            ),
            // "Stopped" past the played threshold marks the item as played and counts it.
            PlayReport::Completed => (
                "/Sessions/Playing/Stopped",
                json!({"ItemId": track.id, "PositionTicks": ticks.max((track.duration * TICKS) as i64)}),
            ),
            PlayReport::Stopped => (
                "/Sessions/Playing/Stopped",
                json!({"ItemId": track.id, "PositionTicks": ticks}),
            ),
        };
        self.send(Request::post_json(self.url(path, &[]), &body))
            .map(|_| ())
    }

    fn lyrics(&self, track: &Track) -> Result<Option<Lyrics>> {
        let resp = self
            .http
            .send(&{
                let mut r = Request::get(self.url(&format!("/Audio/{}/Lyrics", track.id), &[]));
                for (k, v) in self.headers() {
                    r = r.header(&k, v);
                }
                r
            })
            .map_err(|e| anyhow!("{e}"))?;
        if resp.status == 404 {
            return Ok(None);
        }
        let v: Value = check(resp)?.json()?;
        let lines: Vec<&Value> = v
            .get("Lyrics")
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        let synced = lines.iter().any(|l| l.get("Start").is_some());
        let out: Vec<LyricLine> = lines
            .into_iter()
            .map(|l| LyricLine {
                start: synced
                    .then(|| l.get("Start").and_then(Value::as_f64).map(|t| t / TICKS))
                    .flatten(),
                text: s(l, "Text"),
            })
            .collect();
        Ok((!out.is_empty()).then_some(Lyrics { synced, lines: out }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::mock::MockHttp;

    fn backend(http: &Arc<MockHttp>) -> JellyfinBackend {
        JellyfinBackend::new(
            http.clone(),
            "https://jf.example.com/",
            "dev-1",
            "tok-secret".into(),
            "user-1".into(),
        )
    }

    const TRACK: &str = r#"{"Name":"Bend","Id":"t1","Container":"flac","RunTimeTicks":2675461220,"IndexNumber":1,"ParentIndexNumber":1,"ProductionYear":2006,"Album":"Funk","AlbumId":"al1","AlbumPrimaryImageTag":"x","AlbumArtist":"Binaerpilot","Artists":["Binaerpilot","Guest"],"ArtistItems":[{"Name":"Binaerpilot","Id":"ar1"}],"Genres":["Electronic"],"ImageTags":{},"NormalizationGain":-6.6,"UserData":{"IsFavorite":true,"PlayCount":3},"MediaSources":[{"Container":"flac","Size":1000,"Bitrate":900000,"MediaStreams":[{"Type":"Audio","Codec":"flac","BitRate":850000,"SampleRate":96000,"BitDepth":24,"Channels":2}]}]}"#;

    #[test]
    fn track_parsing() {
        let t = track_of(&serde_json::from_str(TRACK).unwrap());
        assert_eq!(t.title, "Bend");
        assert_eq!(t.artist, "Binaerpilot, Guest");
        assert_eq!(t.suffix, "flac");
        assert_eq!(
            (t.sample_rate, t.bit_depth, t.channels),
            (Some(96000), Some(24), Some(2))
        );
        assert_eq!(t.bit_rate, Some(850));
        assert!((t.duration - 267.546).abs() < 0.01);
        assert_eq!(t.cover.as_deref(), Some("al1"));
        assert!(t.starred);
        assert_eq!(t.replay_gain.track_gain, Some(-6.6));
        assert_eq!(t.album_id.as_deref(), Some("al1"));
        assert_eq!(t.artist_id.as_deref(), Some("ar1"));
    }

    #[test]
    fn auth_header_carries_device_and_token() {
        let h = auth_header("dev-1", Some("abc"));
        assert!(h.starts_with("MediaBrowser Client=\"undertow\""));
        assert!(h.contains("DeviceId=\"dev-1\""));
        assert!(h.ends_with("Token=\"abc\""));
        assert!(!auth_header("d", None).contains("Token"));
    }

    #[test]
    fn password_sign_in_returns_token_and_user() {
        let http = MockHttp::new();
        http.reply(
            200,
            r#"{"AccessToken":"tok","User":{"Id":"u1","Name":"demo"},"ServerId":"s"}"#,
        );
        let s = authenticate(&http, "https://j/", "dev", "demo", "pw").unwrap();
        assert_eq!(
            s,
            Secret::Token {
                token: "tok".into(),
                user_id: "u1".into()
            }
        );
        let r = http.last();
        assert_eq!(r.path(), "/Users/AuthenticateByName");
        assert_eq!(r.json_body().unwrap()["Pw"], "pw");
        assert!(
            r.header_value("Authorization")
                .unwrap()
                .contains("DeviceId=\"dev\"")
        );
        // The body holds the password, so Debug must not print it.
        assert!(!format!("{r:?}").contains("pw"));
    }

    #[test]
    fn wrong_password_is_explained() {
        let http = MockHttp::new();
        http.reply(401, "");
        let e = authenticate(&http, "https://j", "dev", "demo", "bad").unwrap_err();
        assert_eq!(e.to_string(), "Wrong user name or password");
    }

    #[test]
    fn quick_connect_flow() {
        let http = MockHttp::new();
        http.reply(200, "true");
        assert!(quick_connect_enabled(&http, "https://j"));
        http.reply(
            200,
            r#"{"Secret":"sec","Code":"123456","Authenticated":false}"#,
        );
        let qc = quick_connect_start(&http, "https://j", "dev").unwrap();
        assert_eq!(qc.code, "123456");
        http.reply(200, r#"{"Secret":"sec","Authenticated":false}"#);
        assert!(
            quick_connect_poll(&http, "https://j", "dev", &qc)
                .unwrap()
                .is_none()
        );
        http.reply(200, r#"{"Secret":"sec","Authenticated":true}"#);
        http.reply(200, r#"{"AccessToken":"tok","User":{"Id":"u1"}}"#);
        let s = quick_connect_poll(&http, "https://j", "dev", &qc)
            .unwrap()
            .unwrap();
        assert!(matches!(s, Secret::Token { .. }));
        let r = http.last();
        assert_eq!(r.path(), "/Users/AuthenticateWithQuickConnect");
        assert_eq!(r.json_body().unwrap()["Secret"], "sec");
    }

    #[test]
    fn requests_use_header_auth_not_url_tokens() {
        let http = Arc::new(MockHttp::new());
        http.reply(200, r#"{"Items":[{"Name":"A","Id":"al1","ChildCount":9,"AlbumArtist":"X","ImageTags":{"Primary":"t"}}]}"#);
        let a = backend(&http).albums(&AlbumList::Newest, 0, 50).unwrap();
        assert_eq!(a[0].track_count, 9);
        assert_eq!(a[0].cover.as_deref(), Some("al1"));
        let r = http.last();
        assert_eq!(r.path(), "/Items");
        assert!(
            r.header_value("Authorization")
                .unwrap()
                .contains("Token=\"tok-secret\"")
        );
        assert!(!r.url.contains("tok-secret"));
        assert_eq!(r.query("userId").unwrap(), "user-1");
        assert_eq!(r.query("IncludeItemTypes").unwrap(), "MusicAlbum");
        assert_eq!(r.query("SortBy").unwrap(), "DateCreated");
        assert_eq!(r.query("Limit").unwrap(), "50");
    }

    #[test]
    fn stream_original_and_transcoded() {
        let http = Arc::new(MockHttp::new());
        let b = backend(&http);
        let t = Track {
            id: "t1".into(),
            suffix: "flac".into(),
            ..Default::default()
        };
        let o = b.stream(&t, Transcode::Original).unwrap();
        assert!(!o.transcoded);
        assert!(o.url.contains("/Audio/t1/stream?static=true"));
        assert!(!o.url.contains("tok-secret"));
        assert!(o.headers[0].1.contains("Token=\"tok-secret\""));
        let x = b.stream(&t, Transcode::Mp3(192)).unwrap();
        assert!(x.transcoded);
        assert_eq!(
            crate::http::query_param(&x.url, "AudioBitRate").unwrap(),
            "192000"
        );
        assert_eq!(
            crate::http::query_param(&x.url, "AudioCodec").unwrap(),
            "mp3"
        );
    }

    #[test]
    fn expired_token_is_a_clear_error() {
        let http = Arc::new(MockHttp::new());
        http.reply(401, "");
        let e = backend(&http).artists().unwrap_err();
        assert!(e.to_string().contains("Sign in again"), "{e}");
        assert_eq!(e.downcast_ref::<ApiError>().unwrap().status, 401);
    }

    #[test]
    fn most_played_groups_tracks_into_albums_in_order() {
        let http = Arc::new(MockHttp::new());
        http.reply(
            200,
            r#"{"Items":[{"Id":"t1","AlbumId":"b"},{"Id":"t2","AlbumId":"a"},{"Id":"t3","AlbumId":"b"}]}"#,
        );
        http.reply(
            200,
            r#"{"Items":[{"Id":"a","Name":"A"},{"Id":"b","Name":"B"}]}"#,
        );
        let a = backend(&http).albums(&AlbumList::Frequent, 0, 10).unwrap();
        assert_eq!(
            a.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(),
            ["b", "a"]
        );
        assert_eq!(http.requests()[0].query("SortBy").unwrap(), "PlayCount");
    }

    #[test]
    fn favorites_and_playback_reports() {
        let http = Arc::new(MockHttp::new());
        http.reply(200, "{}")
            .reply(200, "{}")
            .reply(204, "")
            .reply(204, "")
            .reply(204, "");
        let b = backend(&http);
        b.set_favorite(ItemKind::Album, "al1", true).unwrap();
        b.set_favorite(ItemKind::Album, "al1", false).unwrap();
        let t = Track {
            id: "t1".into(),
            duration: 200.0,
            ..Default::default()
        };
        b.report(&t, 0.0, PlayReport::Started).unwrap();
        b.report(&t, 100.0, PlayReport::Progress).unwrap();
        b.report(&t, 150.0, PlayReport::Completed).unwrap();
        let r = http.requests();
        assert_eq!(r[0].method, crate::http::Method::Post);
        assert_eq!(r[1].method, crate::http::Method::Delete);
        assert_eq!(r[2].path(), "/Sessions/Playing");
        assert_eq!(r[3].path(), "/Sessions/Playing/Progress");
        assert_eq!(r[3].json_body().unwrap()["PositionTicks"], 1_000_000_000i64);
        assert_eq!(r[4].path(), "/Sessions/Playing/Stopped");
        // A completed track reports its full length.
        assert_eq!(r[4].json_body().unwrap()["PositionTicks"], 2_000_000_000i64);
    }

    #[test]
    fn playlist_removal_maps_positions_to_entry_ids() {
        let http = Arc::new(MockHttp::new());
        http.reply(200, r#"{"Id":"p1","Name":"Mix"}"#);
        http.reply(
            200,
            r#"{"Items":[{"Id":"t1","PlaylistItemId":"e1"},{"Id":"t2","PlaylistItemId":"e2"},{"Id":"t3","PlaylistItemId":"e3"}]}"#,
        );
        http.reply(204, "");
        backend(&http)
            .edit_playlist(
                "p1",
                &PlaylistEdit {
                    remove: vec![0, 2],
                    ..Default::default()
                },
            )
            .unwrap();
        let r = http.last();
        assert_eq!(r.method, crate::http::Method::Delete);
        assert_eq!(r.query("entryIds").unwrap(), "e1,e3");
    }

    #[test]
    fn lyrics_synced_none_and_missing() {
        let http = Arc::new(MockHttp::new());
        http.reply(
            200,
            r#"{"Metadata":{},"Lyrics":[{"Text":"one","Start":10000000},{"Text":"two","Start":50000000}]}"#,
        );
        let t = Track {
            id: "t1".into(),
            ..Default::default()
        };
        let b = backend(&http);
        let l = b.lyrics(&t).unwrap().unwrap();
        assert!(l.synced);
        assert_eq!(l.lines[1].start, Some(5.0));
        http.reply(404, "");
        assert!(b.lyrics(&t).unwrap().is_none());
        http.reply(200, r#"{"Lyrics":[{"Text":"plain"}]}"#);
        assert!(!b.lyrics(&t).unwrap().unwrap().synced);
    }
}
