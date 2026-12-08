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
    /// Whether it is a folder of loose game files (`ffx_data/...`,
    /// `ffx_ps2/...` directly in a mods folder, as ffgriever's external
    /// file loader's `data/mods` keeps them) rather than a mod's own
    /// folder: one mod per such mods folder ([`LOOSE_ID`]).
    pub loose: bool,
}

impl Mod {
    /// The folder its game files are in: `files/` when it has one, else
    /// Fahrenheit's `efl/x/` (the files for `FFX_Data.vbf`; its `efl/x2/`
    /// is FFX-2's and is not read), else its own folder for a mod without
    /// code (the hook's file mods); a code mod without `files/` has none.
    #[must_use]
    pub fn content(&self) -> Option<PathBuf> {
        if self.loose {
            return Some(self.dir.clone());
        }
        let files = self.dir.join("files");
        let fahrenheit = self.dir.join("efl").join("x");
        if files.is_dir() {
            Some(files)
        } else if fahrenheit.is_dir() {
            Some(fahrenheit)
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
        if dirs.iter().any(|d| is_archive_root(d)) {
            let mut id = LOOSE_ID.to_string();
            let mut n = 1;
            while found.contains_key(&id) {
                n += 1;
                id = format!("{LOOSE_ID}-{n}");
            }
            let manifest = Manifest {
                id: Some(id.clone()),
                name: Some("Loose game files".into()),
                description: Some(format!(
                    "Game files in {}, by their archive paths",
                    root.display()
                )),
                enabled: Some(true),
                ..Manifest::default()
            };
            found.insert(
                id.clone(),
                Mod {
                    id,
                    dir: root.clone(),
                    manifest,
                    has_manifest: true,
                    loose: true,
                },
            );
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
                loose: false,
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
            let listed = |m: &Mod| config.order.contains(&m.id);
            // loose game files (the external file loader's folder) load
            // first, always, so every mod folder wins over them; then the
            // listed mods in order, then the rest
            let mut out: Vec<Mod> = found
                .iter()
                .filter(|m| m.loose && !off(m) && (listed(m) || m.default_on()))
                .cloned()
                .collect();
            out.extend(
                config
                    .order
                    .iter()
                    .filter_map(|id| by_id(id))
                    .filter(|m| !m.loose && !off(m)),
            );
            out.extend(
                found
                    .iter()
                    .filter(|m| !m.loose && !listed(m) && !off(m) && m.default_on())
                    .cloned(),
            );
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
            let own = !m.loose && root == m.dir;
            // a loose folder: only its archive roots' trees are game files
            let mut paths = Vec::new();
            if m.loose {
                let Ok(entries) = std::fs::read_dir(&root) else {
                    continue;
                };
                let mut tops: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| is_archive_root(p))
                    .collect();
                tops.sort();
                for top in tops {
                    walk(&top, &mut paths, 0);
                }
            } else {
                walk(&root, &mut paths, 0);
            }
            for path in paths {
                let Ok(rel) = path.strip_prefix(&root) else {
                    continue;
                };
                let rel = rel.to_string_lossy();
                if own && !normalize(&rel).contains('/') && is_mod_file(&normalize(&rel)) {
                    continue;
                }
                let Some(key) = archive_key(&rel) else {
                    continue;
                };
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

/// How deep [`walk`] goes (archive paths are at most about 12 folders deep).
const MAX_DEPTH: u32 = 16;

/// Every file under `dir`, sorted; links are not followed.
fn walk(dir: &Path, out: &mut Vec<PathBuf>, depth: u32) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(PathBuf, std::fs::FileType)> = entries
        .flatten()
        .filter_map(|e| Some((e.path(), e.file_type().ok()?)))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    for (p, kind) in entries {
        // a link (symlink, junction) could loop: not followed
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            walk(&p, out, depth + 1);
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

/// The id of a mods folder's loose game files ([`Mod::loose`]).
pub const LOOSE_ID: &str = "loose-files";

/// The first folders of the archive paths in `FFX_Data.vbf`
/// (`ffx_data/gamedata/...`, `ffx_ps2/ffx/...`) and the two small trees it
/// also holds (`docs/formats/vbf.md`).
const ARCHIVE_ROOTS: [&str; 4] = ["ffx_data", "ffx_ps2", "metamenu", "version_config"];

/// Whether `dir` is named like an archive's first folder.
fn is_archive_root(dir: &Path) -> bool {
    dir.is_dir()
        && dir.file_name().is_some_and(|n| {
            let n = n.to_string_lossy().to_ascii_lowercase();
            ARCHIVE_ROOTS.contains(&n.as_str())
        })
}

/// Whether `parts` (a [`normalize`]d path's folders and file) starts an
/// archive path: a root and the folder `FFX_Data.vbf` has under it
/// (`ffx_data/gamedata`, `ffx_ps2/ffx` or `ffx_ps2/yonishi_data`,
/// `metamenu/gamedata` or `metamenu/ps3data`, `version_config/<file>`).
fn starts_archive(parts: &[&str]) -> bool {
    match (parts.first().copied(), parts.get(1).copied()) {
        (Some("ffx_data"), Some("gamedata"))
        | (Some("ffx_ps2"), Some("ffx" | "yonishi_data"))
        | (Some("metamenu"), Some("gamedata" | "ps3data")) => true,
        (Some("version_config"), Some(_)) => parts.len() == 2,
        _ => false,
    }
}

/// The archive path of a mod file from its path under the mod's content
/// folder ([`normalize`]d). Mods ship the tree with a wrapper folder in
/// front (Fahrenheit's `efl/x/`, a VBF tool's output folder, which may be
/// named `FFX_Data` itself, a game folder's `data/mods/`): the archive path
/// starts at the first place that looks like one (`starts_archive`). `None`
/// for Fahrenheit's `efl/x2/` (FFX-2's files). A path with no such place
/// stays as it is.
#[must_use]
pub fn archive_key(rel: &str) -> Option<String> {
    let key = normalize(rel);
    let parts: Vec<&str> = key.split('/').collect();
    if parts.len() > 2 && parts[0] == "efl" && parts[1] == "x2" {
        return None;
    }
    let start = (0..parts.len()).find(|&i| starts_archive(&parts[i..]));
    Some(start.map_or(key.clone(), |i| parts[i..].join("/")))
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
            stack: vec![number].into(),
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
    use super::{
        Config, FileIndex, Selection, archive_key, discover, normalize, runs_other_mods, select,
    };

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
            loose: false,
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
    fn archive_keys_from_other_mods_layouts() {
        // already at an archive root
        assert_eq!(
            archive_key(r"FFX_PS2\ffx\Master\a.bin").as_deref(),
            Some("ffx_ps2/ffx/master/a.bin")
        );
        // Fahrenheit's efl/x, a VBF tool's output folder, a game folder's data/mods
        for wrapped in [
            "efl/x/ffx_ps2/ffx/master/a.bin",
            "FFX_Data.vbf/ffx_ps2/ffx/master/a.bin",
            "data/mods/FFX_PS2/ffx/master/a.bin",
        ] {
            assert_eq!(
                archive_key(wrapped).as_deref(),
                Some("ffx_ps2/ffx/master/a.bin"),
                "{wrapped}"
            );
        }
        // a VBF tool's output folder named like a root
        assert_eq!(
            archive_key("FFX_Data/ffx_data/gamedata/a.bin").as_deref(),
            Some("ffx_data/gamedata/a.bin")
        );
        assert_eq!(
            archive_key("x/version_config/japan.txt").as_deref(),
            Some("version_config/japan.txt")
        );
        // FFX-2's files are not ours
        assert_eq!(archive_key("efl/x2/ffx-2_data/gamedata/a.bin"), None);
        // no archive root: unchanged (never matches a game file)
        assert_eq!(
            archive_key("readme/Notes.md").as_deref(),
            Some("readme/notes.md")
        );
        // a root name alone is no archive path
        assert_eq!(archive_key("a/ffx_data").as_deref(), Some("a/ffx_data"));
    }

    #[test]
    fn mods_other_players_use_work_unchanged() {
        let root = std::env::temp_dir().join(format!("ffx-mods-compat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // ffgriever's external file loader: <game>/data/mods/<archive path>
        let efl = root.join("game/data/mods");
        write(
            &efl.join("ffx_data/GameData/PS3Data/Fonts/D3D11/tuffy.fgen.phyre"),
            "font",
        );
        write(
            &efl.join("FFX_PS2/ffx/master/new_uspc/battle/kernel/item.bin"),
            "item",
        );
        write(&efl.join("readme.txt"), "not a game file");
        // a folder of the player's own beside the archive roots is no game file
        write(&efl.join("notes/todo.bin"), "x");
        // a mods folder with the same flat layout
        let flat = root.join("game/mods");
        write(
            &flat.join("ffx_ps2/ffx/master/new_uspc/battle/kernel/item.bin"),
            "flat!",
        );
        // Fahrenheit: mods/<id>/{id}.manifest.json, its dll, efl/x and efl/x2
        let fh = flat.join("fh.test-mod");
        write(&fh.join("fh.test-mod.manifest.json"), "{}");
        write(&fh.join("fh.test-mod.dll"), "code");
        write(
            &fh.join("efl/x/ffx_ps2/ffx/master/new_uspc/battle/kernel/cmd.bin"),
            "cmd",
        );
        write(&fh.join("efl/x2/ffx-2_data/gamedata/two.bin"), "two");
        // a VBF tool's output folder dropped into a mods folder
        write(
            &flat.join("unpacked/FFX_Data/ffx_ps2/ffx/master/new_uspc/x.bin"),
            "u",
        );
        let found = discover(&[flat.clone(), efl.clone()]);
        let ids: Vec<&str> = found.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "fh.test-mod",
                "loose-files",
                "loose-files-2",
                "notes",
                "unpacked"
            ]
        );
        assert!(found.iter().find(|m| m.id == "loose-files").unwrap().loose);

        // the loose folders run without being turned on; the rest are off
        let on = select(&found, &Config::default(), &Selection::Enabled);
        let ids: Vec<&str> = on.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["loose-files", "loose-files-2"]);
        // all of them, as a player would turn them on
        let all = select(
            &found,
            &Config {
                order: ["loose-files", "loose-files-2", "fh.test-mod", "unpacked"]
                    .map(String::from)
                    .to_vec(),
                disabled: Vec::new(),
            },
            &Selection::Enabled,
        );
        let index = FileIndex::build(&all);
        let font = index
            .get("ffx_data/gamedata/ps3data/fonts/d3d11/tuffy.fgen.phyre")
            .unwrap();
        assert_eq!((font.owner.as_str(), font.size), ("loose-files-2", 4));
        // the efl folder (loaded second) replaces the flat one's item.bin
        let item = index
            .get("ffx_ps2/ffx/master/new_uspc/battle/kernel/item.bin")
            .unwrap();
        assert_eq!((item.owner.as_str(), item.size), ("loose-files-2", 4));
        assert_eq!(
            index
                .get("ffx_ps2/ffx/master/new_uspc/battle/kernel/cmd.bin")
                .unwrap()
                .owner,
            "fh.test-mod"
        );
        assert_eq!(
            index
                .get("ffx_ps2/ffx/master/new_uspc/x.bin")
                .unwrap()
                .owner,
            "unpacked"
        );
        // no readme, no manifest, no dll, no efl/x2, nothing under notes/
        assert_eq!(index.len(), 4);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_mod_folder_wins_over_loose_files_by_default() {
        let root = std::env::temp_dir().join(format!("ffx-mods-prec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // the external file loader's folder, with mixed case, and a mod
        // that sorts before "loose-files" by id
        let efl = root.join("data/mods");
        write(&efl.join("FFX_PS2/FFX/Master/new_uspc/a.BIN"), "loose");
        let mods = root.join("mods");
        write(
            &mods.join("aa/mod.toml"),
            "id = \"aa\"
",
        );
        write(
            &mods.join("aa/files/ffx_ps2/ffx/master/new_uspc/a.bin"),
            "mod!",
        );
        let found = discover(&[mods, efl]);
        let run = select(&found, &Config::default(), &Selection::Enabled);
        let ids: Vec<&str> = run.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["loose-files", "aa"]);
        // named in mods.toml (the launcher does that for every mod it turns on):
        // still after the loose files
        let named = Config {
            order: vec!["aa".into()],
            disabled: Vec::new(),
        };
        let run = select(&found, &named, &Selection::Enabled);
        let ids: Vec<&str> = run.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["loose-files", "aa"]);
        let index = FileIndex::build(&run);
        let f = index.get("ffx_ps2/ffx/master/new_uspc/a.bin").unwrap();
        assert_eq!((f.owner.as_str(), f.size), ("aa", 4));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn paths_as_the_archives_name_them() {
        assert_eq!(normalize("\\FFX_PS2\\Ffx\\a.BIN"), "ffx_ps2/ffx/a.bin");
    }
}
