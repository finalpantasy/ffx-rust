//! The game's real window as the wgpu back end sees it
//! ([`Platform::gfx_window`](crate::platform::Platform::gfx_window);
//! docs/host.md, "The wgpu back end", "Windows").
//!
//! [`Win32Window`] is the `HWND` the platform made for the game
//! ([`created`], from `create_window`): its `raw-window-handle` handles
//! (the window and its module instance, which Vulkan's Win32 surface
//! wants), its client size in the pixels `GetClientRect` gives this
//! process (0 while minimised or after the window went), and
//! [`GfxWindow::on_window_thread`]: a registered message *sent* to the
//! window, which [`super::host_wndproc`] answers on the thread that owns
//! it by running what waits ([`run_pending`]).

use std::collections::VecDeque;
use std::num::NonZeroIsize;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, RecvError, RecvTimeoutError};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use raw_window_handle as rwh;
use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use crate::platform::GfxWindow;

/// How long the window's thread gets to run a job before the caller runs
/// it itself.
const ANSWER_MS: u32 = 2000;

/// The game's window (the last one the platform made that still exists),
/// 0 before.
static GAME: AtomicIsize = AtomicIsize::new(0);

type Job = Box<dyn FnOnce() + Send>;

/// A job for the window's thread; whoever takes it runs it, under the
/// lock, so the other side waits for its end.
struct Slot(Mutex<Option<Job>>);

impl Slot {
    /// Runs the job if it is still there: whether it did.
    fn run(&self) -> bool {
        let mut job = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match job.take() {
            Some(f) => {
                f();
                true
            }
            None => false,
        }
    }
}

/// Waits for `rx` while running what the render worker asks of this
/// thread (the worker makes the window's surface while the window's
/// thread waits for its reply).
pub(crate) fn wait_answering<T>(rx: &Receiver<T>) -> Result<T, RecvError> {
    let got = loop {
        match rx.recv_timeout(Duration::from_millis(1)) {
            Ok(v) => break Ok(v),
            Err(RecvTimeoutError::Timeout) => run_pending(),
            Err(RecvTimeoutError::Disconnected) => break Err(RecvError),
        }
    };
    run_pending();
    got
}

/// What waits for a window's thread.
/// Each with the thread it is for.
static JOBS: Mutex<VecDeque<(u32, Arc<Slot>)>> = Mutex::new(VecDeque::new());

/// The registered message that asks a window's thread to [`run_pending`]
/// (0xC000 and up; 0 when Windows refused the name, which nothing sends).
pub(super) fn message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    *MESSAGE.get_or_init(|| {
        let name: Vec<u16> = "ffx-rust.on-window-thread"
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: a NUL-terminated name.
        unsafe { wm::RegisterWindowMessageW(name.as_ptr()) }
    })
}

/// Runs what waits for the window's thread ([`super::host_wndproc`], at
/// [`message`]).
pub(super) fn run_pending() {
    // SAFETY: a plain query.
    let me = unsafe { GetCurrentThreadId() };
    loop {
        let next = {
            let mut jobs = JOBS.lock().unwrap_or_else(PoisonError::into_inner);
            let i = jobs.iter().position(|(t, _)| *t == me);
            i.and_then(|i| jobs.remove(i))
        };
        let Some((_, slot)) = next else {
            return;
        };
        slot.run();
    }
}

/// The platform made the window `h` for the game.
pub(super) fn created(h: HWND) {
    if !h.is_null() {
        GAME.store(h as isize, Ordering::Relaxed);
    }
}

/// The platform destroyed the window `h`.
pub(super) fn destroyed(h: HWND) {
    let _ = GAME.compare_exchange(h as isize, 0, Ordering::Relaxed, Ordering::Relaxed);
}

/// The game's window for the wgpu back end: `None` before the game made
/// one, and with `FFX_HOST_WGPU_WINDOW=0` (the back end then draws
/// offscreen, as it did on Windows before it had a window).
pub(super) fn game() -> Option<Arc<dyn GfxWindow>> {
    by_handle(GAME.load(Ordering::Relaxed) as HWND)
}

pub(super) fn by_handle(h: HWND) -> Option<Arc<dyn GfxWindow>> {
    if std::env::var("FFX_HOST_WGPU_WINDOW").is_ok_and(|v| v == "0") {
        return None;
    }
    // SAFETY: a query of a handle value.
    if h.is_null() || unsafe { wm::IsWindow(h) } == 0 {
        return None;
    }
    Some(Arc::new(Win32Window::new(h)))
}

/// A real window for the wgpu back end.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Win32Window(isize);

impl Win32Window {
    /// The window `h`.
    pub(crate) fn new(h: HWND) -> Self {
        Self(h as isize)
    }

    fn hwnd(self) -> HWND {
        self.0 as HWND
    }
}

impl rwh::HasWindowHandle for Win32Window {
    fn window_handle(&self) -> Result<rwh::WindowHandle<'_>, rwh::HandleError> {
        let h = self.hwnd();
        // SAFETY: queries of a handle value.
        let (alive, instance) = unsafe {
            (
                wm::IsWindow(h),
                wm::GetWindowLongPtrW(h, wm::GWLP_HINSTANCE),
            )
        };
        let (true, Some(window)) = (alive != 0, NonZeroIsize::new(self.0)) else {
            return Err(rwh::HandleError::Unavailable);
        };
        let mut handle = rwh::Win32WindowHandle::new(window);
        handle.hinstance = NonZeroIsize::new(instance);
        // SAFETY: the window exists now; the game destroys it only as it
        // ends (`WM_CLOSE`, `DestroyWindow`), after its last `Present`,
        // and a `Present` after that finds no client area and draws
        // nothing ([`GfxWindow::size`]).
        Ok(unsafe { rwh::WindowHandle::borrow_raw(rwh::RawWindowHandle::Win32(handle)) })
    }
}

impl rwh::HasDisplayHandle for Win32Window {
    fn display_handle(&self) -> Result<rwh::DisplayHandle<'_>, rwh::HandleError> {
        Ok(rwh::DisplayHandle::windows())
    }
}

impl GfxWindow for Win32Window {
    /// The client area as this process sees it (the pixels the window
    /// code works in: the program declares no DPI awareness of its own),
    /// 0 while minimised or once the window is gone.
    fn size(&self) -> (u32, u32) {
        let h = self.hwnd();
        let mut r = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: queries of a handle value; a local out-structure.
        let ok = unsafe {
            wm::IsWindow(h) != 0 && wm::IsIconic(h) == 0 && wm::GetClientRect(h, &raw mut r) != 0
        };
        if !ok {
            return (0, 0);
        }
        (
            u32::try_from(r.right - r.left).unwrap_or(0),
            u32::try_from(r.bottom - r.top).unwrap_or(0),
        )
    }

    /// On the thread that owns the window: here when that is the caller,
    /// else through [`message`], which that thread answers in its message
    /// pump. A thread that doesn't answer within two seconds (it waits
    /// for the caller, or pumps nothing) leaves the job to the caller:
    /// Direct3D 12 and Vulkan make a surface for a window from any
    /// thread.
    fn on_window_thread(&self, f: Box<dyn FnOnce() + Send>) {
        let h = self.hwnd();
        // SAFETY: plain queries.
        let (owner, me) = unsafe {
            (
                wm::GetWindowThreadProcessId(h, std::ptr::null_mut()),
                GetCurrentThreadId(),
            )
        };
        let message = message();
        if owner == 0 || owner == me || message == 0 {
            return f();
        }
        let slot = Arc::new(Slot(Mutex::new(Some(f))));
        JOBS.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back((owner, slot.clone()));
        // not waited for: the window's thread may itself be waiting for
        // this caller (the render worker makes the surface while the
        // window's thread waits for its reply, in [`wait_answering`], which
        // runs the job); else its next message pump does
        // SAFETY: a message without pointers for a window of this process.
        unsafe { wm::SendNotifyMessageW(h, message, 0, 0) };
        let end = Instant::now() + Duration::from_millis(u64::from(ANSWER_MS));
        while slot
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
        {
            if Instant::now() >= end {
                // not run yet: here; being run: the lock waits for it
                if slot.run() {
                    crate::log::note(
                        "windows platform: the window's thread did not answer; the surface is made on the render thread",
                    );
                }
                return;
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{GfxWindow, Win32Window, wm};
    use crate::platform::windows::{WindowsPlatform, hwnd};
    use crate::platform::{Platform, WindowRequest};

    /// A window of the platform's that is never shown (no `WS_VISIBLE`,
    /// no `ShowWindow`): a popup, so its client area is its size.
    pub(crate) fn hidden_window(class: &'static [u8], width: i32, height: i32) -> u32 {
        let p = WindowsPlatform;
        p.register_class(0, class);
        let w = p.create_window(&WindowRequest {
            ex_style: 0x0800_0080, // WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
            class,
            title: b"ffx-rust test\0",
            style: 0x8000_0000, // WS_POPUP
            x: 0,
            y: 0,
            width,
            height,
        });
        assert_ne!(w, 0);
        w
    }

    /// Resizes a test window without showing, raising or activating it.
    pub(crate) fn resize(window: u32, width: i32, height: i32) {
        // SAFETY: the test's window.
        let ok = unsafe {
            wm::SetWindowPos(
                hwnd(window),
                std::ptr::null_mut(),
                0,
                0,
                width,
                height,
                wm::SWP_NOMOVE | wm::SWP_NOZORDER | wm::SWP_NOACTIVATE,
            )
        };
        assert_ne!(ok, 0);
    }

    #[test]
    fn gfx_window_reports_the_client_size_and_its_handles() {
        use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawWindowHandle};
        let w = hidden_window(b"ffx-rust-test-gfx-window\0", 320, 200);
        let win = Win32Window::new(hwnd(w));
        assert_eq!(win.size(), (320, 200));
        resize(w, 640, 360);
        assert_eq!(win.size(), (640, 360));
        resize(w, 0, 0);
        assert_eq!(win.size(), (0, 0));
        match win.window_handle().expect("a handle").as_raw() {
            RawWindowHandle::Win32(h) => {
                assert_eq!(h.hwnd.get(), hwnd(w) as isize);
                assert!(h.hinstance.is_some());
            }
            other => panic!("{other:?}"),
        }
        assert!(win.display_handle().is_ok());
        // SAFETY: the test's window, never shown.
        unsafe {
            assert_eq!(wm::IsWindowVisible(hwnd(w)), 0);
            wm::DestroyWindow(hwnd(w));
        }
        assert_eq!(win.size(), (0, 0));
        assert!(win.window_handle().is_err());
    }

    #[test]
    fn gfx_window_jobs_run_on_the_windows_thread() {
        use std::sync::mpsc;
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        // a thread that owns a hidden window and pumps its messages
        let (tx, rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let pump = std::thread::spawn(move || {
            let w = hidden_window(b"ffx-rust-test-gfx-thread\0", 64, 64);
            // SAFETY: a plain query.
            tx.send((w, unsafe { GetCurrentThreadId() })).unwrap();
            let p = WindowsPlatform;
            while stop_rx.try_recv().is_err() {
                while p.peek_message(0, 0, 0, 1).is_some() {}
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            // SAFETY: this thread's window.
            unsafe { wm::DestroyWindow(hwnd(w)) };
        });
        let (w, owner) = rx.recv().unwrap();
        let win = Win32Window::new(hwnd(w));
        let (ran_tx, ran_rx) = mpsc::channel();
        win.on_window_thread(Box::new(move || {
            // SAFETY: a plain query.
            ran_tx.send(unsafe { GetCurrentThreadId() }).unwrap();
        }));
        // it ran before the call returned, on the owner
        assert_eq!(ran_rx.try_recv(), Ok(owner));
        // SAFETY: a plain query.
        assert_ne!(owner, unsafe { GetCurrentThreadId() });
        stop_tx.send(()).unwrap();
        pump.join().unwrap();
        // the window is gone: the job runs here
        let (ran_tx, ran_rx) = mpsc::channel();
        win.on_window_thread(Box::new(move || ran_tx.send(()).unwrap()));
        assert_eq!(ran_rx.try_recv(), Ok(()));
    }

    #[test]
    fn a_job_runs_in_the_window_threads_wait_for_the_worker() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        // the window's thread does not pump: it waits for a "worker" that
        // asks it for a job first (the surface made during `open`)
        let w = hidden_window(b"ffx-rust-test-gfx-waiter\0", 64, 64);
        // SAFETY: a plain query.
        let me = unsafe { GetCurrentThreadId() };
        let (reply_tx, reply_rx) = mpsc::channel();
        let (ran_tx, ran_rx) = mpsc::channel();
        let h = w;
        let worker = std::thread::spawn(move || {
            let win = Win32Window::new(hwnd(h));
            win.on_window_thread(Box::new(move || {
                // SAFETY: a plain query.
                ran_tx.send(unsafe { GetCurrentThreadId() }).unwrap();
            }));
            reply_tx.send(7).unwrap();
        });
        let t = Instant::now();
        assert_eq!(super::wait_answering(&reply_rx), Ok(7));
        assert!(
            t.elapsed() < Duration::from_millis(1000),
            "{:?}",
            t.elapsed()
        );
        assert_eq!(ran_rx.try_recv(), Ok(me));
        worker.join().unwrap();
        // SAFETY: the test's window.
        unsafe { wm::DestroyWindow(hwnd(w)) };
    }
}
