//! The game fixes' loader (`docs/fixes.md`): which of `ffx_bridge::fixes`'
//! fixes are on in this run.
//!
//! In a player's run the shipped defaults (all on) apply, then the
//! player's `settings.toml` of the `ffx-rust.fixes` mod, then `FFX_FIXES`.
//! In the harness and in replays the file and the defaults are skipped (the
//! bits stay 0, the original's behavior, so benchmarks, parity and replay
//! gates compare against it) unless `FFX_FIXES` is set.
//!
//! `FFX_FIXES` is `none`, `all`, or a comma list (or `@file`, comma or line
//! separated) of entries read in order: `id` turns a fix on, `-id` off,
//! `none` all off, `all` all on. A list of only `-id` entries starts from
//! the defaults (and the player's file in a player's run), so
//! `FFX_FIXES=-dpi-aware` is "everything as shipped but that one". Any
//! other list starts from none. An unknown id warns and is skipped.

use std::path::Path;

use ffx_bridge::fixes::{self, Fix};
use ffx_mod_settings::Value;

/// The mod folder's id (its settings are `mods/<id>/settings.toml`).
pub const MOD_ID: &str = "ffx-rust.fixes";
/// The settings table of the fixes.
const TABLE: &str = "fixes";
/// The shipped defaults (`mods/ffx-rust.fixes/settings.default.toml`), built
/// into the program so the fixes work in stock mode and without the folder.
pub const DEFAULTS: &str = include_str!("../../../mods/ffx-rust.fixes/settings.default.toml");

/// What a run's fixes are, and what to tell about them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolved {
    /// The bits for [`ffx_bridge::fixes::set`].
    pub bits: u64,
    /// Warnings: unknown ids, values that are no booleans.
    pub warnings: Vec<String>,
}

/// `bits` with the fixes `text` (a settings file) names set to its values.
/// A value that is no boolean leaves the fix as it was (the default).
fn apply_file(mut bits: u64, text: &str, what: &str, warnings: &mut Vec<String>) -> u64 {
    // a byte order mark (Notepad's) would hide the first table's header
    let values = ffx_mod_settings::values(text.trim_start_matches('\u{feff}'));
    for f in Fix::ALL {
        match values.get(&(TABLE.to_owned(), f.id().to_owned())) {
            Some(Value::Bool(true)) => bits |= f.bit(),
            Some(Value::Bool(false)) => bits &= !f.bit(),
            Some(_) => warnings.push(format!(
                "{what}: {} is no true or false, using the default",
                f.id()
            )),
            None => {}
        }
    }
    bits
}

/// The shipped defaults' bits.
#[must_use]
pub fn defaults() -> u64 {
    apply_file(0, DEFAULTS, "defaults", &mut Vec::new())
}

/// The fixes of a run: `file` is the player's `settings.toml` text (read
/// only when `player_run`), `env` the value of `FFX_FIXES`.
#[must_use]
pub fn resolve(player_run: bool, file: Option<&str>, env: Option<&str>) -> Resolved {
    let mut warnings = Vec::new();
    let shipped = defaults();
    let mut current = if player_run { shipped } else { 0 };
    if player_run && let Some(t) = file {
        current = apply_file(current, t, "settings.toml", &mut warnings);
    }
    let Some(tokens) = env.and_then(crate::ports::list_of) else {
        return Resolved {
            bits: current,
            warnings,
        };
    };
    let tokens: Vec<String> = tokens.iter().map(|t| t.to_ascii_lowercase()).collect();
    let only_off = tokens.iter().all(|t| t.starts_with('-'));
    let mut bits = if !only_off {
        0
    } else if player_run {
        current
    } else {
        shipped
    };
    for t in &tokens {
        let (off, id) = t
            .strip_prefix('-')
            .map_or((false, t.as_str()), |i| (true, i));
        let mask = match (id, off) {
            ("all", false) => Some(fixes::bits_of(&Fix::ALL)),
            ("none", false) | ("all", true) => {
                bits = 0;
                continue;
            }
            _ => Fix::from_id(id).map(Fix::bit),
        };
        match mask {
            Some(m) if off => bits &= !m,
            Some(m) => bits |= m,
            None => warnings.push(format!("FFX_FIXES: unknown fix {t}, skipped")),
        }
    }
    Resolved { bits, warnings }
}

/// [`resolve`] with the file read from `settings` (the folder with
/// `GameSetting.ini`): `mods/ffx-rust.fixes/settings.toml`.
#[must_use]
pub fn resolve_from(settings: Option<&Path>, player_run: bool, env: Option<&str>) -> Resolved {
    let text = settings.filter(|_| player_run).and_then(|d| {
        std::fs::read_to_string(d.join("mods").join(MOD_ID).join("settings.toml")).ok()
    });
    resolve(player_run, text.as_deref(), env)
}

/// Sets the run's fixes, once at start, before the table is used.
/// `player_run`: a player's run (no harness, no replay).
pub fn load(settings: Option<&Path>, player_run: bool) -> u64 {
    let env = std::env::var("FFX_FIXES").ok();
    let r = resolve_from(settings, player_run, env.as_deref());
    for w in &r.warnings {
        crate::log::note(&format!("fixes: {w}"));
    }
    fixes::set(r.bits);
    let on: Vec<&str> = fixes::fixes_in(r.bits).into_iter().map(Fix::id).collect();
    crate::log::note(&if on.is_empty() {
        "fixes: none on".to_owned()
    } else {
        format!("fixes on: {}", on.join(", "))
    });
    r.bits
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: u64 = (1 << Fix::ALL.len()) - 1;

    fn file(body: &str) -> String {
        format!("[fixes]\n{body}\n")
    }

    #[test]
    fn registry_matches_the_defaults_file() {
        let values = ffx_mod_settings::values(DEFAULTS);
        let keys: Vec<&str> = values
            .keys()
            .filter(|(t, _)| t == TABLE)
            .map(|(_, k)| k.as_str())
            .collect();
        assert_eq!(keys.len(), Fix::ALL.len(), "{keys:?}");
        for k in keys {
            let f = Fix::from_id(k).unwrap_or_else(|| panic!("{k} is no Fix"));
            assert_eq!(f.id(), k);
            assert_eq!(values[&(TABLE.to_owned(), k.to_owned())], Value::Bool(true));
        }
        for f in Fix::ALL {
            assert!(values.contains_key(&(TABLE.to_owned(), f.id().to_owned())));
        }
        // the player-facing schema lists them all, each marked for a restart
        let groups = ffx_mod_settings::schema(DEFAULTS);
        let settings: Vec<_> = groups.iter().flat_map(|g| &g.settings).collect();
        assert_eq!(settings.len(), Fix::ALL.len());
        assert!(settings.iter().all(|s| s.restart));
    }

    #[test]
    fn player_run_has_the_defaults_on() {
        let r = resolve(true, None, None);
        assert_eq!(r.bits, ALL);
        assert!(r.warnings.is_empty());
    }

    #[test]
    fn the_file_turns_one_off() {
        let r = resolve(true, Some(&file("dpi-aware = false")), None);
        assert_eq!(r.bits, ALL & !Fix::DpiAware.bit());
    }

    #[test]
    fn env_overrides_the_file() {
        let t = file("dpi-aware = false");
        let r = resolve(true, Some(&t), Some("dpi-aware,rumble-graded"));
        assert_eq!(r.bits, Fix::DpiAware.bit() | Fix::RumbleGraded.bit());
        assert_eq!(resolve(true, Some(&t), Some("all")).bits, ALL);
        assert_eq!(resolve(true, Some(&t), Some("none")).bits, 0);
    }

    #[test]
    fn harness_skips_the_file_and_the_defaults() {
        let t = file("dpi-aware = true");
        assert_eq!(resolve(false, Some(&t), None).bits, 0);
        assert_eq!(resolve(false, Some(&t), Some("")).bits, 0);
        // only the environment turns one on there
        assert_eq!(
            resolve(false, Some(&t), Some("farplane-video")).bits,
            Fix::FarplaneVideo.bit()
        );
    }

    #[test]
    fn minus_entries_start_from_the_defaults() {
        let off = Fix::DpiAware.bit() | Fix::RumbleGraded.bit();
        assert_eq!(
            resolve(true, None, Some("-dpi-aware, -rumble-graded")).bits,
            ALL & !off
        );
        // the player's file counts in a player's run, not in the harness
        let t = file("farplane-video = false");
        assert_eq!(
            resolve(true, Some(&t), Some("-dpi-aware")).bits,
            ALL & !Fix::FarplaneVideo.bit() & !Fix::DpiAware.bit()
        );
        assert_eq!(
            resolve(false, Some(&t), Some("-dpi-aware")).bits,
            ALL & !Fix::DpiAware.bit()
        );
        // in order: all, then one off; a plain id first starts from none
        assert_eq!(
            resolve(true, None, Some("all,-dpi-aware")).bits,
            ALL & !Fix::DpiAware.bit()
        );
        assert_eq!(
            resolve(true, None, Some("rumble-graded,-rumble-graded")).bits,
            0
        );
    }

    #[test]
    fn unknown_ids_warn_and_are_skipped() {
        let r = resolve(true, None, Some("rumble-graded,bogus,-nope"));
        assert_eq!(r.bits, Fix::RumbleGraded.bit());
        assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("bogus"));
        // case does not matter
        assert_eq!(
            resolve(true, None, Some("Rumble-Graded")).bits,
            Fix::RumbleGraded.bit()
        );
    }

    #[test]
    fn a_non_boolean_value_is_the_default_with_a_warning() {
        let t = file("dpi-aware = \"no\"\nrumble-graded = 0\nfarplane-video = false\nstray = true");
        let r = resolve(true, Some(&t), None);
        assert_eq!(r.bits, ALL & !Fix::FarplaneVideo.bit());
        assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
    }

    #[test]
    fn a_byte_order_mark_and_junk_do_not_stop_the_load() {
        let t = format!("\u{feff}{}", file("dpi-aware = false"));
        assert_eq!(
            resolve(true, Some(&t), None).bits,
            ALL & !Fix::DpiAware.bit()
        );
        let junk = "[fixes\n= = =\ndpi-aware = false = true\n\u{0}\u{1}[[";
        assert_eq!(resolve(true, Some(junk), None).bits, ALL);
        assert_eq!(resolve(true, None, Some("-all")).bits, 0);
    }

    #[test]
    fn the_shipped_folder_is_a_mod_without_code() {
        let root = std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../mods"));
        let found = crate::mods::discover(&[root]);
        let m = found.iter().find(|m| m.id == MOD_ID).expect("listed");
        assert!(m.manifest.assembly.is_none());
        assert!(m.manifest.enabled.unwrap_or(true));
        assert!(m.has_manifest);
    }

    #[test]
    fn reads_the_players_file_from_the_settings_folder() {
        let dir = std::env::temp_dir().join(format!("ffx-fixes-test-{}", std::process::id()));
        let mods = dir.join("mods").join(MOD_ID);
        std::fs::create_dir_all(&mods).unwrap();
        std::fs::write(
            mods.join("settings.toml"),
            file("keep-display-awake = false"),
        )
        .unwrap();
        let want = ALL & !Fix::KeepDisplayAwake.bit();
        assert_eq!(resolve_from(Some(&dir), true, None).bits, want);
        assert_eq!(resolve_from(Some(&dir), false, None).bits, 0);
        assert_eq!(resolve_from(Some(&dir.join("none")), true, None).bits, ALL);
        assert_eq!(resolve_from(None, true, None).bits, ALL);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
