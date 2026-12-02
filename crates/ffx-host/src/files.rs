//! Files for the `CreateFile` family (docs/host.md, "Imports"): the game
//! folder through `std::fs`, read-only, and a documents folder of the
//! caller's (`GameSetting.ini`, the saves), read-write. The game sees its
//! folder as [`GAME_DIR_WIN`] and the documents folder as [`DOCUMENTS_WIN`];
//! relative paths are relative to the game folder, as the original's
//! working directory is the game folder. Names are matched without case,
//! as on Windows: off Windows each part of a path that doesn't exist as
//! written is looked up in its folder without case ([`child`]).

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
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

/// The game names its numbered save slots `ffx_NNN`.
fn is_save_name(name: &str) -> bool {
    name.strip_prefix("ffx_")
        .is_some_and(|slot| slot.len() == 3 && slot.bytes().all(|b| b.is_ascii_digit()))
}

fn save_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    (is_save_name(&name) || name == "gamesetting.ini").then_some(name)
}

/// Whether a write open is one the fix redirects: `CREATE_ALWAYS` (the
/// `"wb"` and `"w"` of `_wfopen`) of a save in the documents folder.
fn atomic_target(path: &Path, docs: bool, write: bool, disposition: u32) -> bool {
    docs && write && disposition == 2 && save_name(path).is_some()
}

/// Whether a save's write goes through a temporary file: the fix is on and
/// this is not a harness run (the harness compares file bytes).
fn atomic_wanted(fix: bool, harness: bool) -> bool {
    fix && !harness
}

fn atomic_enabled() -> bool {
    atomic_wanted(
        ffx_bridge::fixes::on(ffx_bridge::fixes::Fix::SaveAtomicWrite),
        std::env::var_os("FFX_HARNESS").is_some(),
    )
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

const SAVE_PREFIX: &str = ".ffx-rust.";
const SAVE_SIZE: usize = 0x6900;

/// An uncommitted write is tied to one open handle.
#[derive(Debug)]
struct SaveWrite {
    tmp: PathBuf,
    final_path: PathBuf,
    write_failed: bool,
}

/// Keep the lock file: deleting it would let another process lock a
/// different file while this handle still owns the original lock.
fn lock_save_dir(dir: &Path, attempts: u32) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(".ffx-rust.save.lock"))?;
    for _ in 1..attempts {
        match try_lock(&file) {
            Ok(()) => return Ok(file),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(RENAME_WAIT);
            }
            Err(err) => return Err(err),
        }
    }
    try_lock(&file)?;
    Ok(file)
}

fn try_lock(file: &File) -> io::Result<()> {
    file.try_lock().map_err(|err| match err {
        fs::TryLockError::WouldBlock => io::ErrorKind::WouldBlock.into(),
        fs::TryLockError::Error(err) => err,
    })
}

/// Creates a locked, unique temp. The directory lock covers the gap
/// between creating the file and locking its handle.
fn new_save_temp(dir: &Path) -> io::Result<(File, PathBuf)> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!("{SAVE_PREFIX}{}.{id}.tmp", std::process::id()));
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => {
                if let Err(err) = try_lock(&file) {
                    drop(file);
                    let _ = fs::remove_file(&tmp);
                    return Err(err);
                }
                return Ok((file, tmp));
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
}

fn is_save_temp(name: &str) -> bool {
    name.strip_prefix(SAVE_PREFIX)
        .and_then(|n| n.strip_suffix(".tmp"))
        .and_then(|n| n.split_once('.'))
        .is_some_and(|(pid, id)| pid.parse::<u32>().is_ok() && id.parse::<u64>().is_ok())
}

fn pending_path(path: &Path) -> PathBuf {
    let name = save_name(path).expect("atomic save path");
    path.with_file_name(format!("{SAVE_PREFIX}{name}.pending"))
}

#[cfg(windows)]
fn rename_save(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    // A canonical Windows directory has a verbatim prefix and supports
    // paths beyond MAX_PATH. Both names are always in the same directory.
    let dir = fs::canonicalize(from.parent().expect("save directory"))?;
    let wide = |name: &Path| {
        dir.join(name.file_name().expect("save name"))
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let from = wide(from);
    let to = wide(to);
    // SAFETY: both paths are live, null-terminated wide strings.
    if unsafe {
        MoveFileExW(
            from.as_ptr(),
            to.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn rename_save(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

fn valid_save(mut file: impl Read, final_path: &Path) -> io::Result<bool> {
    let name = save_name(final_path).expect("atomic save path");
    if !is_save_name(&name) {
        // Settings have no CRC. Only a completely written, synced file
        // gets the pending name.
        return Ok(file.read(&mut [0])? != 0);
    }
    use ffx_system::save::{CRC_DATA, CRC_LEN, CRC_WORD};
    let mut data = Vec::new();
    file.take((SAVE_SIZE + 1) as u64).read_to_end(&mut data)?;
    if data.len() != SAVE_SIZE {
        return Ok(false);
    }
    let offset = CRC_WORD as usize;
    let saved = u16::from_le_bytes([data[0x1a], data[0x1b]]);
    if data[offset..offset + 4] != u32::from(saved).to_le_bytes() {
        return Ok(false);
    }
    data[offset..offset + 4].fill(0);
    let start = CRC_DATA as usize;
    Ok(ffx_menu::tk::crc(&data[start..start + CRC_LEN.cast_unsigned() as usize]) == saved)
}

/// Open files by handle.
#[derive(Debug, Default)]
pub struct Files {
    root: PathBuf,
    /// The documents folder on the host (`None`: none, nothing there
    /// opens).
    pub documents: Option<PathBuf>,
    open: HashMap<u32, File>,
    /// Atomic save temps and their commit state, keyed by open handle.
    atomic: HashMap<u32, SaveWrite>,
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
        self.open_with(name, write, disposition, atomic_enabled())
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
            if atomic && save_name(&p).is_some() && !write {
                self.recover(&p);
            }
            let mut o = OpenOptions::new();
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
                    let dir = fin.parent()?;
                    let _lock = lock_save_dir(dir, RENAME_TRIES)
                        .inspect_err(|e| {
                            save_warning(
                                fin,
                                &format!("could not lock save directory ({e})"),
                                false,
                            );
                        })
                        .ok()?;
                    self.sweep(dir);
                    let (file, tmp) = new_save_temp(dir)
                        .inspect_err(|e| {
                            save_warning(
                                fin,
                                &format!("could not create save temporary file ({e})"),
                                false,
                            );
                        })
                        .ok()?;
                    pending = Some(SaveWrite {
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

    /// Discard interrupted writes from our own namespace. The caller holds
    /// the directory lock. Live writers still hold a lock on their temps.
    fn sweep(&mut self, dir: &Path) {
        if self.swept.iter().any(|d| d == dir) {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        self.swept.push(dir.to_path_buf());
        for e in entries.flatten() {
            if !e.file_type().is_ok_and(|ty| ty.is_file())
                || !e.file_name().to_str().is_some_and(is_save_temp)
            {
                continue;
            }
            let path = e.path();
            if let Ok(file) = OpenOptions::new().read(true).write(true).open(&path)
                && file.try_lock().is_ok()
            {
                drop(file);
                let _ = fs::remove_file(path);
            }
        }
    }

    /// Retry a staged save before the game checks a slot or reads it.
    /// This path makes one attempt so save-menu enumeration cannot block
    /// for the full write retry interval on every slot.
    fn recover(&mut self, final_path: &Path) {
        let Some(dir) = final_path.parent() else {
            return;
        };
        let staged = pending_path(final_path);
        if !staged.exists() && self.swept.iter().any(|d| d == dir) {
            return;
        }
        let Ok(_lock) = lock_save_dir(dir, 1) else {
            return;
        };
        self.sweep(dir);
        let Ok(staged_meta) = fs::symlink_metadata(&staged) else {
            return;
        };
        if !staged_meta.is_file() {
            return;
        }
        let contested = match fs::metadata(final_path).and_then(|meta| meta.modified()) {
            Ok(final_time) => staged_meta
                .modified()
                .map_or(true, |staged_time| final_time >= staged_time),
            Err(err) => err.kind() != io::ErrorKind::NotFound,
        };
        match File::open(&staged).and_then(|file| valid_save(file, final_path)) {
            Ok(true) if !contested => {
                if rename_save(&staged, final_path).is_ok() {
                    crate::log::note_always(&format!("files: recovered {}", final_path.display()));
                }
            }
            Ok(false) if fs::remove_file(&staged).is_ok() => {
                crate::log::note_always(&format!(
                    "files: discarded {} (CRC or length is invalid)",
                    staged.display()
                ));
            }
            // A newer or same-time destination could be an external save
            // or a clock change. Leave both files available for recovery.
            _ => {}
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
    /// failed rename preserves the old save and one complete recovery file.
    /// Returns false when an atomic save did not commit.
    pub fn close(&mut self, h: u32) -> bool {
        let mut file = self.open.remove(&h);
        let Some(pending) = self.atomic.remove(&h) else {
            return true;
        };
        if pending.write_failed {
            drop(file);
            let _ = fs::remove_file(&pending.tmp);
            save_warning(&pending.final_path, "write did not complete", false);
            return false;
        }
        let dir = pending.final_path.parent().expect("atomic save directory");
        let result = lock_save_dir(dir, RENAME_TRIES).and_then(|lock| {
            let file = file.as_mut().expect("atomic save handle");
            file.rewind()?;
            if !valid_save(&mut *file, &pending.final_path)? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid save data",
                ));
            }
            file.set_modified(std::time::SystemTime::now())?;
            file.sync_all()?;
            Ok(lock)
        });
        let _lock = match result {
            Ok(lock) => lock,
            Err(e) => {
                drop(file);
                let _ = fs::remove_file(&pending.tmp);
                save_warning(
                    &pending.final_path,
                    &format!("could not prepare save ({e})"),
                    false,
                );
                return false;
            }
        };
        drop(file);
        let staged = pending_path(&pending.final_path);
        if let Err(e) = replace_file(
            &pending.tmp,
            &staged,
            RENAME_TRIES,
            RENAME_WAIT,
            rename_save,
        ) {
            let _ = fs::remove_file(&pending.tmp);
            save_warning(
                &pending.final_path,
                &format!("could not stage save ({e})"),
                false,
            );
            return false;
        }
        if let Err(e) = replace_file(
            &staged,
            &pending.final_path,
            RENAME_TRIES,
            RENAME_WAIT,
            rename_save,
        ) {
            save_warning(
                &pending.final_path,
                &format!(
                    "could not replace save ({e}); pending file at {}",
                    staged.display()
                ),
                true,
            );
            return false;
        }
        true
    }

    /// `GetFileAttributes`: `FILE_ATTRIBUTE_DIRECTORY` (0x10),
    /// `FILE_ATTRIBUTE_NORMAL` (0x80) or `INVALID_FILE_ATTRIBUTES`.
    #[must_use]
    pub fn attributes(&mut self, name: &str) -> u32 {
        self.attributes_with(name, atomic_enabled())
    }

    fn attributes_with(&mut self, name: &str, atomic: bool) -> u32 {
        let Some((path, docs)) = self.resolve(name) else {
            return u32::MAX;
        };
        if atomic && docs && save_name(&path).is_some() {
            self.recover(&path);
        }
        match fs::metadata(path) {
            Ok(m) if m.is_dir() => 0x10,
            Ok(_) => 0x80,
            Err(_) => u32::MAX,
        }
    }
}

fn save_warning(path: &Path, detail: &str, staged: bool) {
    crate::log::note_always(&format!("files: {}: {detail}", path.display()));
    let name = if save_name(path).is_some_and(|n| is_save_name(&n)) {
        "Save"
    } else {
        "Settings"
    };
    let status = if staged {
        "The game will retry when it reads this file."
    } else {
        "Check that the Documents folder is writable and has free space."
    };
    crate::overlay::save_notice(format!("{name} could not be written. {status}"));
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

    fn save_bytes(fill: u8) -> Vec<u8> {
        use ffx_system::save::{CRC_DATA, CRC_LEN, CRC_WORD};
        let mut data = vec![fill; SAVE_SIZE];
        let word = CRC_WORD as usize;
        data[word..word + 4].fill(0);
        let start = CRC_DATA as usize;
        let crc = ffx_menu::tk::crc(&data[start..start + CRC_LEN.cast_unsigned() as usize]);
        data[0x1a..0x1c].copy_from_slice(&crc.to_le_bytes());
        data[word..word + 4].copy_from_slice(&u32::from(crc).to_le_bytes());
        data
    }

    #[test]
    fn overlapping_save_handles_publish_only_their_own_bytes() {
        let d = saves_dir("atomic-overlap");
        let save = d.join("docs/ffx_001");
        std::fs::write(&save, b"old!").unwrap();
        let mut f = files_in(&d);
        let first_bytes = save_bytes(b'A');
        let second_bytes = save_bytes(b'B');
        let first = f.open_with(SAVE, true, 2, true).unwrap();
        let first_temp = f.atomic[&first].tmp.clone();
        f.write(first, &first_bytes[..200]).unwrap();
        let second = f.open_with(SAVE, true, 2, true).unwrap();
        let second_temp = f.atomic[&second].tmp.clone();
        assert_ne!(first_temp, second_temp, "each handle gets its own temp");
        f.write(second, &second_bytes[..200]).unwrap();
        f.write(first, &first_bytes[200..]).unwrap();
        assert_eq!(std::fs::read(&save).unwrap(), b"old!");
        assert!(f.close(first));
        assert_eq!(std::fs::read(&save).unwrap(), first_bytes);
        f.write(second, &second_bytes[200..]).unwrap();
        assert_eq!(std::fs::read(&save).unwrap(), first_bytes);
        assert!(f.close(second));
        assert_eq!(std::fs::read(&save).unwrap(), second_bytes);
        assert!(!first_temp.exists());
        assert!(!second_temp.exists());
        assert!(!pending_path(&save).exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn atomic_write_keeps_the_old_file_until_close() {
        let d = saves_dir("atomic-keep");
        let save = d.join("docs/ffx_001");
        let legacy_temp = d.join("docs/ffx_002.tmp");
        let legacy_dot_temp = d.join("docs/.ffx_003.100.0.tmp");
        let orphaned_temp = d.join("docs/.ffx-rust.100.0.tmp");
        std::fs::write(&save, b"old save").unwrap();
        std::fs::write(&legacy_temp, b"legacy partial").unwrap();
        std::fs::write(&legacy_dot_temp, b"unknown legacy contents").unwrap();
        std::fs::write(&orphaned_temp, b"interrupted save").unwrap();
        let mut f = files_in(&d);
        let h = f.open_with(SAVE, true, 2, true).unwrap();
        let pending_temp = f.atomic[&h].tmp.clone();
        assert!(
            pending_temp
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(SAVE_PREFIX)
        );
        assert_eq!(f.write(h, b"new").unwrap(), 3);
        assert_eq!(std::fs::read(&save).unwrap(), b"old save");
        assert!(legacy_temp.exists());
        assert!(legacy_dot_temp.exists());
        assert!(!orphaned_temp.exists());
        assert!(pending_temp.exists());
        drop(f); // unclosed handles discard only their own partial temp
        assert_eq!(std::fs::read(&save).unwrap(), b"old save");
        assert!(!pending_temp.exists());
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
        let data = save_bytes(b'n');
        f.write(h, &data).unwrap();
        assert!(f.close(h));
        assert_eq!(std::fs::read(&save).unwrap(), data);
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
        assert!(!pending_path(&save).exists());
        assert!(!pending_path(&d.join("docs/GameSetting.ini")).exists());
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
        let data = save_bytes(b'v');
        f.write(h, &data).unwrap();
        std::fs::remove_file(&save).unwrap();
        std::fs::create_dir(&save).unwrap();
        std::fs::write(save.join("x"), b"x").unwrap();
        assert!(!f.close(h));
        assert!(save.is_dir());
        assert!(!pending_temp.exists());
        let staged = d.join("docs/.ffx-rust.ffx_001.pending");
        assert_eq!(std::fs::read(&staged).unwrap(), data);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(windows)]
    #[test]
    fn blocked_autosave_keeps_latest_complete_write_and_recovers_after_restart() {
        use std::os::windows::fs::OpenOptionsExt as _;
        const AUTOSAVE: &str = r"C:\FFXDocuments\ffx_000";
        let d = saves_dir("atomic-autosave-restart");
        let save = d.join("docs/ffx_000");
        let staged = d.join("docs/.ffx-rust.ffx_000.pending");
        std::fs::write(&save, b"old valid save").unwrap();
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x3) // FILE_SHARE_READ | FILE_SHARE_WRITE
            .open(&save)
            .unwrap();
        let mut f = files_in(&d);
        let latest = save_bytes(b'l');
        for payload in [save_bytes(b'f'), latest.clone()] {
            let h = f.open_with(AUTOSAVE, true, 2, true).unwrap();
            f.write(h, &payload).unwrap();
            assert!(!f.close(h));
            assert_eq!(std::fs::read(&save).unwrap(), b"old valid save");
            assert_eq!(std::fs::read(&staged).unwrap(), payload);
        }
        assert_eq!(
            std::fs::read_dir(d.join("docs"))
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".pending"))
                .count(),
            1
        );
        drop(f);
        drop(lock);

        let mut next = files_in(&d);
        let h = next.open_with(AUTOSAVE, false, 3, true).unwrap();
        assert_eq!(next.read(h, SAVE_SIZE).unwrap(), latest);
        assert_eq!(std::fs::read(&save).unwrap(), latest);
        assert!(!staged.exists());
        drop(next);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn recovery_rejects_bad_crc_and_does_not_overwrite_a_newer_save() {
        let d = saves_dir("atomic-recovery-validation");
        let save = d.join("docs/ffx_001");
        let staged = pending_path(&save);
        let old = save_bytes(b'o');
        let mut corrupt = save_bytes(b'c');
        corrupt[0x50] ^= 1;
        fs::write(&save, &old).unwrap();
        fs::write(&staged, corrupt).unwrap();

        let mut f = files_in(&d);
        assert_eq!(f.attributes_with(SAVE, true), 0x80);
        assert!(!staged.exists());
        assert_eq!(fs::read(&save).unwrap(), old);

        fs::write(&staged, save_bytes(b'p')).unwrap();
        let newer = save_bytes(b'n');
        fs::write(&save, &newer).unwrap();
        OpenOptions::new()
            .write(true)
            .open(&staged)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
            .unwrap();
        let h = f.open_with(SAVE, false, 3, true).unwrap();
        assert_eq!(f.read(h, SAVE_SIZE).unwrap(), newer);
        assert_eq!(fs::read(staged).unwrap(), save_bytes(b'p'));
        f.close(h);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn recovery_sweep_preserves_an_open_temp_and_cleans_an_interrupted_temp() {
        let d = saves_dir("atomic-sweep");
        let save = d.join("docs/ffx_001");
        let stale = d.join("docs/.ffx-rust.0.0.tmp");
        let foreign = d.join("docs/ffx_001.tmp");
        let mut writer = files_in(&d);
        let h = writer.open_with(SAVE, true, 2, true).unwrap();
        let live = writer.atomic[&h].tmp.clone();
        fs::write(&stale, b"incomplete").unwrap();
        fs::write(&foreign, b"other program's file").unwrap();

        let mut next = files_in(&d);
        assert_eq!(next.attributes_with(SAVE, true), u32::MAX);
        assert!(live.exists());
        assert!(!stale.exists());
        assert!(foreign.exists());
        assert!(!pending_path(&save).exists());

        let data = save_bytes(b's');
        writer.write(h, &data).unwrap();
        assert!(writer.close(h));
        assert_eq!(fs::read(save).unwrap(), data);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn failed_write_keeps_both_previous_commit_and_previous_pending() {
        let d = saves_dir("atomic-failed-write");
        let save = d.join("docs/ffx_001");
        let staged = pending_path(&save);
        let old = save_bytes(b'o');
        let prior_pending = save_bytes(b'p');
        fs::write(&save, &old).unwrap();
        fs::write(&staged, &prior_pending).unwrap();
        let mut f = files_in(&d);
        let h = f.open_with(SAVE, true, 2, true).unwrap();
        let tmp = f.atomic[&h].tmp.clone();
        f.write(h, &save_bytes(b'f')).unwrap();
        f.atomic.get_mut(&h).unwrap().write_failed = true;
        assert!(!f.close(h));
        assert!(!tmp.exists());
        assert_eq!(fs::read(save).unwrap(), old);
        assert_eq!(fs::read(staged).unwrap(), prior_pending);
        let _ = fs::remove_dir_all(&d);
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
