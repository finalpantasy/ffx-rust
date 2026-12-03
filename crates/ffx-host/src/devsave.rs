//! The harness's `devsave <n> [lockstep]` in `ffx-rust`: loads developer
//! save `n` (1..110) the way the developers' own loader does, at the
//! clock's frame boundary, as the hook's `crate::devsave` does inside
//! `FFX.exe` (docs/harness.md, "Developer saves").
//!
//! The saves are `ffx_data/gamedata/ps3data/savesforviewer/1` .. `110` in
//! `FFX_Data.vbf`. Their loader, `TkDebugLoadViewerSave` (`0x008b55e0`,
//! cdecl `(n)`), has `debugLoadForViewer` (`0x00649040`, cdecl
//! `(n, buffer, size) -> 0 | -1`) read the file with the CRT's `fopen`,
//! which cannot see into the archive. With the harness on, [`register`]
//! puts [`load_for_viewer`] in the table under that address: it reads the
//! same name through the game's own file layer (`fiosUnifyFilename`,
//! `fiosIsFileExist`, `fiosOpen(path, 1)`, `fiosRead`, `fiosClose`), with
//! the original's results (0 and the file's bytes at the buffer's start,
//! the rest of the buffer as it was; -1 when there is no such file).
//! Without the harness it runs the original's port
//! (`ffx_system::wp5h_devsave`). [`load`] then calls
//! `TkDebugLoadViewerSave` (its `ported!` entry, the same module's),
//! with the control taken and, on the title, the title script's part around
//! its Load menu run first, as `loadsave` does.

use std::sync::atomic::{AtomicBool, Ordering};

use ffx_bridge::Mem;
use ffx_system::wp5h_devsave::bridge as dv;

use crate::exec::Exec;
use crate::table::{Args, Conv, Entry, Port, Ret, Table};

const SCRIPT_CONTEXT: u32 = 0x0132_6b28;
const CTRL_WORKS: u32 = 0x0132_5ba0;
const SAVE_DATA: u32 = 0x0112_ca90;
/// `TkDebugLoadViewerSave`'s last loaded save.
const VIEWER_SAVE_LAST: u32 = 0x00c5_a038;
const TITLE_MAP: u16 = 0x17;
/// `AtelSetEventJump2(map, entrance, 1)`: the map change `Native_MapChange` makes.
const MAP_CHANGE: u32 = 0x0086_ff40;

const DEBUG_LOAD_FOR_VIEWER: u32 = 0x0064_9040;
const TK_DEBUG_LOAD_VIEWER_SAVE: u32 = 0x008b_55e0;
const FIOS_UNIFY_FILENAME: u32 = 0x0067_9820;
const FIOS_IS_FILE_EXIST: u32 = 0x0067_96f0;
const FIOS_OPEN: u32 = 0x0067_9730;
const FIOS_READ: u32 = 0x0067_9800;
const FIOS_CLOSE: u32 = 0x0067_9510;

/// The developers' folder, as `debugLoadForViewer` names it.
const FOLDER: &str = "/FFX_Data/GameData/PS3Data/savesforviewer/";
/// The highest developer save the archive holds.
pub const LAST: i32 = 110;
/// `fiosUnifyFilename`'s output size, as the hook passes it.
const PATH_SIZE: u32 = 0x100;

/// Puts the archive reader under `debugLoadForViewer` (`0x00649040`).
pub fn register(t: &mut Table) {
    // push ebp; mov ebp, esp; sub esp, 0x40c
    t.wrap(
        DEBUG_LOAD_FOR_VIEWER,
        Entry {
            name: "debugLoadForViewer",
            conv: Conv::Cdecl,
            words: 3,
            port: Port::Exec(load_for_viewer),
        },
        &[0x55, 0x8b, 0xec, 0x81, 0xec, 0x0c, 0x04, 0x00, 0x00],
    );
}

/// Sets a game's `devsave_loading` while it lives.
struct Loading<'a>(&'a AtomicBool);

impl<'a> Loading<'a> {
    fn new(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Release);
        Self(flag)
    }
}

impl Drop for Loading<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// `debugLoadForViewer(n, buffer, size)`: with the harness or inside
/// [`load`] (a frontend's request, `crate::requests`), 0 with the file's
/// bytes (at most `size`) at `buffer`, -1 when the archive has no save `n`;
/// otherwise (the game's own debug calls), the original.
fn load_for_viewer(e: &mut Exec, args: &Args) -> Ret {
    let a = |i| args.stack.get(i).copied().unwrap_or(0);
    let (n, buffer, size) = (a(0), a(1), a(2));
    if !crate::harness::enabled() && !e.shared().devsave_loading.load(Ordering::Acquire) {
        return Ret::eax(original(e, n, buffer, size));
    }
    Ret::eax(read(e, n.cast_signed(), buffer, size).map_or(u32::MAX, |_| 0))
}

/// The original `debugLoadForViewer` (its port,
/// `ffx_system::wp5h_devsave`), its frame in the arena: the C runtime's
/// `fopen` of the save, which finds no file outside the archive; -1 (and
/// the message to `crossAssertOutput`), or 0 with the file read.
fn original(e: &mut Exec, n: u32, buffer: u32, size: u32) -> u32 {
    let frame = e.alloc(dv::FRAME);
    if frame == 0 {
        return u32::MAX;
    }
    let mut mem = e.mem_owned();
    let r = dv::debug_load_for_viewer(
        &mut mem,
        frame + dv::FRAME,
        n,
        buffer,
        size,
        &mut |_, f, args| e.call_cdecl(f, args).unwrap_or(0),
    );
    e.release(frame);
    r
}

/// Reads developer save `n` into `buffer` through the game's file layer;
/// the byte count.
fn read(e: &mut Exec, n: i32, buffer: u32, size: u32) -> Option<u32> {
    let mut name = format!("{FOLDER}{n}").into_bytes();
    name.push(0);
    #[allow(clippy::cast_possible_truncation)] // a short name
    let block = e.alloc(name.len() as u32 + PATH_SIZE);
    if block == 0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)] // as above
    let path = block + name.len() as u32;
    {
        let mut mem = e.mem();
        mem.write_bytes(block, &name);
        mem.write_bytes(path, &[0; PATH_SIZE as usize]);
    }
    let r = read_named(e, block, path, buffer, size);
    e.release(block);
    r
}

fn read_named(e: &mut Exec, name: u32, path: u32, buffer: u32, size: u32) -> Option<u32> {
    e.call_cdecl(FIOS_UNIFY_FILENAME, &[name, path, PATH_SIZE])
        .ok()?;
    // fiosIsFileExist answers in al
    if e.call_cdecl(FIOS_IS_FILE_EXIST, &[path])
        .ok()?
        .to_le_bytes()[0]
        == 0
    {
        return None;
    }
    // mode 1: read (every reader of the game passes 1)
    let file = e.call_cdecl(FIOS_OPEN, &[path, 1]).ok()?;
    if file == 0 {
        return None;
    }
    let got = e.call_cdecl(FIOS_READ, &[file, buffer, size]).ok();
    let _ = e.call_cdecl(FIOS_CLOSE, &[file]);
    got
}

/// Loads developer save `n` and starts its map: the reply names the map,
/// the entrance, the scenario (story progress) and the place name index,
/// as the hook's.
///
/// # Errors
/// When `n` is out of range, the archive has no such save, no event runs
/// yet, or a call fails.
pub fn load(e: &mut Exec, n: i32) -> Result<String, String> {
    crate::harness::refuse_in_battle(e)?;
    if !(1..=LAST).contains(&n) {
        return Err(format!("developer save {n}: the archive holds 1..{LAST}"));
    }
    if e.mem().read::<u32>(SCRIPT_CONTEXT) == 0 {
        return Err("no event runs yet".into());
    }
    let title = e.mem().read::<u16>(SAVE_DATA) == TITLE_MAP;
    if title {
        crate::harness::leave_title(e)?;
    }
    // the loader skips a repeat of the last save (the mod does the same);
    // it acts only when the current ctrl work holds the control: take it
    // as loadsave does (ctrl work 0, bit 0x80, the context put back)
    let (old, forced) = {
        let mut mem = e.mem();
        mem.write(VIEWER_SAVE_LAST, u32::MAX);
        let old: u32 = mem.read(SCRIPT_CONTEXT);
        mem.write(SCRIPT_CONTEXT, CTRL_WORKS);
        let flags: u8 = mem.read(CTRL_WORKS);
        mem.write(CTRL_WORKS, flags | 0x80);
        (old, flags & 0x80 == 0)
    };
    let r = {
        // this game's `debugLoadForViewer` reads from the archive while
        // the load runs (cleared on every way out)
        let shared = std::sync::Arc::clone(e.shared());
        let _loading = Loading::new(&shared.devsave_loading);
        e.call_cdecl(TK_DEBUG_LOAD_VIEWER_SAVE, &[n.cast_unsigned()])
    };
    e.mem().write(SCRIPT_CONTEXT, old);
    r.map_err(|err| err.to_string())?;
    let mem = e.mem();
    if mem.read::<u32>(VIEWER_SAVE_LAST) != n.cast_unsigned() {
        return Err(format!("developer save {n} could not be read"));
    }
    Ok(format!(
        "developer save {n} map {} entrance {} scenario {} place {} context {old:#x}{}{}",
        mem.read::<u16>(SAVE_DATA),
        mem.read::<u8>(SAVE_DATA + 0xc),
        mem.read::<u16>(SAVE_DATA + 0xbec),
        mem.read::<u16>(SAVE_DATA + 0xe),
        if title { " (from the title)" } else { "" },
        if forced { " (control taken)" } else { "" }
    ))
}

/// The map change `Native_MapChange` makes (`AtelSetEventJump2`,
/// `0x0086ff40(map, entrance, 1)`) for a restored test room, set up as the
/// harness's `loadsave` does it: from the title map the title is left, and
/// the jump runs with ctrl work 0 holding the control (the call acts only
/// then). Returns the map words afterwards.
///
/// # Errors
/// When no event runs yet, or a call fails.
pub fn jump(e: &mut Exec, map: u16, entrance: u8) -> Result<String, String> {
    if e.mem().read::<u32>(SCRIPT_CONTEXT) == 0 {
        return Err("no event runs yet".into());
    }
    let title = e.mem().read::<u16>(SAVE_DATA) == TITLE_MAP;
    if title {
        crate::harness::leave_title(e)?;
    }
    let (old, forced) = {
        let mut mem = e.mem();
        let old: u32 = mem.read(SCRIPT_CONTEXT);
        mem.write(SCRIPT_CONTEXT, CTRL_WORKS);
        let flags: u8 = mem.read(CTRL_WORKS);
        mem.write(CTRL_WORKS, flags | 0x80);
        (old, flags & 0x80 == 0)
    };
    let r = e.call_cdecl(MAP_CHANGE, &[u32::from(map), u32::from(entrance), 1]);
    e.mem().write(SCRIPT_CONTEXT, old);
    r.map_err(|err| err.to_string())?;
    let mem = e.mem();
    Ok(format!(
        "map jump {map} entrance {entrance}: map words {} {} {} context {old:#x}{}{}",
        mem.read::<u16>(SAVE_DATA),
        mem.read::<u16>(SAVE_DATA + 2),
        mem.read::<u8>(SAVE_DATA + 0xc),
        if title { " (from the title)" } else { "" },
        if forced { " (control taken)" } else { "" }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reader_wraps_debug_load_for_viewer() {
        let mut t = Table::new();
        register(&mut t);
        let entry = t.get(DEBUG_LOAD_FOR_VIEWER).expect("an entry");
        assert_eq!(entry.name, "debugLoadForViewer");
        assert_eq!((entry.conv, entry.words), (Conv::Cdecl, 3));
        // the original's prologue is checked against the image
        assert!(t.wrapped().any(|(a, _)| a == DEBUG_LOAD_FOR_VIEWER));
    }

    #[test]
    fn ffx_rust_has_it_in_its_table() {
        let t = crate::ports::table();
        assert_eq!(
            t.get(DEBUG_LOAD_FOR_VIEWER).map(|e| e.name),
            Some("debugLoadForViewer")
        );
        // the loader runs as its port, without the emulator too
        assert_eq!(
            t.get(TK_DEBUG_LOAD_VIEWER_SAVE).map(|e| e.name),
            Some("TkDebugLoadViewerSave")
        );
        assert_eq!(dv::TK_DEBUG_LOAD_VIEWER_SAVE, TK_DEBUG_LOAD_VIEWER_SAVE);
        assert_eq!(dv::DEBUG_LOAD_FOR_VIEWER, DEBUG_LOAD_FOR_VIEWER);
    }
}
