//! Restored content (docs/restored-content.md): pieces the developers
//! left in the game's data and program that a player can switch on. Every
//! item is **off by default**; with none on, the game is unchanged.
//!
//! The switches are the `ffx-rust.restored` mod's settings (`[restored]`
//! `enabled`, the master switch, and one key per item), read once at start
//! by [`load`] in a player's run. The harness, replays and benchmarks never
//! read the file (they compare with the original); `FFX_RESTORED` names the
//! items for any run: `all`, `none`, or a comma list of item ids (also
//! `@path` with one per line).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ffx_mod_settings::Value;

/// The mod folder's id (its settings are `mods/<id>/settings.toml`).
pub const MOD_ID: &str = "ffx-rust.restored";
/// The settings table.
const TABLE: &str = "restored";
/// The master switch's key.
const MASTER: &str = "enabled";
/// The shipped defaults (`mods/ffx-rust.restored/settings.default.toml`).
pub const DEFAULTS: &str = include_str!("../../../mods/ffx-rust.restored/settings.default.toml");

/// One restored piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    /// The 110 developer saves in the archive, read by the game's own loader
    /// (`debugLoadForViewer`, `0x00649040`).
    DeveloperSaves,
    /// The developers' test rooms (test30, test01, test02, testbattle),
    /// reached by key chords.
    TestRooms,
}

impl Item {
    /// Every item.
    pub const ALL: [Item; 2] = [Item::DeveloperSaves, Item::TestRooms];

    /// The settings key and `FFX_RESTORED` name.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Item::DeveloperSaves => "developer-saves",
            Item::TestRooms => "test-rooms",
        }
    }

    /// The item's bit.
    #[must_use]
    pub const fn bit(self) -> u64 {
        1 << self as u32
    }

    /// The item with this id.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Item> {
        Item::ALL.into_iter().find(|i| i.id() == id)
    }
}

static BITS: AtomicU64 = AtomicU64::new(0);

/// Sets the run's items (once, at start).
pub fn set(bits: u64) {
    BITS.store(bits, Ordering::Release);
}

/// Whether `item` is on in this run.
#[must_use]
pub fn on(item: Item) -> bool {
    BITS.load(Ordering::Acquire) & item.bit() != 0
}

/// The test rooms: (`DirectInput` key, `eventid.bin` number, name).
/// Ctrl+Shift+key while the test rooms are on.
pub const ROOMS: [(usize, u16, &str); 4] = [
    (0x3b, 33, "test30 (map warp)"),
    (0x3c, 3, "test01 (story point warp)"),
    (0x3d, 4, "test02 (flag and scenario editor)"),
    (0x3e, 328, "testbattle (battle debug menu)"),
];
/// Developer saves: Ctrl+Shift+F5 loads the next, F6 the previous.
const SAVE_NEXT: usize = 0x3f;
const SAVE_PREV: usize = 0x40;
/// The saves in the archive (`savesforviewer/1` to `110`).
const SAVES: i32 = 110;
const DIK_LCTRL: usize = 0x1d;
const DIK_LSHIFT: usize = 0x2a;
/// The waiting jump: map + 1 in the high half, entrance in the low (0: none).
static JUMP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The waiting developer save (0: none).
static SAVE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// The last developer save loaded (0: none yet).
static CURSOR: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static HELD: AtomicU64 = AtomicU64::new(0);

/// Reads a keyboard state (`DirectInput`, one byte per key, bit 7 down) for
/// the chords of the items that are on. A chord acts once per press.
pub fn poll_hotkeys(keys: &[u8]) {
    poll_with(BITS.load(Ordering::Acquire), keys);
}

fn poll_with(bits: u64, keys: &[u8]) {
    let down = |k: usize| keys.get(k).is_some_and(|b| b & 0x80 != 0);
    let chord = down(DIK_LCTRL) && down(DIK_LSHIFT);
    let mut held = 0u64;
    let was = HELD.load(Ordering::Acquire);
    let mut press = |slot: usize, key: usize| -> bool {
        if chord && down(key) {
            held |= 1 << slot;
            was & (1 << slot) == 0
        } else {
            false
        }
    };
    if bits & Item::TestRooms.bit() != 0 {
        for (i, (key, map, _)) in ROOMS.iter().enumerate() {
            if press(i, *key) {
                JUMP.store((u32::from(*map) + 1) << 8, Ordering::Release);
            }
        }
    }
    if bits & Item::DeveloperSaves.bit() != 0 {
        let at = CURSOR.load(Ordering::Acquire);
        if press(8, SAVE_NEXT) {
            SAVE.store(at % SAVES + 1, Ordering::Release);
        }
        if press(9, SAVE_PREV) {
            SAVE.store(if at <= 1 { SAVES } else { at - 1 }, Ordering::Release);
        }
    }
    HELD.store(held, Ordering::Release);
}

/// The jump the player asked for (map, entrance), taken out.
pub(crate) fn take_jump() -> Option<(u16, u8)> {
    let v = JUMP.swap(0, Ordering::AcqRel);
    let map = u16::try_from((v >> 8).checked_sub(1)?).ok()?;
    Some((map, u8::try_from(v & 0xff).ok()?))
}

/// The developer save the player asked for, taken out; it becomes the
/// cursor for the next press.
pub(crate) fn take_save() -> Option<i32> {
    let n = SAVE.swap(0, Ordering::AcqRel);
    (n != 0).then(|| {
        CURSOR.store(n, Ordering::Release);
        n
    })
}

/// Whether any item is on.
#[must_use]
pub fn any() -> bool {
    BITS.load(Ordering::Acquire) != 0
}

/// The items `file` (a player's `settings.toml`, over the shipped
/// defaults) turns on: none unless its master switch is true.
#[must_use]
pub fn from_file(file: Option<&str>, warnings: &mut Vec<String>) -> u64 {
    let mut values = ffx_mod_settings::values(DEFAULTS);
    if let Some(t) = file {
        values.extend(ffx_mod_settings::values(t.trim_start_matches('\u{feff}')));
    }
    match values.get(&(TABLE.to_owned(), MASTER.to_owned())) {
        Some(Value::Bool(true)) => {}
        Some(Value::Bool(false)) | None => return 0,
        Some(_) => {
            warnings.push(format!("{MASTER} is no true or false, using the default"));
            return 0;
        }
    }
    let mut bits = 0;
    for i in Item::ALL {
        match values.get(&(TABLE.to_owned(), i.id().to_owned())) {
            Some(Value::Bool(true)) => bits |= i.bit(),
            Some(Value::Bool(false)) | None => {}
            Some(_) => warnings.push(format!("{} is no true or false, skipped", i.id())),
        }
    }
    bits
}

/// The items `FFX_RESTORED` lists, or `None` when it is unset or empty.
fn from_env(env: &str, warnings: &mut Vec<String>) -> Option<u64> {
    let mut text = env.trim().to_owned();
    if let Some(path) = text.strip_prefix('@') {
        match std::fs::read_to_string(path.trim()) {
            Ok(t) => text = t.trim_start_matches('\u{feff}').replace(['\r', '\n'], ","),
            Err(e) => {
                warnings.push(format!("FFX_RESTORED: cannot read {path}: {e}; ignored"));
                return None;
            }
        }
    }
    let tokens: Vec<String> = text
        .split(',')
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let mut bits = 0;
    for t in &tokens {
        match t.as_str() {
            "none" => bits = 0,
            "all" => bits = Item::ALL.iter().fold(0, |b, i| b | i.bit()),
            id => match Item::from_id(id) {
                Some(i) => bits |= i.bit(),
                None => warnings.push(format!("FFX_RESTORED: unknown item {id}, skipped")),
            },
        }
    }
    Some(bits)
}

/// A run's items and what to tell about them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolved {
    /// The bits for [`set`].
    pub bits: u64,
    /// Warnings: unknown ids, values that are no booleans.
    pub warnings: Vec<String>,
}

/// The items of a run: the file's (a player's run with the mod on), then
/// `env` (the value of `FFX_RESTORED`) over it in any run.
#[must_use]
pub fn resolve(player_run: bool, mod_on: bool, file: Option<&str>, env: Option<&str>) -> Resolved {
    let mut warnings = Vec::new();
    let mut bits = if player_run && mod_on {
        from_file(file, &mut warnings)
    } else {
        0
    };
    if let Some(b) = env.and_then(|e| from_env(e, &mut warnings)) {
        bits = b;
    }
    Resolved { bits, warnings }
}

/// Whether the `ffx-rust.restored` mod is turned on (as
/// [`crate::fixes::mod_enabled`] for the fixes): the player's `mods.toml`,
/// else the folder's `mod.toml`. A package without the folder counts as off.
#[must_use]
pub fn mod_enabled(roots: &[PathBuf], settings: Option<&Path>) -> bool {
    let file = settings
        .and_then(|d| std::fs::read_to_string(d.join("mods.toml")).ok())
        .map(|t| ffx_mod_settings::ModsFile::parse(&t))
        .unwrap_or_default();
    crate::mods::discover(roots)
        .iter()
        .find(|m| m.id == MOD_ID)
        .is_some_and(|m| file.enabled(MOD_ID, m.default_on()))
}

/// Sets the run's items, once at start, before the game boots.
pub fn load(roots: &[PathBuf], settings: Option<&Path>, player_run: bool) -> u64 {
    let env = std::env::var("FFX_RESTORED").ok();
    let mod_on = player_run && mod_enabled(roots, settings);
    let file = settings.filter(|_| mod_on).and_then(|d| {
        std::fs::read_to_string(d.join("mods").join(MOD_ID).join("settings.toml")).ok()
    });
    let r = resolve(player_run, mod_on, file.as_deref(), env.as_deref());
    for w in &r.warnings {
        crate::log::note(&format!("restored: {w}"));
    }
    set(r.bits);
    let on: Vec<&str> = Item::ALL
        .into_iter()
        .filter(|i| r.bits & i.bit() != 0)
        .map(Item::id)
        .collect();
    if !on.is_empty() {
        crate::log::note(&format!("restored content on: {}", on.join(", ")));
    }
    r.bits
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: u64 = 3;

    #[test]
    fn nothing_is_on_by_default() {
        assert_eq!(resolve(true, true, None, None).bits, 0);
        assert_eq!(resolve(true, true, Some(""), None).bits, 0);
        // not a player's run: the file is not read
        assert_eq!(
            resolve(false, true, Some("[restored]\nenabled = true"), None).bits,
            0
        );
        assert_eq!(
            resolve(true, false, Some("[restored]\nenabled = true"), None).bits,
            0
        );
    }

    #[test]
    fn the_master_switch_turns_the_items_on() {
        let on = "[restored]\nenabled = true\n";
        assert_eq!(resolve(true, true, Some(on), None).bits, ALL);
        let one_off = "[restored]\nenabled = true\ntest-rooms = false\n";
        assert_eq!(
            resolve(true, true, Some(one_off), None).bits,
            Item::DeveloperSaves.bit()
        );
        // an item on with the master off stays off
        let master_off = "[restored]\nenabled = false\ndeveloper-saves = true\n";
        assert_eq!(resolve(true, true, Some(master_off), None).bits, 0);
    }

    #[test]
    fn env_names_items_in_any_run() {
        assert_eq!(
            resolve(false, false, None, Some("developer-saves,test-rooms")).bits,
            ALL
        );
        assert_eq!(resolve(false, false, None, Some("all")).bits, ALL);
        let on = "[restored]\nenabled = true\n";
        assert_eq!(resolve(true, true, Some(on), Some("none")).bits, 0);
        let r = resolve(false, false, None, Some("nothing"));
        assert_eq!((r.bits, r.warnings.len()), (0, 1));
    }

    #[test]
    fn chords_act_once_per_press() {
        let mut k = [0u8; 256];
        poll_with(ALL, &k);
        assert_eq!(take_jump(), None);
        k[DIK_LCTRL] = 0x80;
        k[0x3b] = 0x80;
        poll_with(ALL, &k);
        assert_eq!(take_jump(), None, "needs shift too");
        k[DIK_LSHIFT] = 0x80;
        poll_with(0, &k);
        assert_eq!(take_jump(), None, "items off");
        k[0x3b] = 0;
        poll_with(ALL, &k);
        k[0x3b] = 0x80;
        poll_with(ALL, &k);
        assert_eq!(take_jump(), Some((33, 0)));
        poll_with(ALL, &k);
        assert_eq!(take_jump(), None, "held: no repeat");
        k[0x3b] = 0;
        k[0x3f] = 0x80;
        poll_with(ALL, &k);
        assert_eq!(take_save(), Some(1));
        k[0x3f] = 0;
        poll_with(ALL, &k);
        k[0x3f] = 0x80;
        poll_with(ALL, &k);
        assert_eq!(take_save(), Some(2));
        k[0x3f] = 0;
        k[0x40] = 0x80;
        poll_with(ALL, &k);
        assert_eq!(take_save(), Some(1));
        CURSOR.store(0, Ordering::Release);
    }

    #[test]
    fn registry_matches_the_defaults_file() {
        let values = ffx_mod_settings::values(DEFAULTS);
        assert_eq!(
            values[&(TABLE.to_owned(), MASTER.to_owned())],
            Value::Bool(false)
        );
        for i in Item::ALL {
            assert!(values.contains_key(&(TABLE.to_owned(), i.id().to_owned())));
            assert_eq!(Item::from_id(i.id()), Some(i));
        }
        let groups = ffx_mod_settings::schema(DEFAULTS);
        let settings: Vec<_> = groups.iter().flat_map(|g| &g.settings).collect();
        assert_eq!(settings.len(), Item::ALL.len() + 1);
        assert!(settings.iter().all(|s| s.restart));
    }

    #[test]
    fn the_restored_mod_alone_is_no_mod_for_the_overlay() {
        let m = crate::mods::Mod {
            id: MOD_ID.to_owned(),
            dir: PathBuf::new(),
            manifest: crate::mods::Manifest::default(),
            has_manifest: true,
        };
        assert!(!crate::mods::runs_other_mods(&[m]));
    }
}
