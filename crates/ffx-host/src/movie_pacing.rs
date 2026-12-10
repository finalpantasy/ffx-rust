//! Movie frame pacing on a fast screen (`improve.movie_pacing`, docs/improvements.md row F3,
//! docs/frame-timing.md "Movies"). Opt-in: `FFX_MOVIE_PACING=1`, or `MoviePacing=1` in
//! `GameSetting.ini` in a player's run. Unset, nothing here is called.
//!
//! The movies are 29.97 fps content (`NTSC_FPS`). The game takes one decoded frame per update and
//! the sound is an FMOD stream with no A/V clock, so on a 120 or 144 Hz screen a frame stays up for
//! whatever the tick and the refresh happen to give. This module is the schedule: for a screen
//! refresh rate it says how many refreshes each movie frame stays up (the counts differ by at most
//! one and sum to the exact rate, no drift), and which frame the audio clock wants at a time.
//! It does not interpolate. It is the pure part of F3; the present path does not call it yet
//! (docs/frame-timing.md, "Plan").

/// The movies' frame rate: 30000/1001.
pub const NTSC_FPS: f64 = 30_000.0 / 1_001.0;

/// The setting's key in `GameSetting.ini`.
pub const KEY: &str = "MoviePacing";

/// Whether the setting is on: the environment wins over the file's text.
#[must_use]
pub fn enabled(env: Option<&str>, ini: Option<&str>) -> bool {
    fn on(v: &str) -> bool {
        matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes")
    }
    if let Some(v) = env.filter(|v| !v.trim().is_empty()) {
        return on(v);
    }
    ini.is_some_and(|text| {
        text.lines().any(|l| {
            l.split_once('=')
                .is_some_and(|(k, v)| k.trim().eq_ignore_ascii_case(KEY) && on(v))
        })
    })
}

/// How many refreshes of a `refresh_hz` screen movie frame `n` (from 0) stays up: the refreshes
/// that start before the frame's end time minus those before its start, so the counts are
/// `floor(r)` or `ceil(r)` with `r = refresh_hz / NTSC_FPS` and the running total never drifts.
#[must_use]
pub fn refreshes_for_frame(refresh_hz: f64, n: u64) -> u32 {
    let per = refresh_hz / NTSC_FPS;
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let upto = |k: u64| (k as f64 * per).ceil() as u64;
    #[allow(clippy::cast_possible_truncation)]
    {
        (upto(n + 1) - upto(n)) as u32
    }
}

/// The movie frame the audio clock (seconds since the movie's sound started) wants on screen.
/// Negative times show frame 0.
#[must_use]
pub fn frame_at(audio_seconds: f64) -> u64 {
    if audio_seconds <= 0.0 {
        return 0;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        (audio_seconds * NTSC_FPS).floor() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_differ_by_at_most_one_and_do_not_drift() {
        for hz in [60.0, 120.0, 144.0, 165.0, 240.0] {
            let per = hz / NTSC_FPS;
            let mut total = 0u64;
            for n in 0..30_000u64 {
                let c = refreshes_for_frame(hz, n);
                assert!(f64::from(c) >= per.floor() && f64::from(c) <= per.ceil(), "{hz} {n} {c}");
                total += u64::from(c);
            }
            // 30,000 frames last 1,001 s: exactly hz x 1001 refreshes
            let want = (hz * 1001.0).round() as u64;
            assert!(total.abs_diff(want) <= 1, "{hz}: {total} vs {want}");
        }
    }

    #[test]
    fn a_144_hz_screen_alternates_four_and_five() {
        let c: Vec<u32> = (0..10).map(|n| refreshes_for_frame(144.0, n)).collect();
        assert!(c.iter().all(|&x| x == 4 || x == 5));
        assert_eq!(c.iter().sum::<u32>(), 48); // 10 frames = 48.05 refreshes
    }

    #[test]
    fn audio_clock_picks_the_frame() {
        assert_eq!(frame_at(-1.0), 0);
        assert_eq!(frame_at(1.0), 29);
        assert_eq!(frame_at(1001.0), 30_000);
    }

    #[test]
    fn setting_env_wins_over_file() {
        assert!(!enabled(None, None));
        assert!(enabled(Some("1"), None));
        assert!(!enabled(Some("0"), Some("MoviePacing=1")));
        assert!(enabled(None, Some("A=2\r\nmoviepacing = on\n")));
        assert!(!enabled(None, Some("MoviePacing=0")));
    }
}
