//! Application state and behaviour. The `ui` modules only draw this and push [`Act`]s; every
//! change to the world happens in [`App::apply`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::audio::decode::StreamInfo;
use crate::audio::engine::{
    Cmd, Engine, EngineSettings, Event, PlayItem, PlayState, Snapshot, TestSink,
};
use crate::audio::output::{DeviceInfo, OutputFormat, list_devices};
use crate::backend::{self, MusicBackend, PlayReport, Secret, ServerConfig};
use crate::http::{Http, UreqHttp};
use crate::images::Images;
use crate::load::Load;
use crate::media_keys::{Key, MediaKeys};
use crate::model::*;
use crate::net::Task;
use crate::queue::Queue;
use crate::scrobble::{self, Tracker};
use crate::secrets::{Keychain, SecretStore};
use crate::store::{self, Config, Paths};

/// Albums fetched per request.
pub const PAGE: usize = 60;

#[derive(Debug, Clone, PartialEq)]
pub enum View {
    Albums,
    Artists,
    Genres,
    Playlists,
    Favorites,
    Search,
    Album(String),
    Artist(String),
    Playlist(String),
    Queue,
    Playing,
    Settings,
}

/// Everything the UI can ask for. Applied after the frame is drawn.
pub enum Act {
    Go(View),
    Back,
    PlayTracks(Vec<Track>, usize),
    Enqueue(Vec<Track>),
    PlayNext(Vec<Track>),
    Favorite(ItemKind, String, bool),
    AddToPlaylist(String, Vec<String>),
    NewPlaylist(String, Vec<String>),
    RemoveFromPlaylist(String, usize),
    DeletePlaylist(String),
    RenamePlaylist(String, String),
    TogglePause,
    Next,
    Previous,
    Stop,
    SeekTo(f64),
    SeekBy(f64),
    SetVolume(f32),
    ToggleShuffle,
    CycleRepeat,
    JumpQueue(usize),
    RemoveQueue(usize),
    MoveQueue(usize, usize),
    ClearQueue,
    SetAlbumList(AlbumList),
    LoadMoreAlbums,
    Reload,
    SettingsChanged,
    SwitchServer(String),
    RemoveServer(String),
    ShowAddServer(bool),
    Retry,
}

#[derive(Default)]
pub struct Now {
    pub token: u64,
    pub track: Option<Track>,
    pub info: Option<StreamInfo>,
    pub output: Option<OutputFormat>,
    pub gain_db: Option<f32>,
    pub lyrics: Load<Option<Lyrics>>,
}

#[derive(Default)]
pub struct Library {
    pub list: Option<AlbumList>,
    pub albums: Vec<Album>,
    pub albums_load: Load<Vec<Album>>,
    pub albums_done: bool,
    pub artists: Load<Vec<Artist>>,
    pub artist_filter: String,
    pub genres: Load<Vec<Genre>>,
    pub playlists: Load<Vec<Playlist>>,
    pub favorites: Load<Favorites>,
    pub search: Load<SearchResults>,
    pub search_text: String,
    pub search_for: String,
    pub search_due: Option<Instant>,
    pub album: (String, Load<(Album, Vec<Track>)>),
    pub artist: (String, Load<(Artist, Vec<Album>)>),
    pub playlist: (String, Load<(Playlist, Vec<Track>)>),
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub until: Instant,
}

pub struct App {
    pub ctx: egui::Context,
    pub paths: Paths,
    pub cfg: Config,
    pub http: Arc<dyn Http>,
    pub secrets: Arc<dyn SecretStore>,
    pub backend: Option<Arc<dyn MusicBackend>>,
    pub server_info: Load<ServerInfo>,
    pub engine: Engine,
    pub snap: Snapshot,
    /// Test hook: rewrites the engine snapshot each frame (screenshots show a fixed moment).
    #[cfg(test)]
    pub snap_patch: Option<fn(&mut Snapshot)>,
    pub queue: Queue,
    pub view: View,
    pub history: Vec<View>,
    pub images: Images,
    pub lib: Library,
    pub now: Now,
    pub devices: Vec<DeviceInfo>,
    pub toast: Option<Toast>,
    pub add: crate::ui::servers::AddServer,
    pub show_add: bool,
    pub acts: Vec<Act>,
    pub new_playlist_name: String,
    pub focus_search: bool,
    tracker: Tracker,
    media: Option<MediaKeys>,
    next_token: u64,
    pending_next: Option<(u64, usize)>,
    error_streak: u32,
    last_tick: Instant,
    last_save: Instant,
    queue_dirty: bool,
    cfg_dirty: bool,
    persist: bool,
    pending_create: Option<Task<Result<Playlist, String>>>,
    pending_edit: Option<(Task<Result<(), String>>, &'static str)>,
    pending_fav: Option<Task<Result<(), String>>>,
}

pub struct Options {
    pub paths: Paths,
    pub secrets: Arc<dyn SecretStore>,
    pub http: Arc<dyn Http>,
    pub test_sink: Option<TestSink>,
    pub hwnd: Option<*mut std::ffi::c_void>,
    /// Write config and queue to disk (off in tests that must not touch it).
    pub persist: bool,
}

impl Options {
    pub fn real(hwnd: Option<*mut std::ffi::c_void>) -> Self {
        Self {
            paths: Paths::discover(),
            secrets: Arc::new(Keychain),
            http: Arc::new(UreqHttp),
            test_sink: None,
            hwnd,
            persist: true,
        }
    }
}

pub fn engine_settings(s: &store::Settings) -> EngineSettings {
    EngineSettings {
        gapless: s.gapless,
        replaygain: s.replaygain,
        preamp_db: s.preamp_db,
        untagged_db: s.untagged_db,
        device: s.device.clone(),
        exclusive: s.exclusive,
        bit_perfect: s.bit_perfect,
        buffer_secs: s.buffer_secs,
        volume: s.volume,
    }
}

impl App {
    pub fn new(ctx: &egui::Context, opts: Options) -> Self {
        let mut cfg = store::load(&opts.paths);
        if cfg.device_id.is_empty() {
            cfg.device_id = store::random_id(8);
        }
        let wake: Arc<dyn Fn() + Send + Sync> = {
            let ctx = ctx.clone();
            Arc::new(move || ctx.request_repaint())
        };
        let engine = Engine::start(engine_settings(&cfg.settings), wake.clone(), opts.test_sink)
            .expect("the playback thread could not start");
        let media = if cfg.settings.media_keys {
            MediaKeys::new(opts.hwnd, wake)
        } else {
            None
        };
        let mut queue = if cfg.settings.restore_queue {
            store::load_queue(&opts.paths)
                .map(Queue::from_snapshot)
                .unwrap_or_default()
        } else {
            Queue::new()
        };
        queue.set_shuffle(cfg.shuffle);
        queue.set_repeat(cfg.repeat);
        let mut app = Self {
            ctx: ctx.clone(),
            paths: opts.paths,
            http: opts.http,
            secrets: opts.secrets,
            backend: None,
            server_info: Load::Idle,
            engine,
            snap: Snapshot::default(),
            #[cfg(test)]
            snap_patch: None,
            queue,
            view: View::Albums,
            history: Vec::new(),
            images: Images::new(),
            lib: Library::default(),
            now: Now::default(),
            devices: Vec::new(),
            toast: None,
            add: Default::default(),
            show_add: false,
            acts: Vec::new(),
            new_playlist_name: String::new(),
            focus_search: false,
            tracker: Tracker::default(),
            media,
            next_token: 1,
            pending_next: None,
            error_streak: 0,
            last_tick: Instant::now(),
            last_save: Instant::now(),
            queue_dirty: false,
            cfg_dirty: true,
            persist: opts.persist,
            pending_create: None,
            pending_edit: None,
            pending_fav: None,
            cfg,
        };
        // A restored queue shows its current track, paused at the start.
        app.now.track = app.queue.current().cloned();
        app.connect_active();
        app.show_add = app.cfg.servers.is_empty();
        app
    }

    // ---- servers ---------------------------------------------------------------------------

    pub fn connect_active(&mut self) {
        self.backend = None;
        self.server_info = Load::Idle;
        self.lib = Library::default();
        let Some(sc) = self.cfg.active().cloned() else {
            return;
        };
        match self.secrets.get(&sc.id) {
            Ok(Some(secret)) => {
                match backend::connect(self.http.clone(), &sc, &secret, &self.cfg.device_id) {
                    Ok(b) => {
                        let b2 = b.clone();
                        self.server_info = Load::start(&self.ctx, move || b2.ping());
                        self.backend = Some(b);
                    }
                    Err(e) => self.server_info = Load::Failed(format!("{e:#}")),
                }
            }
            Ok(None) => {
                self.server_info = Load::Failed(
                    "The saved password for this server is missing. Sign in again.".into(),
                )
            }
            Err(e) => self.server_info = Load::Failed(format!("{e:#}")),
        }
    }

    pub fn add_server(&mut self, cfg: ServerConfig, secret: Secret) -> Result<()> {
        self.secrets.set(&cfg.id, &secret)?;
        self.cfg.add_server(cfg.clone());
        self.cfg.active_server = Some(cfg.id);
        self.cfg_dirty = true;
        self.show_add = false;
        self.stop_playback();
        self.connect_active();
        self.view = View::Albums;
        self.history.clear();
        Ok(())
    }

    pub fn active_name(&self) -> String {
        self.cfg
            .active()
            .map(|s| s.name.clone())
            .unwrap_or_else(|| "No server".into())
    }

    // ---- toasts ----------------------------------------------------------------------------

    pub fn say(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast {
            text: text.into(),
            error: false,
            until: Instant::now() + Duration::from_secs(3),
        });
        self.ctx.request_repaint_after(Duration::from_secs(3));
    }

    pub fn complain(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast {
            text: text.into(),
            error: true,
            until: Instant::now() + Duration::from_secs(8),
        });
        self.ctx.request_repaint_after(Duration::from_secs(8));
    }

    // ---- library loading -------------------------------------------------------------------

    fn load_album_page(&mut self) {
        let Some(b) = self.backend.clone() else {
            return;
        };
        let list = self.lib.list.clone().unwrap_or(AlbumList::Newest);
        let offset = self.lib.albums.len();
        self.lib.albums_load = Load::start(&self.ctx, move || b.albums(&list, offset, PAGE));
    }

    /// Start whatever the current view needs and has not asked for yet.
    fn ensure_loaded(&mut self) {
        let Some(b) = self.backend.clone() else {
            return;
        };
        let ctx = self.ctx.clone();
        if self.lib.playlists.is_idle() {
            let b = b.clone();
            self.lib.playlists = Load::start(&ctx, move || b.playlists());
        }
        match self.view.clone() {
            View::Albums => {
                if self.lib.list.is_none() {
                    self.lib.list = Some(AlbumList::Newest);
                }
                if self.lib.albums.is_empty()
                    && self.lib.albums_load.is_idle()
                    && !self.lib.albums_done
                {
                    self.load_album_page();
                }
            }
            View::Artists if self.lib.artists.is_idle() => {
                let b = b.clone();
                self.lib.artists = Load::start(&ctx, move || b.artists());
            }
            View::Genres if self.lib.genres.is_idle() => {
                let b = b.clone();
                self.lib.genres = Load::start(&ctx, move || b.genres());
            }
            View::Favorites if self.lib.favorites.is_idle() => {
                let b = b.clone();
                self.lib.favorites = Load::start(&ctx, move || b.favorites());
            }
            View::Album(id) if self.lib.album.0 != id => {
                let b = b.clone();
                self.lib.album = (id.clone(), Load::start(&ctx, move || b.album(&id)));
            }
            View::Artist(id) if self.lib.artist.0 != id => {
                let b = b.clone();
                self.lib.artist = (id.clone(), Load::start(&ctx, move || b.artist(&id)));
            }
            View::Playlist(id) if self.lib.playlist.0 != id => {
                let b = b.clone();
                self.lib.playlist = (id.clone(), Load::start(&ctx, move || b.playlist(&id)));
            }
            _ => {}
        }
        // Search runs a moment after typing stops.
        if let Some(due) = self.lib.search_due
            && Instant::now() >= due
        {
            self.lib.search_due = None;
            let q = self.lib.search_text.trim().to_string();
            if q.len() >= 2 && q != self.lib.search_for {
                self.lib.search_for = q.clone();
                self.lib.search = Load::start(&ctx, move || b.search(&q));
            } else if q.is_empty() {
                self.lib.search_for.clear();
                self.lib.search = Load::Idle;
            }
        }
    }

    pub fn search_changed(&mut self) {
        self.lib.search_due = Some(Instant::now() + Duration::from_millis(350));
        self.ctx.request_repaint_after(Duration::from_millis(360));
    }

    pub fn reload_view(&mut self) {
        match self.view.clone() {
            View::Albums => {
                self.lib.albums.clear();
                self.lib.albums_done = false;
                self.lib.albums_load = Load::Idle;
            }
            View::Artists => self.lib.artists = Load::Idle,
            View::Genres => self.lib.genres = Load::Idle,
            View::Playlists => self.lib.playlists = Load::Idle,
            View::Favorites => self.lib.favorites = Load::Idle,
            View::Album(_) => self.lib.album.0.clear(),
            View::Artist(_) => self.lib.artist.0.clear(),
            View::Playlist(_) => {
                self.lib.playlist.0.clear();
                self.lib.playlists = Load::Idle;
            }
            View::Search => {
                self.lib.search_for.clear();
                self.lib.search_due = Some(Instant::now());
            }
            _ => {}
        }
    }

    fn poll_loads(&mut self) {
        self.lib.albums_load.poll();
        if let Load::Ready(_) = self.lib.albums_load
            && let Load::Ready(page) = std::mem::take(&mut self.lib.albums_load)
        {
            self.lib.albums_done = page.len() < PAGE;
            self.lib.albums.extend(page);
        }
        self.lib.artists.poll();
        self.lib.genres.poll();
        self.lib.playlists.poll();
        self.lib.favorites.poll();
        self.lib.search.poll();
        self.lib.album.1.poll();
        self.lib.artist.1.poll();
        self.lib.playlist.1.poll();
        self.server_info.poll();
        self.now.lyrics.poll();
        if let Some(e) = self.lib.albums_load.error().map(String::from) {
            self.lib.albums_load = Load::Idle;
            self.lib.albums_done = true;
            self.complain(e);
        }
    }

    // ---- playback --------------------------------------------------------------------------

    fn new_token(&mut self) -> u64 {
        self.next_token += 1;
        self.next_token
    }

    fn make_item(&mut self, track: &Track) -> Option<PlayItem> {
        let b = self.backend.clone()?;
        match b.stream(track, self.cfg.settings.transcode) {
            Ok(spec) => Some(PlayItem {
                token: self.new_token(),
                track: track.clone(),
                spec,
            }),
            Err(e) => {
                self.complain(format!("Cannot play \"{}\": {e:#}", track.title));
                None
            }
        }
    }

    /// Work out which track follows the current one and tell the engine.
    fn prepare_next(&mut self) -> Option<PlayItem> {
        self.pending_next = None;
        let idx = self.queue.peek_next(true)?;
        let track = self.queue.tracks().get(idx)?.clone();
        let item = self.make_item(&track)?;
        self.pending_next = Some((item.token, idx));
        Some(item)
    }

    pub fn refresh_next(&mut self) {
        if self.now.track.is_none() || self.snap.token.is_none() {
            return;
        }
        let next = self.prepare_next();
        self.engine.send(Cmd::SetNext(next));
    }

    /// Start the queue's current track.
    pub fn play_current(&mut self, start_at: f64) {
        let Some(track) = self.queue.current().cloned() else {
            return;
        };
        let Some(item) = self.make_item(&track) else {
            return;
        };
        self.finish_tracking();
        self.now.token = item.token;
        self.now.track = Some(track.clone());
        self.now.info = None;
        self.now.output = None;
        self.now.gain_db = None;
        self.load_lyrics(&track);
        let next = self.prepare_next();
        self.engine.send(Cmd::Play {
            item,
            next,
            start_at,
        });
        self.queue_dirty = true;
        self.snap = Snapshot {
            token: Some(self.now.token),
            state: PlayState::Buffering,
            duration: track.duration,
            ..Default::default()
        };
    }

    fn load_lyrics(&mut self, track: &Track) {
        self.now.lyrics = Load::Idle;
        if let Some(b) = self.backend.clone() {
            let t = track.clone();
            self.now.lyrics = Load::start(&self.ctx, move || b.lyrics(&t));
        }
    }

    pub fn play_tracks(&mut self, tracks: Vec<Track>, start: usize) {
        if tracks.is_empty() {
            return;
        }
        self.queue.set(tracks, Some(start));
        self.error_streak = 0;
        self.play_current(0.0);
    }

    fn stop_playback(&mut self) {
        self.finish_tracking();
        self.engine.send(Cmd::Stop);
        self.snap = Snapshot::default();
        self.pending_next = None;
        self.now = Now::default();
        if let Some(m) = &mut self.media {
            m.set_state(0, 0.0, None);
        }
    }

    pub fn is_playing(&self) -> bool {
        self.snap.state == PlayState::Playing || self.snap.state == PlayState::Buffering
    }

    fn toggle_pause(&mut self) {
        match self.snap.state {
            PlayState::Playing | PlayState::Buffering => {
                self.engine.send(Cmd::Pause);
                self.snap.state = PlayState::Paused;
            }
            PlayState::Paused => {
                self.engine.send(Cmd::Resume);
                self.snap.state = PlayState::Playing;
            }
            PlayState::Stopped => {
                if self.queue.current().is_some() {
                    self.play_current(0.0);
                } else if !self.queue.is_empty() {
                    self.queue.jump(0);
                    self.play_current(0.0);
                }
            }
        }
    }

    fn go_next(&mut self) {
        if self.queue.advance(false).is_some() {
            self.error_streak = 0;
            self.play_current(0.0);
        } else {
            self.stop_playback();
        }
    }

    fn go_previous(&mut self) {
        if self.snap.position > 3.0 && self.snap.state != PlayState::Stopped {
            self.engine.send(Cmd::Seek(0.0));
            return;
        }
        if self.queue.previous().is_some() {
            self.play_current(0.0);
        } else {
            self.engine.send(Cmd::Seek(0.0));
        }
    }

    pub fn push_engine_settings(&mut self) {
        self.engine
            .send(Cmd::Settings(engine_settings(&self.cfg.settings)));
        self.cfg_dirty = true;
    }

    // ---- play reports ----------------------------------------------------------------------

    fn report(&self, track: &Track, position: f64, what: PlayReport) {
        if !self.cfg.settings.scrobble {
            return;
        }
        if let Some(b) = self.backend.clone() {
            let t = track.clone();
            crate::net::spawn(move || {
                let _ = b.report(&t, position, what);
            });
        }
    }

    fn begin_tracking(&mut self, track: &Track) {
        if self.tracker.start(track.duration).is_some() {
            self.report(track, 0.0, PlayReport::Started);
        }
    }

    /// The previous track is over (or abandoned): close its report.
    fn finish_tracking(&mut self) {
        if let Some(t) = self.now.track.clone()
            && !self.tracker.counted()
            && self.tracker.listened() > 0.0
        {
            self.report(&t, self.snap.position, PlayReport::Stopped);
        }
        self.tracker.stop();
    }

    // ---- engine events ---------------------------------------------------------------------

    fn drain_engine(&mut self) {
        while let Ok(ev) = self.engine.events.try_recv() {
            match ev {
                Event::Started {
                    token,
                    info,
                    output,
                    gain_db,
                } if token == self.now.token => {
                    self.now.info = Some(info);
                    self.now.output = Some(output);
                    self.now.gain_db = gain_db;
                    self.error_streak = 0;
                    if let Some(t) = self.now.track.clone() {
                        self.begin_tracking(&t);
                        if let Some(m) = &mut self.media {
                            m.set_track(&t.title, t.display_artist(), &t.album, t.duration);
                        }
                    }
                }
                Event::Changed {
                    token,
                    info,
                    output,
                    gain_db,
                } => {
                    if let Some((next_token, _)) = self.pending_next
                        && next_token == token
                    {
                        self.finish_tracking();
                        self.queue.advance(true);
                        self.now.token = token;
                        self.now.track = self.queue.current().cloned();
                        self.now.info = Some(info);
                        self.now.output = Some(output);
                        self.now.gain_db = gain_db;
                        self.error_streak = 0;
                        self.queue_dirty = true;
                        if let Some(t) = self.now.track.clone() {
                            self.load_lyrics(&t);
                            self.begin_tracking(&t);
                            if let Some(m) = &mut self.media {
                                m.set_track(&t.title, t.display_artist(), &t.album, t.duration);
                            }
                        }
                        let next = self.prepare_next();
                        self.engine.send(Cmd::SetNext(next));
                    }
                }
                Event::Finished { token } if token == self.now.token => {
                    self.finish_tracking();
                    self.pending_next = None;
                    self.snap = Snapshot::default();
                    if let Some(m) = &mut self.media {
                        m.set_state(0, 0.0, None);
                    }
                }
                Event::Error { token, message } => {
                    self.complain(message);
                    if token == self.now.token || token == 0 {
                        self.error_streak += 1;
                        self.finish_tracking();
                        // A bad file should not stop the whole queue, but never loop forever.
                        if self.error_streak < 3 && self.queue.advance(true).is_some() {
                            self.play_current(0.0);
                        } else {
                            self.snap = Snapshot::default();
                            self.pending_next = None;
                        }
                    }
                }
                Event::Notice(m) => self.say(m),
                _ => {}
            }
        }
    }

    // ---- per-frame work --------------------------------------------------------------------

    /// Call once per frame before drawing.
    pub fn tick(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64().min(0.5);
        self.last_tick = now;
        if self.devices.is_empty() && self.view == View::Settings {
            self.devices = list_devices();
        }
        self.drain_engine();
        self.snap = self.engine.snapshot();
        #[cfg(test)]
        if let Some(patch) = self.snap_patch {
            patch(&mut self.snap);
        }
        if self.snap.state == PlayState::Playing
            && let Some(t) = self.now.track.clone()
            && self.tracker.played(dt) == Some(scrobble::Event::Scrobble)
        {
            self.report(&t, self.snap.position, PlayReport::Completed);
        }
        self.poll_loads();
        self.ensure_loaded();
        self.media_keys();
        if let Some(t) = &self.toast
            && now >= t.until
        {
            self.toast = None;
        }
        if self.persist && now.duration_since(self.last_save) > Duration::from_secs(20) {
            self.save();
        }
        if self.snap.state == PlayState::Playing {
            // Position readout and progress bar: ~15 fps is plenty.
            self.ctx.request_repaint_after(Duration::from_millis(66));
        }
    }

    fn media_keys(&mut self) {
        let Some(m) = &mut self.media else { return };
        let state = match self.snap.state {
            PlayState::Playing | PlayState::Buffering => 2,
            PlayState::Paused => 1,
            PlayState::Stopped => 0,
        };
        m.set_state(
            state,
            self.snap.position,
            self.now.track.as_ref().map(|t| t.id.clone()),
        );
        let mut keys = Vec::new();
        while let Ok(k) = m.events.try_recv() {
            keys.push(k);
        }
        for k in keys {
            match k {
                Key::Play if self.snap.state == PlayState::Paused => self.toggle_pause(),
                Key::Play => self.toggle_pause_if_stopped(),
                Key::Pause if self.is_playing() => self.toggle_pause(),
                Key::Toggle => self.toggle_pause(),
                Key::Next => self.go_next(),
                Key::Previous => self.go_previous(),
                Key::Stop => self.stop_playback(),
                Key::SeekBy(d) => self
                    .engine
                    .send(Cmd::Seek((self.snap.position + d).max(0.0))),
                Key::SeekTo(p) => self.engine.send(Cmd::Seek(p)),
                Key::Pause => {}
            }
        }
    }

    fn toggle_pause_if_stopped(&mut self) {
        if self.snap.state == PlayState::Stopped {
            self.toggle_pause();
        }
    }

    pub fn save(&mut self) {
        self.last_save = Instant::now();
        if !self.persist {
            return;
        }
        self.cfg.shuffle = self.queue.shuffle();
        self.cfg.repeat = self.queue.repeat();
        if self.cfg_dirty {
            if let Err(e) = store::save(&self.paths, &self.cfg) {
                log::warn!("could not save settings: {e:#}");
            } else {
                self.cfg_dirty = false;
            }
        }
        if self.queue_dirty && self.cfg.settings.restore_queue {
            if let Err(e) = store::save_queue(&self.paths, &self.queue.snapshot()) {
                log::warn!("could not save the queue: {e:#}");
            } else {
                self.queue_dirty = false;
            }
        }
    }

    // ---- actions ---------------------------------------------------------------------------

    pub fn go(&mut self, v: View) {
        if self.view != v {
            let old = std::mem::replace(&mut self.view, v);
            if self.history.last() != Some(&old) {
                self.history.push(old);
            }
            if self.history.len() > 50 {
                self.history.remove(0);
            }
        }
        if self.view == View::Settings {
            self.devices = list_devices();
        }
    }

    pub fn apply(&mut self, act: Act) {
        match act {
            Act::Go(v) => self.go(v),
            Act::Back => {
                if let Some(v) = self.history.pop() {
                    self.view = v;
                }
            }
            Act::PlayTracks(t, i) => self.play_tracks(t, i),
            Act::Enqueue(t) => {
                let n = t.len();
                self.queue.append(t);
                self.queue_dirty = true;
                self.refresh_next();
                self.say(format!("Added {n} to the queue"));
            }
            Act::PlayNext(t) => {
                self.queue.play_next(t);
                self.queue_dirty = true;
                self.refresh_next();
                self.say("Will play next");
            }
            Act::Favorite(kind, id, on) => self.set_favorite(kind, id, on),
            Act::AddToPlaylist(pl, ids) => {
                self.edit_playlist(
                    &pl,
                    PlaylistEdit {
                        add: ids,
                        ..Default::default()
                    },
                    "Added to playlist",
                );
            }
            Act::NewPlaylist(name, ids) => {
                if let Some(b) = self.backend.clone() {
                    let ctx = self.ctx.clone();
                    let r = crate::net::run(&ctx, move || {
                        b.create_playlist(&name, &ids).map_err(|e| format!("{e:#}"))
                    });
                    self.lib.playlists = Load::Idle;
                    self.pending_create = Some(r);
                }
            }
            Act::RemoveFromPlaylist(pl, pos) => {
                self.edit_playlist(
                    &pl,
                    PlaylistEdit {
                        remove: vec![pos],
                        ..Default::default()
                    },
                    "Removed",
                );
                self.lib.playlist.0.clear();
            }
            Act::DeletePlaylist(id) => {
                if let Some(b) = self.backend.clone() {
                    crate::net::spawn(move || {
                        let _ = b.delete_playlist(&id);
                    });
                    self.lib.playlists = Load::Idle;
                    self.view = View::Playlists;
                    self.history.clear();
                }
            }
            Act::RenamePlaylist(id, name) => {
                self.edit_playlist(
                    &id,
                    PlaylistEdit {
                        rename: Some(name),
                        ..Default::default()
                    },
                    "Renamed",
                );
            }
            Act::TogglePause => self.toggle_pause(),
            Act::Next => self.go_next(),
            Act::Previous => self.go_previous(),
            Act::Stop => self.stop_playback(),
            Act::SeekTo(p) => self.engine.send(Cmd::Seek(p)),
            Act::SeekBy(d) => self
                .engine
                .send(Cmd::Seek((self.snap.position + d).max(0.0))),
            Act::SetVolume(v) => {
                self.cfg.settings.volume = v.clamp(0.0, 1.0);
                self.push_engine_settings();
            }
            Act::ToggleShuffle => {
                let on = !self.queue.shuffle();
                self.queue.set_shuffle(on);
                self.cfg.shuffle = on;
                self.cfg_dirty = true;
                self.queue_dirty = true;
                self.refresh_next();
            }
            Act::CycleRepeat => {
                let r = self.queue.repeat().cycle();
                self.queue.set_repeat(r);
                self.cfg.repeat = r;
                self.cfg_dirty = true;
                self.refresh_next();
            }
            Act::JumpQueue(i) => {
                if self.queue.jump(i).is_some() {
                    self.error_streak = 0;
                    self.play_current(0.0);
                }
            }
            Act::RemoveQueue(i) => {
                let was_current = self.queue.current_index() == Some(i);
                self.queue.remove(i);
                self.queue_dirty = true;
                if was_current {
                    if self.queue.current().is_some() {
                        self.play_current(0.0);
                    } else {
                        self.stop_playback();
                    }
                } else {
                    self.refresh_next();
                }
            }
            Act::MoveQueue(from, to) => {
                self.queue.move_item(from, to);
                self.queue_dirty = true;
                self.refresh_next();
            }
            Act::ClearQueue => {
                self.stop_playback();
                self.queue.clear();
                self.queue_dirty = true;
            }
            Act::SetAlbumList(l) => {
                self.lib.list = Some(l);
                self.lib.albums.clear();
                self.lib.albums_done = false;
                self.lib.albums_load = Load::Idle;
            }
            Act::LoadMoreAlbums => {
                if self.lib.albums_load.is_idle() && !self.lib.albums_done {
                    self.load_album_page();
                }
            }
            Act::Reload => self.reload_view(),
            Act::SettingsChanged => {
                self.push_engine_settings();
                self.ctx
                    .set_zoom_factor(self.cfg.settings.ui_scale.clamp(0.75, 2.0));
            }
            Act::SwitchServer(id) => {
                if self.cfg.active_server.as_deref() != Some(&id) {
                    self.stop_playback();
                    self.cfg.active_server = Some(id);
                    self.cfg_dirty = true;
                    self.connect_active();
                    self.view = View::Albums;
                    self.history.clear();
                }
            }
            Act::RemoveServer(id) => {
                let _ = self.secrets.delete(&id);
                let was_active = self.cfg.active_server.as_deref() == Some(&id);
                self.cfg.remove_server(&id);
                self.cfg_dirty = true;
                if was_active {
                    self.stop_playback();
                    self.connect_active();
                }
                self.show_add = self.cfg.servers.is_empty();
            }
            Act::ShowAddServer(on) => self.show_add = on,
            Act::Retry => self.connect_active(),
        }
    }

    pub fn apply_pending(&mut self) {
        let acts = std::mem::take(&mut self.acts);
        for a in acts {
            self.apply(a);
        }
        if let Some(task) = &self.pending_create
            && let Some(r) = task.poll()
        {
            self.pending_create = None;
            match r {
                Ok(p) => {
                    self.say(format!("Created playlist \"{}\"", p.name));
                    self.lib.playlists = Load::Idle;
                }
                Err(e) => self.complain(e),
            }
        }
        if let Some((task, ok)) = &self.pending_edit
            && let Some(r) = task.poll()
        {
            let ok = *ok;
            self.pending_edit = None;
            match r {
                Ok(()) => {
                    self.say(ok);
                    self.lib.playlists = Load::Idle;
                    self.lib.playlist.0.clear();
                }
                Err(e) => self.complain(e),
            }
        }
        if let Some(task) = &self.pending_fav
            && let Some(r) = task.poll()
        {
            self.pending_fav = None;
            if let Err(e) = r {
                self.complain(format!("Could not change the favorite: {e}"));
            }
        }
    }

    fn edit_playlist(&mut self, id: &str, edit: PlaylistEdit, ok: &'static str) {
        let Some(b) = self.backend.clone() else {
            return;
        };
        let id = id.to_string();
        let ctx = self.ctx.clone();
        let task = crate::net::run(&ctx, move || {
            b.edit_playlist(&id, &edit).map_err(|e| format!("{e:#}"))
        });
        self.pending_edit = Some((task, ok));
        self.lib.playlists = Load::Idle;
    }

    fn set_favorite(&mut self, kind: ItemKind, id: String, on: bool) {
        // Show the change at once; the request follows.
        let flag = |starred: &mut bool, same: bool| {
            if same {
                *starred = on;
            }
        };
        if let Some(t) = &mut self.now.track {
            flag(&mut t.starred, kind == ItemKind::Track && t.id == id);
        }
        if let Some((_, tracks)) = self.lib.album.1.ready_mut() {
            for t in tracks {
                flag(&mut t.starred, kind == ItemKind::Track && t.id == id);
            }
        }
        if let Some((a, _)) = self.lib.album.1.ready_mut() {
            flag(&mut a.starred, kind == ItemKind::Album && a.id == id);
        }
        for a in &mut self.lib.albums {
            flag(&mut a.starred, kind == ItemKind::Album && a.id == id);
        }
        self.lib.favorites = Load::Idle;
        if let Some(b) = self.backend.clone() {
            let ctx = self.ctx.clone();
            let task = crate::net::run(&ctx, move || {
                b.set_favorite(kind, &id, on).map_err(|e| format!("{e:#}"))
            });
            self.pending_fav = Some(task);
        }
    }

    /// Keyboard shortcuts. Text fields keep their keys.
    pub fn handle_keys(&mut self, ctx: &egui::Context) {
        use egui::{Key, Modifiers};
        let typing = ctx.egui_wants_keyboard_input();
        let (space, next, prev, vol_up, vol_down, seek_f, seek_b, search, queue, esc) =
            ctx.input(|i| {
                (
                    i.key_pressed(Key::Space) && !i.modifiers.any(),
                    i.modifiers.matches_exact(Modifiers::COMMAND) && i.key_pressed(Key::ArrowRight),
                    i.modifiers.matches_exact(Modifiers::COMMAND) && i.key_pressed(Key::ArrowLeft),
                    i.modifiers.matches_exact(Modifiers::COMMAND) && i.key_pressed(Key::ArrowUp),
                    i.modifiers.matches_exact(Modifiers::COMMAND) && i.key_pressed(Key::ArrowDown),
                    i.modifiers.matches_exact(Modifiers::SHIFT) && i.key_pressed(Key::ArrowRight),
                    i.modifiers.matches_exact(Modifiers::SHIFT) && i.key_pressed(Key::ArrowLeft),
                    i.modifiers.matches_exact(Modifiers::COMMAND) && i.key_pressed(Key::F),
                    i.modifiers.matches_exact(Modifiers::COMMAND) && i.key_pressed(Key::Q),
                    i.key_pressed(Key::Escape),
                )
            });
        if search {
            self.go(View::Search);
            self.focus_search = true;
        }
        if queue {
            self.go(View::Queue);
        }
        if esc && !typing && self.view == View::Playing {
            self.apply(Act::Back);
        }
        if typing {
            return;
        }
        let vol = self.cfg.settings.volume;
        if space {
            self.toggle_pause();
        }
        if next {
            self.go_next();
        }
        if prev {
            self.go_previous();
        }
        if vol_up {
            self.apply(Act::SetVolume((vol + 0.05).min(1.0)));
        }
        if vol_down {
            self.apply(Act::SetVolume((vol - 0.05).max(0.0)));
        }
        if seek_f {
            self.apply(Act::SeekBy(10.0));
        }
        if seek_b {
            self.apply(Act::SeekBy(-10.0));
        }
    }

    /// Final cleanup on exit.
    pub fn shutdown(&mut self) {
        self.finish_tracking();
        self.cfg_dirty = true;
        self.queue_dirty = true;
        self.save();
        self.engine.send(Cmd::Stop);
    }
}
