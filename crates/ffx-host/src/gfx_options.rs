//! The graphics improvements a player turns on (`docs/graphics-options.md`).
//!
//! | Option | Setting (`mods/ffx-rust.improvements`) | Variable | Off |
//! | --- | --- | --- | --- |
//! | internal resolution scale | `improve.render_scale`, percent 25..=400 | `FFX_RENDER_SCALE` | 100 |
//!
//! The player's file (`mods/ffx-rust.improvements/settings.toml` beside
//! `GameSetting.ini`) is read in a player's run only; the variable wins in
//! every kind of run, so the harness and replays see the original unless it
//! is set. A value outside the range is 100 with a warning in the log.

use std::path::Path;

use ffx_mod_settings::Value;

/// The mod's id.
pub const MOD_ID: &str = "ffx-rust.improvements";
/// The shipped defaults, built in.
pub const DEFAULTS: &str = include_str!("../../../mods/ffx-rust.improvements/settings.default.toml");

/// A run's scale and the warnings about values it could not read. `file` is
/// the player's settings text (read only when `player_run`), `env` the value
/// of `FFX_RENDER_SCALE`.
#[must_use]
pub fn resolve_scale(player_run: bool, file: Option<&str>, env: Option<&str>) -> (u32, Vec<String>) {
    use ffx_bridge::render_scale::{MAX, MIN};
    let mut warnings = Vec::new();
    let mut pct = 100;
    let mut take = |what: &str, v: Option<i64>| match v.and_then(|n| u32::try_from(n).ok()) {
        Some(n) if (MIN..=MAX).contains(&n) => pct = n,
        _ => warnings.push(format!(
            "{what} is not a whole percent in {MIN}..={MAX}, using 100"
        )),
    };
    if player_run
        && let Some(t) = file
        && let Some(v) = ffx_mod_settings::values(t.trim_start_matches('\u{feff}'))
            .get(&("improve".to_owned(), "render_scale".to_owned()))
    {
        take(
            "improve.render_scale",
            if let Value::Int(n) = v { Some(*n) } else { None },
        );
    }
    if let Some(v) = env.filter(|v| !v.trim().is_empty()) {
        take("FFX_RENDER_SCALE", v.trim().parse().ok());
    }
    (pct, warnings)
}

/// Applies the options, once at start before the game boots. `settings` is
/// the folder with `GameSetting.ini`.
pub fn load(settings: Option<&Path>, player_run: bool) {
    let file = settings.filter(|_| player_run).and_then(|d| {
        std::fs::read_to_string(d.join("mods").join(MOD_ID).join("settings.toml")).ok()
    });
    let env = std::env::var("FFX_RENDER_SCALE").ok();
    let (pct, warnings) = resolve_scale(player_run, file.as_deref(), env.as_deref());
    for w in &warnings {
        crate::log::note(&format!("graphics: {w}"));
    }
    if pct != 100 {
        ffx_bridge::render_scale::set_pct(pct);
        crate::log::note(&format!("graphics: internal resolution {pct}%"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_default_is_off() {
        let (p, w) = resolve_scale(true, Some(DEFAULTS), None);
        assert_eq!((p, w.len()), (100, 0));
        let groups = ffx_mod_settings::schema(DEFAULTS);
        let s: Vec<_> = groups.iter().flat_map(|g| &g.settings).collect();
        assert_eq!(s.len(), 1);
        assert!(s[0].restart);
    }

    #[test]
    fn file_in_a_player_run_only() {
        let t = "[improve]\nrender_scale = 150\n";
        assert_eq!(resolve_scale(true, Some(t), None).0, 150);
        assert_eq!(resolve_scale(false, Some(t), None).0, 100);
    }

    #[test]
    fn env_wins_and_bad_values_warn() {
        let t = "[improve]\nrender_scale = 150\n";
        assert_eq!(resolve_scale(true, Some(t), Some("200")).0, 200);
        let (p, w) = resolve_scale(true, Some("[improve]\nrender_scale = 9\n"), None);
        assert_eq!((p, w.len()), (100, 1));
        assert_eq!(resolve_scale(false, None, Some("x")).1.len(), 1);
    }
}
