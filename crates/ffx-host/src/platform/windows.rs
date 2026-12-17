//! [`WindowsPlatform`]: the real Win32 window and its messages, the cursor
//! and the timers (docs/host.md, "Windows", "The platform seam").
//!
//! - **The window.** [`Platform::register_class`] registers a real class
//!   of the game's name whose procedure is [`host_wndproc`] (a Rust
//!   function), with `FFX.exe`'s own icon; [`Platform::create_window`]
//!   makes the real window with the game's strings, styles and size. The
//!   game holds the real `HWND` (a 32-bit value: window handles fit in 32
//!   bits on 64-bit Windows too).
//! - **Messages.** What Windows *sends* to the window (`WM_SIZE`,
//!   `WM_ACTIVATE`, `WM_CLOSE`) reaches [`host_wndproc`] on the game's
//!   main thread with no executor at hand: it is queued for
//!   [`Platform::take_sent`]. `PeekMessage` peeks the real queue.
//! - **Background mode** (`FFX_HARNESS_BACKGROUND=1`, the harness's,
//!   [`crate::harness::background`]): the window is made without
//!   `WS_VISIBLE`, `ShowWindow` shows it without activating it and puts it
//!   at the bottom of the window stack, `SetWindowPos` never raises or
//!   activates it, and the pointer the game reads is far outside its
//!   window, as `ffx-hook`'s harness does for `FFX.exe`. The game never
//!   moves or clips the user's mouse pointer (`SetCursorPos`, `ClipCursor`
//!   do nothing; outside the harness too, for now).
//! - **Input** ([`input`]): the host's `DirectInput8` behind the game's
//!   devices, `XInput`, the raw input device names.
//! - **Sound** (`audio_out`): the mix on the default device through WASAPI
//!   (the hook's `rust_audio_out.rs`, compiled here too).
//! - **Steam** ([`steam`], `super::steam_api`): `steam_api64.dll`, loaded
//!   at run time.
//! - **The documents folder and message boxes** (`shell`, `ffx-launch`'s):
//!   `SHGetFolderPathW(CSIDL_PERSONAL)`, `MessageBoxW`.
//! - **The process end**: `TerminateProcess`.
//! - **Graphics.** The real D3D11 device ([`crate::d3d11`]), its swap chain
//!   on the real window; for the wgpu back end (`FFX_HOST_GFX=wgpu`:
//!   Direct3D 12 or Vulkan) the same window as a [`super::GfxWindow`]
//!   ([`gfx_window`]).
//! - **Timers.** `timeBeginPeriod`/`timeEndPeriod` forward, so `Sleep`
//!   has the 1 ms granularity the game asks for, not Windows' default
//!   15.6 ms.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, UpdateWindow};
use windows_sys::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows_sys::Win32::System::LibraryLoader::{
    EnumResourceNamesW, GetModuleHandleW, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE,
    LoadLibraryExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use super::{DeviceCall, DeviceInfo, Message, Platform, Point, Property, Rect, WindowRequest};

/// The mix on the default output device (WASAPI, shared mode, the `wasapi`
/// crate): the hook's `rust_audio_out.rs`, the same file, compiled here
/// too.
#[path = "../../../ffx-hook/src/rust_audio_out.rs"]
mod audio_out;
pub(crate) mod gfx_window;
mod input;
/// The documents folder and the message box: `ffx-launch`'s, the same
/// file, compiled here too.
#[path = "../../../ffx-launch/src/shell.rs"]
mod shell;
/// Steam's library (`steam_api64.dll` here), shared with the native
/// platform.
pub use super::steam_api as steam;

/// The report's path, for [`native_failure`]'s message.
static FAILURE_LOG: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();

/// A player's run that fails in native code (an access violation or an
/// instruction the processor lacks, outside what a hard stop catches) ended
/// with no window and no word: "it does nothing" (a tester, 2026-12-17).
/// From here on the first such failure leaves a line in the report (`log`,
/// [`log_to_file_when_silent`]'s path) and a message box, then goes on to
/// Windows as before (its error reporting, the exit code).
pub fn report_native_failures(log: Option<std::path::PathBuf>) {
    use windows_sys::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter;
    let _ = FAILURE_LOG.set(log);
    // SAFETY: a filter with the documented signature, for the whole process.
    unsafe { SetUnhandledExceptionFilter(Some(native_failure)) };
}

/// The filter of [`report_native_failures`]: `EXCEPTION_CONTINUE_SEARCH`
/// (0), so Windows ends the process as it would have.
unsafe extern "system" fn native_failure(
    info: *const windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32 {
    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    const CONTINUE_SEARCH: i32 = 0;
    if ONCE.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return CONTINUE_SEARCH;
    }
    // SAFETY: Windows passes valid exception pointers (null checked).
    let Some(record) =
        (unsafe { info.as_ref() }).and_then(|i| unsafe { i.ExceptionRecord.as_ref() })
    else {
        return CONTINUE_SEARCH;
    };
    #[allow(clippy::cast_sign_loss)] // NTSTATUS bits, shown as Windows shows them
    let code = record.ExceptionCode as u32;
    let what = match code {
        0xC000_0005 => "a memory access violation",
        0xC000_001D => "an instruction this processor does not have",
        0xC000_00FD => "a stack overflow",
        0xC000_0135 | 0xC000_0139 => "a missing system file",
        _ => "an error",
    };
    let place = module_of(record.ExceptionAddress as usize);
    eprintln!("ffx-rust: stopped by {what} (Windows exception {code:#010x}) in {place}");
    let report = match FAILURE_LOG.get() {
        Some(Some(p)) => format!("The report is {}.", p.display()),
        _ => "The report is ffx-rust.log, next to ffx-rust.exe.".to_owned(),
    };
    shell::message_box(
        "ffx-rust",
        &format!(
            "ffx-rust stopped: {what} (Windows exception {code:#010X}) in {place}. The game \
             could not go on.\n\n{report} Please send it with a note of what you were doing."
        ),
        false,
    );
    CONTINUE_SEARCH
}

/// `module.dll+0x1234` for a code address (the file name only, no folder),
/// or the bare address outside every module.
fn module_of(addr: usize) -> String {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    let mut module = std::ptr::null_mut();
    // SAFETY: FROM_ADDRESS reads `addr` as an address, not a string; no
    // reference is taken (UNCHANGED_REFCOUNT).
    let found = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            addr as *const u16,
            &raw mut module,
        )
    } != 0;
    if !found {
        return format!("{addr:#x}");
    }
    let mut buf = [0u16; 260];
    // SAFETY: `buf` holds the 260 characters the call is told about.
    let n = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), 260) } as usize;
    let path = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    let name = path.rsplit(['\\', '/']).next().unwrap_or("?");
    format!("{name}+{:#x}", addr.wrapping_sub(module as usize))
}

const WM_SIZE: u32 = 0x0005;
const WM_ACTIVATE: u32 = 0x0006;
const WM_CLOSE: u32 = 0x0010;
const WS_VISIBLE: u32 = 0x1000_0000;

/// The Windows platform.
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowsPlatform;

/// The player's `FFX.exe`, whose icon the real window class shows
/// ([`Platform::set_icon_source`]).
static ICON_SOURCE: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);

thread_local! {
    /// Messages Windows sent to a game window on this thread, for the
    /// game's procedure at its next `PeekMessage`.
    static SENT: RefCell<VecDeque<[u32; 4]>> = const { RefCell::new(VecDeque::new()) };
}

/// The real `HWND` of the game's 32-bit window handle, sign-extended as
/// 64-bit Windows extends handles: the special handles the game passes
/// (`HWND_NOTOPMOST` -2, `HWND_TOPMOST` -1 to `SetWindowPos`) are
/// negative, and zero-extended they name no window (the call fails).
#[allow(clippy::cast_possible_wrap)] // the handle's bits, as the 32-bit game holds them
pub(crate) fn hwnd(v: u32) -> HWND {
    v as i32 as isize as HWND
}

/// The game's 32-bit value of a real `HWND`: its low 32 bits (64-bit
/// Windows' handles are significant in those).
#[allow(clippy::cast_possible_truncation)] // the low 32 bits are the handle
fn hwnd_u32(h: HWND) -> u32 {
    h as usize as u32
}

fn rect(r: Rect) -> RECT {
    RECT {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

fn from_rect(r: RECT) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

/// The first icon group of [`ICON_SOURCE`] at `size` pixels (0: the
/// system's default size), or null when there is none. The module stays
/// loaded as a data file (icons are shared from it).
fn game_icon(size: i32) -> wm::HICON {
    use std::os::windows::ffi::OsStrExt;
    unsafe extern "system" fn first(
        _: windows_sys::Win32::Foundation::HMODULE,
        _: windows_sys::core::PCWSTR,
        name: windows_sys::core::PCWSTR,
        found: isize,
    ) -> windows_sys::core::BOOL {
        // SAFETY: `found` is the `usize` the caller passed (below).
        unsafe { *(found as *mut usize) = name as usize };
        0
    }
    let Some(path) = ICON_SOURCE.lock().ok().and_then(|s| s.clone()) else {
        return std::ptr::null_mut();
    };
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: plain calls; `wide` and `name` outlive them.
    unsafe {
        let module = LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
        );
        if module.is_null() {
            return std::ptr::null_mut();
        }
        let mut name = 0usize;
        EnumResourceNamesW(
            module,
            wm::RT_GROUP_ICON,
            Some(first),
            (&raw mut name) as isize,
        );
        if name == 0 {
            return std::ptr::null_mut();
        }
        wm::LoadImageW(
            module,
            name as windows_sys::core::PCWSTR,
            wm::IMAGE_ICON,
            size,
            size,
            if size == 0 { wm::LR_DEFAULTSIZE } else { 0 },
        )
        .cast()
    }
}

/// The real window procedure of every game window: queues what the game
/// must see, answers the rest as Windows does.
#[allow(clippy::cast_possible_truncation)] // the game's 32-bit words
unsafe extern "system" fn host_wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    // the graphics back end's work for this thread (registered messages
    // start at 0xC000)
    if msg >= 0xc000 && msg == gfx_window::message() {
        gfx_window::run_pending();
        return 0;
    }
    match msg {
        WM_SIZE | WM_ACTIVATE | WM_CLOSE => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 32-bit words
            let m = [hwnd_u32(h), msg, w as u32, l as u32];
            if msg == WM_ACTIVATE {
                // WA_INACTIVE 0, WA_ACTIVE 1, WA_CLICKACTIVE 2 (the keyboard
                // reads while the window is active: the input notes)
                let state = w & 0xffff;
                crate::input::trace::activation(hwnd_u32(h), state as u32);
            }
            SENT.with(|q| q.borrow_mut().push_back(m));
            if msg == WM_CLOSE {
                return 0;
            }
        }
        // a device arrived: the game's rescan (`g_InputRescan`) reads only the
        // event, so the pointer in lParam stays here
        wm::WM_DEVICECHANGE if w == wm::DBT_DEVICEARRIVAL as WPARAM => {
            crate::input::trace::device_arrival();
            SENT.with(|q| q.borrow_mut().push_back([hwnd_u32(h), msg, w as u32, 0]));
        }
        _ => {}
    }
    // SAFETY: the arguments Windows gave us.
    unsafe { wm::DefWindowProcA(h, msg, w, l) }
}

/// `FFX_HOST_DPI_AWARE=1` (or the `dpi-aware` fix, `docs/fixes.md`):
/// makes the process per-monitor DPI aware before its first window, so on a
/// scaled display the window, its client area and the screen are in the
/// display's own pixels (a 3840 x 2160 window is 3840 x 2160 of them).
/// Without either, as before, the program declares nothing and Windows
/// scales its windows by the display's factor. `FFX_HOST_DPI_AWARE=0` or
/// `1` wins over the fix. The fixes load before the first `register_class`
/// (`bin/ffx-rust.rs`).
fn dpi_awareness() {
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let var = std::env::var("FFX_HOST_DPI_AWARE").ok();
        let fix = ffx_bridge::fixes::on(ffx_bridge::fixes::Fix::DpiAware);
        if !dpi_awareness_wanted(var.as_deref(), fix) {
            return;
        }
        // SAFETY: a plain call.
        let ok =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        crate::log::note(&format!(
            "windows platform: per-monitor DPI awareness {} ({})",
            if ok == 0 { "refused" } else { "set" },
            if matches!(var.as_deref(), Some("0" | "1")) {
                "FFX_HOST_DPI_AWARE"
            } else {
                "the dpi-aware fix"
            }
        ));
    });
}

/// Whether the process becomes DPI aware: `var` is `FFX_HOST_DPI_AWARE`.
/// `fix` false is today's rule (only `1`); `fix` true is the fix (`1` and
/// `0` win, anything else, or unset, is aware).
fn dpi_awareness_wanted(var: Option<&str>, fix: bool) -> bool {
    match var {
        Some("1") => true,
        Some("0") => false,
        _ => fix,
    }
}

/// The real structure of a game message.
fn real_msg(m: &Message) -> wm::MSG {
    // SAFETY: a zeroed plain structure.
    let mut r: wm::MSG = unsafe { std::mem::zeroed() };
    r.hwnd = hwnd(m.window);
    r.message = m.message;
    r.wParam = m.wparam as usize;
    #[allow(clippy::cast_possible_wrap)]
    {
        r.lParam = m.lparam as i32 as isize;
    }
    r.pt.x = m.point.x;
    r.pt.y = m.point.y;
    r.time = m.time;
    r
}

#[allow(clippy::cast_possible_wrap)] // lParam: the game's 32-bit word, sign-extended
fn lparam(l: u32) -> LPARAM {
    l as i32 as isize
}

impl Platform for WindowsPlatform {
    fn name(&self) -> &'static str {
        "windows"
    }

    fn windowed(&self) -> bool {
        true
    }

    fn set_icon_source(&self, exe: &std::path::Path) {
        if let Ok(mut s) = ICON_SOURCE.lock() {
            *s = Some(exe.to_path_buf());
        }
    }

    fn register_class(&self, style: u32, name: &[u8]) -> u16 {
        dpi_awareness();
        // SAFETY: plain calls with locals that outlive them.
        unsafe {
            let real = wm::WNDCLASSA {
                style,
                lpfnWndProc: Some(host_wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: GetModuleHandleW(std::ptr::null()),
                hIcon: game_icon(0),
                hCursor: wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: name.as_ptr(),
            };
            wm::RegisterClassA(&raw const real)
        }
    }

    fn create_window(&self, r: &WindowRequest<'_>) -> u32 {
        let mut style = r.style;
        if crate::harness::background() {
            style &= !WS_VISIBLE;
        }
        // SAFETY: the strings outlive the call; no parent, menu or param on
        // the real side (the game's param reaches its procedure in the
        // game-facing side's WM_CREATE).
        let real = unsafe {
            wm::CreateWindowExA(
                r.ex_style,
                r.class.as_ptr(),
                r.title.as_ptr(),
                style,
                r.x,
                r.y,
                r.width,
                r.height,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            )
        };
        gfx_window::created(real);
        hwnd_u32(real)
    }

    fn show_window(&self, window: u32, cmd: i32) -> i32 {
        let h = hwnd(window);
        let mut cmd = cmd;
        let background = crate::harness::background() && cmd != 0;
        if background {
            cmd = if matches!(cmd, 2 | 6 | 7) {
                wm::SW_SHOWMINNOACTIVE
            } else {
                wm::SW_SHOWNOACTIVATE
            };
        }
        // SAFETY: the game's window.
        let r = unsafe { wm::ShowWindow(h, cmd) };
        if background {
            // SAFETY: as above; only the stacking order changes.
            unsafe {
                wm::SetWindowPos(
                    h,
                    wm::HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    wm::SWP_NOMOVE | wm::SWP_NOSIZE | wm::SWP_NOACTIVATE,
                );
            }
        }
        r
    }

    fn set_window_pos(
        &self,
        window: u32,
        after: u32,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> i32 {
        let mut after = hwnd(after);
        let mut flags = flags;
        if crate::harness::background() {
            after = wm::HWND_BOTTOM;
            flags |= wm::SWP_NOACTIVATE;
            flags &= !wm::SWP_NOZORDER;
        }
        // SAFETY: the game's window.
        unsafe { wm::SetWindowPos(hwnd(window), after, x, y, cx, cy, flags) }
    }

    fn client_rect(&self, window: u32) -> (i32, Rect) {
        let mut r = rect(Rect::default());
        // SAFETY: a local out-structure.
        let ok = unsafe { wm::GetClientRect(hwnd(window), &raw mut r) };
        (ok, from_rect(r))
    }

    fn window_rect(&self, window: u32) -> (i32, Rect) {
        let mut r = rect(Rect::default());
        // SAFETY: a local out-structure.
        let ok = unsafe { wm::GetWindowRect(hwnd(window), &raw mut r) };
        (ok, from_rect(r))
    }

    fn adjust_window_rect(&self, r: &mut Rect, style: u32, menu: i32) -> i32 {
        let mut real = rect(*r);
        // SAFETY: a local.
        let ok = unsafe { wm::AdjustWindowRect(&raw mut real, style, menu) };
        *r = from_rect(real);
        ok
    }

    fn client_to_screen(&self, window: u32, point: &mut Point) -> i32 {
        let mut p = POINT {
            x: point.x,
            y: point.y,
        };
        // SAFETY: a local.
        let ok = unsafe { ClientToScreen(hwnd(window), &raw mut p) };
        *point = Point { x: p.x, y: p.y };
        ok
    }

    fn take_sent(&self) -> Option<[u32; 4]> {
        SENT.with(|q| q.borrow_mut().pop_front())
    }

    fn peek_message(&self, window: u32, min: u32, max: u32, remove: u32) -> Option<Message> {
        // SAFETY: a zeroed plain structure.
        let mut m: wm::MSG = unsafe { std::mem::zeroed() };
        // SAFETY: a local out-structure; the filter is the game's.
        let got = unsafe { wm::PeekMessageW(&raw mut m, hwnd(window), min, max, remove) };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 32-bit words
        (got != 0).then(|| Message {
            window: hwnd_u32(m.hwnd),
            message: m.message,
            wparam: m.wParam as u32,
            lparam: m.lParam as u32,
            time: m.time,
            point: Point {
                x: m.pt.x,
                y: m.pt.y,
            },
        })
    }

    fn translate_message(&self, message: &Message) -> i32 {
        let m = real_msg(message);
        // SAFETY: a local copy of the game's message.
        unsafe { wm::TranslateMessage(&raw const m) }
    }

    fn dispatch_message(&self, message: &Message) -> u32 {
        let m = real_msg(message);
        // SAFETY: a local copy of a message for a window that isn't the game's.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let r = unsafe { wm::DispatchMessageW(&raw const m) } as u32;
        r
    }

    fn def_window_proc(&self, window: u32, message: u32, wparam: u32, l: u32) -> u32 {
        // SAFETY: the game's window and a message with a plain `lParam`
        // (posted, or one `host_wndproc` queued).
        let r = unsafe { wm::DefWindowProcA(hwnd(window), message, wparam as usize, lparam(l)) };
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let r = r as u32;
        r
    }

    fn set_window_long(&self, window: u32, index: i32, value: i32) -> i32 {
        // SAFETY: the game's window.
        unsafe { wm::SetWindowLongA(hwnd(window), index, value) }
    }

    fn window_long(&self, window: u32, index: i32) -> i32 {
        // SAFETY: the game's window.
        unsafe { wm::GetWindowLongA(hwnd(window), index) }
    }

    fn set_window_text(&self, window: u32, text: &[u8]) -> i32 {
        // SAFETY: a NUL-terminated string.
        unsafe { wm::SetWindowTextA(hwnd(window), text.as_ptr()) }
    }

    fn register_device_notification(&self, window: u32) {
        // HID game controllers and the XUSB class (an Xbox-style pad is
        // both); one registration each, kept for the life of the window
        const CLASSES: [windows_sys::core::GUID; 2] = [
            windows_sys::core::GUID::from_u128(0x4d1e55b2_f16f_11cf_88cb_001111000030),
            windows_sys::core::GUID::from_u128(0xec87f1e3_c13b_4100_b5f7_8b84d54260cb),
        ];
        for class in CLASSES {
            #[allow(clippy::cast_possible_truncation)] // a small struct
            let filter = wm::DEV_BROADCAST_DEVICEINTERFACE_W {
                dbcc_size: size_of::<wm::DEV_BROADCAST_DEVICEINTERFACE_W>() as u32,
                dbcc_devicetype: wm::DBT_DEVTYP_DEVICEINTERFACE,
                dbcc_reserved: 0,
                dbcc_classguid: class,
                dbcc_name: [0],
            };
            // SAFETY: the game's window and a filter that lives through the call.
            let h = unsafe {
                wm::RegisterDeviceNotificationW(
                    hwnd(window),
                    (&raw const filter).cast(),
                    wm::DEVICE_NOTIFY_WINDOW_HANDLE,
                )
            };
            crate::input::trace::device_notification(!h.is_null());
        }
    }

    fn update_window(&self, window: u32) -> i32 {
        // SAFETY: the game's window.
        unsafe { UpdateWindow(hwnd(window)) }
    }

    fn destroy_window(&self, window: u32) -> i32 {
        gfx_window::destroyed(hwnd(window));
        // SAFETY: the game's window.
        unsafe { wm::DestroyWindow(hwnd(window)) }
    }

    fn set_parent(&self, child: u32, parent: u32) -> u32 {
        // SAFETY: the game's window and the parent it was handed.
        hwnd_u32(unsafe { wm::SetParent(hwnd(child), hwnd(parent)) })
    }

    fn post_message(&self, window: u32, message: u32, wparam: u32, l: u32) -> i32 {
        // SAFETY: a message with plain words for the game's window.
        unsafe { wm::PostMessageA(hwnd(window), message, wparam as usize, lparam(l)) }
    }

    fn post_quit_message(&self, code: i32) {
        // SAFETY: a plain call.
        unsafe { wm::PostQuitMessage(code) }
    }

    fn system_metric(&self, index: i32) -> i32 {
        // SAFETY: a plain query.
        unsafe { wm::GetSystemMetrics(index) }
    }

    fn cursor_pos(&self) -> Point {
        let mut p = POINT {
            x: -32000,
            y: -32000,
        };
        if !crate::harness::background() {
            // SAFETY: a local.
            unsafe { wm::GetCursorPos(&raw mut p) };
        }
        Point { x: p.x, y: p.y }
    }

    fn set_cursor_pos(&self, _: i32, _: i32) -> i32 {
        1
    }

    fn clip_cursor(&self, _: Option<Rect>) -> i32 {
        1
    }

    fn clip_rect(&self) -> Rect {
        let mut r = rect(Rect::default());
        // SAFETY: a local.
        unsafe { wm::GetClipCursor(&raw mut r) };
        from_rect(r)
    }

    fn show_cursor(&self, show: i32) -> i32 {
        // SAFETY: a plain call.
        unsafe { wm::ShowCursor(show) }
    }

    fn refresh_hz(&self, window: u32) -> u32 {
        use windows_sys::Win32::Graphics::Gdi as gdi;
        // SAFETY: plain calls on local out-structures, sized as asked.
        unsafe {
            let monitor = gdi::MonitorFromWindow(hwnd(window), gdi::MONITOR_DEFAULTTONEAREST);
            if monitor.is_null() {
                return 0;
            }
            let mut info: gdi::MONITORINFOEXW = std::mem::zeroed();
            #[allow(clippy::cast_possible_truncation)] // a small structure
            {
                info.monitorInfo.cbSize = std::mem::size_of::<gdi::MONITORINFOEXW>() as u32;
            }
            if gdi::GetMonitorInfoW(monitor, (&raw mut info).cast()) == 0 {
                return 0;
            }
            let mut mode: gdi::DEVMODEW = std::mem::zeroed();
            #[allow(clippy::cast_possible_truncation)] // a small structure
            {
                mode.dmSize = std::mem::size_of::<gdi::DEVMODEW>() as u16;
            }
            if gdi::EnumDisplaySettingsW(
                info.szDevice.as_ptr(),
                gdi::ENUM_CURRENT_SETTINGS,
                &raw mut mode,
            ) == 0
            {
                return 0;
            }
            // 0 and 1: the hardware's default
            if mode.dmDisplayFrequency > 1 {
                mode.dmDisplayFrequency
            } else {
                0
            }
        }
    }

    fn timer_period(&self, begin: bool, ms: u32) -> u32 {
        // SAFETY: plain calls.
        unsafe {
            if begin {
                timeBeginPeriod(ms)
            } else {
                timeEndPeriod(ms)
            }
        }
    }

    fn graphics(&self) -> Box<dyn crate::gfx::Backend> {
        Box::new(crate::d3d11::D3d11::default())
    }

    fn gfx_window(&self) -> Option<std::sync::Arc<dyn super::GfxWindow>> {
        gfx_window::game()
    }

    fn gfx_window_for(&self, window: u32) -> Option<std::sync::Arc<dyn super::GfxWindow>> {
        gfx_window::by_handle(hwnd(window))
    }

    fn input_devices(&self) -> bool {
        true
    }

    fn input_open(&self, handle: u32, guid: u128) -> Result<String, i32> {
        input::create_device(handle, guid)
    }

    fn input_has(&self, handle: u32) -> bool {
        input::has(handle)
    }

    fn input_release(&self, handle: u32) {
        input::release(handle);
    }

    fn input_status(&self, guid: u128) -> Option<i32> {
        input::device_status(guid)
    }

    fn input_controllers(&self, flags: u32) -> Vec<Vec<u8>> {
        input::controllers(flags)
    }

    fn input_objects(&self, handle: u32, flags: u32) -> Option<Vec<Vec<u8>>> {
        input::objects(handle, flags)
    }

    fn input_set_format(&self, handle: u32, format: &crate::input::Format) -> Option<i32> {
        input::set_data_format(handle, format)
    }

    fn input_set_cooperative_level(&self, handle: u32, window: u32, flags: u32) -> Option<i32> {
        input::set_cooperative_level(handle, window, flags)
    }

    fn input_property(
        &self,
        handle: u32,
        prop: &Property,
        data: &mut [u8],
        set: bool,
    ) -> Option<i32> {
        input::property(handle, prop, data, set)
    }

    fn input_context(&self, window: u32) -> String {
        input::context(window)
    }

    fn input_call(&self, handle: u32, call: DeviceCall) -> Option<i32> {
        input::simple(handle, call)
    }

    fn input_state(&self, handle: u32, size: usize) -> Option<Result<Vec<u8>, i32>> {
        input::device_state(handle, size)
    }

    fn input_data(
        &self,
        handle: u32,
        flags: u32,
        max: u32,
    ) -> Option<Result<(Vec<[u32; 5]>, i32), i32>> {
        input::device_data(handle, flags, max)
    }

    fn input_info(&self, handle: u32, what: DeviceInfo, data: &mut [u8]) -> Option<i32> {
        input::info(handle, what, data)
    }

    fn xinput_state(&self, user: u32) -> Result<[u8; 16], u32> {
        input::xinput_get_state(user)
    }

    fn xinput_set_state(&self, user: u32, vibration: [u8; 4]) -> u32 {
        input::xinput_set_state(user, vibration)
    }

    fn xinput_ids(&self) -> Vec<(u32, u32)> {
        input::xinput_ids()
    }

    fn audio_start(&self) {
        audio_out::start();
    }

    fn audio_running(&self) -> bool {
        audio_out::on()
    }

    fn audio_queued(&self) -> usize {
        audio_out::queued()
    }

    fn audio_underruns(&self) -> u64 {
        audio_out::underruns()
    }

    fn audio_push(&self, block: &[f32]) {
        audio_out::push(block);
    }

    fn steam(&self) -> Result<Box<dyn crate::steam::Backend>, String> {
        steam::load()
    }

    fn documents_folder(&self) -> Option<std::path::PathBuf> {
        shell::documents()
    }

    fn message_box(&self, title: &str, text: &str, warning: bool) {
        shell::message_box(title, text, warning);
    }

    fn end_process(&self, code: u32) -> ! {
        crate::hook_hits::flush();
        terminate(code);
        #[allow(clippy::cast_possible_wrap)] // an exit code's bits
        std::process::exit(code as i32)
    }
}

/// `TerminateProcess` of this process: no `atexit` handlers, no DLL detach.
pub(crate) fn terminate(code: u32) {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
    // SAFETY: ends this process.
    unsafe {
        TerminateProcess(GetCurrentProcess(), code);
    }
}

/// The console of the program that started this one, for a program built
/// for the Windows subsystem (`ffx-rust`: a player's start opens no
/// console window): standard handles the starter passed (a pipe, a file)
/// stay; the missing ones go to the starter's console when it has one
/// (`AttachConsole(ATTACH_PARENT_PROCESS)`, `CONOUT$` / `CONIN$`), so a
/// run from a terminal prints its messages there. Without a console they
/// stay missing and the messages go nowhere (Rust's standard streams
/// treat a missing handle as a sink).
pub fn attach_console() {
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE,
        STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };
    let missing = |id: STD_HANDLE| {
        // SAFETY: reads this process's standard handle.
        let h = unsafe { GetStdHandle(id) };
        h.is_null() || h == INVALID_HANDLE_VALUE
    };
    let ids = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
    if !ids.into_iter().any(missing) {
        return;
    }
    // SAFETY: no arguments but the constant; fails when the starter has
    // no console or this process has one.
    if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
        return;
    }
    for id in ids {
        if !missing(id) {
            continue;
        }
        let name: Vec<u16> = if id == STD_INPUT_HANDLE {
            "CONIN$"
        } else {
            "CONOUT$"
        }
        .encode_utf16()
        .chain([0])
        .collect();
        // SAFETY: a NUL-terminated name, no security attributes or template.
        let h = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };
        if h != INVALID_HANDLE_VALUE {
            // SAFETY: a console handle this process owns from now on.
            unsafe { SetStdHandle(id, h) };
        }
    }
}

/// The report of a start that has nowhere to print (a double-click, the
/// launcher's Play button: no console window, no handles passed): the
/// standard output and error go to `ffx-rust.log` beside the program (the
/// run before kept as `ffx-rust.previous.log`), or to the temporary folder
/// when that folder can't be written to, as `ffx-launch.exe`'s report is
/// (docs/player.md, "Reporting a problem"). A start that has handles (a
/// terminal, `ffx-launch.exe --rust`, a harness) keeps them. Only the error
/// handle is checked: with it present nothing changes, and with it missing
/// the error handle always goes to the report, and so does the output
/// handle when that is missing too. Call after
/// [`attach_console`]. Returns the log's path when it took over.
#[must_use]
pub fn log_to_file_when_silent() -> Option<std::path::PathBuf> {
    use std::os::windows::io::IntoRawHandle;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
    };
    let missing = |id: STD_HANDLE| {
        // SAFETY: reads this process's standard handle.
        let h = unsafe { GetStdHandle(id) };
        h.is_null() || h == INVALID_HANDLE_VALUE
    };
    if !missing(STD_ERROR_HANDLE) {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let (file, path) = open_report(exe.parent()?)?;
    let out_missing = missing(STD_OUTPUT_HANDLE);
    let raw = file.into_raw_handle();
    // SAFETY: a file handle this process owns from now on (never closed:
    // the report is open until the process ends).
    unsafe {
        SetStdHandle(STD_ERROR_HANDLE, raw);
        if out_missing {
            SetStdHandle(STD_OUTPUT_HANDLE, raw);
        }
    }
    Some(path)
}

/// Opens the report in `dir` (or the temporary folder), keeping the one
/// before as `ffx-rust.previous.log`.
fn open_report(dir: &std::path::Path) -> Option<(std::fs::File, std::path::PathBuf)> {
    let path = dir.join("ffx-rust.log");
    let _ = std::fs::rename(&path, dir.join("ffx-rust.previous.log"));
    match std::fs::File::create(&path) {
        Ok(f) => Some((f, path)),
        Err(_) => {
            let path = std::env::temp_dir().join("ffx-rust.log");
            std::fs::File::create(&path).ok().map(|f| (f, path))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{dpi_awareness_wanted, open_report};

    /// Fix off (today): only `FFX_HOST_DPI_AWARE=1` makes the process aware.
    #[test]
    fn dpi_awareness_is_opt_in_without_the_fix() {
        assert!(!dpi_awareness_wanted(None, false));
        assert!(!dpi_awareness_wanted(Some("0"), false));
        assert!(!dpi_awareness_wanted(Some("yes"), false));
        assert!(dpi_awareness_wanted(Some("1"), false));
    }

    /// Fix on: the process is DPI aware (the window gets the pixel size the
    /// settings ask for on a scaled display) unless `FFX_HOST_DPI_AWARE=0`.
    #[test]
    fn dpi_awareness_is_on_with_the_fix_unless_the_variable_says_0() {
        assert!(dpi_awareness_wanted(None, true));
        assert!(dpi_awareness_wanted(Some("1"), true));
        assert!(dpi_awareness_wanted(Some("yes"), true));
        assert!(!dpi_awareness_wanted(Some("0"), true));
    }

    use super::{Platform, WindowRequest, WindowsPlatform, hwnd, wm};

    /// The game's switch to windowed mode (`0x0062bf00`, the window mode
    /// 0): the style without `WS_VISIBLE` (which hides the window), then
    /// `SetWindowPos(HWND_NOTOPMOST, ..., SWP_SHOWWINDOW)`, which shows it
    /// again at the new size. With the game's 32-bit `HWND_NOTOPMOST`
    /// zero-extended the call failed and the window stayed hidden.
    #[test]
    fn the_windowed_switch_shows_the_window_again() {
        let p = WindowsPlatform;
        assert_ne!(p.register_class(0, b"ffx-rust-test-windowed\0"), 0);
        let w = p.create_window(&WindowRequest {
            ex_style: 0,
            class: b"ffx-rust-test-windowed\0",
            title: b"ffx-rust test\0",
            style: 0x8000_0000, // WS_POPUP, as borderless
            x: 0,
            y: 0,
            width: 320,
            height: 200,
        });
        assert_ne!(w, 0);
        p.show_window(w, 4); // SW_SHOWNOACTIVATE
        p.set_window_long(w, -16, 0x00ca_0000);
        // SAFETY: the test's window.
        assert_eq!(unsafe { wm::IsWindowVisible(hwnd(w)) }, 0);
        assert_eq!(p.set_window_pos(w, 0xffff_fffe, 0, 0, 400, 300, 0x40), 1);
        // SAFETY: as above.
        let visible = unsafe { wm::IsWindowVisible(hwnd(w)) };
        let mut r = super::rect(super::Rect::default());
        // SAFETY: as above; a local out-structure.
        unsafe { wm::GetWindowRect(hwnd(w), &raw mut r) };
        // SAFETY: as above.
        unsafe { wm::DestroyWindow(hwnd(w)) };
        assert_ne!(visible, 0);
        assert_eq!((r.right - r.left, r.bottom - r.top), (400, 300));
    }

    /// A start with nowhere to print gets `ffx-rust.log` beside the
    /// program, and the run before is kept as `ffx-rust.previous.log`.
    #[test]
    fn the_report_keeps_the_run_before() {
        let dir = std::env::temp_dir().join(format!("ffx-report-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (_, first) = open_report(&dir).unwrap();
        assert_eq!(first, dir.join("ffx-rust.log"));
        std::fs::write(&first, "run 1").unwrap();
        let (_, second) = open_report(&dir).unwrap();
        assert_eq!(second, dir.join("ffx-rust.log"));
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "");
        assert_eq!(
            std::fs::read_to_string(dir.join("ffx-rust.previous.log")).unwrap(),
            "run 1"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
