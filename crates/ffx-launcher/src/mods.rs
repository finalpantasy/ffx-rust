//! The mods the launcher lists (docs/mods.md): found where ffx-rust finds
//! them (`mods/` beside the launcher, then the game folder's `mods/`), each
//! with its on/off state (`mods.toml` beside `GameSetting.ini`) and its
//! settings (`settings.default.toml`'s hints, the player's
//! `mods/<id>/settings.toml` beside `GameSetting.ini`). Changes reach the
//! game at its next start.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ffx_mod_settings::{Group, Kind, ModsFile, Setting, Value, schema, values, write_changes};

/// A setting's place: its table and key.
pub type Key = (String, String);

/// One mod.
#[derive(Debug, Clone)]
pub struct Mod {
    /// Its id.
    pub id: String,
    /// The name shown.
    pub name: String,
    /// What it does.
    pub description: String,
    /// Its `mod.toml`'s `enabled` (whether it runs when `mods.toml` doesn't
    /// name it).
    pub manifest_on: bool,
    /// Its settings (empty without a `settings.default.toml`).
    pub groups: Vec<Group>,
    /// Its `settings.default.toml`.
    defaults: String,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct Manifest {
    id: Option<String>,
    name: Option<String>,
    description: Option<String>,
    enabled: Option<bool>,
}

/// The mods in `roots`' subfolders: root by root (the mods beside the
/// launcher, the packaged ones, first), by folder within one; the first
/// root wins a duplicate id.
#[must_use]
pub fn discover(roots: &[PathBuf]) -> Vec<Mod> {
    let mut found: Vec<Mod> = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        // loose game files (ffx_data/, ffx_ps2/ ... directly in a mods
        // folder) are one mod, as ffx-host's `mods::discover` makes it
        if dirs.iter().any(|d| is_archive_root(d)) {
            let mut id = "loose-files".to_string();
            let mut n = 1;
            while found.iter().any(|f| f.id == id) {
                n += 1;
                id = format!("loose-files-{n}");
            }
            found.push(Mod {
                id,
                name: "Loose game files".into(),
                description: format!("Game files in {}, by their archive paths", root.display()),
                manifest_on: true,
                groups: Vec::new(),
                defaults: String::new(),
            });
        }
        for dir in dirs {
            if is_archive_root(&dir) {
                continue;
            }
            let folder = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if folder.starts_with('.') {
                continue;
            }
            let text = std::fs::read_to_string(dir.join("mod.toml")).ok();
            let has_manifest = text.is_some();
            let m: Manifest = text
                .and_then(|t| toml::from_str(&t).ok())
                .unwrap_or_default();
            let id = m.id.unwrap_or_else(|| folder.clone());
            let defaults =
                std::fs::read_to_string(dir.join("settings.default.toml")).unwrap_or_default();
            if found.iter().any(|f| f.id == id) {
                continue;
            }
            found.push(Mod {
                name: m.name.unwrap_or(folder),
                description: m.description.unwrap_or_default(),
                // a folder without mod.toml is off until turned on (ffx-host's
                // Mod::default_on)
                manifest_on: has_manifest && m.enabled.unwrap_or(true),
                groups: schema(&defaults),
                defaults,
                id,
            });
        }
    }
    found
}

/// Whether `dir` is named like the first folder of an archive path in
/// `FFX_Data.vbf` (ffx-host's `mods::ARCHIVE_ROOTS`).
fn is_archive_root(dir: &Path) -> bool {
    dir.is_dir()
        && dir.file_name().is_some_and(|n| {
            matches!(
                n.to_string_lossy().to_ascii_lowercase().as_str(),
                "ffx_data" | "ffx_ps2" | "metamenu" | "version_config"
            )
        })
}

/// Where ffx-rust finds mods: `mods/` beside the launcher (where ffx-rust
/// is), then the game folder's, then its `data/mods` (loose game files).
#[must_use]
pub fn roots(game: Option<&Path>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = crate::system::exe_dir()
        .map(|d| d.join("mods"))
        .into_iter()
        .collect();
    if let Some(g) = game {
        let m = g.join("mods");
        if !roots.contains(&m) {
            roots.push(m);
        }
        let loose = g.join("data").join("mods");
        if !roots.contains(&loose) {
            roots.push(loose);
        }
    }
    roots
}

/// Whether `v` is a value `s` can have: the kind's type, a listed choice, a
/// number inside its range.
#[must_use]
pub fn fits(s: &Setting, v: &Value) -> bool {
    match (&s.kind, v) {
        (Kind::Bool, Value::Bool(_)) | (Kind::Text, Value::Str(_)) => true,
        (Kind::Choice(choices), Value::Str(x)) => choices.iter().any(|(c, _)| c == x),
        (Kind::Number { range, integer, .. }, v) => v.as_f64().is_some_and(|x| {
            x.is_finite()
                && range.is_none_or(|(lo, hi)| (lo..=hi).contains(&x))
                && (!*integer || x.fract() == 0.0)
        }),
        _ => false,
    }
}

/// The mods with the player's choices, as edited in the mod window.
#[derive(Debug, Clone)]
pub struct State {
    /// The mods.
    pub mods: Vec<Mod>,
    /// Whether each runs.
    pub enabled: Vec<bool>,
    /// Each mod's values (defaults where the player has none).
    pub values: Vec<BTreeMap<Key, Value>>,
    file: ModsFile,
    saved_enabled: Vec<bool>,
    saved_values: Vec<BTreeMap<Key, Value>>,
    /// The folder of `GameSetting.ini`.
    settings_dir: Option<PathBuf>,
}

impl State {
    /// The mods in `roots` and the player's choices from `settings_dir`.
    #[must_use]
    pub fn load(roots: &[PathBuf], settings_dir: Option<&Path>) -> Self {
        let mods = discover(roots);
        let file = settings_dir
            .and_then(|d| std::fs::read_to_string(d.join("mods.toml")).ok())
            .map(|t| ModsFile::parse(&t))
            .unwrap_or_default();
        let enabled: Vec<bool> = mods
            .iter()
            .map(|m| file.enabled(&m.id, m.manifest_on))
            .collect();
        let values: Vec<BTreeMap<Key, Value>> = mods
            .iter()
            .map(|m| {
                let mut v = values(&m.defaults);
                if let Some(text) =
                    settings_dir.and_then(|d| std::fs::read_to_string(settings_file(d, &m.id)).ok())
                {
                    v.extend(values(&text));
                }
                v
            })
            .collect();
        // a value the setting cannot have (a typo, an old file) is its
        // default; the saved copy keeps what the file says, so the next
        // save writes the default over it
        let saved_values = values.clone();
        let values: Vec<BTreeMap<Key, Value>> = mods
            .iter()
            .zip(values)
            .map(|(m, mut v)| {
                for s in m.groups.iter().flat_map(|g| &g.settings) {
                    let key = (s.table.clone(), s.key.clone());
                    if v.get(&key).is_some_and(|x| !fits(s, x)) {
                        v.insert(key, s.default.clone());
                    }
                }
                v
            })
            .collect();
        Self {
            saved_enabled: enabled.clone(),
            saved_values,
            mods,
            enabled,
            values,
            file,
            settings_dir: settings_dir.map(Path::to_path_buf),
        }
    }

    /// The place of the mod `id` in [`Self::mods`].
    #[must_use]
    pub fn index(&self, id: &str) -> Option<usize> {
        self.mods.iter().position(|m| m.id == id)
    }

    /// The setting `table.key` of the mod `id`, with the mod's place.
    #[must_use]
    pub fn setting(&self, id: &str, table: &str, key: &str) -> Option<(usize, &Setting)> {
        let i = self.index(id)?;
        self.mods[i]
            .groups
            .iter()
            .flat_map(|g| &g.settings)
            .find(|s| s.table == table && s.key == key)
            .map(|s| (i, s))
    }

    /// Whether anything changed since the last save.
    #[must_use]
    pub fn changed(&self) -> bool {
        self.enabled != self.saved_enabled || self.values != self.saved_values
    }

    /// Writes what changed: `mods.toml`, and each changed mod's
    /// `settings.toml` (made from its defaults when it has none; only the
    /// changed lines, the comments kept).
    ///
    /// # Errors
    /// No settings folder, or a file that can't be written.
    pub fn save(&mut self) -> Result<(), String> {
        let dir = self
            .settings_dir
            .clone()
            .ok_or("The settings folder (Documents) was not found.")?;
        if self.enabled != self.saved_enabled {
            for (m, &on) in self.mods.iter().zip(&self.enabled) {
                // a mod off by its own mod.toml is turned on by naming it in the order
                self.file.set_enabled(&m.id, on);
                if on && !m.manifest_on && !self.file.order.contains(&m.id) {
                    self.file.order.push(m.id.clone());
                }
            }
            let path = dir.join("mods.toml");
            std::fs::write(&path, self.file.to_text())
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        for (i, m) in self.mods.iter().enumerate() {
            if self.values[i] == self.saved_values[i] {
                continue;
            }
            let path = settings_file(&dir, &m.id);
            let current = std::fs::read_to_string(&path).unwrap_or_else(|_| m.defaults.clone());
            let on_file = values(&current);
            let changes: Vec<(String, String, Value)> = self.values[i]
                .iter()
                .filter(|(k, v)| on_file.get(*k) != Some(*v))
                .map(|((t, k), v)| (t.clone(), k.clone(), v.clone()))
                .collect();
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            std::fs::write(&path, write_changes(&current, &changes))
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        self.saved_enabled.clone_from(&self.enabled);
        self.saved_values.clone_from(&self.values);
        Ok(())
    }

    /// The names of the mods that run, for the SETTING window.
    #[must_use]
    pub fn summary(&self) -> String {
        let on: Vec<&str> = self
            .mods
            .iter()
            .zip(&self.saved_enabled)
            .filter(|(_, e)| **e)
            .map(|(m, _)| m.name.as_str())
            .collect();
        match on.as_slice() {
            [] if self.mods.is_empty() => "No mods installed".to_owned(),
            [] => "All mods off".to_owned(),
            [one] => format!("{one} is on"),
            [first, rest @ ..] => format!("{first} and {} more are on", rest.len()),
        }
    }
}

/// A mod's `settings.toml` beside `GameSetting.ini`.
fn settings_file(settings_dir: &Path, id: &str) -> PathBuf {
    settings_dir.join("mods").join(id).join("settings.toml")
}

#[cfg(test)]
mod tests {
    use super::{State, discover};
    use ffx_mod_settings::Value;

    #[test]
    fn loose_game_files_are_one_mod_on_by_default() {
        let root = std::env::temp_dir().join(format!("ffx-launcher-loose-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // ffgriever's external file loader: <game>/data/mods/<archive path>
        let efl = root.join("data/mods");
        std::fs::create_dir_all(efl.join("ffx_data/gamedata")).unwrap();
        std::fs::create_dir_all(efl.join("FFX_PS2/ffx")).unwrap();
        std::fs::create_dir_all(efl.join("other-mod")).unwrap();
        let found = discover(std::slice::from_ref(&efl));
        let ids: Vec<&str> = found.iter().map(|m| m.id.as_str()).collect();
        // the archive folders are no mods; the loose files are one, on; a
        // folder of the player's own is off
        assert_eq!(ids, ["loose-files", "other-mod"]);
        assert_eq!(
            found.iter().map(|m| m.manifest_on).collect::<Vec<_>>(),
            [true, false]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn load_change_save() {
        let root = std::env::temp_dir().join(format!("ffx-launcher-mods-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mods = root.join("mods");
        let settings = root.join("settings");
        std::fs::create_dir_all(mods.join("a")).unwrap();
        std::fs::create_dir_all(&settings).unwrap();
        std::fs::write(mods.join("a/mod.toml"), "id = \"yuta.a\"\nname = \"A\"\n").unwrap();
        std::fs::write(
            mods.join("a/settings.default.toml"),
            "[x]\n# A rate.\n# @range 1 10\nrate = 5\non = true\n",
        )
        .unwrap();
        std::fs::create_dir_all(mods.join("b")).unwrap();
        let mut s = State::load(std::slice::from_ref(&mods), Some(&settings));
        assert_eq!(s.mods.len(), 2);
        // by folder: "a" before "b"; b has no mod.toml: off by default
        assert_eq!(s.enabled, [true, false]);
        assert_eq!(s.summary(), "A is on");
        assert!(!s.changed());
        s.enabled[1] = true;
        s.values[0].insert(("x".into(), "rate".into()), Value::Int(7));
        assert!(s.changed());
        s.save().unwrap();
        let written = std::fs::read_to_string(settings.join("mods/yuta.a/settings.toml")).unwrap();
        assert_eq!(
            written,
            "[x]\n# A rate.\n# @range 1 10\nrate = 7\non = true\n"
        );
        let again = State::load(&[mods], Some(&settings));
        assert_eq!(again.enabled, [true, true]);
        assert_eq!(again.values[0][&("x".into(), "rate".into())], Value::Int(7));
        assert_eq!(again.summary(), "A and 1 more are on");
        let _ = std::fs::remove_dir_all(&root);
    }
}
