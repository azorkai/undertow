//! When does a play count? The Last.fm convention that Subsonic/Jellyfin users expect: the track
//! is longer than 30 seconds and was played for half its length or 4 minutes, whichever is less.
//! Seeking does not count as listening: only elapsed playing time is added.

/// What the tracker asks the caller to report to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The track started: send "now playing".
    NowPlaying,
    /// The play counts: scrobble it.
    Scrobble,
}

#[derive(Debug, Default)]
pub struct Tracker {
    duration: f64,
    listened: f64,
    announced: bool,
    counted: bool,
    active: bool,
}

pub const MIN_TRACK_SECS: f64 = 30.0;
pub const MAX_THRESHOLD_SECS: f64 = 240.0;

/// Seconds that must be listened to before the play counts.
pub fn threshold(duration: f64) -> Option<f64> {
    (duration > MIN_TRACK_SECS).then(|| (duration * 0.5).min(MAX_THRESHOLD_SECS))
}

impl Tracker {
    /// A new track began (or the same one restarted).
    pub fn start(&mut self, duration: f64) -> Option<Event> {
        *self = Tracker {
            duration,
            active: true,
            announced: true,
            ..Default::default()
        };
        Some(Event::NowPlaying)
    }

    /// `dt` seconds of audio were actually played (not paused, not skipped by seeking).
    pub fn played(&mut self, dt: f64) -> Option<Event> {
        if !self.active || self.counted || dt <= 0.0 {
            return None;
        }
        self.listened += dt;
        if threshold(self.duration).is_some_and(|t| self.listened >= t) {
            self.counted = true;
            return Some(Event::Scrobble);
        }
        None
    }

    pub fn listened(&self) -> f64 {
        self.listened
    }

    pub fn counted(&self) -> bool {
        self.counted
    }

    pub fn announced(&self) -> bool {
        self.announced
    }

    pub fn stop(&mut self) {
        self.active = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_rules() {
        assert_eq!(threshold(20.0), None);
        assert_eq!(threshold(30.0), None);
        assert_eq!(threshold(100.0), Some(50.0));
        assert_eq!(threshold(1000.0), Some(240.0));
    }

    #[test]
    fn counts_once_after_half() {
        let mut t = Tracker::default();
        assert_eq!(t.start(200.0), Some(Event::NowPlaying));
        let mut scrobbles = 0;
        for _ in 0..200 {
            if t.played(1.0) == Some(Event::Scrobble) {
                scrobbles += 1;
            }
        }
        assert_eq!(scrobbles, 1);
        assert!(t.counted());
        assert!((t.listened() - 100.0).abs() < 1.5);
    }

    #[test]
    fn long_track_counts_at_four_minutes() {
        let mut t = Tracker::default();
        t.start(1200.0);
        assert_eq!(t.played(239.0), None);
        assert_eq!(t.played(1.0), Some(Event::Scrobble));
    }

    #[test]
    fn short_tracks_never_count_and_restart_resets() {
        let mut t = Tracker::default();
        t.start(25.0);
        assert_eq!(t.played(25.0), None);
        t.start(100.0);
        assert_eq!(t.played(49.0), None);
        t.start(100.0);
        assert_eq!(t.played(49.0), None, "a restart resets the listened time");
        assert_eq!(t.played(1.0), Some(Event::Scrobble));
    }

    #[test]
    fn stopped_tracker_ignores_time() {
        let mut t = Tracker::default();
        t.start(100.0);
        t.stop();
        assert_eq!(t.played(90.0), None);
    }
}
