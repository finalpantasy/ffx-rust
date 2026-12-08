//! The game fixes' loader (`docs/fixes.md`): which of `ffx_bridge::fixes`'
//! fixes are on in this run.
//!
//! In a player's run the shipped defaults (all on) apply, then the
//! player's `settings.toml` of the `ffx-rust.fixes` mod, then `FFX_FIXES`.
//! The mod's own switch (`mods.toml`, the F8 window, the launcher) turns the
//! defaults and the file off at once; `FFX_FIXES` still wins over it.
//! In the harness and in replays the file and the defaults are skipped (the
//! bits stay 0, the original's behavior, so benchmarks, parity and replay
//! gates compare against it) unless `FFX_FIXES` is set.
//!
//! `FFX_FIXES` is `none`, `all`, or a comma list (or `@file`, comma or line
//! separated) of entries read in order: `id` turns a fix on, `-id` off,
//! `none` all off, `all` all on. A list of only `-id` entries starts from
//! the defaults (and the player's file in a player's run), so
//! `FFX_FIXES=-dpi-aware` is "everything as shipped but that one". Any
//! other list starts from none. An unknown id warns and is skipped. An
//! `@file` that cannot be read warns and leaves the run's fixes as they
//! would be without `FFX_FIXES`.

use std::path::{Path, PathBuf};

use ffx_bridge::fixes::{self, Fix};
use ffx_mod_settings::Value;

/// The mod folder's id (its settings are `mods/<id>/settings.toml`).
pub const MOD_ID: &str = "ffx-rust.fixes";
/// The settings table of the fixes.
const TABLE: &str = "fixes";
/// The shipped defaults (`mods/ffx-rust.fixes/settings.default.toml`), built
/// into the program so the fixes work in stock mode and without the folder.
pub const DEFAULTS: &str = include_str!("../../../mods/ffx-rust.fixes/settings.default.toml");

/// Whether this start is a player's run: `plain_start` (a start with no
/// arguments, or the launcher's with `FFX_LAUNCH_DEFAULT_MODS=1`), and
/// neither under the test harness nor a replay. Everything else (the harness, replays, benchmarks) runs without
/// fixes and mods unless the environment says, so it compares with the
/// original game.
#[must_use]
pub fn is_player_run(plain_start: bool, harness: bool, replay: bool) -> bool {
    plain_start && !harness && !replay
}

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

/// The ids `env` (the value of `FFX_FIXES`) lists, in order, or `None` when
/// it lists nothing to apply: empty, or an `@file` that cannot be read or
/// holds no entry (each of the last two with a warning).
fn env_tokens(env: &str, warnings: &mut Vec<String>) -> Option<Vec<String>> {
    let Some(path) = env.trim().strip_prefix('@') else {
        return split_tokens(env);
    };
    let path = path.trim();
    let read = if path.is_empty() {
        Err("no path after @".to_owned())
    } else {
        std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))
    };
    let text = match read {
        Ok(t) => t.trim_start_matches('\u{feff}').replace(['\r', '\n'], ","),
        Err(e) => {
            warnings.push(format!("FFX_FIXES: {e}; ignored"));
            return None;
        }
    };
    let tokens = split_tokens(&text);
    if tokens.is_none() {
        warnings.push(format!("FFX_FIXES: {path} lists no fix; ignored"));
    }
    tokens
}

/// The comma separated entries of `text`, trimmed and lower case; `None`
/// when there is none.
fn split_tokens(text: &str) -> Option<Vec<String>> {
    let l: Vec<String> = text
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    (!l.is_empty()).then_some(l)
}

/// The fixes of a run: `file` is the player's `settings.toml` text (read
/// only when `player_run`), `env` the value of `FFX_FIXES`.
#[must_use]
pub fn resolve(player_run: bool, file: Option<&str>, env: Option<&str>) -> Resolved {
    resolve_with(player_run, true, file, env)
}

/// [`resolve`] with the mod's switch: `mod_on` false (turned off in
/// `mods.toml` or its `mod.toml`) leaves a player's run without the
/// defaults and the file, as the harness is; `FFX_FIXES` still applies.
#[must_use]
pub fn resolve_with(
    player_run: bool,
    mod_on: bool,
    file: Option<&str>,
    env: Option<&str>,
) -> Resolved {
    let mut warnings = Vec::new();
    let shipped = defaults();
    let from_defaults = player_run && mod_on;
    let mut current = if from_defaults { shipped } else { 0 };
    if from_defaults && let Some(t) = file {
        current = apply_file(current, t, "settings.toml", &mut warnings);
    }
    let Some(tokens) = env.and_then(|e| env_tokens(e, &mut warnings)) else {
        return Resolved {
            bits: current,
            warnings,
        };
    };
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

/// Whether the `ffx-rust.fixes` mod is turned on: the player's `mods.toml`
/// (in `settings`), else the folder's `mod.toml` found in `roots`. A
/// package without the folder counts as on (the defaults are built in).
#[must_use]
pub fn mod_enabled(roots: &[PathBuf], settings: Option<&Path>) -> bool {
    let file = settings
        .and_then(|d| std::fs::read_to_string(d.join("mods.toml")).ok())
        .map(|t| ffx_mod_settings::ModsFile::parse(&t))
        .unwrap_or_default();
    let manifest_on = crate::mods::discover(roots)
        .iter()
        .find(|m| m.id == MOD_ID)
        .is_none_or(crate::mods::Mod::default_on);
    file.enabled(MOD_ID, manifest_on)
}

/// [`resolve_with`] with the file read from `settings` (the folder with
/// `GameSetting.ini`): `mods/ffx-rust.fixes/settings.toml`.
#[must_use]
pub fn resolve_from(
    settings: Option<&Path>,
    player_run: bool,
    mod_on: bool,
    env: Option<&str>,
) -> Resolved {
    let text = settings.filter(|_| player_run && mod_on).and_then(|d| {
        std::fs::read_to_string(d.join("mods").join(MOD_ID).join("settings.toml")).ok()
    });
    resolve_with(player_run, mod_on, text.as_deref(), env)
}

/// Sets the run's fixes, once at start, before the table is used.
/// `player_run`: a player's run (no harness, no replay). `roots`: the mod
/// folders (for the mod's own switch).
pub fn load(roots: &[PathBuf], settings: Option<&Path>, player_run: bool) -> u64 {
    let env = std::env::var("FFX_FIXES").ok();
    let mod_on = !player_run || mod_enabled(roots, settings);
    if !mod_on {
        crate::log::note(
            "fixes: the ffx-rust.fixes mod is turned off; none on unless FFX_FIXES says",
        );
    }
    let r = resolve_from(settings, player_run, mod_on, env.as_deref());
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
    /// The shipped defaults: every fix but the player's options, which
    /// are off until turned on.
    const SHIPPED: u64 = ALL & !Fix::Ultrawide.bit();

    fn file(body: &str) -> String {
        format!("[fixes]\n{body}\n")
    }

    #[test]
    fn only_a_players_start_is_a_player_run() {
        assert!(is_player_run(true, false, false));
        // the harness and replays compare with the original: never fixes
        assert!(!is_player_run(true, true, false));
        assert!(!is_player_run(true, false, true));
        assert!(!is_player_run(false, false, false));
        // so a harness start resolves to the original's behavior
        let run = is_player_run(true, true, false);
        assert_eq!(resolve(run, Some(&file("dpi-aware = true")), None).bits, 0);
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
            // on by default but the player's options (`ultrawide`)
            assert_eq!(
                values[&(TABLE.to_owned(), k.to_owned())],
                Value::Bool(f != Fix::Ultrawide)
            );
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
        assert_eq!(r.bits, SHIPPED);
        assert!(r.warnings.is_empty());
    }

    #[test]
    fn the_file_turns_one_off() {
        let r = resolve(true, Some(&file("dpi-aware = false")), None);
        assert_eq!(r.bits, SHIPPED & !Fix::DpiAware.bit());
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
            SHIPPED & !off
        );
        // the player's file counts in a player's run, not in the harness
        let t = file("farplane-video = false");
        assert_eq!(
            resolve(true, Some(&t), Some("-dpi-aware")).bits,
            SHIPPED & !Fix::FarplaneVideo.bit() & !Fix::DpiAware.bit()
        );
        assert_eq!(
            resolve(false, Some(&t), Some("-dpi-aware")).bits,
            SHIPPED & !Fix::DpiAware.bit()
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
        assert_eq!(r.bits, SHIPPED & !Fix::FarplaneVideo.bit());
        assert_eq!(r.warnings.len(), 2, "{:?}", r.warnings);
    }

    #[test]
    fn a_byte_order_mark_and_junk_do_not_stop_the_load() {
        let t = format!("\u{feff}{}", file("dpi-aware = false"));
        assert_eq!(
            resolve(true, Some(&t), None).bits,
            SHIPPED & !Fix::DpiAware.bit()
        );
        let junk = "[fixes\n= = =\ndpi-aware = false = true\n\u{0}\u{1}[[";
        assert_eq!(resolve(true, Some(junk), None).bits, SHIPPED);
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
    fn the_package_ships_the_folder() {
        // without it the launcher and the F8 window list no "Game fixes"
        let list = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tools/release/bundled-mods.txt"
        ))
        .unwrap();
        assert!(
            list.lines().any(|l| l.trim() == MOD_ID),
            "tools/release/bundled-mods.txt lacks {MOD_ID}"
        );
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
        let want = SHIPPED & !Fix::KeepDisplayAwake.bit();
        assert_eq!(resolve_from(Some(&dir), true, true, None).bits, want);
        assert_eq!(resolve_from(Some(&dir), false, true, None).bits, 0);
        assert_eq!(
            resolve_from(Some(&dir.join("none")), true, true, None).bits,
            SHIPPED
        );
        assert_eq!(resolve_from(None, true, true, None).bits, SHIPPED);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A scratch folder for one test, removed at the end.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("ffx-fixes-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
        fn write(&self, name: &str, text: &str) -> String {
            let p = self.0.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            p.to_string_lossy().into_owned()
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_env_file_lists_fixes_by_commas_or_lines() {
        let d = Scratch::new("list");
        let f = d.write(
            "list.txt",
            "\u{feff}dpi-aware\r\nRumble-Graded, keep-display-awake\r\n",
        );
        let r = resolve(false, None, Some(&format!("@{f}")));
        assert_eq!(
            r.bits,
            Fix::DpiAware.bit() | Fix::RumbleGraded.bit() | Fix::KeepDisplayAwake.bit()
        );
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let off = d.write("off.txt", "-dpi-aware\n");
        assert_eq!(
            resolve(true, None, Some(&format!("@{off}"))).bits,
            SHIPPED & !Fix::DpiAware.bit()
        );
    }

    #[test]
    fn a_missing_env_file_warns_and_keeps_the_runs_fixes() {
        let d = Scratch::new("missing");
        let gone = d.0.join("not-there.txt");
        let env = format!("@{}", gone.display());
        // a player's run: the defaults stay on (not a silent all-off)
        let r = resolve(true, None, Some(&env));
        assert_eq!(r.bits, SHIPPED);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(
            r.warnings[0].starts_with("FFX_FIXES: cannot read "),
            "{:?}",
            r.warnings
        );
        assert!(r.warnings[0].contains("not-there.txt"), "{:?}", r.warnings);
        // the player's file still counts
        let t = file("dpi-aware = false");
        assert_eq!(
            resolve(true, Some(&t), Some(&env)).bits,
            SHIPPED & !Fix::DpiAware.bit()
        );
        // the harness stays the original's behavior
        let r = resolve(false, None, Some(&env));
        assert_eq!(r.bits, 0);
        assert_eq!(r.warnings.len(), 1);
    }

    #[test]
    fn an_empty_env_file_or_path_warns() {
        let d = Scratch::new("empty");
        let f = d.write("empty.txt", "\n  \r\n");
        let r = resolve(true, None, Some(&format!("@{f}")));
        assert_eq!(r.bits, SHIPPED);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("lists no fix"), "{:?}", r.warnings);
        let r = resolve(true, None, Some("@"));
        assert_eq!(r.bits, SHIPPED);
        assert!(r.warnings[0].contains("no path"), "{:?}", r.warnings);
        // an empty value is the same as unset, with no warning
        assert_eq!(resolve(true, None, Some("")).warnings, Vec::<String>::new());
    }

    #[test]
    fn the_mod_switch_off_means_no_defaults_and_no_file() {
        let t = file("dpi-aware = true");
        let r = resolve_with(true, false, Some(&t), None);
        assert_eq!(r.bits, 0);
        assert_eq!(r.warnings, Vec::<String>::new());
        // FFX_FIXES wins over the switch, as over the file
        assert_eq!(resolve_with(true, false, None, Some("all")).bits, ALL);
        assert_eq!(
            resolve_with(true, false, None, Some("rumble-graded")).bits,
            Fix::RumbleGraded.bit()
        );
        // a list of only `-id` entries removes from what the run has: nothing
        assert_eq!(resolve_with(true, false, None, Some("-dpi-aware")).bits, 0);
        // on, it is the player's run as before
        assert_eq!(resolve_with(true, true, None, None).bits, SHIPPED);
    }

    #[test]
    fn the_mod_switch_off_skips_the_players_file() {
        let d = Scratch::new("off");
        d.write(
            &format!("mods/{MOD_ID}/settings.toml"),
            &file("dpi-aware = false"),
        );
        assert_eq!(
            resolve_from(Some(&d.0), true, true, None).bits,
            SHIPPED & !Fix::DpiAware.bit()
        );
        assert_eq!(resolve_from(Some(&d.0), true, false, None).bits, 0);
    }

    #[test]
    fn the_mods_switch_is_read_from_mods_toml_and_the_manifest() {
        let shipped = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../mods"));
        let d = Scratch::new("switch");
        let roots = [shipped];
        // no mods.toml: the shipped mod.toml says enabled
        assert!(mod_enabled(&roots, Some(&d.0)));
        assert!(mod_enabled(&roots, None));
        // no folder at all (an older package): on, the defaults are built in
        assert!(mod_enabled(&[], Some(&d.0)));
        // the F8 window and the launcher write this
        d.write("mods.toml", "order = []\ndisabled = [\"ffx-rust.fixes\"]\n");
        assert!(!mod_enabled(&roots, Some(&d.0)));
        assert!(!mod_enabled(&[], Some(&d.0)));
        // another mod turned off does not touch it
        d.write("mods.toml", "disabled = [\"yuta.fps-unlock\"]\n");
        assert!(mod_enabled(&roots, Some(&d.0)));
        // a folder whose mod.toml says enabled = false is off until listed
        let own = Scratch::new("own");
        own.write(
            &format!("{MOD_ID}/mod.toml"),
            "id = \"ffx-rust.fixes\"\nname = \"Game fixes\"\napi = 1\nenabled = false\n",
        );
        let roots = [own.0.clone()];
        let blank = Scratch::new("blank");
        assert!(!mod_enabled(&roots, Some(&blank.0)));
        blank.write("mods.toml", "order = [\"ffx-rust.fixes\"]\n");
        assert!(mod_enabled(&roots, Some(&blank.0)));
    }
}
