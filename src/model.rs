//! Server-independent data model: what the UI and the player talk about.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerKind {
    /// Subsonic API 1.16 and OpenSubsonic (Navidrome, Gonic, Airsonic-Advanced, ...).
    Subsonic,
    Jellyfin,
}

impl ServerKind {
    pub fn label(self) -> &'static str {
        match self {
            ServerKind::Subsonic => "OpenSubsonic",
            ServerKind::Jellyfin => "Jellyfin",
        }
    }
}

/// What a server told us about itself while connecting.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ServerInfo {
    pub kind: Option<ServerKind>,
    /// Product name, e.g. "navidrome", "Jellyfin Server".
    pub product: String,
    pub version: String,
    /// Subsonic only: the server implements OpenSubsonic.
    pub open_subsonic: bool,
    /// Subsonic only: `apiKeyAuthentication` extension is available.
    pub api_key_auth: bool,
    /// Jellyfin only: Quick Connect is enabled.
    pub quick_connect: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct ReplayGainInfo {
    /// dB
    pub track_gain: Option<f32>,
    pub album_gain: Option<f32>,
    /// Linear peak (1.0 = full scale).
    pub track_peak: Option<f32>,
    pub album_peak: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub album: String,
    pub album_id: Option<String>,
    pub artist: String,
    pub artist_id: Option<String>,
    pub album_artist: Option<String>,
    pub track_no: Option<u32>,
    pub disc_no: Option<u32>,
    pub year: Option<u32>,
    /// Seconds.
    pub duration: f64,
    /// Cover art id (server specific).
    pub cover: Option<String>,
    /// File suffix / container, lower-case ("flac", "mp3", "opus").
    pub suffix: String,
    pub bit_rate: Option<u32>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
    pub channels: Option<u32>,
    pub size: Option<u64>,
    pub genre: Option<String>,
    pub starred: bool,
    pub play_count: Option<u64>,
    pub replay_gain: ReplayGainInfo,
    /// Jellyfin playlist entry id (needed to remove an item from a playlist).
    pub entry_id: Option<String>,
}

impl Track {
    pub fn display_artist(&self) -> &str {
        if self.artist.is_empty() {
            self.album_artist.as_deref().unwrap_or("Unknown artist")
        } else {
            &self.artist
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Album {
    pub id: String,
    pub name: String,
    pub artist: String,
    pub artist_id: Option<String>,
    pub year: Option<u32>,
    pub cover: Option<String>,
    pub track_count: u32,
    pub duration: f64,
    pub genre: Option<String>,
    pub starred: bool,
    pub play_count: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Artist {
    pub id: String,
    pub name: String,
    pub album_count: u32,
    pub cover: Option<String>,
    pub starred: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Genre {
    pub name: String,
    pub album_count: u32,
    pub track_count: u32,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub owner: Option<String>,
    pub track_count: u32,
    pub duration: f64,
    pub cover: Option<String>,
    pub public: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SearchResults {
    pub artists: Vec<Artist>,
    pub albums: Vec<Album>,
    pub tracks: Vec<Track>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Favorites {
    pub artists: Vec<Artist>,
    pub albums: Vec<Album>,
    pub tracks: Vec<Track>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LyricLine {
    /// Seconds from the start of the track; `None` for unsynchronised lyrics.
    pub start: Option<f64>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Lyrics {
    pub synced: bool,
    pub lines: Vec<LyricLine>,
}

impl Lyrics {
    /// Index of the line being sung at `pos` seconds (synced lyrics only).
    pub fn current_line(&self, pos: f64) -> Option<usize> {
        if !self.synced {
            return None;
        }
        let mut cur = None;
        for (i, l) in self.lines.iter().enumerate() {
            match l.start {
                Some(s) if s <= pos => cur = Some(i),
                Some(_) => break,
                None => {}
            }
        }
        cur
    }
}

/// Which album list to fetch.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AlbumList {
    Newest,
    Frequent,
    Recent,
    Random,
    AlphaByName,
    Starred,
    ByGenre(String),
}

impl AlbumList {
    pub fn label(&self) -> String {
        match self {
            AlbumList::Newest => "Recently added".into(),
            AlbumList::Frequent => "Most played".into(),
            AlbumList::Recent => "Recently played".into(),
            AlbumList::Random => "Random".into(),
            AlbumList::AlphaByName => "A to Z".into(),
            AlbumList::Starred => "Favorites".into(),
            AlbumList::ByGenre(g) => format!("Genre: {g}"),
        }
    }
}

/// Which track list to fetch.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TrackList {
    All,
    Random,
    Starred,
    ByGenre(String),
}

/// Kind of library item a favourite flag applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemKind {
    Track,
    Album,
    Artist,
}

/// A change to a playlist, applied in one request where the server allows it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlaylistEdit {
    pub rename: Option<String>,
    pub add: Vec<String>,
    /// Positions (0-based) of entries to remove.
    pub remove: Vec<usize>,
}

/// What to ask the server for when streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", content = "kbps", rename_all = "snake_case")]
pub enum Transcode {
    /// The original file, untouched.
    #[default]
    Original,
    Opus(u32),
    Mp3(u32),
}

impl Transcode {
    pub fn label(self) -> String {
        match self {
            Transcode::Original => "Original (no transcoding)".into(),
            Transcode::Opus(k) => format!("Opus {k} kbps"),
            Transcode::Mp3(k) => format!("MP3 {k} kbps"),
        }
    }

    pub fn is_original(self) -> bool {
        self == Transcode::Original
    }
}

/// How to fetch the audio of one track.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamSpec {
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// The server converts the stream: no reliable length, no byte-range seeking.
    pub transcoded: bool,
    /// Container/codec the stream will have, for display and probing hints.
    pub suffix: String,
}

pub fn fmt_duration(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".into();
    }
    let s = secs.round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_formatting() {
        assert_eq!(fmt_duration(0.0), "0:00");
        assert_eq!(fmt_duration(59.6), "1:00");
        assert_eq!(fmt_duration(245.0), "4:05");
        assert_eq!(fmt_duration(3725.0), "1:02:05");
        assert_eq!(fmt_duration(f64::NAN), "0:00");
    }

    #[test]
    fn current_lyric_line() {
        let l = Lyrics {
            synced: true,
            lines: vec![
                LyricLine {
                    start: Some(1.0),
                    text: "a".into(),
                },
                LyricLine {
                    start: Some(5.0),
                    text: "b".into(),
                },
            ],
        };
        assert_eq!(l.current_line(0.5), None);
        assert_eq!(l.current_line(1.0), Some(0));
        assert_eq!(l.current_line(9.0), Some(1));
        let plain = Lyrics {
            synced: false,
            lines: l.lines.clone(),
        };
        assert_eq!(plain.current_line(9.0), None);
    }
}
