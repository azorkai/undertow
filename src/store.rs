//! Settings and the server list, as one small JSON file in the user's config directory.
//! No secrets in here: those are in the OS keychain (see `secrets`).

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::backend::ServerConfig;
use crate::model::Transcode;
use crate::queue::{Repeat, Snapshot};
use crate::replaygain::GainMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    System,
    Dark,
    Light,
}

impl Theme {
    pub fn label(self) -> &'static str {
        match self {
            Theme::System => "Follow the system",
            Theme::Dark => "Dark",
            Theme::Light => "Light",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    pub transcode: Transcode,
    pub replaygain: GainMode,
    /// dB added to tracks that carry ReplayGain data.
    pub preamp_db: f32,
    /// dB used for tracks without ReplayGain data.
    pub untagged_db: f32,
    pub gapless: bool,
    /// Output device name; `None` is the system default.
    pub device: Option<String>,
    /// Ask the device for exclusive access (WASAPI exclusive on Windows).
    pub exclusive: bool,
    /// Keep the file's own sample rate when the device supports it.
    pub bit_perfect: bool,
    pub volume: f32,
    pub scrobble: bool,
    pub media_keys: bool,
    pub ui_scale: f32,
    /// Seconds of audio read ahead of the decoder from the network.
    pub buffer_secs: u32,
    pub restore_queue: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            transcode: Transcode::Original,
            replaygain: GainMode::Off,
            preamp_db: 0.0,
            untagged_db: -6.0,
            gapless: true,
            device: None,
            exclusive: false,
            bit_perfect: true,
            volume: 1.0,
            scrobble: true,
            media_keys: true,
            ui_scale: 1.0,
            buffer_secs: 8,
            restore_queue: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub servers: Vec<ServerConfig>,
    pub active_server: Option<String>,
    pub settings: Settings,
    /// Stable id the servers see this install as (Jellyfin lists it under "Devices").
    pub device_id: String,
    pub shuffle: bool,
    pub repeat: Repeat,
}

impl Config {
    pub fn active(&self) -> Option<&ServerConfig> {
        let id = self.active_server.as_deref()?;
        self.servers.iter().find(|s| s.id == id)
    }

    pub fn add_server(&mut self, server: ServerConfig) {
        if let Some(existing) = self.servers.iter_mut().find(|s| s.id == server.id) {
            *existing = server;
        } else {
            self.active_server = Some(server.id.clone());
            self.servers.push(server);
        }
    }

    pub fn remove_server(&mut self, id: &str) {
        self.servers.retain(|s| s.id != id);
        if self.active_server.as_deref() == Some(id) {
            self.active_server = self.servers.first().map(|s| s.id.clone());
        }
    }
}

/// Random lowercase-hex id, `bytes * 2` characters long.
pub fn random_id(bytes: usize) -> String {
    use rand::Rng as _;
    let mut rng = rand::rng();
    (0..bytes)
        .map(|_| format!("{:02x}", rng.random::<u8>()))
        .collect()
}

/// Where files live. One directory for config, one for caches; both can be redirected for tests
/// (`UNDERTOW_HOME`).
#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl Paths {
    pub fn discover() -> Self {
        if let Some(home) = std::env::var_os("UNDERTOW_HOME") {
            let home = PathBuf::from(home);
            return Self {
                config_dir: home.join("config"),
                cache_dir: home.join("cache"),
            };
        }
        match directories::ProjectDirs::from("dev", "undertow", "undertow") {
            Some(d) => Self {
                config_dir: d.config_dir().to_path_buf(),
                cache_dir: d.cache_dir().to_path_buf(),
            },
            None => Self {
                config_dir: PathBuf::from("undertow-data/config"),
                cache_dir: PathBuf::from("undertow-data/cache"),
            },
        }
    }

    pub fn under(root: &Path) -> Self {
        Self {
            config_dir: root.join("config"),
            cache_dir: root.join("cache"),
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }

    pub fn queue_file(&self) -> PathBuf {
        self.config_dir.join("queue.json")
    }
}

/// Load the config. A missing file gives defaults; an unreadable one is moved aside (not lost)
/// and defaults are used, so the app always starts.
pub fn load(paths: &Paths) -> Config {
    let file = paths.config_file();
    let mut cfg = match std::fs::read_to_string(&file) {
        Ok(text) => match serde_json::from_str::<Config>(&text) {
            Ok(c) => c,
            Err(e) => {
                log::warn!("config file is unreadable ({e}); keeping a copy and starting fresh");
                let _ = std::fs::rename(&file, file.with_extension("json.broken"));
                Config::default()
            }
        },
        Err(_) => Config::default(),
    };
    if cfg.device_id.is_empty() {
        cfg.device_id = random_id(16);
    }
    cfg
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replace {}", path.display()))
}

pub fn save(paths: &Paths, cfg: &Config) -> Result<()> {
    write_atomic(&paths.config_file(), &serde_json::to_vec_pretty(cfg)?)
}

pub fn save_queue(paths: &Paths, snap: &Snapshot) -> Result<()> {
    write_atomic(&paths.queue_file(), &serde_json::to_vec(snap)?)
}

pub fn load_queue(paths: &Paths) -> Option<Snapshot> {
    let text = std::fs::read_to_string(paths.queue_file()).ok()?;
    serde_json::from_str(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ServerKind;

    fn temp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("undertow-test-{}", random_id(6)));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn server(id: &str) -> ServerConfig {
        ServerConfig {
            id: id.into(),
            name: id.into(),
            url: "https://x".into(),
            kind: ServerKind::Subsonic,
            username: "u".into(),
            insecure_tls: false,
        }
    }

    #[test]
    fn round_trip_and_device_id() {
        let root = temp();
        let paths = Paths::under(&root);
        let mut c = load(&paths);
        assert_eq!(c.device_id.len(), 32);
        c.add_server(server("a"));
        c.settings.exclusive = true;
        c.settings.replaygain = GainMode::Album;
        save(&paths, &c).unwrap();
        let back = load(&paths);
        assert_eq!(back, c);
        assert_eq!(back.active().unwrap().id, "a");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn config_file_never_holds_credentials() {
        let root = temp();
        let paths = Paths::under(&root);
        let mut c = Config::default();
        c.add_server(server("a"));
        save(&paths, &c).unwrap();
        let text = std::fs::read_to_string(paths.config_file()).unwrap();
        for word in ["password", "token", "api_key", "secret"] {
            assert!(!text.to_lowercase().contains(word), "{word} in config");
        }
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn broken_file_is_kept_aside() {
        let root = temp();
        let paths = Paths::under(&root);
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        std::fs::write(paths.config_file(), "{not json").unwrap();
        let c = load(&paths);
        assert!(c.servers.is_empty());
        assert!(paths.config_dir.join("config.json.broken").exists());
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn partial_files_fill_in_defaults() {
        let c: Config = serde_json::from_str(r#"{"settings":{"gapless":false}}"#).unwrap();
        assert!(!c.settings.gapless);
        assert!(c.settings.bit_perfect);
        assert_eq!(c.settings.untagged_db, -6.0);
    }

    #[test]
    fn removing_the_active_server_picks_another() {
        let mut c = Config::default();
        c.add_server(server("a"));
        c.add_server(server("b"));
        assert_eq!(c.active_server.as_deref(), Some("b"));
        c.remove_server("b");
        assert_eq!(c.active_server.as_deref(), Some("a"));
        c.remove_server("a");
        assert!(c.active().is_none());
    }

    #[test]
    fn queue_snapshot_persists() {
        let root = temp();
        let paths = Paths::under(&root);
        let snap = Snapshot {
            tracks: vec![crate::model::Track {
                id: "t".into(),
                ..Default::default()
            }],
            current: Some(0),
            repeat: Repeat::All,
            shuffle: true,
        };
        save_queue(&paths, &snap).unwrap();
        let back = load_queue(&paths).unwrap();
        assert_eq!(back.tracks.len(), 1);
        assert!(back.shuffle);
        std::fs::remove_dir_all(root).ok();
    }
}
