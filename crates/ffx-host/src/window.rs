//! The game-facing side of the window, message, cursor and timer imports
//! (docs/host.md, "Windows", "The platform seam"): the game's arguments
//! read from the arena, the platform ([`crate::platform::get`]) asked,
//! the results written back. Bound ahead of the other stand-ins on every
//! platform.
//!
//! The game's window procedures stay here: `RegisterClassA` keeps the
//! game's procedure (`Phyre_PFramework_PWindowWin32Base_WndProc`,
//! `0x00625130`) by class, and on a platform with real windows
//! ([`crate::platform::Platform::windowed`]) `CreateWindowExA` gives it
//! its `WM_CREATE` (a `CREATESTRUCTA` in the arena) as Windows would have
//! during the call; `DispatchMessageA/W` and `SendMessageA/W` of a message
//! for the game's window call it in the executor (emulated or ported),
//! and the messages the platform *sent* to the window are given to it at
//! the next `PeekMessage`, including `WM_CLOSE` on Windows so the game's
//! shutdown can return to the launcher. Other desktops end the run on
//! close. `DestroyWindow` gives the game's procedure
//! its `WM_DESTROY`, as Windows does during the call. `DefWindowProcA`
//! answers the `WM_CREATE` the host made up itself. On the headless
//! platform the game holds a stand-in window and its procedure never
//! runs.

use std::sync::Mutex;

use ffx_bridge::Mem;

use crate::exec::{Exec, Stop};
use crate::imports::ImportFn;
use crate::platform::{self, Message, Point, Rect, WindowRequest};
use crate::table::{Args, Conv, Ret};

const USER32: &str = "USER32.dll";
const WM_CREATE: u32 = 0x0001;
const WM_DESTROY: u32 = 0x0002;
const WM_SIZE: u32 = 0x0005;
const WM_CLOSE: u32 = 0x0010;
const GWL_WNDPROC: i32 = -4;
const GWL_STYLE: i32 = -16;
const SIZE_RESTORED: u32 = 0;
const SIZE_MINIMIZED: u32 = 1;
const WS_CAPTION: u32 = 0x00c0_0000;
const WS_MINIMIZE: u32 = 0x2000_0000;

struct GameWindow {
    handle: u32,
    procedure: u32,
    fixed_client: Option<(u32, u32)>,
    pending_client: Option<(u32, u32)>,
}

/// The game's window procedures, by class name (lower case).
static CLASSES: Mutex<Vec<(String, u32)>> = Mutex::new(Vec::new());
/// The game's procedure of each window the platform made (its handle).
static WINDOWS: Mutex<Vec<GameWindow>> = Mutex::new(Vec::new());

fn a(args: &Args, i: usize) -> u32 {
    args.stack.get(i).copied().unwrap_or(0)
}

#[allow(clippy::cast_possible_wrap)] // the game's int arguments
fn i(args: &Args, n: usize) -> i32 {
    a(args, n) as i32
}

#[allow(clippy::cast_sign_loss)] // a Win32 result's bits
fn ret(v: i32) -> Ret {
    Ret::eax(v as u32)
}

/// A NUL-terminated string from the arena (at most 1 KB), with its NUL.
fn c_string(e: &Exec, at: u32) -> Vec<u8> {
    let mem = e.mem();
    let mut s = Vec::new();
    if at == 0 {
        return s;
    }
    for i in 0..1024 {
        let b: u8 = mem.read(at + i);
        if b == 0 {
            break;
        }
        s.push(b);
    }
    s.push(0);
    s
}

/// The game's procedure for its window `h`.
fn game_proc(h: u32) -> Option<u32> {
    WINDOWS
        .lock()
        .ok()
        .and_then(|w| w.iter().find(|x| x.handle == h).map(|x| x.procedure))
}

pub(crate) fn fixed_client_size(hwnd: u32) -> Option<(u32, u32)> {
    WINDOWS.lock().ok().and_then(|w| {
        w.iter()
            .find(|x| x.handle == hwnd)
            .and_then(|x| x.fixed_client)
    })
}

fn requested_client_size(hwnd: u32) -> Option<(u32, u32)> {
    WINDOWS.lock().ok().and_then(|w| {
        w.iter()
            .find(|x| x.handle == hwnd)
            .and_then(|x| x.pending_client.or(x.fixed_client))
    })
}

pub(crate) fn decorated_fixed_client(hwnd: u32) -> bool {
    fixed_client_size(hwnd).is_some()
        && (platform::get().window_long(hwnd, GWL_STYLE).cast_unsigned() & WS_CAPTION) == WS_CAPTION
}

/// Notify the game through its window procedure, with no native window resize.
pub(crate) fn request_fixed_client_size(hwnd: u32, (width, height): (u32, u32)) -> bool {
    let size = (width, height);
    if !valid_client_size(size) {
        return false;
    }
    let Ok(mut windows) = WINDOWS.lock() else {
        return false;
    };
    let Some(window) = windows.iter_mut().find(|window| window.handle == hwnd) else {
        return false;
    };
    if window.fixed_client.is_none() {
        return false;
    }
    if window.pending_client.or(window.fixed_client) == Some(size) {
        return true;
    }
    if platform::get().post_message(hwnd, WM_SIZE, SIZE_RESTORED, (height << 16) | width) == 0 {
        return false;
    }
    window.pending_client = Some(size);
    drop(windows);
    crate::log::note(&format!(
        "window: requested internal resolution {width}x{height}"
    ));
    true
}

#[cfg(feature = "gfx-wgpu")]
pub(crate) fn update_fixed_client_size(hwnd: u32, size: (u32, u32)) {
    if valid_client_size(size)
        && let Ok(mut windows) = WINDOWS.lock()
        && let Some(window) = windows.iter_mut().find(|x| x.handle == hwnd)
        && window.fixed_client.is_some()
    {
        window.fixed_client = Some(size);
        if window.pending_client == Some(size) {
            window.pending_client = None;
        }
    }
}

pub(crate) fn logical_client_point(hwnd: u32, screen: (i32, i32)) -> Option<(i32, i32)> {
    let logical = fixed_client_size(hwnd)?;
    let platform = platform::get();
    let (ok, physical) = platform.client_rect(hwnd);
    let mut origin = Point::default();
    if ok == 0 || platform.client_to_screen(hwnd, &mut origin) == 0 {
        return Some((-1, -1));
    }
    let size = (
        physical
            .right
            .saturating_sub(physical.left)
            .max(0)
            .unsigned_abs(),
        physical
            .bottom
            .saturating_sub(physical.top)
            .max(0)
            .unsigned_abs(),
    );
    let client = (
        screen.0.saturating_sub(origin.x),
        screen.1.saturating_sub(origin.y),
    );
    Some(map_client_point(logical, size, client))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn map_client_point(logical: (u32, u32), surface: (u32, u32), client: (i32, i32)) -> (i32, i32) {
    let Some(fit) = crate::gfx::present_viewport::Viewport::fit(logical, surface) else {
        return (-1, -1);
    };
    let (x, y) = fit.fractions(client.0 as f32, client.1 as f32);
    if !(0.0..1.0).contains(&x) || !(0.0..1.0).contains(&y) {
        return (-1, -1);
    }
    (
        (f64::from(x) * f64::from(logical.0)) as i32,
        (f64::from(y) * f64::from(logical.1)) as i32,
    )
}

fn valid_client_size((width, height): (u32, u32)) -> bool {
    (1..=32767).contains(&width) && (1..=32767).contains(&height)
}

fn parse_client_size(setting: &str) -> Option<(u32, u32)> {
    let (width, height) = setting.split_once('x')?;
    let size = (width.parse().ok()?, height.parse().ok()?);
    valid_client_size(size).then_some(size)
}

/// The guest requested an outer window. Keep its existing client request
/// and add the same frame to the smaller client requested from Windows.
fn fixed_create_request<'a>(
    e: &Exec,
    p: &dyn platform::Platform,
    mut request: WindowRequest<'a>,
) -> Option<(WindowRequest<'a>, (u32, u32))> {
    let setting = std::env::var("FFX_HOST_WGPU_CLIENT").ok()?;
    if !cfg!(all(windows, feature = "gfx-wgpu"))
        || !request.class.eq_ignore_ascii_case(b"PhyreFrameworkClass\0")
        || request.style & WS_CAPTION != WS_CAPTION
        || e.shared().gfx.config().backend != crate::gfx::Choice::Wgpu
        || std::env::var("FFX_HOST_WGPU_WINDOW").is_ok_and(|v| v == "0")
    {
        return None;
    }
    let Some((width, height)) = parse_client_size(&setting) else {
        crate::log::note("FFX_HOST_WGPU_CLIENT expects a positive WIDTHxHEIGHT");
        return None;
    };
    let mut frame = Rect::default();
    if p.adjust_window_rect(&mut frame, request.style, 0) == 0 {
        return None;
    }
    let frame_width = frame.right.checked_sub(frame.left)?;
    let frame_height = frame.bottom.checked_sub(frame.top)?;
    let guest = (
        u32::try_from(request.width.checked_sub(frame_width)?).ok()?,
        u32::try_from(request.height.checked_sub(frame_height)?).ok()?,
    );
    if !valid_client_size(guest) {
        return None;
    }
    request.width = i32::try_from(width).ok()?.checked_add(frame_width)?;
    request.height = i32::try_from(height).ok()?.checked_add(frame_height)?;
    crate::log::note(&format!(
        "window: fixed logical client {}x{}; requested native client {width}x{height}",
        guest.0, guest.1
    ));
    Some((request, guest))
}

/// Shows the game's owner-bound quit confirmation during interactive Windows play.
#[cfg(windows)]
pub(crate) fn quit_confirmation(owner: u32, text: &str, caption: &str, style: u32) -> Option<u32> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MB_ICONEXCLAMATION, MB_OKCANCEL, MessageBoxW,
    };

    if style != (MB_OKCANCEL | MB_ICONEXCLAMATION)
        || crate::harness::enabled()
        || crate::harness::background()
        || !platform::get().windowed()
        || game_proc(owner).is_none()
    {
        return None;
    }
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let caption: Vec<u16> = caption.encode_utf16().chain([0]).collect();
    let owner = platform::windows::hwnd(owner);
    // SAFETY: the live game window is the owner and both strings are terminated.
    // No window registry lock is held while the dialog pumps native messages.
    let result = unsafe { MessageBoxW(owner, text.as_ptr(), caption.as_ptr(), style) };
    Some(result.cast_unsigned())
}

/// Calls the game's window procedure.
fn call_game(e: &mut Exec, proc_: u32, mut m: [u32; 4]) -> u32 {
    if m[1] == WM_SIZE
        && m[2] != SIZE_MINIMIZED
        && let Some((width, height)) = requested_client_size(m[0])
    {
        // A queued render-size request can arrive after the native window
        // has minimized. Its native restore will deliver the pending size.
        if platform::get().window_long(m[0], GWL_STYLE).cast_unsigned() & WS_MINIMIZE != 0 {
            return 0;
        }
        m[3] = (height << 16) | width;
    }
    let args = Args {
        stack: m.to_vec(),
        ..Args::default()
    };
    e.call(proc_, Conv::Stdcall, &args).map_or(0, |r| r.eax)
}

/// Gives the game's procedure the messages the platform sent since the
/// last time. Other desktops still end the run on `WM_CLOSE`.
fn deliver_sent(e: &mut Exec) {
    // a lost graphics device: the run ends as for the window's close
    if crate::gfx::stop_requested() {
        crate::gfx::wait_stop_box();
        e.end(Stop::Milestone("the graphics device was lost".into()));
        return;
    }
    while let Some(m) = platform::get().take_sent() {
        if !cfg!(windows) && m[1] == WM_CLOSE {
            e.end(Stop::Milestone("the window was closed (WM_CLOSE)".into()));
            return;
        }
        if let Some(p) = game_proc(m[0]) {
            call_game(e, p, m);
        }
    }
}

/// `RegisterClassA(&wndclass)`.
fn register_class_a(e: &mut Exec, args: &Args) -> Ret {
    let at = a(args, 0);
    let wc: [u32; 10] = e.mem().read(at);
    let name = c_string(e, wc[9]);
    let key = String::from_utf8_lossy(&name[..name.len().saturating_sub(1)]).to_lowercase();
    if let Ok(mut c) = CLASSES.lock() {
        c.retain(|(n, _)| *n != key);
        c.push((key, wc[1]));
    }
    let p = platform::get();
    let atom = p.register_class(wc[0], &name);
    if p.windowed() {
        e.stats.messages.push(format!(
            "RegisterClassA -> {atom:#x} (game procedure {:#010x})",
            wc[1]
        ));
    }
    Ret::eax(u32::from(atom))
}

/// `CreateWindowExA(ex, class, title, style, x, y, w, h, parent, menu,
/// instance, param)`: the platform's window; on a windowed platform the
/// game's `WM_CREATE` (`--stop-at USER32.dll!CreateWindowExA` stops here
/// instead).
fn create_window_ex_a(e: &mut Exec, args: &Args) -> Ret {
    let class = c_string(e, a(args, 1));
    let title = c_string(e, a(args, 2));
    let p = platform::get();
    let request = WindowRequest {
        ex_style: a(args, 0),
        class: &class,
        title: &title,
        style: a(args, 3),
        x: i(args, 4),
        y: i(args, 5),
        width: i(args, 6),
        height: i(args, 7),
    };
    let proc_ = if p.windowed() {
        let key = String::from_utf8_lossy(&class[..class.len().saturating_sub(1)]).to_lowercase();
        CLASSES
            .lock()
            .ok()
            .and_then(|c| c.iter().find(|(n, _)| *n == key).map(|&(_, p)| p))
    } else {
        None
    };
    let (native, fixed_client) = proc_
        .and_then(|_| fixed_create_request(e, p, request))
        .map_or((request, None), |(native, guest)| (native, Some(guest)));
    let hw = p.create_window(&native);
    if !p.windowed() {
        // a stand-in that gets no messages
        e.stats
            .milestones
            .push("first window (CreateWindowExA)".into());
        return Ret::eax(hw);
    }
    e.stats.milestones.push(format!(
        "first window (CreateWindowExA: a real one, {} x {}{})",
        native.width,
        native.height,
        if crate::harness::background() {
            ", background"
        } else {
            ""
        }
    ));
    if hw == 0 {
        return Ret::eax(0);
    }
    if let Some(proc_) = proc_ {
        if let Ok(mut l) = WINDOWS.lock() {
            l.push(GameWindow {
                handle: hw,
                procedure: proc_,
                fixed_client,
                pending_client: None,
            });
        }
        // WM_CREATE with a CREATESTRUCTA in the arena: params, instance,
        // menu, parent, cy, cx, y, x, style, name, class, ex style
        let cs = e.alloc(48);
        let words = [
            a(args, 11),
            a(args, 10),
            a(args, 9),
            a(args, 8),
            a(args, 7),
            a(args, 6),
            a(args, 5),
            a(args, 4),
            a(args, 3),
            a(args, 2),
            a(args, 1),
            a(args, 0),
        ];
        e.mem().write(cs, words);
        let r = call_game(e, proc_, [hw, WM_CREATE, 0, cs]);
        e.release(cs);
        if r == u32::MAX {
            p.destroy_window(hw);
            if let Ok(mut l) = WINDOWS.lock() {
                l.retain(|window| window.handle != hw);
            }
            return Ret::eax(0);
        }
    }
    Ret::eax(hw)
}

/// `ShowWindow(hwnd, cmd)`.
fn show_window(_: &mut Exec, args: &Args) -> Ret {
    ret(platform::get().show_window(a(args, 0), i(args, 1)))
}

/// `SetWindowPos(hwnd, after, x, y, cx, cy, flags)`.
fn set_window_pos(_: &mut Exec, args: &Args) -> Ret {
    ret(platform::get().set_window_pos(
        a(args, 0),
        a(args, 1),
        i(args, 2),
        i(args, 3),
        i(args, 4),
        i(args, 5),
        a(args, 6),
    ))
}

/// `GetClientRect` / `GetWindowRect(hwnd, &rect)`.
fn rect_query(e: &mut Exec, args: &Args, client: bool) -> Ret {
    let p = platform::get();
    let (ok, mut r) = if client {
        p.client_rect(a(args, 0))
    } else {
        p.window_rect(a(args, 0))
    };
    if client
        && ok != 0
        && let Some((width, height)) = requested_client_size(a(args, 0))
    {
        r = Rect::from_words([0, 0, width, height]);
    }
    if a(args, 1) != 0 {
        e.mem().write(a(args, 1), r.words());
    }
    ret(ok)
}

fn get_client_rect(e: &mut Exec, args: &Args) -> Ret {
    rect_query(e, args, true)
}

fn get_window_rect(e: &mut Exec, args: &Args) -> Ret {
    rect_query(e, args, false)
}

/// `AdjustWindowRect(&rect, style, menu)`.
fn adjust_window_rect(e: &mut Exec, args: &Args) -> Ret {
    let at = a(args, 0);
    let before = Rect::from_words(e.mem().read(at));
    let mut r = before;
    let ok = platform::get().adjust_window_rect(&mut r, a(args, 1), i(args, 2));
    if r != before {
        e.mem().write(at, r.words());
    }
    ret(ok)
}

/// `ClientToScreen(hwnd, &point)`.
#[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)] // the game's ints
fn client_to_screen(e: &mut Exec, args: &Args) -> Ret {
    let at = a(args, 1);
    let w: [u32; 2] = e.mem().read(at);
    let before = Point {
        x: w[0] as i32,
        y: w[1] as i32,
    };
    let mut pt = before;
    let ok = platform::get().client_to_screen(a(args, 0), &mut pt);
    if pt != before {
        e.mem().write(at, [pt.x as u32, pt.y as u32]);
    }
    ret(ok)
}

/// `PeekMessageA/W(&msg, hwnd, min, max, remove)`: first the messages
/// the platform sent (to the game's procedure), then its queue.
fn peek_message(e: &mut Exec, args: &Args) -> Ret {
    deliver_sent(e);
    if e.stopped().is_some() {
        return Ret::eax(0);
    }
    let (window, min, max, remove) = (a(args, 1), a(args, 2), a(args, 3), a(args, 4));
    let p = platform::get();
    let mut got = p.peek_message(window, min, max, remove);
    // the mods' overlay (crate::overlay): F8, and the window's input while
    // it is open, never reach the game; every key the mods see
    while crate::overlay::on()
        && let Some(m) = got
    {
        if remove & 1 == 0 {
            if !crate::overlay::would_take(m.message, m.wparam) {
                break;
            }
            // taken: off the queue for the overlay
            let _ = p.peek_message(window, min, max, remove | 1);
        }
        match crate::overlay::message(m.window, m.message, m.wparam, m.lparam) {
            crate::overlay::Taken::No => break,
            crate::overlay::Taken::Yes => {}
            crate::overlay::Taken::Translate => {
                p.translate_message(&m);
            }
        }
        got = p.peek_message(window, min, max, remove);
    }
    // a message sent while peeking
    deliver_sent(e);
    if let Some(m) = got
        && a(args, 0) != 0
    {
        #[allow(clippy::cast_sign_loss)] // the game's ints
        let words = [
            m.window,
            m.message,
            m.wparam,
            m.lparam,
            m.time,
            m.point.x as u32,
            m.point.y as u32,
        ];
        e.mem().write(a(args, 0), words);
    }
    Ret::eax(u32::from(got.is_some()))
}

/// The `MSG` at `at` in the arena.
#[allow(clippy::cast_possible_wrap)] // the game's ints
fn read_msg(e: &Exec, at: u32) -> Message {
    let w: [u32; 7] = e.mem().read(at);
    Message {
        window: w[0],
        message: w[1],
        wparam: w[2],
        lparam: w[3],
        time: w[4],
        point: Point {
            x: w[5] as i32,
            y: w[6] as i32,
        },
    }
}

/// `TranslateMessage(&msg)`.
fn translate_message(e: &mut Exec, args: &Args) -> Ret {
    let m = read_msg(e, a(args, 0));
    ret(platform::get().translate_message(&m))
}

/// `DispatchMessageA/W(&msg)`: the game's procedure for its window, the
/// platform for others.
fn dispatch_message(e: &mut Exec, args: &Args) -> Ret {
    let w: [u32; 4] = e.mem().read(a(args, 0));
    if let Some(p) = game_proc(w[0]) {
        return Ret::eax(call_game(e, p, w));
    }
    let m = read_msg(e, a(args, 0));
    Ret::eax(platform::get().dispatch_message(&m))
}

/// `DefWindowProcA(hwnd, msg, w, l)`: the platform's, except for the
/// `WM_CREATE` the host made up (its `lParam` is an arena address).
fn def_window_proc_a(_: &mut Exec, args: &Args) -> Ret {
    let msg = a(args, 1);
    if msg == WM_CREATE {
        return Ret::eax(0);
    }
    Ret::eax(platform::get().def_window_proc(a(args, 0), msg, a(args, 2), a(args, 3)))
}

/// `SendMessageA/W(hwnd, msg, w, l)`: the game's procedure for its own
/// window; nothing for others.
fn send_message(e: &mut Exec, args: &Args) -> Ret {
    let m = [a(args, 0), a(args, 1), a(args, 2), a(args, 3)];
    match game_proc(m[0]) {
        Some(p) => Ret::eax(call_game(e, p, m)),
        None => Ret::eax(0),
    }
}

/// `SetWindowLongA(hwnd, index, value)`: the platform's, except the window
/// procedure (`GWL_WNDPROC`), which this side keeps.
fn set_window_long_a(_: &mut Exec, args: &Args) -> Ret {
    let index = i(args, 1);
    let h = a(args, 0);
    if index == GWL_WNDPROC {
        let old = game_proc(h).unwrap_or(0);
        if let Ok(mut l) = WINDOWS.lock() {
            for window in l.iter_mut().filter(|window| window.handle == h) {
                window.procedure = a(args, 2);
            }
        }
        return Ret::eax(old);
    }
    ret(platform::get().set_window_long(h, index, i(args, 2)))
}

/// `GetWindowLongA(hwnd, index)`.
fn get_window_long_a(_: &mut Exec, args: &Args) -> Ret {
    let index = i(args, 1);
    if index == GWL_WNDPROC {
        return Ret::eax(game_proc(a(args, 0)).unwrap_or(0));
    }
    ret(platform::get().window_long(a(args, 0), index))
}

/// `RegisterDeviceNotificationA(hwnd, filter, flags)`: the game asks to hear
/// of every device that arrives (`g_InputRescan`, docs/formats/platform.md).
/// The platform asks Windows for the real window; the game gets a handle
/// either way.
pub(crate) fn register_device_notification(e: &mut Exec, args: &Args) -> Ret {
    // not for a harness game in background mode or with `FFX_HOST_INPUT=0`:
    // no real device reaches it, and no arrival may change a replay
    if crate::input::real() {
        platform::get().register_device_notification(a(args, 0));
    }
    Ret::eax(e.new_handle())
}

/// `SetWindowTextA(hwnd, text)`.
fn set_window_text_a(e: &mut Exec, args: &Args) -> Ret {
    let text = c_string(e, a(args, 1));
    ret(platform::get().set_window_text(a(args, 0), &text))
}

/// `GetSystemMetrics(index)`.
fn get_system_metrics(_: &mut Exec, args: &Args) -> Ret {
    ret(platform::get().system_metric(i(args, 0)))
}

/// `GetCursorPos(&point)`.
#[allow(clippy::cast_sign_loss)] // the game's ints
fn get_cursor_pos(e: &mut Exec, args: &Args) -> Ret {
    let p = platform::get().cursor_pos();
    e.mem().write(a(args, 0), [p.x as u32, p.y as u32]);
    Ret::eax(1)
}

/// `SetCursorPos(x, y)`.
fn set_cursor_pos(_: &mut Exec, args: &Args) -> Ret {
    ret(platform::get().set_cursor_pos(i(args, 0), i(args, 1)))
}

/// `ClipCursor(&rect)` (null: free).
fn clip_cursor(e: &mut Exec, args: &Args) -> Ret {
    let at = a(args, 0);
    let r = (at != 0).then(|| Rect::from_words(e.mem().read(at)));
    ret(platform::get().clip_cursor(r))
}

/// `GetClipCursor(&rect)`.
fn get_clip_cursor(e: &mut Exec, args: &Args) -> Ret {
    let r = platform::get().clip_rect();
    e.mem().write(a(args, 0), r.words());
    Ret::eax(1)
}

/// `UpdateWindow(hwnd)`.
fn update_window(_: &mut Exec, args: &Args) -> Ret {
    ret(platform::get().update_window(a(args, 0)))
}

/// `DestroyWindow(hwnd)`: the game's procedure gets the `WM_DESTROY`
/// Windows sends during the call (on a platform with real windows, as
/// `WM_CREATE`), while the window still exists (the procedure finds its
/// object through `GetWindowLongA(GWL_USERDATA)` and ignores a window
/// without one), then the platform destroys it. The game answers it with
/// `PostQuitMessage` (`Phyre_PFramework_PWindowWin32Base_WndProc`), whose
/// `WM_QUIT` ends its message loop: quitting from the game's menu posts
/// `WM_CLOSE`, whose handler destroys the window. Without it the loop ran
/// on with no window.
fn destroy_window(e: &mut Exec, args: &Args) -> Ret {
    let h = a(args, 0);
    if let Some(p) = game_proc(h).filter(|_| platform::get().windowed()) {
        call_game(e, p, [h, WM_DESTROY, 0, 0]);
    }
    let r = platform::get().destroy_window(h);
    if let Ok(mut l) = WINDOWS.lock() {
        l.retain(|window| window.handle != h);
    }
    ret(r)
}

/// `SetParent(child, parent)`: the embedded mode's host window
/// (`PWindowWin32_AttachToHost`); the previous parent.
fn set_parent(_: &mut Exec, args: &Args) -> Ret {
    Ret::eax(platform::get().set_parent(a(args, 0), a(args, 1)))
}

/// `PostQuitMessage(code)`.
fn post_quit_message(_: &mut Exec, args: &Args) -> Ret {
    platform::get().post_quit_message(i(args, 0));
    Ret::VOID
}

/// `PostMessageA(hwnd, msg, w, l)`.
fn post_message_a(_: &mut Exec, args: &Args) -> Ret {
    ret(platform::get().post_message(a(args, 0), a(args, 1), a(args, 2), a(args, 3)))
}

/// `ShowCursor(show)`.
fn show_cursor(_: &mut Exec, args: &Args) -> Ret {
    ret(platform::get().show_cursor(i(args, 0)))
}

/// `timeBeginPeriod(ms)` / `timeEndPeriod(ms)`.
fn time_begin_period(_: &mut Exec, args: &Args) -> Ret {
    Ret::eax(platform::get().timer_period(true, a(args, 0)))
}

fn time_end_period(_: &mut Exec, args: &Args) -> Ret {
    Ret::eax(platform::get().timer_period(false, a(args, 0)))
}

/// Every import of this side: DLL, name, convention, stack words.
pub const TABLE: &[(&str, &str, Conv, usize, ImportFn)] = &[
    (USER32, "RegisterClassA", Conv::Stdcall, 1, register_class_a),
    (
        USER32,
        "CreateWindowExA",
        Conv::Stdcall,
        12,
        create_window_ex_a,
    ),
    (USER32, "ShowWindow", Conv::Stdcall, 2, show_window),
    (USER32, "SetWindowPos", Conv::Stdcall, 7, set_window_pos),
    (USER32, "GetClientRect", Conv::Stdcall, 2, get_client_rect),
    (USER32, "GetWindowRect", Conv::Stdcall, 2, get_window_rect),
    (
        USER32,
        "AdjustWindowRect",
        Conv::Stdcall,
        3,
        adjust_window_rect,
    ),
    (USER32, "ClientToScreen", Conv::Stdcall, 2, client_to_screen),
    (USER32, "PeekMessageA", Conv::Stdcall, 5, peek_message),
    (USER32, "PeekMessageW", Conv::Stdcall, 5, peek_message),
    (
        USER32,
        "TranslateMessage",
        Conv::Stdcall,
        1,
        translate_message,
    ),
    (
        USER32,
        "DispatchMessageA",
        Conv::Stdcall,
        1,
        dispatch_message,
    ),
    (
        USER32,
        "DispatchMessageW",
        Conv::Stdcall,
        1,
        dispatch_message,
    ),
    (
        USER32,
        "DefWindowProcA",
        Conv::Stdcall,
        4,
        def_window_proc_a,
    ),
    (USER32, "SendMessageA", Conv::Stdcall, 4, send_message),
    (USER32, "SendMessageW", Conv::Stdcall, 4, send_message),
    (
        USER32,
        "SetWindowLongA",
        Conv::Stdcall,
        3,
        set_window_long_a,
    ),
    (
        USER32,
        "GetWindowLongA",
        Conv::Stdcall,
        2,
        get_window_long_a,
    ),
    (
        USER32,
        "SetWindowTextA",
        Conv::Stdcall,
        2,
        set_window_text_a,
    ),
    (
        USER32,
        "GetSystemMetrics",
        Conv::Stdcall,
        1,
        get_system_metrics,
    ),
    (USER32, "GetCursorPos", Conv::Stdcall, 1, get_cursor_pos),
    (USER32, "SetCursorPos", Conv::Stdcall, 2, set_cursor_pos),
    (USER32, "ClipCursor", Conv::Stdcall, 1, clip_cursor),
    (USER32, "GetClipCursor", Conv::Stdcall, 1, get_clip_cursor),
    (USER32, "UpdateWindow", Conv::Stdcall, 1, update_window),
    (USER32, "DestroyWindow", Conv::Stdcall, 1, destroy_window),
    (USER32, "SetParent", Conv::Stdcall, 2, set_parent),
    (
        USER32,
        "PostQuitMessage",
        Conv::Stdcall,
        1,
        post_quit_message,
    ),
    (USER32, "PostMessageA", Conv::Stdcall, 4, post_message_a),
    (USER32, "ShowCursor", Conv::Stdcall, 1, show_cursor),
    (
        "WINMM.dll",
        "timeBeginPeriod",
        Conv::Stdcall,
        1,
        time_begin_period,
    ),
    (
        "WINMM.dll",
        "timeEndPeriod",
        Conv::Stdcall,
        1,
        time_end_period,
    ),
];

#[cfg(test)]
mod tests {
    use super::{map_client_point, parse_client_size};

    #[test]
    fn fixed_client_validation_accepts_only_packable_positive_dimensions() {
        assert_eq!(parse_client_size("1280x720"), Some((1280, 720)));
        assert_eq!(parse_client_size("5120x2880"), Some((5120, 2880)));
        for invalid in [
            "0x720",
            "1280x0",
            "32768x720",
            "-1280x720",
            "1280 720",
            "1280x720x1",
        ] {
            assert_eq!(parse_client_size(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn fixed_client_pointer_uses_the_visible_game_image() {
        let logical = (3840, 2160);
        assert_eq!(
            map_client_point(logical, (1280, 720), (640, 360)),
            (1920, 1080)
        );
        assert_eq!(
            map_client_point(logical, (960, 720), (480, 360)),
            (1920, 1080)
        );
        assert_eq!(map_client_point(logical, (960, 720), (480, 89)), (-1, -1));
        assert_eq!(map_client_point(logical, (960, 720), (480, 630)), (-1, -1));
        assert_eq!(map_client_point(logical, (0, 0), (0, 0)), (-1, -1));
    }
}
