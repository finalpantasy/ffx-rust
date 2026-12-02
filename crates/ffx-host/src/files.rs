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

/// Puts the finished `tmp` in place of `fin`: a rename, retried `tries`
/// times `wait` apart; if it never goes through, `tmp`'s bytes are copied
/// over `fin` in place, which is what the original's `"wb"` write did (and
/// the old file is then no longer whole while the copy runs). `tmp` is
/// removed either way. An error: neither worked, the old file is kept.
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
    let copied = std::fs::copy(tmp, fin).map(|_| ());
    let _ = std::fs::remove_file(tmp);
    match copied {
        Ok(()) => {
            crate::log::note(&format!(
                "files: {} replaced in place after the rename failed ({})",
                fin.display(),
                last.err().map_or_else(String::new, |e| e.to_string())
            ));
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// The last part of `path`, lossy.
fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

/// `<path>.tmp`, beside the file.
fn tmp_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".tmp");
    PathBuf::from(s)
}

/// Open files by handle.
#[derive(Debug, Default)]
pub struct Files {
    root: PathBuf,
    /// The documents folder on the host (`None`: none, nothing there
    /// opens).
    pub documents: Option<PathBuf>,
    open: HashMap<u32, std::fs::File>,
    /// Handles written through a temporary file (`save-atomic-write`):
    /// the `.tmp` path and the final path it replaces at close.
    atomic: HashMap<u32, (PathBuf, PathBuf)>,
    /// Handles of saves written in place (the fix off), by file name: a
    /// hard stop with one open may leave that save incomplete.
    in_place: HashMap<u32, String>,
    /// Folders already swept of stray `.tmp` files.
    swept: Vec<PathBuf>,
    next: u32,
    /// Every path opened (or tried), for the report.
    pub log: Vec<(String, bool)>,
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
            in_place: HashMap::new(),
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
    /// empty or partial file. With `atomic` such an open writes `<name>.tmp`
    /// beside it and [`Files::close`] moves it over the final file.
    pub fn open_with(
        &mut self,
        name: &str,
        write: bool,
        disposition: u32,
        atomic: bool,
    ) -> Option<u32> {
        let resolved = self.resolve(name);
        // a save (or the settings) opened for a write that is not through a
        // temporary file: [`Files::writes_in_progress`] reports it
        let save_target = resolved.clone().filter(|(p, docs)| {
            *docs
                && write
                && p.file_name()
                    .is_some_and(|n| is_save_name(&n.to_string_lossy().to_ascii_lowercase()))
        });
        let swap = resolved
            .as_ref()
            .filter(|(p, docs)| atomic && atomic_target(p, *docs, write, disposition))
            .map(|(p, _)| p.clone());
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
                    o.open(tmp_path(fin)).ok()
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
        if let Some(fin) = swap {
            self.atomic.insert(self.next, (tmp_path(&fin), fin));
        } else if let Some((p, true)) = &save_target {
            self.in_place.insert(self.next, file_name_of(p));
        }
        Some(self.next)
    }

    /// The saves and settings files with a write open: what a hard stop
    /// right now would interrupt (`crate::hardstop`). A file written
    /// through a temporary file is `safe` (the file on disk is still the
    /// old one); one written in place is not.
    #[must_use]
    pub fn writes_in_progress(&self) -> Vec<crate::hardstop::SaveWrite> {
        let mut out: Vec<crate::hardstop::SaveWrite> = self
            .atomic
            .values()
            .map(|(_, fin)| crate::hardstop::SaveWrite {
                name: file_name_of(fin),
                safe: true,
            })
            .chain(self.in_place.values().map(|n| crate::hardstop::SaveWrite {
                name: n.clone(),
                safe: false,
            }))
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Deletes the stray `.tmp` files of an interrupted write in the folder
    /// of `fin`, once per folder.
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
        f.write_all(data).ok()?;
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
    /// A file written through a temporary file (`save-atomic-write`) is
    /// flushed to disk and moved over the final file ([`replace_file`]: the
    /// rename retried for about 2 s, then a copy in place); if even that
    /// fails the temporary file is removed and the old file stays.
    pub fn close(&mut self, h: u32) {
        self.in_place.remove(&h);
        let file = self.open.remove(&h);
        let Some((tmp, fin)) = self.atomic.remove(&h) else {
            return;
        };
        let synced = file.is_some_and(|f| f.sync_all().is_ok());
        if !synced {
            let _ = std::fs::remove_file(&tmp);
            crate::log::note(&format!(
                "files: {} not flushed; the old file is kept",
                fin.display()
            ));
            return;
        }
        if let Err(e) = replace_file(&tmp, &fin, RENAME_TRIES, RENAME_WAIT, |a, b| {
            std::fs::rename(a, b)
        }) {
            crate::log::note(&format!(
                "files: {} not replaced ({e}); the old file is kept",
                fin.display()
            ));
        }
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
    fn atomic_write_keeps_the_old_file_until_close() {
        let d = saves_dir("atomic-keep");
        let save = d.join("docs/ffx_001");
        std::fs::write(&save, b"old save").unwrap();
        // an interrupted write of an earlier run
        std::fs::write(d.join("docs/ffx_002.tmp"), b"half").unwrap();
        let mut f = files_in(&d);
        let h = f.open_with(SAVE, true, 2, true).unwrap();
        assert_eq!(f.write(h, b"new").unwrap(), 3);
        // the process dies here: the handle is dropped without close
        assert_eq!(std::fs::read(&save).unwrap(), b"old save");
        assert!(!d.join("docs/ffx_002.tmp").exists(), "stray .tmp swept");
        drop(f);
        assert_eq!(std::fs::read(&save).unwrap(), b"old save");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn atomic_write_replaces_on_close() {
        let d = saves_dir("atomic-close");
        let save = d.join("docs/ffx_001");
        std::fs::write(&save, b"old save").unwrap();
        let mut f = files_in(&d);
        let h = f.open_with(SAVE, true, 2, true).unwrap();
        f.write(h, b"new save, longer").unwrap();
        f.close(h);
        assert_eq!(std::fs::read(&save).unwrap(), b"new save, longer");
        assert!(!d.join("docs/ffx_001.tmp").exists());
        // GameSetting.ini, any case; no old file
        let h = f
            .open_with("C:\\FFXDocuments\\GameSetting.ini", true, 2, true)
            .unwrap();
        f.write(h, b"ini").unwrap();
        f.close(h);
        assert_eq!(
            std::fs::read(d.join("docs/GameSetting.ini")).unwrap(),
            b"ini"
        );
        assert_eq!(std::fs::read_dir(d.join("docs")).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_failed_replace_keeps_the_old_file() {
        let d = saves_dir("atomic-fail");
        let save = d.join("docs/ffx_001");
        std::fs::write(&save, b"old save").unwrap();
        let mut f = files_in(&d);
        let h = f.open_with(SAVE, true, 2, true).unwrap();
        f.write(h, b"new").unwrap();
        // the final path becomes a non-empty directory: the rename fails
        std::fs::remove_file(&save).unwrap();
        std::fs::create_dir(&save).unwrap();
        std::fs::write(save.join("x"), b"x").unwrap();
        f.close(h);
        assert!(save.is_dir());
        assert!(!d.join("docs/ffx_001.tmp").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_blocked_rename_falls_back_to_a_copy_in_place() {
        use std::time::Duration;
        let d = saves_dir("atomic-copy");
        let (tmp, fin) = (d.join("docs/ffx_001.tmp"), d.join("docs/ffx_001"));
        std::fs::write(&fin, b"old save").unwrap();
        std::fs::write(&tmp, b"new save").unwrap();
        let mut calls = 0;
        let r = replace_file(&tmp, &fin, 3, Duration::ZERO, |_, _| {
            calls += 1;
            Err(std::io::ErrorKind::PermissionDenied.into())
        });
        assert!(r.is_ok());
        assert_eq!(calls, 3, "the rename is retried");
        assert_eq!(std::fs::read(&fin).unwrap(), b"new save");
        assert!(!tmp.exists());
        // a rename that works on the third try needs no copy
        std::fs::write(&tmp, b"third").unwrap();
        let mut calls = 0;
        let r = replace_file(&tmp, &fin, 5, Duration::ZERO, |a, b| {
            calls += 1;
            if calls < 3 {
                Err(std::io::ErrorKind::PermissionDenied.into())
            } else {
                std::fs::rename(a, b)
            }
        });
        assert!(r.is_ok());
        assert_eq!(calls, 3);
        assert_eq!(std::fs::read(&fin).unwrap(), b"third");
        assert!(!tmp.exists());
        // neither works (the final path is a non-empty directory): an error
        std::fs::write(&tmp, b"lost").unwrap();
        std::fs::remove_file(&fin).unwrap();
        std::fs::create_dir(&fin).unwrap();
        std::fs::write(fin.join("x"), b"x").unwrap();
        let r = replace_file(&tmp, &fin, 2, Duration::ZERO, |a, b| std::fs::rename(a, b));
        assert!(r.is_err());
        assert!(fin.is_dir());
        assert!(!tmp.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_hard_stop_in_a_write_leaves_the_old_save_and_names_the_write() {
        let d = saves_dir("hardstop");
        let save = d.join("docs/ffx_001");
        std::fs::write(&save, b"old save").unwrap();
        let mut f = files_in(&d);
        assert_eq!(f.writes_in_progress(), vec![]);
        let h = f.open_with(SAVE, true, 2, true).unwrap();
        f.write(h, b"half of the new sav").unwrap();
        // the hard stop: the report names the write as safe
        assert_eq!(
            f.writes_in_progress(),
            vec![crate::hardstop::SaveWrite {
                name: "ffx_001".into(),
                safe: true
            }]
        );
        // the process ends: nothing closes the handle, nothing renames
        drop(f);
        assert_eq!(std::fs::read(&save).unwrap(), b"old save");
        assert_eq!(
            std::fs::read(d.join("docs/ffx_001.tmp")).unwrap(),
            b"half of the new sav",
            "the half write stays as .tmp, never as the save"
        );
        // the next run sweeps it at its first save write and writes whole
        let mut g = files_in(&d);
        let h = g.open_with(SAVE, true, 2, true).unwrap();
        assert_eq!(std::fs::read(d.join("docs/ffx_001.tmp")).unwrap(), b"");
        g.write(h, b"new save").unwrap();
        g.close(h);
        assert_eq!(std::fs::read(&save).unwrap(), b"new save");
        assert_eq!(g.writes_in_progress(), vec![], "closed: none in progress");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_save_written_in_place_is_named_as_unsafe_until_it_closes() {
        let dir = saves_dir("hardstop-inplace");
        let mut files = files_in(&dir);
        let handle = files.open_with(SAVE, true, 2, false).unwrap();
        assert_eq!(
            files.writes_in_progress(),
            vec![crate::hardstop::SaveWrite {
                name: "ffx_001".into(),
                safe: false
            }]
        );
        files.close(handle);
        assert_eq!(files.writes_in_progress(), vec![]);
        // a read of a save and a write of another file are no save writes
        std::fs::write(dir.join("docs/ffx_002"), b"x").unwrap();
        let reader = files
            .open_with(r"C:\FFXDocuments\ffx_002", false, 3, true)
            .unwrap();
        let other = files
            .open_with(r"C:\FFXDocuments\other.dat", true, 2, true)
            .unwrap();
        assert_eq!(files.writes_in_progress(), vec![]);
        files.close(reader);
        files.close(other);
        let _ = std::fs::remove_dir_all(&dir);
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
