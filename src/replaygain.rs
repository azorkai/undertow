//! ReplayGain: turn the gain/peak tags of a track into one linear factor.

use serde::{Deserialize, Serialize};

use crate::model::ReplayGainInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GainMode {
    /// Untouched samples: required for bit-perfect output.
    #[default]
    Off,
    Track,
    Album,
}

impl GainMode {
    pub fn label(self) -> &'static str {
        match self {
            GainMode::Off => "Off (bit-perfect)",
            GainMode::Track => "Track gain",
            GainMode::Album => "Album gain",
        }
    }
}

pub fn db_to_linear(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

pub fn linear_to_db(x: f32) -> f32 {
    20.0 * x.max(1e-9).log10()
}

/// Linear factor to apply to the samples. `1.0` means "leave the samples alone".
///
/// * `fallback_db`: gain for tracks that carry no ReplayGain data (usually a negative preamp).
/// * The factor never lifts the track's peak above full scale (no clipping, no limiter needed).
pub fn factor(info: &ReplayGainInfo, mode: GainMode, preamp_db: f32, fallback_db: f32) -> f32 {
    let (gain, peak) = match mode {
        GainMode::Off => return 1.0,
        GainMode::Track => (
            info.track_gain.or(info.album_gain),
            info.track_peak.or(info.album_peak),
        ),
        GainMode::Album => (
            info.album_gain.or(info.track_gain),
            info.album_peak.or(info.track_peak),
        ),
    };
    let db = match gain {
        Some(g) => g + preamp_db,
        None => fallback_db,
    };
    let mut f = db_to_linear(db);
    if let Some(p) = peak.filter(|p| *p > 0.0) {
        f = f.min(1.0 / p);
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(track: Option<f32>, album: Option<f32>, peak: Option<f32>) -> ReplayGainInfo {
        ReplayGainInfo {
            track_gain: track,
            album_gain: album,
            track_peak: peak,
            album_peak: peak,
        }
    }

    #[test]
    fn off_is_exactly_one() {
        assert_eq!(
            factor(&info(Some(-9.0), None, None), GainMode::Off, 3.0, -6.0),
            1.0
        );
    }

    #[test]
    fn db_conversions() {
        assert!((db_to_linear(-6.0206) - 0.5).abs() < 1e-3);
        assert!((linear_to_db(0.5) + 6.0206).abs() < 1e-3);
    }

    #[test]
    fn track_gain_with_preamp() {
        let f = factor(&info(Some(-6.0), None, None), GainMode::Track, 0.0, 0.0);
        assert!((f - db_to_linear(-6.0)).abs() < 1e-6);
        let f = factor(&info(Some(-6.0), None, None), GainMode::Track, 2.0, 0.0);
        assert!((f - db_to_linear(-4.0)).abs() < 1e-6);
    }

    #[test]
    fn album_mode_falls_back_to_track_gain_and_back() {
        let f = factor(&info(Some(-3.0), None, None), GainMode::Album, 0.0, 0.0);
        assert!((f - db_to_linear(-3.0)).abs() < 1e-6);
        let f = factor(&info(None, Some(-5.0), None), GainMode::Track, 0.0, 0.0);
        assert!((f - db_to_linear(-5.0)).abs() < 1e-6);
    }

    #[test]
    fn peak_prevents_clipping() {
        // +6 dB on a track whose peak is 0.8 would clip: cap at 1/0.8.
        let f = factor(&info(Some(6.0), None, Some(0.8)), GainMode::Track, 0.0, 0.0);
        assert!((f - 1.25).abs() < 1e-6);
    }

    #[test]
    fn untagged_tracks_use_the_fallback() {
        let f = factor(&info(None, None, None), GainMode::Track, 0.0, -6.0);
        assert!((f - db_to_linear(-6.0)).abs() < 1e-6);
    }
}
