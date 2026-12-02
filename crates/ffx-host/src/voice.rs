//! The voice language's loader (`docs/voice-language.md`): whether the
//! voices, sound effects and movies are Japanese whatever the text.
//!
//! The setting is `VoiceLanguage=` in `GameSetting.ini` (`follow`, the
//! default, or `jp`; the launcher's SETTING dialog writes it) and
//! `FFX_VOICE_LANGUAGE`, which wins over the file in every kind of run. The
//! file is read in a player's run only: the harness, the replays and their
//! gates play the original's languages unless the variable says otherwise,
//! as the fixes do (`docs/fixes.md`).

use std::path::Path;

use ffx_bridge::voice::{self, Voice};

/// The key in `GameSetting.ini`.
pub const KEY: &str = "VoiceLanguage";

/// The value of `key` in the text of an ini file: the first `key = value`
/// line (the key's case does not matter), as the launcher reads them. A
/// byte order mark before the first line is skipped.
#[must_use]
pub fn ini_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.trim_start_matches('\u{feff}').lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        k.trim().eq_ignore_ascii_case(key).then(|| v.trim())
    })
}

/// A run's voice language and the warnings about values it could not read.
/// `ini` is the text of `GameSetting.ini` (read only when `player_run`),
/// `env` the value of `FFX_VOICE_LANGUAGE`.
#[must_use]
pub fn resolve(player_run: bool, ini: Option<&str>, env: Option<&str>) -> (Voice, Vec<String>) {
    let mut warnings = Vec::new();
    let mut now = Voice::Follow;
    if player_run && let Some(v) = ini.and_then(|t| ini_value(t, KEY)) {
        match Voice::from_id(v) {
            Some(x) => now = x,
            None => warnings.push(format!(
                "GameSetting.ini: {KEY}={v} is unknown (follow, jp), using follow"
            )),
        }
    }
    if let Some(v) = env {
        match Voice::from_id(v) {
            Some(x) => now = x,
            None => warnings.push(format!(
                "FFX_VOICE_LANGUAGE={v} is unknown (follow, jp), skipped"
            )),
        }
    }
    (now, warnings)
}

/// Sets the run's voice language, once at start, before the game boots.
/// `settings` is the folder with `GameSetting.ini`; `player_run`: a
/// player's run (no harness, no replay).
pub fn load(settings: Option<&Path>, player_run: bool) {
    let ini = settings
        .filter(|_| player_run)
        .and_then(|d| std::fs::read(d.join("GameSetting.ini")).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    let env = std::env::var("FFX_VOICE_LANGUAGE").ok();
    let (v, warnings) = resolve(player_run, ini.as_deref(), env.as_deref());
    for w in &warnings {
        crate::log::note(&format!("voice language: {w}"));
    }
    voice::set(v);
    crate::log::note(&format!("voice language: {}", v.id()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_read_whatever_its_case_and_spacing() {
        assert_eq!(
            ini_value("Language=en\r\nVoiceLanguage=jp\r\n", KEY),
            Some("jp")
        );
        assert_eq!(ini_value("voicelanguage = JP \n", KEY), Some("JP"));
        assert_eq!(ini_value("\u{feff}VoiceLanguage=jp", KEY), Some("jp"));
        assert_eq!(ini_value("Language=en\n", KEY), None);
    }

    #[test]
    fn a_player_run_reads_the_file_and_other_runs_do_not() {
        let ini = "Language=en\nVoiceLanguage=jp\n";
        assert_eq!(resolve(true, Some(ini), None).0, Voice::Japanese);
        assert_eq!(resolve(false, Some(ini), None).0, Voice::Follow);
        assert_eq!(resolve(true, None, None).0, Voice::Follow);
        assert_eq!(resolve(true, Some("Language=en\n"), None).0, Voice::Follow);
    }

    #[test]
    fn the_variable_wins_in_every_kind_of_run() {
        let ini = "VoiceLanguage=jp\n";
        assert_eq!(resolve(true, Some(ini), Some("follow")).0, Voice::Follow);
        assert_eq!(resolve(false, None, Some("jp")).0, Voice::Japanese);
        assert_eq!(resolve(true, None, Some("JP")).0, Voice::Japanese);
    }

    #[test]
    fn an_unknown_value_warns_and_keeps_the_default() {
        let (v, w) = resolve(true, Some("VoiceLanguage=en\n"), None);
        assert_eq!((v, w.len()), (Voice::Follow, 1));
        let (v, w) = resolve(false, None, Some("klingon"));
        assert_eq!((v, w.len()), (Voice::Follow, 1));
        // a bad variable leaves what the file said
        let (v, w) = resolve(true, Some("VoiceLanguage=jp\n"), Some("klingon"));
        assert_eq!((v, w.len()), (Voice::Japanese, 1));
    }
}
