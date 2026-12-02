//! Hardware media keys and the OS "now playing" widget (SMTC on Windows, MPRIS on Linux,
//! Now Playing on macOS) through souvlaki. Entirely optional: if the OS refuses, the player just
//! works without it.

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};

/// What a media key asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Key {
    Play,
    Pause,
    Toggle,
    Next,
    Previous,
    Stop,
    /// Relative seek in seconds.
    SeekBy(f64),
    SeekTo(f64),
}

pub struct MediaKeys {
    controls: MediaControls,
    pub events: Receiver<Key>,
    last: Option<(Option<String>, u8)>,
}

impl MediaKeys {
    /// `hwnd` is required on Windows and ignored elsewhere.
    pub fn new(hwnd: Option<*mut c_void>, wake: Arc<dyn Fn() + Send + Sync>) -> Option<Self> {
        #[cfg(windows)]
        hwnd?;
        let mut controls = MediaControls::new(PlatformConfig {
            dbus_name: "undertow",
            display_name: "Undertow",
            hwnd,
        })
        .map_err(|e| log::warn!("media keys unavailable: {e:?}"))
        .ok()?;
        let (tx, events) = channel();
        controls
            .attach(handler(tx, wake))
            .map_err(|e| log::warn!("media keys unavailable: {e:?}"))
            .ok()?;
        Some(Self {
            controls,
            events,
            last: None,
        })
    }

    pub fn set_track(&mut self, title: &str, artist: &str, album: &str, duration: f64) {
        let _ = self.controls.set_metadata(MediaMetadata {
            title: Some(title),
            artist: Some(artist),
            album: Some(album),
            cover_url: None,
            duration: Some(Duration::from_secs_f64(duration.max(0.0))),
        });
        self.last = None;
    }

    /// `state`: 0 stopped, 1 paused, 2 playing. Only talks to the OS when something changed.
    pub fn set_state(&mut self, state: u8, position: f64, token: Option<String>) {
        if self.last.as_ref() == Some(&(token.clone(), state)) {
            return;
        }
        self.last = Some((token, state));
        let progress = Some(MediaPosition(Duration::from_secs_f64(position.max(0.0))));
        let _ = self.controls.set_playback(match state {
            2 => MediaPlayback::Playing { progress },
            1 => MediaPlayback::Paused { progress },
            _ => MediaPlayback::Stopped,
        });
    }
}

fn handler(
    tx: Sender<Key>,
    wake: Arc<dyn Fn() + Send + Sync>,
) -> impl Fn(MediaControlEvent) + Send + 'static {
    move |e| {
        let key = match e {
            MediaControlEvent::Play => Key::Play,
            MediaControlEvent::Pause => Key::Pause,
            MediaControlEvent::Toggle => Key::Toggle,
            MediaControlEvent::Next => Key::Next,
            MediaControlEvent::Previous => Key::Previous,
            MediaControlEvent::Stop => Key::Stop,
            MediaControlEvent::Seek(SeekDirection::Forward) => Key::SeekBy(10.0),
            MediaControlEvent::Seek(SeekDirection::Backward) => Key::SeekBy(-10.0),
            MediaControlEvent::SeekBy(SeekDirection::Forward, d) => Key::SeekBy(d.as_secs_f64()),
            MediaControlEvent::SeekBy(SeekDirection::Backward, d) => Key::SeekBy(-d.as_secs_f64()),
            MediaControlEvent::SetPosition(MediaPosition(d)) => Key::SeekTo(d.as_secs_f64()),
            _ => return,
        };
        let _ = tx.send(key);
        wake();
    }
}
