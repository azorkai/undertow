//! Server backends. Both OpenSubsonic and Jellyfin sit behind [`MusicBackend`], so the UI and the
//! player never know which one they talk to.

pub mod jellyfin;
pub mod subsonic;

use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::http::{Http, Request};
use crate::model::*;

/// Everything stored on disk about a server. Secrets are NOT here: they live in the OS keychain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerConfig {
    pub id: String,
    pub name: String,
    pub url: String,
    pub kind: ServerKind,
    pub username: String,
    /// Accept self-signed / unverifiable TLS certificates for this server.
    #[serde(default)]
    pub insecure_tls: bool,
}

/// The credential that is kept in the OS keychain.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Secret {
    /// Subsonic: the password (token + salt are derived per request).
    Password { password: String },
    /// OpenSubsonic `apiKeyAuthentication` extension.
    ApiKey { key: String },
    /// Jellyfin access token and the user it belongs to.
    Token { token: String, user_id: String },
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(redacted)")
    }
}

/// Playback report sent to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayReport {
    /// A track started: "now playing".
    Started,
    /// Position update while playing.
    Progress,
    /// The track was played (long enough): count it.
    Completed,
    /// Playback of this track ended before the scrobble threshold.
    Stopped,
}

pub trait MusicBackend: Send + Sync {
    fn kind(&self) -> ServerKind;
    fn base_url(&self) -> &str;

    /// Verify the credentials and return what the server says about itself.
    fn ping(&self) -> Result<ServerInfo>;

    fn albums(&self, list: &AlbumList, offset: usize, count: usize) -> Result<Vec<Album>>;
    fn album(&self, id: &str) -> Result<(Album, Vec<Track>)>;
    fn artists(&self) -> Result<Vec<Artist>>;
    fn artist(&self, id: &str) -> Result<(Artist, Vec<Album>)>;
    fn genres(&self) -> Result<Vec<Genre>>;
    fn tracks(&self, list: &TrackList, offset: usize, count: usize) -> Result<Vec<Track>>;
    fn search(&self, query: &str) -> Result<SearchResults>;

    fn playlists(&self) -> Result<Vec<Playlist>>;
    fn playlist(&self, id: &str) -> Result<(Playlist, Vec<Track>)>;
    fn create_playlist(&self, name: &str, track_ids: &[String]) -> Result<Playlist>;
    fn edit_playlist(&self, id: &str, edit: &PlaylistEdit) -> Result<()>;
    fn delete_playlist(&self, id: &str) -> Result<()>;

    fn favorites(&self) -> Result<Favorites>;
    fn set_favorite(&self, kind: ItemKind, id: &str, on: bool) -> Result<()>;

    /// URL (and headers) to stream a track.
    fn stream(&self, track: &Track, transcode: Transcode) -> Result<StreamSpec>;
    /// URL of a cover image about `size` pixels wide. Works without extra headers.
    fn cover_url(&self, cover_id: &str, size: u32) -> String;

    /// Tell the server about playback ("now playing", scrobble).
    fn report(&self, track: &Track, position: f64, what: PlayReport) -> Result<()>;
    /// Lyrics of a track; `None` when the server has none.
    fn lyrics(&self, track: &Track) -> Result<Option<Lyrics>>;
}

/// Make `url` end without a slash and carry a scheme (https unless it looks like a LAN/dev host).
pub fn normalize_url(input: &str) -> Result<Vec<String>> {
    let s = input.trim().trim_end_matches('/');
    if s.is_empty() {
        bail!("Enter the server address, e.g. https://music.example.com");
    }
    if s.contains(char::is_whitespace) {
        bail!("The server address must not contain spaces");
    }
    if s.starts_with("http://") || s.starts_with("https://") {
        return Ok(vec![s.to_string()]);
    }
    if s.contains("://") {
        bail!("Only http:// and https:// addresses are supported");
    }
    Ok(vec![format!("https://{s}"), format!("http://{s}")])
}

/// Work out what kind of server lives at `input` and return the address that answered.
pub fn detect(http: &dyn Http, input: &str) -> Result<(String, ServerInfo)> {
    let mut last_err: Option<anyhow::Error> = None;
    for base in normalize_url(input)? {
        match detect_at(http, &base) {
            Ok(info) => return Ok((base, info)),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("no address to try")))
}

fn detect_at(http: &dyn Http, base: &str) -> Result<ServerInfo> {
    // Jellyfin first: a public, unauthenticated endpoint with an unmistakable answer.
    let jf = http.send(&Request::get(format!("{base}/System/Info/Public")));
    let mut reachable = jf.is_ok();
    if let Ok(resp) = &jf
        && resp.ok()
        && let Some(info) = jellyfin::parse_public_info(&resp.body)
    {
        return Ok(info);
    }
    // Subsonic: `ping` answers (with an auth error if we send no credentials) in the standard
    // envelope. That envelope is what identifies the server.
    let ping = http.send(&Request::get(format!(
        "{base}/rest/ping?v={}&c={}&f=json",
        subsonic::API_VERSION,
        subsonic::CLIENT
    )));
    reachable |= ping.is_ok();
    match ping {
        Ok(resp) => {
            if let Some(mut info) = subsonic::parse_ping_envelope(&resp.body) {
                // Extension discovery needs no credentials per the OpenSubsonic spec.
                if info.open_subsonic
                    && let Ok(ext) = http.send(&Request::get(format!(
                        "{base}/rest/getOpenSubsonicExtensions?v={}&c={}&f=json",
                        subsonic::API_VERSION,
                        subsonic::CLIENT
                    )))
                {
                    info.api_key_auth = subsonic::has_extension(&ext.body, "apiKeyAuthentication");
                }
                return Ok(info);
            }
        }
        Err(e) if !reachable => return Err(e),
        Err(_) => {}
    }
    if !reachable {
        bail!("Could not reach {base}");
    }
    bail!("{base} answered, but it does not look like a Subsonic, Navidrome or Jellyfin server")
}

/// Build a backend for a stored server and its credential.
pub fn connect(
    http: Arc<dyn Http>,
    cfg: &ServerConfig,
    secret: &Secret,
    device_id: &str,
) -> Result<Arc<dyn MusicBackend>> {
    crate::net::trust_host(&cfg.url, cfg.insecure_tls);
    match (cfg.kind, secret) {
        (ServerKind::Subsonic, Secret::Password { password }) => {
            Ok(Arc::new(subsonic::SubsonicBackend::new(
                http,
                &cfg.url,
                subsonic::Auth::Password {
                    user: cfg.username.clone(),
                    password: password.clone(),
                },
            )))
        }
        (ServerKind::Subsonic, Secret::ApiKey { key }) => Ok(Arc::new(
            subsonic::SubsonicBackend::new(http, &cfg.url, subsonic::Auth::ApiKey(key.clone())),
        )),
        (ServerKind::Jellyfin, Secret::Token { token, user_id }) => {
            Ok(Arc::new(jellyfin::JellyfinBackend::new(
                http,
                &cfg.url,
                device_id,
                token.clone(),
                user_id.clone(),
            )))
        }
        _ => Err(anyhow!(
            "the stored credential does not match this kind of server; sign in again"
        )),
    }
}

/// First sign-in: turn what the user typed into a credential, verifying it against the server.
pub fn sign_in(
    http: Arc<dyn Http>,
    cfg: &ServerConfig,
    password: &str,
    api_key: Option<&str>,
    device_id: &str,
) -> Result<(Secret, Arc<dyn MusicBackend>)> {
    crate::net::trust_host(&cfg.url, cfg.insecure_tls);
    let secret = match cfg.kind {
        ServerKind::Subsonic => match api_key.filter(|k| !k.is_empty()) {
            Some(k) => Secret::ApiKey { key: k.to_string() },
            None => Secret::Password {
                password: password.to_string(),
            },
        },
        ServerKind::Jellyfin => {
            jellyfin::authenticate(http.as_ref(), &cfg.url, device_id, &cfg.username, password)?
        }
    };
    let backend = connect(http, cfg, &secret, device_id)?;
    backend.ping().context("sign-in check failed")?;
    Ok((secret, backend))
}

/// Shared helpers for the two backends.
pub(crate) fn non_empty(s: Option<&str>) -> Option<String> {
    s.map(str::trim).filter(|s| !s.is_empty()).map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::mock::MockHttp;

    #[test]
    fn urls_are_normalized() {
        assert_eq!(
            normalize_url(" https://m.example.com/ ").unwrap(),
            vec!["https://m.example.com"]
        );
        assert_eq!(
            normalize_url("10.0.0.2:4533").unwrap(),
            vec!["https://10.0.0.2:4533", "http://10.0.0.2:4533"]
        );
        assert!(normalize_url("").is_err());
        assert!(normalize_url("ftp://x").is_err());
        assert!(normalize_url("a b").is_err());
    }

    #[test]
    fn detects_jellyfin() {
        let http = MockHttp::new();
        http.reply(
            200,
            r#"{"LocalAddress":"http://j:8096","ServerName":"home","Version":"10.10.3","ProductName":"Jellyfin Server","Id":"abc"}"#,
        );
        let (base, info) = detect(&http, "http://j:8096").unwrap();
        assert_eq!(base, "http://j:8096");
        assert_eq!(info.kind, Some(ServerKind::Jellyfin));
        assert_eq!(info.version, "10.10.3");
    }

    #[test]
    fn detects_open_subsonic_with_api_key_extension() {
        let http = MockHttp::new();
        http.reply(404, "not found");
        http.reply(
            200,
            r#"{"subsonic-response":{"status":"failed","version":"1.16.1","type":"navidrome","serverVersion":"0.54.0","openSubsonic":true,"error":{"code":10,"message":"Missing parameter"}}}"#,
        );
        http.reply(
            200,
            r#"{"subsonic-response":{"status":"ok","version":"1.16.1","openSubsonic":true,"openSubsonicExtensions":[{"name":"apiKeyAuthentication","versions":[1]},{"name":"songLyrics","versions":[1]}]}}"#,
        );
        let (_, info) = detect(&http, "http://n:4533").unwrap();
        assert_eq!(info.kind, Some(ServerKind::Subsonic));
        assert_eq!(info.product, "navidrome");
        assert!(info.open_subsonic && info.api_key_auth);
    }

    #[test]
    fn detects_plain_subsonic_without_open_extensions() {
        let http = MockHttp::new();
        http.reply(404, "");
        http.reply(
            200,
            r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#,
        );
        let (_, info) = detect(&http, "http://s").unwrap();
        assert_eq!(info.kind, Some(ServerKind::Subsonic));
        assert!(!info.open_subsonic);
        assert_eq!(http.remaining(), 0);
    }

    #[test]
    fn unknown_server_is_a_clear_error() {
        let http = MockHttp::new();
        http.reply(200, "<html>nginx</html>");
        http.reply(200, "<html>nginx</html>");
        let e = detect(&http, "http://x").unwrap_err().to_string();
        assert!(e.contains("does not look like"), "{e}");
    }

    #[test]
    fn bare_host_falls_back_from_https_to_http() {
        let http = MockHttp::new();
        http.network_error().network_error();
        http.reply(404, "").reply(
            200,
            r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#,
        );
        let (base, _) = detect(&http, "music.lan").unwrap();
        assert_eq!(base, "http://music.lan");
    }

    #[test]
    fn unreachable_host_reports_the_network_error() {
        let http = MockHttp::new();
        http.network_error().network_error();
        let e = detect(&http, "https://down.example")
            .unwrap_err()
            .to_string();
        assert!(e.contains("connection refused"), "{e}");
    }

    #[test]
    fn secrets_do_not_debug_print() {
        let s = Secret::Password {
            password: "hunter2".into(),
        };
        assert!(!format!("{s:?}").contains("hunter2"));
    }
}
