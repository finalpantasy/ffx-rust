//! The mods' .NET code (docs/mods.md, "How it works"): ffx-rust hosts the
//! runtime through `hostfxr` and hands the mod SDK (`FfxRust.Modding`,
//! `mods/sdk`) a table of its functions ([`Api`]).
//!
//! - **Where .NET is:** the player's .NET 10, which the installer sees to
//!   (docs/mods.md, "Where .NET is"): `dotnet/` beside `ffx-rust`, else
//!   `DOTNET_ROOT`, else the usual installs. `hostfxr` is the newest
//!   `host/fxr/<version>/` there.
//! - **Where the SDK is:** `modding/` beside `ffx-rust`, else
//!   `FFX_MODDING_DIR`: `FfxRust.Modding.dll` and its
//!   `.runtimeconfig.json`.
//! - **The start** ([`start`], before the boot):
//!   `hostfxr_initialize_for_runtime_config` with the SDK's runtime config
//!   and the .NET folder, `load_assembly_and_get_function_pointer` for
//!   `FfxRust.Modding.Host.Start` (an `UnmanagedCallersOnly` method), which
//!   gets the [`Api`] and the mods as JSON, loads each mod's assembly and
//!   runs its `Load`, and hands back its hook dispatcher ([`Callbacks`]).
//!   The hooks a mod adds in `Load` join the function table as
//!   [`Link::Managed`]; later ones are refused (the table is fixed once the
//!   game runs).
//! - **A hook's call** ([`run_hook`]): the arguments in a [`CallFrame`],
//!   the executor as this thread's router (so the mod's `Game.Call`
//!   reaches it), then the dispatcher; the mod's `Next()` comes back
//!   through [`Api::next`].

use std::cell::Cell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use super::Mod;
use crate::exec::{Exec, Next};
use crate::table::{Args, Conv, Link, Ret, Table};

/// `CallFrame::flags`: `eax` is a result.
pub const RET_EAX: u32 = 1;
/// `CallFrame::flags`: `edx` is a result too (64-bit).
pub const RET_EDX: u32 = 2;
/// `CallFrame::flags`: `st0` is a result.
pub const RET_ST0: u32 = 4;

/// One hooked call as the mod sees it.
#[repr(C)]
#[derive(Debug)]
pub struct CallFrame {
    /// The function's address.
    pub addr: u32,
    /// Its convention ([`conv_number`]).
    pub conv: u32,
    /// `ecx`.
    pub ecx: u32,
    /// `edx`.
    pub edx: u32,
    /// The stack words (the mod may change them before `Next()`).
    pub stack: *mut u32,
    /// How many.
    pub words: u32,
    /// The result: `eax`.
    pub eax: u32,
    /// The result: `edx`.
    pub ret_edx: u32,
    /// Which results are set ([`RET_EAX`], [`RET_EDX`], [`RET_ST0`]).
    pub flags: u32,
    /// The result: `ST0`.
    pub st0: f64,
    /// The executor (the host's; the mod passes it back).
    exec: *mut c_void,
    /// The rest of the chain (the host's).
    next: Next,
}

/// What a call from a mod returned ([`Api::call`]).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct CallOut {
    /// `eax`.
    pub eax: u32,
    /// `edx`.
    pub edx: u32,
    /// `ST0`, as the call's float kind stored it.
    pub st0: f64,
}

/// ffx-rust's functions for the SDK. `size` and `version` first, so the
/// SDK can tell what it got.
#[repr(C)]
#[derive(Debug)]
pub struct Api {
    /// `size_of::<Api>()`.
    pub size: u32,
    /// [`super::API`].
    pub version: u32,
    /// A log line (UTF-8): level 0 info, 1 warning, 2 error.
    pub log: extern "C" fn(level: i32, text: *const u8, len: usize),
    /// Hooks `addr` with the dispatcher's hook `id`: 0, or -1 when no
    /// function is at `addr`, -2 when the game already runs.
    pub hook: extern "C" fn(addr: u32, id: u32) -> i32,
    /// The rest of a hooked call's chain, with the frame's (possibly
    /// changed) arguments; its result into the frame.
    pub next: extern "C" fn(frame: *mut CallFrame),
    /// Calls the game's function at `addr` (`conv` as [`conv_number`],
    /// `float` 0 none, 1 `f32`, 2 `f64`): 0, or -1 off a game thread.
    pub call: extern "C" fn(
        addr: u32,
        conv: u32,
        ecx: u32,
        edx: u32,
        stack: *const u32,
        words: u32,
        float: u32,
        out: *mut CallOut,
    ) -> i32,
    /// The arena's base (game address 0), null before the boot.
    pub arena: extern "C" fn() -> *mut u8,
}

/// What the SDK hands back from `Start`.
#[repr(C)]
#[derive(Debug)]
pub struct Callbacks {
    /// Runs hook `id` on a call.
    pub dispatch: Option<extern "C" fn(id: u32, frame: *mut CallFrame)>,
}

/// The SDK's dispatcher (0 until started).
static DISPATCH: AtomicUsize = AtomicUsize::new(0);
/// The arena's base, set at the boot ([`booted`]).
static ARENA: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());

thread_local! {
    /// The table while `Start` runs: the hooks the mods add join it.
    static TABLE: Cell<*mut Table> = const { Cell::new(std::ptr::null_mut()) };
}

/// A convention's number in the API: 0 `cdecl`, 1 `stdcall`, 2
/// `thiscall`, 3 `fastcall`, 4 `fastcall` with the caller popping.
#[must_use]
pub fn conv_number(c: Conv) -> u32 {
    match c {
        Conv::Cdecl => 0,
        Conv::Stdcall => 1,
        Conv::Thiscall => 2,
        Conv::Fastcall => 3,
        Conv::FastcallCallerPops => 4,
    }
}

fn conv_of(n: u32) -> Conv {
    match n {
        1 => Conv::Stdcall,
        2 => Conv::Thiscall,
        3 => Conv::Fastcall,
        4 => Conv::FastcallCallerPops,
        _ => Conv::Cdecl,
    }
}

extern "C" fn api_log(level: i32, text: *const u8, len: usize) {
    if text.is_null() {
        return;
    }
    // SAFETY: the SDK passes `len` bytes of UTF-8 it owns for the call.
    let bytes = unsafe { std::slice::from_raw_parts(text, len) };
    let kind = match level {
        1 => "warning: ",
        2 => "error: ",
        _ => "",
    };
    // stderr too: the notes the report keeps are capped, and a mod's log
    // is for players and modders (ffx-launch keeps stderr in ffx-rust.log)
    let line = format!("mod: {kind}{}", String::from_utf8_lossy(bytes));
    eprintln!("{line}");
    crate::log::note(&line);
}

extern "C" fn api_hook(addr: u32, id: u32) -> i32 {
    let table = TABLE.with(Cell::get);
    if table.is_null() {
        return -2;
    }
    // SAFETY: set by `start` for the duration of `Start`, on this thread,
    // from a `&mut Table` nothing else uses meanwhile.
    let table = unsafe { &mut *table };
    if table.chain(addr, Link::Managed(id)) {
        0
    } else {
        -1
    }
}

extern "C" fn api_next(frame: *mut CallFrame) {
    // SAFETY: the frame `run_hook` made, still on its stack (the mod calls
    // `Next()` from inside the hook).
    let f = unsafe { &mut *frame };
    // SAFETY: as above, `stack` holds `words` words.
    let stack = unsafe { std::slice::from_raw_parts(f.stack, f.words as usize) }.to_vec();
    let args = Args {
        ecx: f.ecx,
        edx: f.edx,
        stack,
        slots: 0,
    };
    // SAFETY: the executor `run_hook` was called with, suspended in the
    // hook's call on this thread.
    let e = unsafe { &mut *f.exec.cast::<Exec>() };
    let ret = f.next.call(e, &args);
    put_ret(f, ret);
}

#[allow(clippy::too_many_arguments)] // the C call's shape
extern "C" fn api_call(
    addr: u32,
    conv: u32,
    ecx: u32,
    edx: u32,
    stack: *const u32,
    words: u32,
    float: u32,
    out: *mut CallOut,
) -> i32 {
    if !ffx_bridge::route::active() {
        return -1;
    }
    let stack = if stack.is_null() || words == 0 {
        &[][..]
    } else {
        // SAFETY: the SDK passes `words` words it owns for the call.
        unsafe { std::slice::from_raw_parts(stack, words as usize) }
    };
    let float = match float {
        1 => ffx_bridge::route::Float::F32,
        2 => ffx_bridge::route::Float::F64,
        _ => ffx_bridge::route::Float::None,
    };
    let r = ffx_bridge::route::call(addr, conv_of(conv), ecx, edx, stack, float);
    if !out.is_null() {
        // SAFETY: the SDK's out-structure.
        unsafe {
            *out = CallOut {
                eax: r.eax,
                edx: r.edx,
                st0: r.st0,
            };
        }
    }
    0
}

extern "C" fn api_arena() -> *mut u8 {
    ARENA.load(Ordering::Acquire)
}

fn put_ret(f: &mut CallFrame, ret: Ret) {
    f.flags = 0;
    if ret.sets_eax {
        f.eax = ret.eax;
        f.flags |= RET_EAX;
    }
    if let Some(d) = ret.edx {
        f.ret_edx = d;
        f.flags |= RET_EDX;
    }
    if let Some(s) = ret.st0 {
        f.st0 = s;
        f.flags |= RET_ST0;
    }
}

fn ret_of(f: &CallFrame) -> Ret {
    Ret {
        eax: f.eax,
        edx: (f.flags & RET_EDX != 0).then_some(f.ret_edx),
        st0: (f.flags & RET_ST0 != 0).then_some(f.st0),
        sets_eax: f.flags & RET_EAX != 0,
    }
}

/// Runs the mod hook `id` on a call: its frame, the executor as the
/// router, the SDK's dispatcher; the hook's result.
pub fn run_hook(e: &mut Exec, id: u32, args: &Args, next: Next) -> Ret {
    let dispatch = DISPATCH.load(Ordering::Acquire);
    if dispatch == 0 {
        return next.call(e, args);
    }
    // SAFETY: set from the SDK's `Callbacks::dispatch`, a function pointer.
    let dispatch: extern "C" fn(u32, *mut CallFrame) = unsafe { std::mem::transmute(dispatch) };
    let conv = e
        .shared()
        .table
        .get(next.addr(e))
        .map_or(Conv::Cdecl, |entry| entry.conv);
    let mut stack = args.stack.clone();
    let words = u32::try_from(stack.len()).unwrap_or(u32::MAX);
    let addr = next.addr(e);
    let exec: *mut Exec = e;
    let mut frame = CallFrame {
        addr,
        conv: conv_number(conv),
        ecx: args.ecx,
        edx: args.edx,
        stack: stack.as_mut_ptr(),
        words,
        eax: 0,
        ret_edx: 0,
        flags: 0,
        st0: 0.0,
        exec: exec.cast(),
        next,
    };
    // SAFETY: the executor outlives the guard; while the hook runs it
    // reaches the executor only through the router and the frame (on this
    // thread, nested), as a routed port does.
    let me: &mut dyn ffx_bridge::route::Router = unsafe { &mut *exec };
    let router = unsafe { ffx_bridge::route::enter(NonNull::from(me)) };
    dispatch(id, &raw mut frame);
    drop(router);
    ret_of(&frame)
}

/// Notes the arena's base for the mods (`Api::arena`): after the boot.
pub fn booted(e: &Exec) {
    ARENA.store(e.arena().base(), Ordering::Release);
}

/// The .NET install: `dotnet/` beside `ffx-rust`, `DOTNET_ROOT`, the
/// usual system and per-user installs.
fn dotnet_root(exe_dir: Option<&Path>) -> Option<PathBuf> {
    let mut tries: Vec<PathBuf> = Vec::new();
    if let Some(d) = exe_dir {
        tries.push(d.join("dotnet"));
    }
    if let Some(r) = std::env::var_os("DOTNET_ROOT").filter(|v| !v.is_empty()) {
        tries.push(PathBuf::from(r));
    }
    if cfg!(windows) {
        if let Some(p) = std::env::var_os("ProgramFiles") {
            tries.push(PathBuf::from(p).join("dotnet"));
        }
        // a per-user install (dotnet-install.ps1's default)
        if let Some(p) = std::env::var_os("LOCALAPPDATA") {
            tries.push(PathBuf::from(p).join("Microsoft").join("dotnet"));
        }
    } else if cfg!(target_os = "macos") {
        tries.push("/usr/local/share/dotnet".into());
        tries.push("/opt/homebrew/share/dotnet".into());
    } else {
        tries.extend(
            ["/usr/lib/dotnet", "/usr/share/dotnet", "/usr/lib64/dotnet"].map(PathBuf::from),
        );
    }
    if let Some(home) = std::env::var_os("HOME") {
        tries.push(PathBuf::from(home).join(".dotnet"));
    }
    tries
        .into_iter()
        .find(|d| d.join("host").join("fxr").is_dir())
}

/// The newest `hostfxr` under `root`.
fn hostfxr(root: &Path) -> Option<PathBuf> {
    let file = if cfg!(windows) {
        "hostfxr.dll"
    } else if cfg!(target_os = "macos") {
        "libhostfxr.dylib"
    } else {
        "libhostfxr.so"
    };
    let mut versions: Vec<(Vec<u64>, PathBuf)> = std::fs::read_dir(root.join("host").join("fxr"))
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let v: Vec<u64> = name
                .split(['.', '-'])
                .map_while(|p| p.parse().ok())
                .collect();
            let lib = e.path().join(file);
            (!v.is_empty() && lib.is_file()).then_some((v, lib))
        })
        .collect();
    versions.sort();
    versions.pop().map(|(_, p)| p)
}

/// The SDK's folder: `modding/` beside `ffx-rust`, else
/// `FFX_MODDING_DIR`.
fn sdk_dir(exe_dir: Option<&Path>) -> Option<PathBuf> {
    let has = |d: &Path| d.join("FfxRust.Modding.dll").is_file();
    exe_dir
        .map(|d| d.join("modding"))
        .filter(|d| has(d))
        .or_else(|| {
            std::env::var_os("FFX_MODDING_DIR")
                .map(PathBuf::from)
                .filter(|d| has(d))
        })
}

/// A path as `hostfxr`'s `char_t` string: UTF-16 on Windows, bytes
/// elsewhere, NUL-terminated.
#[cfg(windows)]
fn char_t(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    p.as_os_str().encode_wide().chain([0]).collect()
}
#[cfg(not(windows))]
fn char_t(p: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    p.as_os_str()
        .as_bytes()
        .iter()
        .copied()
        .chain([0])
        .collect()
}
#[cfg(windows)]
fn char_s(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
#[cfg(not(windows))]
fn char_s(s: &str) -> Vec<u8> {
    s.bytes().chain([0]).collect()
}

#[cfg(windows)]
type CharT = u16;
#[cfg(not(windows))]
type CharT = u8;

/// `hostfxr_initialize_parameters`.
#[repr(C)]
struct InitParams {
    size: usize,
    host_path: *const CharT,
    dotnet_root: *const CharT,
}

type InitFn = unsafe extern "C" fn(*const CharT, *const InitParams, *mut *mut c_void) -> i32;
type DelegateFn = unsafe extern "C" fn(*mut c_void, i32, *mut *mut c_void) -> i32;
type CloseFn = unsafe extern "C" fn(*mut c_void) -> i32;
type LoadFn = unsafe extern "C" fn(
    *const CharT,
    *const CharT,
    *const CharT,
    *const CharT,
    *mut c_void,
    *mut *mut c_void,
) -> i32;
type StartFn = unsafe extern "C" fn(*const Api, *const u8, i32, *mut Callbacks) -> i32;

/// `hdt_load_assembly_and_get_function_pointer`.
const LOAD_ASSEMBLY_AND_GET_FUNCTION_POINTER: i32 = 5;

/// The mods as the SDK's `Start` reads them (JSON).
fn mods_json(mods: &[Mod], settings: Option<&Path>) -> String {
    fn s(v: &str) -> String {
        let mut o = String::from("\"");
        for c in v.chars() {
            match c {
                '"' => o.push_str("\\\""),
                '\\' => o.push_str("\\\\"),
                c if u32::from(c) < 0x20 => {
                    use std::fmt::Write as _;
                    let _ = write!(o, "\\u{:04x}", u32::from(c));
                }
                c => o.push(c),
            }
        }
        o.push('"');
        o
    }
    let items: Vec<String> = mods
        .iter()
        .filter_map(|m| {
            let asm = m.assembly()?;
            let data = settings.map_or_else(|| m.dir.clone(), |d| d.join("mods").join(&m.id));
            Some(format!(
                "{{\"id\":{},\"name\":{},\"folder\":{},\"assembly\":{},\"data\":{}}}",
                s(&m.id),
                s(m.name()),
                s(&m.dir.to_string_lossy()),
                s(&asm.to_string_lossy()),
                s(&data.to_string_lossy()),
            ))
        })
        .collect();
    format!("{{\"api\":{},\"mods\":[{}]}}", super::API, items.join(","))
}

/// ffx-rust's functions for the SDK.
#[allow(clippy::cast_possible_truncation)] // a few dozen bytes
static API_TABLE: Api = Api {
    size: std::mem::size_of::<Api>() as u32,
    version: super::API,
    log: api_log,
    hook: api_hook,
    next: api_next,
    call: api_call,
    arena: api_arena,
};

/// The library `hostfxr` stays loaded for the process.
static HOSTFXR: std::sync::OnceLock<libloading::Library> = std::sync::OnceLock::new();

/// Starts .NET and the mods' code ([`dotnet`](self)); their hooks join
/// `table`. A problem is a note and no code mods (the files stay).
pub fn start(table: &mut Table, mods: &[Mod], settings: Option<&Path>) {
    if let Err(why) = try_start(table, mods, settings) {
        crate::log::note(&format!("mods: .NET: {why}; the mods' code doesn't run"));
    }
}

fn try_start(table: &mut Table, mods: &[Mod], settings: Option<&Path>) -> Result<(), String> {
    let exe = std::env::current_exe().ok();
    let exe_dir = exe.as_deref().and_then(Path::parent);
    let root = dotnet_root(exe_dir).ok_or("no .NET 10 runtime installed")?;
    let fxr = hostfxr(&root).ok_or_else(|| format!("no hostfxr in {}", root.display()))?;
    let sdk = sdk_dir(exe_dir).ok_or("no FfxRust.Modding.dll (modding/ beside ffx-rust)")?;
    let assembly = sdk.join("FfxRust.Modding.dll");
    let config = sdk.join("FfxRust.Modding.runtimeconfig.json");
    // SAFETY: loading the runtime's host library, which has no
    // initialisers with requirements of ours.
    let lib =
        unsafe { libloading::Library::new(&fxr) }.map_err(|e| format!("{}: {e}", fxr.display()))?;
    let lib = HOSTFXR.get_or_init(|| lib);
    // SAFETY: the documented exports with their documented signatures.
    let (init, delegate, close) = unsafe {
        (
            *lib.get::<InitFn>(b"hostfxr_initialize_for_runtime_config\0")
                .map_err(|e| e.to_string())?,
            *lib.get::<DelegateFn>(b"hostfxr_get_runtime_delegate\0")
                .map_err(|e| e.to_string())?,
            *lib.get::<CloseFn>(b"hostfxr_close\0")
                .map_err(|e| e.to_string())?,
        )
    };
    let config_s = char_t(&config);
    let root_s = char_t(&root);
    let host_s = exe.as_deref().map_or_else(|| char_t(Path::new("")), char_t);
    let params = InitParams {
        size: std::mem::size_of::<InitParams>(),
        host_path: host_s.as_ptr(),
        dotnet_root: root_s.as_ptr(),
    };
    let mut handle: *mut c_void = std::ptr::null_mut();
    // SAFETY: NUL-terminated strings and a parameter block that outlive
    // the call; the out-handle is a local.
    let rc = unsafe { init(config_s.as_ptr(), &raw const params, &raw mut handle) };
    if rc < 0 || handle.is_null() {
        return Err(format!(
            "hostfxr_initialize_for_runtime_config: {:#x}",
            rc.cast_unsigned()
        ));
    }
    let mut load: *mut c_void = std::ptr::null_mut();
    // SAFETY: the handle just made; the out-pointer is a local.
    let rc = unsafe {
        delegate(
            handle,
            LOAD_ASSEMBLY_AND_GET_FUNCTION_POINTER,
            &raw mut load,
        )
    };
    // SAFETY: the handle isn't needed once the delegate is had.
    unsafe { close(handle) };
    if rc < 0 || load.is_null() {
        return Err(format!(
            "hostfxr_get_runtime_delegate: {:#x}",
            rc.cast_unsigned()
        ));
    }
    // SAFETY: the delegate's documented signature.
    let load: LoadFn = unsafe { std::mem::transmute(load) };
    let asm_s = char_t(&assembly);
    let type_s = char_s("FfxRust.Modding.Host, FfxRust.Modding");
    let method_s = char_s("Start");
    let mut start: *mut c_void = std::ptr::null_mut();
    // `UNMANAGEDCALLERSONLY_METHOD`: `(const char_t*)-1`
    let unmanaged = usize::MAX as *const CharT;
    // SAFETY: NUL-terminated strings that outlive the call.
    let rc = unsafe {
        load(
            asm_s.as_ptr(),
            type_s.as_ptr(),
            method_s.as_ptr(),
            unmanaged,
            std::ptr::null_mut(),
            &raw mut start,
        )
    };
    if rc < 0 || start.is_null() {
        return Err(format!(
            "FfxRust.Modding.Host.Start in {}: {:#x}",
            assembly.display(),
            rc.cast_unsigned()
        ));
    }
    // SAFETY: `Start`'s signature in the SDK.
    let start: StartFn = unsafe { std::mem::transmute(start) };
    let json = mods_json(mods, settings);
    let mut cb = Callbacks { dispatch: None };
    TABLE.with(|t| t.set(table));
    let len = i32::try_from(json.len()).unwrap_or(i32::MAX);
    // SAFETY: the API table is static; the JSON outlives the call; the
    // callbacks are a local the SDK fills.
    let rc = unsafe { start(&raw const API_TABLE, json.as_ptr(), len, &raw mut cb) };
    TABLE.with(|t| t.set(std::ptr::null_mut()));
    if let Some(d) = cb.dispatch {
        DISPATCH.store(d as usize, Ordering::Release);
    }
    if rc != 0 {
        return Err(format!("the SDK's Start returned {rc}"));
    }
    crate::log::note(&format!(
        "mods: .NET {} from {}",
        fxr.parent()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy())
            .unwrap_or_default(),
        root.display()
    ));
    Ok(())
}
