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
//!   on the real window.
//! - **Timers.** `timeBeginPeriod`/`timeEndPeriod` forward, so `Sleep`
//!   has the 1 ms granularity the game asks for, not Windows' default
//!   15.6 ms.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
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
mod input;
/// The documents folder and the message box: `ffx-launch`'s, the same
/// file, compiled here too.
#[path = "../../../ffx-launch/src/shell.rs"]
mod shell;
/// Steam's library (`steam_api64.dll` here), shared with the native
/// platform.
pub use super::steam_api as steam;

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
    /// Subscriptions are owned by their window's thread and released on destroy.
    static DEVICE_NOTIFICATIONS: RefCell<HashMap<u32, wm::HDEVNOTIFY>> = RefCell::new(HashMap::new());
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
unsafe extern "system" fn host_wndproc(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> isize {
    match msg {
        WM_SIZE | WM_ACTIVATE | WM_CLOSE => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 32-bit words
            let m = [hwnd_u32(h), msg, w as u32, l as u32];
            SENT.with(|q| q.borrow_mut().push_back(m));
            if msg == WM_CLOSE {
                return 0;
            }
        }
        wm::WM_DEVICECHANGE if w == wm::DBT_DEVICEARRIVAL as WPARAM => {
            let window = hwnd_u32(h);
            if DEVICE_NOTIFICATIONS
                .with(|registrations| registrations.borrow().contains_key(&window))
            {
                // Keep the event code and clear the temporary native pointer.
                SENT.with(|q| {
                    q.borrow_mut()
                        .push_back([window, msg, wm::DBT_DEVICEARRIVAL, 0])
                });
            }
        }
        wm::WM_NCDESTROY => {
            let notification = DEVICE_NOTIFICATIONS
                .try_with(|registrations| registrations.borrow_mut().remove(&hwnd_u32(h)))
                .ok()
                .flatten();
            if let Some(notification) = notification {
                // SAFETY: this is the handle the window registered on this thread.
                unsafe { wm::UnregisterDeviceNotification(notification) };
            }
        }
        _ => {}
    }
    // SAFETY: the arguments Windows gave us.
    unsafe { wm::DefWindowProcA(h, msg, w, l) }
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

    fn update_window(&self, window: u32) -> i32 {
        // SAFETY: the game's window.
        unsafe { UpdateWindow(hwnd(window)) }
    }

    fn register_device_notification(&self, window: u32) -> bool {
        if DEVICE_NOTIFICATIONS.with(|registrations| registrations.borrow().contains_key(&window)) {
            return true;
        }
        // SAFETY: IsWindow accepts any handle value and checks the recipient.
        if unsafe { wm::IsWindow(hwnd(window)) } == 0 {
            return false;
        }
        let filter = wm::DEV_BROADCAST_DEVICEINTERFACE_W {
            dbcc_size: u32::try_from(size_of::<wm::DEV_BROADCAST_DEVICEINTERFACE_W>())
                .expect("the Win32 device notification filter fits in a DWORD"),
            dbcc_devicetype: wm::DBT_DEVTYP_DEVICEINTERFACE,
            dbcc_reserved: 0,
            dbcc_classguid: windows_sys::core::GUID::from_u128(0),
            dbcc_name: [0],
        };
        // SAFETY: the window and filter are valid for the call. The interface
        // class in the filter is ignored with DEVICE_NOTIFY_ALL_INTERFACE_CLASSES.
        let notification = unsafe {
            wm::RegisterDeviceNotificationW(
                hwnd(window),
                (&raw const filter).cast(),
                wm::DEVICE_NOTIFY_WINDOW_HANDLE | wm::DEVICE_NOTIFY_ALL_INTERFACE_CLASSES,
            )
        };
        if notification.is_null() {
            return false;
        }
        DEVICE_NOTIFICATIONS.with(|registrations| {
            registrations.borrow_mut().insert(window, notification);
        });
        true
    }

    fn destroy_window(&self, window: u32) -> i32 {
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

#[cfg(test)]
mod tests {
    use super::{DEVICE_NOTIFICATIONS, Platform, WindowRequest, WindowsPlatform, hwnd, wm};

    #[test]
    fn controller_arrivals_reach_only_the_subscribed_window() {
        let p = WindowsPlatform;
        let class = b"ffx-rust-test-controller-arrival\0";
        assert_ne!(p.register_class(0, class), 0);
        let window = p.create_window(&WindowRequest {
            ex_style: wm::WS_EX_NOACTIVATE,
            class,
            title: b"ffx-rust test\0",
            style: wm::WS_POPUP,
            x: 0,
            y: 0,
            width: 16,
            height: 16,
        });
        assert_ne!(window, 0);
        while p.take_sent().is_some() {}

        let device = wm::DEV_BROADCAST_DEVICEINTERFACE_W {
            dbcc_size: u32::try_from(size_of::<wm::DEV_BROADCAST_DEVICEINTERFACE_W>()).unwrap(),
            dbcc_devicetype: wm::DBT_DEVTYP_DEVICEINTERFACE,
            dbcc_reserved: 0,
            dbcc_classguid: windows_sys::core::GUID::from_u128(
                0x4d1e55b2_f16f_11cf_88cb_001111000030,
            ),
            dbcc_name: [0],
        };
        let send_device_change = |event: u32| {
            // SAFETY: synchronous delivery to our hidden window while device lives.
            unsafe {
                wm::SendMessageA(
                    hwnd(window),
                    wm::WM_DEVICECHANGE,
                    event as usize,
                    (&raw const device) as isize,
                )
            };
        };
        send_device_change(wm::DBT_DEVICEARRIVAL);
        let before = p.take_sent();
        let rejected_invalid_window = !p.register_device_notification(0);
        let registered = p.register_device_notification(window);
        let duplicate_ok = p.register_device_notification(window);

        send_device_change(wm::DBT_DEVICEREMOVECOMPLETE);
        send_device_change(wm::DBT_DEVICEARRIVAL);
        let delivered: Vec<_> = std::iter::from_fn(|| p.take_sent()).collect();
        // SAFETY: our hidden window still exists.
        let visible = unsafe { wm::IsWindowVisible(hwnd(window)) };
        let destroyed = p.destroy_window(window);
        let retained = DEVICE_NOTIFICATIONS.with(|handles| handles.borrow().contains_key(&window));

        assert_eq!(visible, 0);
        assert_ne!(destroyed, 0);
        assert!(!retained);
        assert!(rejected_invalid_window);
        assert!(registered);
        assert!(duplicate_ok);
        assert_eq!(before, None);
        assert_eq!(
            delivered,
            [[window, wm::WM_DEVICECHANGE, wm::DBT_DEVICEARRIVAL, 0]]
        );
    }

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
}
