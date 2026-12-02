//! Files for the `CreateFile` family (docs/host.md, "Imports"): the game
//! folder through `std::fs`, read-only, and a documents folder of the
//! caller's (`GameSetting.ini`, the saves), read-write. The game sees its
//! folder as [`GAME_DIR_WIN`] and the documents folder as [`DOCUMENTS_WIN`];
//! relative paths are relative to the game folder, as the original's
//! working directory is the game folder. Names are matched without case,
//! as on Windows: off Windows each part of a path that doesn't exist as
//! written is looked up in its folder without case ([`child`]).

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// The game folder as the game sees it.
pub const GAME_DIR_WIN: &str = "C:\\FFX";
/// The documents folder as the game sees it (`SHGetFolderPathW`).
pub const DOCUMENTS_WIN: &str = "C:\\FFXDocuments";

/// `dir/name`, the name matched without case off Windows when it doesn't
/// exist as written (a file the game is about to create keeps its name).
#[must_use]
pub fn child(dir: &Path, name: &str) -> PathBuf {
    let exact = dir.join(name);
    if cfg!(windows) || exact.exists() {
        return exact;
    }
    let found = std::fs::read_dir(dir).ok().and_then(|entries| {
        entries
            .flatten()
            .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name))
    });
    found.map_or(exact, |e| e.path())
}

/// The save-file names the `save-atomic-write` fix covers (lowercase
/// `name`): the saves `ffx_*` and `GameSetting.ini`.
fn is_save_name(name: &str) -> bool {
    name.starts_with("ffx_") || name == "gamesetting.ini"
}

/// Whether a write open is one the fix redirects: `CREATE_ALWAYS` (the
/// `"wb"` and `"w"` of `_wfopen`) of a save in the documents folder.
fn atomic_target(path: &Path, docs: bool, write: bool, disposition: u32) -> bool {
    docs && write
        && disposition == 2
        && path.file_name().is_some_and(|n| {
            let n = n.to_string_lossy().to_ascii_lowercase();
            !n.ends_with(".tmp") && is_save_name(&n)
        })
}

/// Whether a save's write goes through a temporary file: the fix is on and
/// this is not a harness run (the harness compares file bytes).
fn atomic_wanted(fix: bool, harness: bool) -> bool {
    fix && !harness
}

/// How often and how far apart the host retries the rename that puts a
/// finished save in place: a virus scanner, `OneDrive` or Steam Cloud can
/// hold the old file for a moment without `FILE_SHARE_DELETE`.
const RENAME_TRIES: u32 = 20;
const RENAME_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// Puts the finished `tmp` in place of `fin` by renaming it, retrying
/// `tries` times with `wait` between attempts. On failure it leaves both
/// files untouched and returns the last rename error.
fn replace_file(
    tmp: &Path,
    fin: &Path,
    tries: u32,
    wait: std::time::Duration,
    mut rename: impl FnMut(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let mut last = Ok(());
    for i in 0..tries.max(1) {
        if i > 0 {
            std::thread::sleep(wait);
        }
        last = rename(tmp, fin);
        if last.is_ok() {
            return Ok(());
        }
    }
    last
}

/// A pending save is tied to one open handle. If commit fails, its
/// complete temp remains on disk for recovery and the path is logged.
#[derive(Debug)]
struct PendingSave {
    tmp: PathBuf,
    final_path: PathBuf,
    write_failed: bool,
}

/// Creates a unique dot-prefixed temp beside the destination. `create_new`
/// prevents two concurrent handles from sharing or truncating one another's
/// bytes. These names do not match the legacy `ffx_*.tmp` sweep, so a full
/// temp retained after a failed commit survives process restart for recovery.
fn new_save_temp(path: &Path) -> Option<(std::fs::File, PathBuf)> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name()?.to_string_lossy();
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_file_name(format!(".{name}.{}.{id}.tmp", std::process::id()));
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => return Some((file, tmp)),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
}

/// Open files by handle.
#[derive(Debug, Default)]
pub struct Files {
    root: PathBuf,
    /// The documents folder on the host (`None`: none, nothing there
    /// opens).
    pub documents: Option<PathBuf>,
    open: HashMap<u32, std::fs::File>,
    /// Atomic save temps and their commit state, keyed by open handle.
    atomic: HashMap<u32, PendingSave>,
    /// Folders already swept of stray `.tmp` files.
    swept: Vec<PathBuf>,
    next: u32,
    /// Every path opened (or tried), for the report.
    pub log: Vec<(String, bool)>,
}

impl Drop for Files {
    fn drop(&mut self) {
        for (handle, pending) in self.atomic.drain() {
            self.open.remove(&handle);
            let _ = std::fs::remove_file(pending.tmp);
        }
    }
}

impl Files {
    /// Files under `root` (the real game folder).
    #[must_use]
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            documents: None,
            open: HashMap::new(),
            atomic: HashMap::new(),
            swept: Vec::new(),
            next: 0x1000,
            log: Vec::new(),
        }
    }

    /// The game folder.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The host path of a game path, and whether it is in the documents
    /// folder (writable); `None` outside both folders.
    #[must_use]
    pub fn resolve(&self, name: &str) -> Option<(PathBuf, bool)> {
        let lower = name.to_ascii_lowercase();
        let tail = |prefix: &str| {
            lower
                .strip_prefix(&prefix.to_ascii_lowercase())
                .filter(|r| r.is_empty() || r.starts_with(['\\', '/']))
                .map(|r| &name[name.len() - r.len()..])
        };
        let (mut p, rel, docs) = if let Some(rest) = tail(DOCUMENTS_WIN) {
            (self.documents.clone()?, rest, true)
        } else if let Some(rest) = tail(GAME_DIR_WIN) {
            (self.root.clone(), rest, false)
        } else if name.len() > 1 && name.as_bytes()[1] == b':' {
            return None;
        } else {
            (self.root.clone(), name, false)
        };
        for part in rel
            .split(['\\', '/'])
            .filter(|s| !s.is_empty() && *s != ".")
        {
            if part == ".." {
                return None;
            }
            p = child(&p, part);
        }
        Some((p, docs))
    }

    /// Opens `name` (`disposition`: `CREATE_NEW` 1, `CREATE_ALWAYS` 2,
    /// `OPEN_EXISTING` 3, `OPEN_ALWAYS` 4, `TRUNCATE_EXISTING` 5). The game
    /// folder opens for reading only; the documents folder for anything.
    /// With the `save-atomic-write` fix (not in a harness run) a save's
    /// write open goes to a temporary file, see [`Files::open_with`].
    pub fn open(&mut self, name: &str, write: bool, disposition: u32) -> Option<u32> {
        let fix = ffx_bridge::fixes::on(ffx_bridge::fixes::Fix::SaveAtomicWrite);
        let harness = std::env::var_os("FFX_HARNESS").is_some();
        self.open_with(name, write, disposition, atomic_wanted(fix, harness))
    }

    /// [`Files::open`] with the `save-atomic-write` fix as `atomic`.
    ///
    /// The original opens `ffx_NNN` and `GameSetting.ini` with `"wb"`,
    /// which truncates the final file at once (`SaveDataManager_debugSave_Internal`
    /// `0x006f0510`, `SaveDataMachine_WriteFile` `0x006f0860`,
    /// `Settings_Save` `0x00401d80`), so a crash before `fclose` leaves an
    /// empty or partial file. With `atomic` such an open gets a unique
    /// dot-prefixed temp beside the final file; [`Files::close`] commits it.
    pub fn open_with(
        &mut self,
        name: &str,
        write: bool,
        disposition: u32,
        atomic: bool,
    ) -> Option<u32> {
        let resolved = self.resolve(name);
        let swap = resolved
            .as_ref()
            .filter(|(p, docs)| atomic && atomic_target(p, *docs, write, disposition))
            .map(|(p, _)| p.clone());
        let mut pending = None;
        let found = resolved.and_then(|(p, docs)| {
            if !docs {
                return (!write && matches!(disposition, 3 | 4))
                    .then(|| std::fs::File::open(&p).ok())
                    .flatten();
            }
            let mut o = std::fs::OpenOptions::new();
            o.read(true).write(write);
            match disposition {
                1 => o.write(true).create_new(true),
                2 => o.write(true).create(true).truncate(true),
                4 => o.write(true).create(true),
                5 => o.write(true).truncate(true),
                _ => &mut o,
            };
            match &swap {
                Some(fin) => {
                    self.sweep(fin);
                    let (file, tmp) = new_save_temp(fin)?;
                    pending = Some(PendingSave {
                        tmp,
                        final_path: fin.clone(),
                        write_failed: false,
                    });
                    Some(file)
                }
                None => o.open(&p).ok(),
            }
        });
        self.log.push((name.to_string(), found.is_some()));
        if found.is_none() && write {
            // a write the game expects to work (its save writer crashes on
            // purpose when `_wfopen` fails): noted at once
            crate::log::note(&format!(
                "files: {name} not opened for writing (disposition {disposition}; host path {:?})",
                self.resolve(name).map(|(p, _)| p)
            ));
        }
        let f = found?;
        self.next += 4;
        self.open.insert(self.next, f);
        if let Some(pending) = pending {
            self.atomic.insert(self.next, pending);
        }
        Some(self.next)
    }

    /// Deletes legacy `ffx_*.tmp` files from interrupted writes once per
    /// folder. Dot-prefixed unique temps are intentionally left alone: a full
    /// temp retained after a failed commit remains available for recovery.
    fn sweep(&mut self, fin: &Path) {
        let Some(dir) = fin.parent() else { return };
        if self.swept.iter().any(|d| d == dir) {
            return;
        }
        self.swept.push(dir.to_path_buf());
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            if n.ends_with(".tmp") && is_save_name(&n[..n.len() - 4]) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    /// Opens a file of the host's (a mod's file standing in for a game
    /// file, `crate::mods`) for reading: its handle, as [`Files::open`]
    /// gives one.
    pub fn open_host(&mut self, path: &Path) -> Option<u32> {
        let f = std::fs::File::open(path).ok()?;
        self.next += 4;
        self.open.insert(self.next, f);
        Some(self.next)
    }

    /// Writes `data`; the bytes written.
    pub fn write(&mut self, h: u32, data: &[u8]) -> Option<usize> {
        use std::io::Write as _;
        let f = self.open.get_mut(&h)?;
        if f.write_all(data).is_err() {
            if let Some(pending) = self.atomic.get_mut(&h) {
                pending.write_failed = true;
            }
            return None;
        }
        Some(data.len())
    }

    /// `CreateDirectory` in the documents folder (elsewhere: refused).
    pub fn create_dir(&mut self, name: &str) -> bool {
        match self.resolve(name) {
            Some((p, true)) => std::fs::create_dir_all(p).is_ok(),
            _ => false,
        }
    }

    /// Reads up to `n` bytes.
    pub fn read(&mut self, h: u32, n: usize) -> Option<Vec<u8>> {
        let f = self.open.get_mut(&h)?;
        let mut buf = vec![0; n];
        let mut got = 0;
        while got < n {
            match f.read(&mut buf[got..]) {
                Ok(0) => break,
                Ok(k) => got += k,
                Err(_) => return None,
            }
        }
        buf.truncate(got);
        Some(buf)
    }

    /// The file's size.
    #[must_use]
    pub fn size(&self, h: u32) -> Option<u64> {
        self.open.get(&h)?.metadata().ok().map(|m| m.len())
    }

    /// Moves the file pointer (`FILE_BEGIN` 0, `FILE_CURRENT` 1,
    /// `FILE_END` 2); returns the new position.
    pub fn seek(&mut self, h: u32, to: i64, method: u32) -> Option<u64> {
        let f = self.open.get_mut(&h)?;
        let from = match method {
            0 => SeekFrom::Start(u64::try_from(to).ok()?),
            1 => SeekFrom::Current(to),
            _ => SeekFrom::End(to),
        };
        f.seek(from).ok()
    }

    /// The file's creation, last access and last write times as FILETIMEs
    /// (100 ns since 1601-01-01), the real ones (`GetFileTime`): the save
    /// list sorts by them, newest first, so the save just written is the
    /// first manual entry, as in the original. A time the host can't give
    /// is the write time.
    #[must_use]
    pub fn times(&self, h: u32) -> Option<[u64; 3]> {
        let m = self.open.get(&h)?.metadata().ok()?;
        let ft = |t: std::io::Result<std::time::SystemTime>| -> Option<u64> {
            let d = t.ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
            u64::try_from(d.as_nanos() / 100)
                .ok()
                .map(|n| n + 116_444_736_000_000_000)
        };
        let written = ft(m.modified())?;
        Some([
            ft(m.created()).unwrap_or(written),
            ft(m.accessed()).unwrap_or(written),
            written,
        ])
    }

    /// Closes a handle (unknown handles are fine: events, threads).
    ///
    /// Atomic saves commit only after all writes, the flush, and the final
    /// rename succeed. A failed write or flush removes the partial temp. A
    /// failed rename preserves the old save and retains the complete temp;
    /// its path is written to the log for recovery. Dropping an unclosed
    /// handle removes its temp. Returns false when an atomic save did not
    /// commit.
    pub fn close(&mut self, h: u32) -> bool {
        let file = self.open.remove(&h);
        let Some(pending) = self.atomic.remove(&h) else {
            return true;
        };
        if pending.write_failed {
            drop(file);
            let _ = std::fs::remove_file(&pending.tmp);
            crate::log::note(&format!(
                "files: {} not committed after a short or failed write",
                pending.final_path.display()
            ));
            return false;
        }
        let synced = file.as_ref().is_some_and(|f| f.sync_all().is_ok());
        if !synced {
            drop(file);
            let _ = std::fs::remove_file(&pending.tmp);
            crate::log::note(&format!(
                "files: {} not flushed; the old file is kept",
                pending.final_path.display()
            ));
            return false;
        }
        drop(file);
        if let Err(e) = replace_file(
            &pending.tmp,
            &pending.final_path,
            RENAME_TRIES,
            RENAME_WAIT,
            |a, b| std::fs::rename(a, b),
        ) {
            // `pending` was removed from the map before the failure path, so
            // `Drop` cannot delete the complete temp needed for recovery.
            crate::log::note(&format!(
                "files: {} not replaced ({e}); old save kept; complete pending save at {}",
                pending.final_path.display(),
                pending.tmp.display()
            ));
            return false;
        }
        true
    }

    /// `GetFileAttributes`: `FILE_ATTRIBUTE_DIRECTORY` (0x10),
    /// `FILE_ATTRIBUTE_NORMAL` (0x80) or `INVALID_FILE_ATTRIBUTES`.
    #[must_use]
    pub fn attributes(&self, name: &str) -> u32 {
        match self
            .resolve(name)
            .and_then(|(p, _)| std::fs::metadata(p).ok())
        {
            Some(m) if m.is_dir() => 0x10,
            Some(_) => 0x80,
            None => u32::MAX,
        }
    }
}

/// Whether two paths name one file, for the tests: on Windows the file
/// system matches names without case, so [`child`] keeps a name as it was
/// asked for and the path differs from the file's own in case only.
#[cfg(test)]
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    let names = |p: &Path| -> Vec<String> {
        p.components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    if cfg!(windows) {
        names(a) == names(b)
    } else {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_paths_match_without_case() {
        let root = std::env::temp_dir().join(format!("ffx-files-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Data/Movie")).unwrap();
        std::fs::write(root.join("Data/Movie/Intro.BIK"), b"x").unwrap();
        let mut f = Files::new(&root);
        let (p, docs) = f.resolve("C:\\FFX\\data\\movie\\intro.bik").unwrap();
        assert!(!docs);
        assert!(same_file(&p, &root.join("Data/Movie/Intro.BIK")), "{p:?}");
        assert_eq!(std::fs::read(&p).unwrap(), b"x");
        assert!(f.open("data/MOVIE/intro.bik", false, 3).is_some());
        // a name that doesn't exist keeps its case (a file to be made)
        let new = f.resolve("data\\New.txt").unwrap().0;
        assert!(same_file(&new, &root.join("Data/New.txt")), "{new:?}");
        assert_eq!(new.file_name().unwrap(), "New.txt");
        let _ = std::fs::remove_dir_all(&root);
    }

    fn saves_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ffx-files-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("docs")).unwrap();
        std::fs::create_dir_all(d.join("game")).unwrap();
        d
    }

    fn files_in(d: &Path) -> Files {
        let mut f = Files::new(&d.join("game"));
        f.documents = Some(d.join("docs"));
        f
    }

    const SAVE: &str = "C:\\FFXDocuments\\ffx_001";

    #[test]
    fn overlapping_save_handles_publish_only_their_own_bytes() {
        let d = saves_dir("atomic-overlap");
        let save = d.join("docs/ffx_001");
        std::fs::write(&save, b"old!").unwrap();
        let mut first_host = files_in(&d);
        let first = first_host.open_with(SAVE, true, 2, true).unwrap();
        let first_temp = first_host.atomic[&first].tmp.clone();
        first_host.write(first, b"AA").unwrap();
        let mut second_host = files_in(&d);
        let second = second_host.open_with(SAVE, true, 2, true).unwrap();
        let second_temp = second_host.atomic[&second].tmp.clone();
        assert_ne!(first_temp, second_temp, "each handle gets its own temp");
        second_host.write(second, b"BB").unwrap();
        first_host.write(first, b"aa").unwrap();
        assert_eq!(std::fs::read(&save).unwrap(), b"old!");
        assert!(first_host.close(first));
        assert_eq!(std::fs::read(&save).unwrap(), b"AAaa");
        second_host.write(second, b"bb").unwrap();
        assert_eq!(std::fs::read(&save).unwrap(), b"AAaa");
        assert!(second_host.close(second));
        assert_eq!(std::fs::read(&save).unwrap(), b"BBbb");
        assert!(!first_temp.exists());
        assert!(!second_temp.exists());
        assert_eq!(std::fs::read_dir(d.join("docs")).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn atomic_write_keeps_the_old_file_until_close() {
        let d = saves_dir("atomic-keep");
        let save = d.join("docs/ffx_001");
        let legacy_temp = d.join("docs/ffx_002.tmp");
        let orphaned_temp = d.join("docs/.ffx_003.100.0.tmp");
        std::fs::write(&save, b"old save").unwrap();
        std::fs::write(&legacy_temp, b"legacy partial").unwrap();
        std::fs::write(&orphaned_temp, b"complete pending save").unwrap();
        let mut f = files_in(&d);
        let h = f.open_with(SAVE, true, 2, true).unwrap();
        let pending_temp = f.atomic[&h].tmp.clone();
        assert!(
            pending_temp
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".ffx_001.")
        );
        assert_eq!(f.write(h, b"new").unwrap(), 3);
        assert_eq!(std::fs::read(&save).unwrap(), b"old save");
        assert!(!legacy_temp.exists(), "legacy `.tmp` sweep still runs");
        assert!(
            orphaned_temp.exists(),
            "unique pending temps survive the legacy sweep"
        );
        assert!(pending_temp.exists());
        drop(f); // unclosed handles discard only their own partial temp
        assert_eq!(std::fs::read(&save).unwrap(), b"old save");
        assert!(!pending_temp.exists());
        assert!(
            orphaned_temp.exists(),
            "an orphan is left available for recovery"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn atomic_write_replaces_on_close() {
        let d = saves_dir("atomic-close");
        let save = d.join("docs/ffx_001");
        std::fs::write(&save, b"old save").unwrap();
        let mut f = files_in(&d);
        let h = f.open_with(SAVE, true, 2, true).unwrap();
        let pending_temp = f.atomic[&h].tmp.clone();
        f.write(h, b"new save, longer").unwrap();
        assert!(f.close(h));
        assert_eq!(std::fs::read(&save).unwrap(), b"new save, longer");
        assert!(!pending_temp.exists());
        // GameSetting.ini, any case; no old file
        let h = f
            .open_with(r"C:\FFXDocuments\GameSetting.ini", true, 2, true)
            .unwrap();
        let ini_temp = f.atomic[&h].tmp.clone();
        f.write(h, b"ini").unwrap();
        assert!(f.close(h));
        assert_eq!(
            std::fs::read(d.join("docs/GameSetting.ini")).unwrap(),
            b"ini"
        );
        assert!(!ini_temp.exists());
        assert_eq!(std::fs::read_dir(d.join("docs")).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failed_replace_keeps_the_pending_write() {
        let d = saves_dir("atomic-fail");
        let save = d.join("docs/ffx_001");
        std::fs::write(&save, b"old save").unwrap();
        let mut f = files_in(&d);
        let h = f.open_with(SAVE, true, 2, true).unwrap();
        let pending_temp = f.atomic[&h].tmp.clone();
        f.write(h, b"new complete save").unwrap();
        std::fs::remove_file(&save).unwrap();
        std::fs::create_dir(&save).unwrap();
        std::fs::write(save.join("x"), b"x").unwrap();
        assert!(!f.close(h));
        assert!(save.is_dir());
        assert_eq!(std::fs::read(&pending_temp).unwrap(), b"new complete save");
        drop(f); // the failed close removed this handle from pending cleanup
        assert_eq!(std::fs::read(&pending_temp).unwrap(), b"new complete save");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_blocked_rename_keeps_the_old_file_and_pending_write() {
        use std::time::Duration;
        let d = saves_dir("atomic-replace");
        let (tmp, fin) = (d.join("docs/ffx_001.tmp"), d.join("docs/ffx_001"));
        std::fs::write(&fin, b"old save").unwrap();
        std::fs::write(&tmp, b"new complete save").unwrap();
        let mut calls = 0;
        let result = replace_file(&tmp, &fin, 3, Duration::ZERO, |_, _| {
            calls += 1;
            Err(std::io::ErrorKind::PermissionDenied.into())
        });
        assert!(result.is_err());
        assert_eq!(calls, 3, "the rename is retried");
        assert_eq!(std::fs::read(&fin).unwrap(), b"old save");
        assert_eq!(std::fs::read(&tmp).unwrap(), b"new complete save");

        let mut calls = 0;
        let result = replace_file(&tmp, &fin, 5, Duration::ZERO, |a, b| {
            calls += 1;
            if calls < 3 {
                Err(std::io::ErrorKind::PermissionDenied.into())
            } else {
                std::fs::rename(a, b)
            }
        });
        assert!(result.is_ok());
        assert_eq!(calls, 3);
        assert_eq!(std::fs::read(&fin).unwrap(), b"new complete save");
        assert!(!tmp.exists());

        std::fs::write(&tmp, b"pending").unwrap();
        std::fs::remove_file(&fin).unwrap();
        std::fs::create_dir(&fin).unwrap();
        std::fs::write(fin.join("x"), b"x").unwrap();
        assert!(
            replace_file(&tmp, &fin, 1, Duration::ZERO, |a, b| {
                std::fs::rename(a, b)
            })
            .is_err()
        );
        assert!(fin.is_dir());
        assert_eq!(std::fs::read(&tmp).unwrap(), b"pending");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_harness_run_writes_in_place() {
        assert!(atomic_wanted(true, false));
        assert!(!atomic_wanted(true, true), "FFX_HARNESS set");
        assert!(!atomic_wanted(false, false), "fix off");
        assert!(!atomic_wanted(false, true));
    }

    #[test]
    fn original_write_truncates_at_open() {
        let d = saves_dir("atomic-off");
        let save = d.join("docs/ffx_001");
        std::fs::write(&save, b"old save").unwrap();
        let mut f = files_in(&d);
        let h = f.open_with(SAVE, true, 2, false).unwrap();
        // with the fix off the final file is empty at once, as in the original
        assert_eq!(std::fs::read(&save).unwrap(), b"");
        f.write(h, b"new").unwrap();
        f.close(h);
        assert_eq!(std::fs::read(&save).unwrap(), b"new");
        assert!(!d.join("docs/ffx_001.tmp").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn atomic_target_rules() {
        let p = |n: &str| PathBuf::from("docs").join(n);
        assert!(atomic_target(&p("ffx_000"), true, true, 2));
        assert!(atomic_target(&p("FFX_100"), true, true, 2));
        assert!(atomic_target(&p("GameSetting.ini"), true, true, 2));
        // reads, other dispositions, other files, other folders, .tmp
        assert!(!atomic_target(&p("ffx_000"), true, false, 2));
        assert!(!atomic_target(&p("ffx_000"), true, true, 4));
        assert!(!atomic_target(&p("ffx_000"), true, true, 3));
        assert!(!atomic_target(&p("other.dat"), true, true, 2));
        assert!(!atomic_target(&p("ffx_000.tmp"), true, true, 2));
        assert!(!atomic_target(&p("ffx_000"), false, true, 2));
    }
}
