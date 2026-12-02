//! Mods (docs/mods.md): folders in `mods/` beside `ffx-rust` (and in the
//! game folder's `mods/`, where the 32-bit hook and FFX Studio keep
//! theirs), each with a `mod.toml`, files that stand in for the game's,
//! and a .NET assembly that hooks the game's functions ([`dotnet`]).
//!
//! - **Which and in what order** ([`select`]): `mods.toml` in the
//!   documents folder lists the order and the mods turned off; a mod it
//!   doesn't name runs when its `mod.toml` says `enabled = true` (the
//!   default), after the named ones, by id; a folder without `mod.toml`
//!   runs only once the player turns it on. `FFX_NO_MODS=1`: none.
//!   `FFX_MODS=a,b`: exactly those, in that order (the harness's and the
//!   replays' way in: they run none otherwise).
//! - **Files** ([`FileIndex`]): a mod's `files/` folder (else the mod's
//!   folder itself, the hook's layout) holds game files by their path in
//!   the archives (`ffx_ps2/ffx/master/...`), matched without case; a
//!   later mod's file replaces an earlier one's.
//!   `Phyre_PSerialization_PStreamFileWin32_openFile` (`0x00607f40`), the
//!   one way the game opens an archive's file, gets a hook that opens the
//!   mod's file instead (the game's loose-file path then reads it), and
//!   the PS2 file layer's size lookups (`CDfileSize_CD` `0x0076c320`,
//!   `CDfileSize_PC` `0x00a428a0`) answer the mod file's size, rounded up
//!   to 16 bytes, so a file that grew isn't cut (the hook's `mods.rs`
//!   does the same in `FFX.exe`; docs/hooking.md, "Mods").

pub mod dotnet;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ffx_bridge::Mem as _;
use serde::Deserialize;

use crate::exec::{Exec, Next};
use crate::table::{Args, Conv, Link, Ret, Table};

/// The mod API version this build offers (`mod.toml`'s `api`).
pub const API: u32 = 1;

/// A mod's `mod.toml`. Every field is optional: FFX Studio's file mods
/// write only `name`, `description` and `enabled`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Manifest {
    /// Unique id; the folder's name when missing.
    pub id: Option<String>,
    /// The name players see.
    pub name: Option<String>,
    /// The mod's version.
    pub version: Option<String>,
    /// Who made it.
    pub authors: Vec<String>,
    /// What it does.
    pub description: Option<String>,
    /// The mod API version it was built for.
    pub api: Option<u32>,
    /// Its .NET assembly, a file in its folder.
    pub assembly: Option<String>,
    /// Whether it runs when `mods.toml` doesn't name it (default `true`).
    pub enabled: Option<bool>,
}

/// One mod found on disk.
#[derive(Debug, Clone)]
pub struct Mod {
    /// Its id ([`Manifest::id`], else the folder's name).
    pub id: String,
    /// Its folder.
    pub dir: PathBuf,
    /// Its `mod.toml` (empty when it has none).
    pub manifest: Manifest,
    /// Whether it has a `mod.toml`.
    pub has_manifest: bool,
}

impl Mod {
    /// The folder its game files are in: `files/` when it has one, else
    /// its own folder for a mod without code (the hook's file mods); a code
    /// mod without `files/` has none.
    #[must_use]
    pub fn content(&self) -> Option<PathBuf> {
        let files = self.dir.join("files");
        if files.is_dir() {
            Some(files)
        } else {
            self.manifest.assembly.is_none().then(|| self.dir.clone())
        }
    }

    /// Its assembly's path, when it has one.
    #[must_use]
    pub fn assembly(&self) -> Option<PathBuf> {
        self.manifest.assembly.as_ref().map(|a| self.dir.join(a))
    }

    /// Whether it runs when `mods.toml` doesn't name it: its `mod.toml`'s
    /// `enabled` (default `true`); a folder without `mod.toml` (the 32-bit
    /// hook's file mods, FFX Studio's) is off until the player turns it on
    /// (user, 2026-11-30).
    #[must_use]
    pub fn default_on(&self) -> bool {
        self.has_manifest && self.manifest.enabled.unwrap_or(true)
    }

    /// The name players see.
    #[must_use]
    pub fn name(&self) -> &str {
        self.manifest.name.as_deref().unwrap_or(&self.id)
    }
}

/// Every mod in `roots`' subfolders, by id; the first root wins a
/// duplicate id. A folder without `mod.toml` is a mod too (the hook's
/// file mods); an unreadable `mod.toml` is skipped with a note.
#[must_use]
pub fn discover(roots: &[PathBuf]) -> Vec<Mod> {
    let mut found: BTreeMap<String, Mod> = BTreeMap::new();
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
        for dir in dirs {
            let folder = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if folder.starts_with('.') {
                continue;
            }
            let text = std::fs::read_to_string(dir.join("mod.toml"));
            let has_manifest = text.is_ok();
            let manifest = match text {
                Ok(text) => match toml::from_str::<Manifest>(&text) {
                    Ok(m) => m,
                    Err(e) => {
                        crate::log::note(&format!(
                            "mods: {}: mod.toml: {e}; skipped",
                            dir.display()
                        ));
                        continue;
                    }
                },
                Err(_) => Manifest::default(),
            };
            let id = manifest.id.clone().unwrap_or(folder);
            found.entry(id.clone()).or_insert(Mod {
                id,
                dir,
                manifest,
                has_manifest,
            });
        }
    }
    found.into_values().collect()
}

/// `mods.toml`: the order and the mods turned off.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Config {
    /// The order mods load in (ids); the rest follow by id.
    pub order: Vec<String>,
    /// Mods that don't run.
    pub disabled: Vec<String>,
}

impl Config {
    /// `mods.toml` in `dir` (missing or unreadable: the defaults, with a
    /// note for the unreadable one).
    #[must_use]
    pub fn read(dir: Option<&Path>) -> Self {
        let Some(path) = dir.map(|d| d.join("mods.toml")) else {
            return Self::default();
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        toml::from_str(&text).unwrap_or_else(|e| {
            crate::log::note(&format!("mods: {}: {e}; ignored", path.display()));
            Self::default()
        })
    }
}

/// Which mods run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// None.
    None,
    /// The enabled ones, by `mods.toml` and their own `enabled`.
    Enabled,
    /// Exactly these, in this order.
    Only(Vec<String>),
}

impl Selection {
    /// From the environment: `FFX_NO_MODS=1` none, `FFX_MODS=a,b` those,
    /// else [`Selection::Enabled`] when `default_on` (a player's run) and
    /// none otherwise (the harness, replays, tests).
    #[must_use]
    pub fn from_env(default_on: bool) -> Self {
        if std::env::var("FFX_NO_MODS").is_ok_and(|v| v == "1") {
            return Self::None;
        }
        if let Ok(list) = std::env::var("FFX_MODS") {
            let ids: Vec<String> = list
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            return Self::Only(ids);
        }
        if default_on {
            Self::Enabled
        } else {
            Self::None
        }
    }
}

/// The mods that run, in load order.
#[must_use]
pub fn select(found: &[Mod], config: &Config, selection: &Selection) -> Vec<Mod> {
    let by_id = |id: &str| found.iter().find(|m| m.id == id).cloned();
    match selection {
        Selection::None => Vec::new(),
        Selection::Only(ids) => ids
            .iter()
            .filter_map(|id| {
                let m = by_id(id);
                if m.is_none() {
                    crate::log::note(&format!("mods: FFX_MODS names {id}, which isn't installed"));
                }
                m
            })
            .collect(),
        Selection::Enabled => {
            let off = |m: &Mod| config.disabled.contains(&m.id);
            let mut out: Vec<Mod> = config
                .order
                .iter()
                .filter_map(|id| by_id(id))
                .filter(|m| !off(m))
                .collect();
            for m in found {
                let listed = config.order.contains(&m.id);
                if !listed && !off(m) && m.default_on() {
                    out.push(m.clone());
                }
            }
            out
        }
    }
}

/// A game file a mod provides.
#[derive(Debug, Clone)]
pub struct ModFile {
    /// The file on the host.
    pub path: PathBuf,
    /// Its size.
    pub size: u64,
    /// The mod's id.
    pub owner: String,
}

/// The game files the selected mods provide, by archive path (`/`,
/// lower case).
#[derive(Debug, Clone, Default)]
pub struct FileIndex {
    files: HashMap<String, ModFile>,
}

impl FileIndex {
    /// The files of `mods`, in load order: a later mod's file replaces an
    /// earlier one's. A mod's own `mod.toml`, `settings.default.toml` and
    /// assembly (and what sits beside its `files/`) are no game files.
    #[must_use]
    pub fn build(mods: &[Mod]) -> Self {
        let mut files = HashMap::new();
        for m in mods {
            let Some(root) = m.content() else {
                continue;
            };
            let own = root == m.dir;
            let mut paths = Vec::new();
            walk(&root, &mut paths);
            for path in paths {
                let Ok(rel) = path.strip_prefix(&root) else {
                    continue;
                };
                let key = normalize(&rel.to_string_lossy());
                if own && !key.contains('/') && is_mod_file(&key) {
                    continue;
                }
                let size = std::fs::metadata(&path).map_or(0, |md| md.len());
                let file = ModFile {
                    path,
                    size,
                    owner: m.id.clone(),
                };
                if let Some(old) = files.insert(key.clone(), file) {
                    crate::log::note(&format!("mods: {} replaces {}'s {key}", m.id, old.owner));
                }
            }
        }
        Self { files }
    }

    /// The mod file for archive path `key` ([`normalize`]d).
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&ModFile> {
        self.files.get(key)
    }

    /// How many files.
    #[must_use]
    pub fn len(&self) -> usize {
        self.files.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

/// A mod folder's own files, which are no game files when its game files
/// sit in the folder itself.
fn is_mod_file(name: &str) -> bool {
    name == "mod.toml"
        || name == "settings.default.toml"
        || name.ends_with(".dll")
        || name.ends_with(".pdb")
        || name.ends_with(".json")
        || name.ends_with(".txt")
        || name.ends_with(".md")
}

/// Every file under `dir`, sorted.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// A path as the archives name it: `/` for `\`, ASCII lower case, no
/// leading `/`.
#[must_use]
pub fn normalize(path: &str) -> String {
    path.chars()
        .map(|c| {
            if c == '\\' {
                '/'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect::<String>()
        .trim_start_matches('/')
        .to_string()
}

/// The files of the mods that run ([`setup`]); the hooks read it.
static FILES: OnceLock<FileIndex> = OnceLock::new();

/// What [`setup`] did.
#[derive(Debug, Default)]
pub struct Loaded {
    /// The mods that run, in load order.
    pub mods: Vec<Mod>,
    /// How many game files they replace.
    pub files: usize,
}

impl Loaded {
    /// Whether a mod other than the built-in game fixes
    /// ([`crate::fixes::MOD_ID`]) and the restored content switches
    /// ([`crate::restored::MOD_ID`], no code) runs. The fixes mod ships in every
    /// package and runs in every player's run, so "a mod runs" for the
    /// overlay and the .NET side means this, not `!mods.is_empty()`.
    #[must_use]
    pub fn runs_other_mods(&self) -> bool {
        runs_other_mods(&self.mods)
    }
}

/// Whether `mods` holds a mod other than the game fixes.
#[must_use]
pub fn runs_other_mods(mods: &[Mod]) -> bool {
    mods.iter()
        .any(|m| m.id != crate::fixes::MOD_ID && m.id != crate::restored::MOD_ID)
}

/// Finds and selects the mods ([`discover`], [`Config::read`],
/// [`select`]), hooks the file opens when they provide files, and starts
/// their .NET code ([`dotnet::start`]), whose hooks join `table`. Once,
/// before the boot.
pub fn setup(
    table: &mut Table,
    roots: &[PathBuf],
    settings: Option<&Path>,
    selection: &Selection,
) -> Loaded {
    let found = discover(roots);
    let mods = select(&found, &Config::read(settings), selection);
    if mods.is_empty() {
        return Loaded::default();
    }
    for m in &mods {
        crate::log::note(&format!("mods: {} ({})", m.name(), m.dir.display()));
    }
    let index = FileIndex::build(&mods);
    let files = index.len();
    if !index.is_empty() {
        let hooked = [
            (OPEN_FILE, Link::Rust(open_file) as Link),
            (CD_FILE_SIZE_CD, Link::Rust(cd_file_size)),
            (CD_FILE_SIZE_PC, Link::Rust(cd_file_size)),
        ];
        for (addr, link) in hooked {
            if !table.chain(addr, link) {
                crate::log::note(&format!(
                    "mods: nothing at {addr:#010x} to hook for the files"
                ));
            }
        }
        crate::log::note(&format!("mods: {files} game files replaced"));
    }
    let _ = FILES.set(index);
    if mods.iter().any(|m| m.manifest.assembly.is_some()) {
        dotnet::start(table, &mods, settings);
    }
    Loaded { mods, files }
}

/// `Phyre_PSerialization_PStreamFileWin32_openFile(file; path, mode, 3
/// unused)`.
const OPEN_FILE: u32 = 0x0060_7f40;
/// `CDfileSize_CD(number)`.
const CD_FILE_SIZE_CD: u32 = 0x0076_c320;
/// `CDfileSize_PC(number)`.
const CD_FILE_SIZE_PC: u32 = 0x00a4_28a0;
/// `CDfileName_PC(number)`: the PS2 path of a file of the current module
/// (`host0:/ffx/master/...`).
const CD_FILE_NAME: u32 = 0x00a4_2830;
/// `BigFileStream_sBigFileStreamInstacne`: the archive file system
/// (`+0x3c`: the length of the root prefix its paths carry).
const FILE_SYS: u32 = 0x00cc_9c48;

/// A NUL-terminated string of game memory (at most 1 KB).
fn c_string(e: &Exec, at: u32) -> String {
    let mem = e.mem();
    let mut bytes = Vec::new();
    for i in 0..1024 {
        let b: u8 = mem.read(at + i);
        if b == 0 {
            break;
        }
        bytes.push(b);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The `openFile` hook: a read open of a file a mod provides opens the
/// mod's file read-only (a `File` is the OS handle and the archive entry;
/// entry 0 makes the game read the handle) and returns 0, as the original
/// does on success. Read-only matters: `PStreamFile::closeFile` calls
/// `SetEndOfFile`.
fn open_file(e: &mut Exec, args: &Args, next: Next) -> Ret {
    let file = args.ecx;
    let path = args.stack.first().copied().unwrap_or(0);
    let mode = args.stack.get(1).copied().unwrap_or(0);
    if let Some(index) = FILES.get()
        && path != 0
        && mode & 0xff != 0
    {
        let fs: u32 = e.mem().read(FILE_SYS);
        let root = if fs == 0 {
            0
        } else {
            e.mem().read::<u32>(fs + 0x3c) as usize
        };
        let full = normalize(&c_string(e, path));
        let key = full.get(root..).unwrap_or(&full);
        if let Some(m) = index.get(key) {
            let handle = e
                .shared()
                .files
                .lock()
                .ok()
                .and_then(|mut f| f.open_host(&m.path));
            if let Some(h) = handle {
                crate::log::note(&format!("mods: {key} from {}", m.owner));
                let mut mem = e.mem();
                ffx_bridge::Mem::write(&mut mem, file, h);
                ffx_bridge::Mem::write(&mut mem, file + 4, 0u32);
                return Ret::eax(0);
            }
            crate::log::note(&format!("mods: {}: cannot open {}", key, m.path.display()));
        }
    }
    next.call(e, args)
}

/// The size lookups' hook: the mod file's size for a PS2 file a mod
/// provides, rounded up to 16 bytes as `CDfileSize_PC` rounds; else the
/// game's.
fn cd_file_size(e: &mut Exec, args: &Args, next: Next) -> Ret {
    let number = args.stack.first().copied().unwrap_or(0);
    let size = FILES.get().filter(|i| !i.is_empty()).and_then(|index| {
        let name_args = Args {
            stack: vec![number],
            ..Args::default()
        };
        let name = e.call(CD_FILE_NAME, Conv::Cdecl, &name_args).ok()?.eax;
        if name == 0 {
            return None;
        }
        let path = normalize(&c_string(e, name));
        let rest = path
            .strip_prefix("host0:")
            .or_else(|| path.strip_prefix("cdrom0:"))?;
        let key = format!("ffx_ps2/{}", rest.trim_start_matches('/'));
        u32::try_from(index.get(&key)?.size.next_multiple_of(16)).ok()
    });
    match size {
        Some(s) => Ret::eax(s),
        None => next.call(e, args),
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, FileIndex, Selection, discover, normalize, runs_other_mods, select};

    fn write(path: &std::path::Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn the_fixes_mod_alone_is_no_mod_for_the_overlay() {
        let one = |id: &str| super::Mod {
            id: id.to_owned(),
            dir: std::path::PathBuf::new(),
            manifest: super::Manifest::default(),
            has_manifest: true,
        };
        assert!(!runs_other_mods(&[]));
        assert!(!runs_other_mods(&[one(crate::fixes::MOD_ID)]));
        assert!(runs_other_mods(&[one("yuta.fps-unlock")]));
        assert!(runs_other_mods(&[
            one(crate::fixes::MOD_ID),
            one("yuta.fps-unlock")
        ]));
        // what the player's run asks of the overlay with only the fixes mod
        assert!(!crate::overlay::wanted(
            runs_other_mods(&[one(crate::fixes::MOD_ID)]),
            false,
            false
        ));
    }

    #[test]
    fn discovery_order_and_files() {
        let root = std::env::temp_dir().join(format!("ffx-mods-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mods = root.join("mods");
        // a code mod with files/
        write(
            &mods.join("b-mod/mod.toml"),
            "id = \"yuta.b\"\nname = \"B\"\nassembly = \"b.dll\"\n",
        );
        write(&mods.join("b-mod/files/FFX_PS2/Thing.BIN"), "bb");
        write(&mods.join("b-mod/b.dll"), "x");
        // a file mod in the hook's layout, no mod.toml
        write(&mods.join("a-files/ffx_ps2/thing.bin"), "a");
        write(&mods.join("a-files/ffx_ps2/other.bin"), "a");
        write(&mods.join("a-files/readme.txt"), "not a game file");
        // turned off by its manifest
        write(&mods.join("c-off/mod.toml"), "enabled = false\n");
        let found = discover(std::slice::from_ref(&mods));
        let ids: Vec<&str> = found.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["a-files", "c-off", "yuta.b"]);

        // a-files has no mod.toml: off until mods.toml turns it on
        let defaults = select(&found, &Config::default(), &Selection::Enabled);
        let ids: Vec<&str> = defaults.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["yuta.b"]);
        let turned_on = Config {
            order: vec!["a-files".into()],
            disabled: Vec::new(),
        };
        let all = select(&found, &turned_on, &Selection::Enabled);
        let ids: Vec<&str> = all.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["a-files", "yuta.b"]);

        let config = Config {
            order: vec!["yuta.b".into(), "c-off".into()],
            disabled: vec!["a-files".into()],
        };
        let ids: Vec<String> = select(&found, &config, &Selection::Enabled)
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids, ["yuta.b", "c-off"]);
        assert!(select(&found, &config, &Selection::None).is_empty());
        let only = select(&found, &config, &Selection::Only(vec!["a-files".into()]));
        assert_eq!(only.len(), 1);

        // b loads after a: its thing.bin wins; a's readme is no game file
        let index = FileIndex::build(&all);
        assert_eq!(index.len(), 2);
        assert_eq!(index.get("ffx_ps2/thing.bin").unwrap().owner, "yuta.b");
        assert_eq!(index.get("ffx_ps2/thing.bin").unwrap().size, 2);
        assert_eq!(index.get("ffx_ps2/other.bin").unwrap().owner, "a-files");
        assert!(index.get("readme.txt").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn paths_as_the_archives_name_them() {
        assert_eq!(normalize("\\FFX_PS2\\Ffx\\a.BIN"), "ffx_ps2/ffx/a.bin");
    }
}
