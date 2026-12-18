//! The window side of the wgpu back end: the surface on a platform's
//! window ([`crate::platform::GfxWindow`]), how it is configured and what
//! happens when it can't show a frame (docs/host.md, "The wgpu back end").
//!
//! - **The API**: [`backends`] (`FFX_HOST_WGPU_BACKEND`).
//! - **The surface** is made on the thread that owns the window
//!   ([`create_surface`]); a surface the system reports lost
//!   [`LOST_BEFORE_REMAKE`] times in a row is dropped and made again
//!   (`Wgpu::remake_surface`).
//! - **The present mode** ([`mode`]) follows the game's sync interval (its
//!   `VSync` setting, or a mod's): FIFO above 0, else immediate (tearing;
//!   Direct3D 12 lists it only where DXGI allows tearing), else mailbox
//!   (no wait, no tearing; Direct3D 12 always has it), else FIFO.
//!   `FFX_HOST_WGPU_PRESENT=fifo|mailbox|immediate` asks for one mode
//!   whatever the interval, where the surface has it. [`latency`] is the
//!   frames queued for the display: 1 with tearing, else 2.
//! - **Nothing to show** (a minimised window has no client area, a
//!   surface that times out, a lost device): the frame is dropped, and
//!   `Wgpu::surface_idle` holds such presents to [`IDLE`] apart, so a game
//!   whose pacing is the display's doesn't spin.
//! - **The probe** (`FFX_HOST_WGPU_SURFACE_PROBE=<n>`): every `n`th frame
//!   is read back from the surface's own texture before it is presented
//!   and described in a note, for runs where nobody can look at the window.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use super::{Handle, Wgpu, w};
use crate::exec::Shared;
use crate::platform::GfxWindow;

/// `Lost` answers in a row before the surface is made again (the first
/// ones get a new configuration).
const LOST_BEFORE_REMAKE: u32 = 3;
/// The least time between two presents that show nothing.
const IDLE: Duration = Duration::from_micros(16_667);

#[cfg(test)]
thread_local! {
    /// A test's API, in place of `FFX_HOST_WGPU_BACKEND`.
    static BACKENDS: Cell<Option<w::Backends>> = const { Cell::new(None) };
}

/// The API `name` names (`FFX_HOST_WGPU_BACKEND`).
fn parse_backends(name: &str) -> Option<w::Backends> {
    match name {
        "vulkan" => Some(w::Backends::VULKAN),
        "dx12" => Some(w::Backends::DX12),
        "metal" => Some(w::Backends::METAL),
        "gl" => Some(w::Backends::GL),
        _ => None,
    }
}

/// The API the settings file asked for (`crate::graphics_api`).
static PREFERRED: std::sync::OnceLock<w::Backends> = std::sync::OnceLock::new();

/// Asks for the API `name` names when `FFX_HOST_WGPU_BACKEND` names none.
pub(super) fn prefer(name: &str) {
    if let Some(b) = parse_backends(name) {
        let _ = PREFERRED.set(b);
    }
}

/// The APIs the device may be on: `FFX_HOST_WGPU_BACKEND`'s, else the
/// settings file's, else the system's primary ones.
pub(super) fn backends() -> w::Backends {
    #[cfg(test)]
    if let Some(b) = BACKENDS.get() {
        return b;
    }
    std::env::var("FFX_HOST_WGPU_BACKEND")
        .ok()
        .and_then(|v| parse_backends(&v))
        .or_else(|| PREFERRED.get().copied())
        .unwrap_or(w::Backends::PRIMARY)
}

/// The adapter `FFX_HOST_WGPU_ADAPTER` names among `adapters` (each with
/// its name and whether it can show on the window's surface; offscreen
/// every one can): the first whose name holds `wanted`, whatever the
/// case, and can.
///
/// # Errors
/// When no name matches, or none of the matches can show on the window.
pub(super) fn pick_adapter(wanted: &str, adapters: &[(String, bool)]) -> Result<usize, String> {
    let lower = wanted.to_lowercase();
    let named = |(name, _): &&(String, bool)| name.to_lowercase().contains(&lower);
    if let Some(i) = adapters.iter().position(|a| named(&a) && a.1) {
        return Ok(i);
    }
    let matches: Vec<&str> = adapters
        .iter()
        .filter(named)
        .map(|a| a.0.as_str())
        .collect();
    if matches.is_empty() {
        Err(format!("no adapter named like {wanted}"))
    } else {
        Err(format!(
            "the adapter named like {wanted} ({}) cannot present to the window",
            matches.join(", ")
        ))
    }
}

/// The mode `name` names (`FFX_HOST_WGPU_PRESENT`).
fn parse_mode(name: &str) -> Option<w::PresentMode> {
    match name {
        "fifo" => Some(w::PresentMode::Fifo),
        "mailbox" => Some(w::PresentMode::Mailbox),
        "immediate" => Some(w::PresentMode::Immediate),
        _ => None,
    }
}

/// The present mode for the game's sync interval `sync` on a surface
/// that offers `offered`; `asked` (`FFX_HOST_WGPU_PRESENT`) wins where the
/// surface has it.
pub(super) fn mode(
    sync: u32,
    asked: Option<w::PresentMode>,
    offered: &[w::PresentMode],
) -> w::PresentMode {
    if let Some(m) = asked.filter(|m| offered.contains(m)) {
        return m;
    }
    if sync > 0 {
        return w::PresentMode::Fifo;
    }
    [w::PresentMode::Immediate, w::PresentMode::Mailbox]
        .into_iter()
        .find(|m| offered.contains(m))
        .unwrap_or(w::PresentMode::Fifo)
}

/// The frames queued for the display in `mode` (wgpu keeps it inside
/// what the surface allows): one where a frame is shown as it comes, else
/// two (FIFO's queue; mailbox's spare image, so taking the next one
/// never waits for the display).
pub(super) fn latency(mode: w::PresentMode) -> u32 {
    if mode == w::PresentMode::Immediate {
        1
    } else {
        2
    }
}

/// The surface's alpha mode: `Opaque` when the surface offers it (the
/// game's back buffer is not meant to be see-through, and its alpha byte
/// holds whatever the last blend left there), else the first it offers,
/// else `Auto`.
pub(super) fn alpha_mode(modes: &[w::CompositeAlphaMode]) -> w::CompositeAlphaMode {
    if modes.contains(&w::CompositeAlphaMode::Opaque) {
        w::CompositeAlphaMode::Opaque
    } else {
        modes
            .first()
            .copied()
            .unwrap_or(w::CompositeAlphaMode::Auto)
    }
}

/// The surface on `win`, made on the thread that owns the window.
pub(super) fn create_surface(
    instance: &w::Instance,
    win: &Arc<dyn GfxWindow>,
) -> Result<w::Surface<'static>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let (inst, handle) = (instance.clone(), win.clone());
    win.on_window_thread(Box::new(move || {
        let s = inst.create_surface(w::SurfaceTarget::DisplayAndWindow(Box::new(Handle(handle))));
        let _ = tx.send(s.map_err(|e| e.to_string()));
    }));
    rx.recv().unwrap_or_else(|_| Err("not made".into()))
}

/// What a probe saw in a frame on the surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Probed {
    /// The surface texture's size.
    pub size: (u32, u32),
    /// The mean red, green and blue.
    pub mean: [u8; 3],
    /// Pixels that are not black, in thousandths.
    pub lit: u32,
}

/// The surface's state beside the surface itself.
pub(super) struct State {
    /// The instance, for making the surface again.
    instance: w::Instance,
    /// What the surface can do, asked once per configuration.
    pub caps: Option<w::SurfaceCapabilities>,
    /// The mode and format last noted.
    noted: Option<(w::PresentMode, w::TextureFormat)>,
    /// `FFX_HOST_WGPU_PRESENT`.
    pub asked: Option<w::PresentMode>,
    /// `Lost` answers in a row.
    lost: Cell<u32>,
    /// The last present that showed nothing.
    idle: Option<Instant>,
    /// The device was lost.
    device_lost: Arc<AtomicBool>,
    /// Every how many shown frames the probe reads one (0: never).
    pub probe_every: u32,
    /// Fit the game's back buffer inside the surface instead of stretching.
    pub aspect_fit: bool,
    shown: Cell<u32>,
    probed: Mutex<Option<Probed>>,
}

impl State {
    /// The state of a device of `instance`; `device`'s loss is noted.
    pub fn new(instance: w::Instance, device: &w::Device) -> Self {
        let device_lost = Arc::new(AtomicBool::new(false));
        let flag = device_lost.clone();
        device.set_device_lost_callback(move |reason, message| {
            let plan = loss_plan(
                reason == w::DeviceLostReason::Destroyed,
                std::env::var_os("FFX_HARNESS").is_some(),
                std::env::var("FFX_HARNESS_BACKGROUND").is_ok_and(|v| v == "1"),
            );
            let Some(plan) = plan else {
                // the device's own end at shutdown is no loss
                return;
            };
            flag.store(true, Ordering::Relaxed);
            crate::log::note(&format!(
                "gfx wgpu: the device was lost ({reason:?}): {message}; the game stops"
            ));
            // the main loop ends the run (no work in this callback)
            crate::gfx::request_stop();
            if plan.message_box {
                show_loss_box();
            }
        });
        let var = |name: &str| std::env::var(name).unwrap_or_default();
        Self {
            instance,
            caps: None,
            noted: None,
            asked: parse_mode(&var("FFX_HOST_WGPU_PRESENT")),
            lost: Cell::new(0),
            idle: None,
            device_lost,
            probe_every: var("FFX_HOST_WGPU_SURFACE_PROBE").parse().unwrap_or(0),
            aspect_fit: var("FFX_HOST_WGPU_ASPECT_FIT") == "1",
            shown: Cell::new(0),
            probed: Mutex::new(None),
        }
    }

    /// Whether the device was lost.
    pub fn device_lost(&self) -> bool {
        self.device_lost.load(Ordering::Relaxed)
    }

    /// The surface texture's usage: a render target, readable for the
    /// probe where the surface allows it.
    pub fn usage(&self) -> w::TextureUsages {
        let readable = self
            .caps
            .as_ref()
            .is_some_and(|c| c.usages.contains(w::TextureUsages::COPY_SRC));
        if self.probe_every > 0 && readable {
            w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC
        } else {
            w::TextureUsages::RENDER_ATTACHMENT
        }
    }

    /// Notes a configuration whose mode or format is new.
    pub fn note(&mut self, config: &w::SurfaceConfiguration, sync: u32, info: &str) {
        let key = (config.present_mode, config.format);
        if self.noted == Some(key) {
            return;
        }
        self.noted = Some(key);
        let offered = self
            .caps
            .as_ref()
            .map(|c| c.present_modes.clone())
            .unwrap_or_default();
        crate::log::note(&format!(
            "gfx wgpu: the window's surface {}x{} {:?}, {:?} for sync interval {sync} (offered {offered:?}), frame latency {} on {info}",
            config.width,
            config.height,
            config.format,
            config.present_mode,
            config.desired_maximum_frame_latency,
        ));
    }

    /// A frame is about to be presented from `texture` (the surface's):
    /// the `Lost` count starts over, and the probe reads the frame when
    /// its turn has come.
    pub fn shown(
        &self,
        device: &w::Device,
        queue: &w::Queue,
        texture: &w::Texture,
        run: &Weak<Shared>,
    ) {
        self.lost.set(0);
        let n = self.shown.get().wrapping_add(1);
        self.shown.set(n);
        if self.probe_every == 0
            || !n.is_multiple_of(self.probe_every)
            || !texture.usage().contains(w::TextureUsages::COPY_SRC)
        {
            return;
        }
        let Some(p) = probe(device, queue, texture, run) else {
            return;
        };
        crate::log::note(&format!(
            "gfx wgpu: surface probe: frame {n}, {}x{} {:?}, mean rgb {} {} {}, {} of 1000 pixels not black",
            p.size.0,
            p.size.1,
            texture.format(),
            p.mean[0],
            p.mean[1],
            p.mean[2],
            p.lit
        ));
        if let Ok(mut last) = self.probed.lock() {
            *last = Some(p);
        }
    }

    /// The last frame the probe read.
    #[cfg(test)]
    pub fn probed(&self) -> Option<Probed> {
        self.probed.lock().ok().and_then(|p| *p)
    }
}

/// Reads `texture` (a surface's, 8-bit BGRA or RGBA) back.
fn probe(
    device: &w::Device,
    queue: &w::Queue,
    texture: &w::Texture,
    run: &Weak<Shared>,
) -> Option<Probed> {
    if super::run_overdue(run) {
        return None;
    }
    let red = match texture.format().remove_srgb_suffix() {
        w::TextureFormat::Bgra8Unorm => 2,
        w::TextureFormat::Rgba8Unorm => 0,
        _ => return None,
    };
    let (wd, ht) = (texture.width(), texture.height());
    let pitch = (wd * 4).next_multiple_of(w::COPY_BYTES_PER_ROW_ALIGNMENT);
    let buffer = device.create_buffer(&w::BufferDescriptor {
        label: Some("surface probe"),
        size: u64::from(pitch) * u64::from(ht),
        usage: w::BufferUsages::COPY_DST | w::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&w::CommandEncoderDescriptor::default());
    enc.copy_texture_to_buffer(
        w::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: w::Origin3d::ZERO,
            aspect: w::TextureAspect::All,
        },
        w::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: w::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(pitch),
                rows_per_image: Some(ht),
            },
        },
        w::Extent3d {
            width: wd,
            height: ht,
            depth_or_array_layers: 1,
        },
    );
    if super::run_overdue(run) {
        return None;
    }
    let index = queue.submit([enc.finish()]);
    let data = super::map_read(device, &buffer, index, run)?;
    let (mut sum, mut lit) = ([0u64; 3], 0u64);
    for row in data.chunks_exact(pitch as usize) {
        for px in row[..(wd * 4) as usize].as_chunks::<4>().0 {
            let rgb = [px[red], px[1], px[2 - red]];
            for (s, c) in sum.iter_mut().zip(rgb) {
                *s += u64::from(c);
            }
            lit += u64::from(rgb != [0, 0, 0]);
        }
    }
    let pixels = u64::from(wd) * u64::from(ht);
    #[allow(clippy::cast_possible_truncation)] // means of bytes, a part of 1000
    Some(Probed {
        size: (wd, ht),
        mean: sum.map(|s| (s / pixels.max(1)) as u8),
        lit: (lit * 1000 / pixels.max(1)) as u32,
    })
}

impl Wgpu {
    /// A present that shows nothing on a window that is there (no client
    /// area, a surface that answers nothing, a lost device): waits so such
    /// presents come no closer than [`IDLE`]. Without a window (offscreen)
    /// nothing waits. In VR the headset paces the frames (`xrWaitFrame`):
    /// a hidden desktop window must not hold them back either.
    pub(super) fn surface_idle(&mut self) {
        if self.xr_running() {
            return;
        }
        let Some(dev) = self.dev.as_mut() else {
            return;
        };
        if self.window.is_none() || dev.surface.is_none() {
            return;
        }
        if let Some(wait) = dev
            .present
            .idle
            .and_then(|last| (last + IDLE).checked_duration_since(Instant::now()))
        {
            std::thread::sleep(wait);
        }
        dev.present.idle = Some(Instant::now());
    }

    /// The surface no longer matches its window (`Outdated`) or went
    /// (`lost`): the next present configures it again; one that keeps
    /// answering `Lost` is made again.
    pub(super) fn surface_stale(&mut self, lost: bool) {
        let Some(dev) = self.dev.as_mut() else {
            return;
        };
        dev.config = None;
        dev.present.caps = None;
        if !lost {
            return;
        }
        let n = dev.present.lost.get() + 1;
        dev.present.lost.set(n);
        if n >= LOST_BEFORE_REMAKE {
            self.remake_surface();
        }
    }

    /// Drops the window's surface and makes a new one (the old one first:
    /// a window carries one swap chain).
    pub(super) fn remake_surface(&mut self) {
        let (Some(win), Some(dev)) = (self.window.clone(), self.dev.as_mut()) else {
            return;
        };
        dev.surface = None;
        dev.config = None;
        dev.present.caps = None;
        dev.present.lost.set(0);
        match create_surface(&dev.present.instance, &win) {
            Ok(s) => {
                dev.surface = Some(s);
                self.fail("the window's surface was lost and made again");
            }
            Err(e) => self.fail(format!("the window's surface was lost: {e}; offscreen")),
        }
    }
}

/// What a lost device asks for.
#[derive(Debug, PartialEq, Eq)]
struct LossPlan {
    /// A message box tells the player (a person is at the game).
    message_box: bool,
}

/// The answer to a lost device: none for the device's own end
/// (`destroyed`), else the game stops, with a box unless a harness or a
/// background run has no one to read it.
fn loss_plan(destroyed: bool, harness: bool, background: bool) -> Option<LossPlan> {
    (!destroyed).then_some(LossPlan {
        message_box: cfg!(windows) && !harness && !background,
    })
}

/// A message box, from a thread of its own (the callback may run with the
/// graphics lock held; the box waits for a click).
fn show_loss_box() {
    #[cfg(windows)]
    {
        let h = std::thread::Builder::new()
            .name("gpu-lost-box".into())
            .spawn(|| {
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MessageBoxW,
                };
                let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
                let text = wide(
                    "The graphics device was lost. The game has stopped. Saves on disk are not affected.",
                );
                let title = wide("Final Fantasy X");
                // SAFETY: NUL-terminated buffers that outlive the call.
                unsafe {
                    MessageBoxW(
                        std::ptr::null_mut(),
                        text.as_ptr(),
                        title.as_ptr(),
                        MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
                    );
                }
            });
        // the run waits for the click before it exits (else the box dies with it)
        if let Ok(h) = h {
            crate::gfx::hold_stop_for(h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_device_stops_the_game_but_its_own_end_does_not() {
        assert_eq!(loss_plan(true, false, false), None);
        let boxed = cfg!(windows);
        assert_eq!(
            loss_plan(false, false, false),
            Some(LossPlan { message_box: boxed })
        );
        // a harness or a background run: the stop, no box
        for (h, b) in [(true, false), (false, true), (true, true)] {
            assert_eq!(
                loss_plan(false, h, b),
                Some(LossPlan { message_box: false })
            );
        }
    }

    #[test]
    fn the_sync_interval_picks_the_present_mode() {
        use w::PresentMode::{Fifo, FifoRelaxed, Immediate, Mailbox};
        // Direct3D 12 with and without tearing, a Vulkan driver with
        // FIFO alone
        let tearing = [Mailbox, Fifo, Immediate];
        let no_tearing = [Mailbox, Fifo];
        let fifo_only = [Fifo, FifoRelaxed];
        for sync in 1..=4 {
            assert_eq!(mode(sync, None, &tearing), Fifo);
        }
        assert_eq!(mode(0, None, &tearing), Immediate);
        assert_eq!(mode(0, None, &no_tearing), Mailbox);
        assert_eq!(mode(0, None, &fifo_only), Fifo);
        // asked for: only where the surface has it
        assert_eq!(mode(1, Some(Mailbox), &tearing), Mailbox);
        assert_eq!(mode(0, Some(Fifo), &tearing), Fifo);
        assert_eq!(mode(0, Some(Immediate), &no_tearing), Mailbox);
        assert_eq!(mode(1, Some(Immediate), &no_tearing), Fifo);
        assert_eq!(
            (latency(Immediate), latency(Mailbox), latency(Fifo)),
            (1, 2, 2)
        );
    }

    #[test]
    fn a_named_adapter_must_show_on_the_window() {
        let list = |v: &[(&str, bool)]| -> Vec<(String, bool)> {
            v.iter().map(|&(n, c)| (n.to_string(), c)).collect()
        };
        // a match that can't show on the window, then one that can
        let two = list(&[
            ("Intel(R) UHD Graphics", true),
            ("NVIDIA GeForce RTX (headless)", false),
            ("NVIDIA GeForce RTX", true),
        ]);
        assert_eq!(pick_adapter("nvidia", &two), Ok(2));
        assert_eq!(pick_adapter("UHD", &two), Ok(0));
        // matches, none of which can
        let none = list(&[("llvmpipe (LLVM 19)", false), ("Radeon", true)]);
        let e = pick_adapter("llvmpipe", &none).unwrap_err();
        assert!(
            e.contains("llvmpipe (LLVM 19)") && e.contains("cannot present to the window"),
            "{e}"
        );
        // no such name
        assert_eq!(
            pick_adapter("arc", &none).unwrap_err(),
            "no adapter named like arc"
        );
        // offscreen every adapter can: the first name match
        let offscreen = list(&[("Radeon", true), ("llvmpipe A", true), ("llvmpipe B", true)]);
        assert_eq!(pick_adapter("LLVMPIPE", &offscreen), Ok(1));
    }

    #[test]
    fn the_settings_names_parse() {
        assert_eq!(parse_mode("fifo"), Some(w::PresentMode::Fifo));
        assert_eq!(parse_mode("mailbox"), Some(w::PresentMode::Mailbox));
        assert_eq!(parse_mode("immediate"), Some(w::PresentMode::Immediate));
        assert_eq!(parse_mode(""), None);
        assert_eq!(parse_mode("Fifo"), None);
        assert_eq!(parse_backends("dx12"), Some(w::Backends::DX12));
        assert_eq!(parse_backends("vulkan"), Some(w::Backends::VULKAN));
        assert_eq!(parse_backends("metal"), Some(w::Backends::METAL));
        assert_eq!(parse_backends("gl"), Some(w::Backends::GL));
        assert_eq!(parse_backends("d3d12"), None);
    }
}

/// The surface on a real window of the Windows platform that is never
/// shown, on Direct3D 12 and on Vulkan.
#[cfg(all(test, windows))]
mod window_tests {
    use super::*;
    use crate::com::S_OK;
    use crate::com_methods::class;
    use crate::gfx::{Backend, Create, Op, SwapChainDesc};
    use crate::platform::windows::gfx_window::{Win32Window, tests as win};
    use crate::platform::windows::hwnd;

    const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
    const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
    const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

    fn config(g: &Wgpu) -> Option<(u32, u32, w::PresentMode, u32)> {
        let c = g.dev.as_ref()?.config.as_ref()?;
        Some((
            c.width,
            c.height,
            c.present_mode,
            c.desired_maximum_frame_latency,
        ))
    }

    fn probed(g: &Wgpu) -> Probed {
        g.dev
            .as_ref()
            .and_then(|d| d.present.probed())
            .expect("a probed frame")
    }

    /// Clears the back buffer to `colour` and presents it `frames` times.
    fn present(g: &mut Wgpu, colour: [f32; 4], sync: u32, frames: usize) {
        for _ in 0..frames {
            g.op(&Op::ClearTarget(2, colour));
            assert_eq!(g.present(sync, 0), S_OK);
        }
    }

    fn the_window_shows_frames(api: w::Backends, class_name: &'static [u8]) {
        let window = win::hidden_window(class_name, 320, 180);
        let handle: Arc<dyn GfxWindow> = Arc::new(Win32Window::new(hwnd(window)));
        BACKENDS.set(Some(api));
        let mut g = Wgpu::new(Some(handle));
        // a 64 x 36 RGBA8 swap chain on the window: the internal size is
        // the game's, not the window's
        let mut desc = [0u32; 15];
        (desc[0], desc[1], desc[4], desc[7], desc[9]) = (64, 36, 28, 1, 0x20);
        desc[11] = window;
        if g.create_device(&SwapChainDesc(desc), 0) != S_OK {
            eprintln!("no {api:?} adapter: skipped");
            // SAFETY: the test's window.
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd(window)) };
            return;
        }
        eprintln!("{}", g.adapter());
        {
            let dev = g.dev.as_mut().expect("a device");
            assert!(dev.surface.is_some(), "{:?}", g.failures);
            dev.present.probe_every = 1;
        }
        assert_eq!(g.back_buffer(1), S_OK);
        let rtv = Create::View {
            class: class::RTV,
            resource: 1,
            desc: None,
        };
        assert_eq!(g.create(2, &rtv), S_OK);

        // vertical sync: FIFO, at the window's size
        present(&mut g, RED, 1, 4);
        assert_eq!(config(&g), Some((320, 180, w::PresentMode::Fifo, 2)));
        let p = probed(&g);
        assert_eq!((p.size, p.mean, p.lit), ((320, 180), [255, 0, 0], 1000));
        assert_eq!(g.back_buffer_size(), Some((64, 36)));

        // the window grows: the surface follows, the back buffer stays
        win::resize(window, 640, 360);
        present(&mut g, GREEN, 1, 3);
        assert_eq!(config(&g), Some((640, 360, w::PresentMode::Fifo, 2)));
        let p = probed(&g);
        assert_eq!((p.size, p.mean, p.lit), ((640, 360), [0, 255, 0], 1000));
        assert_eq!(g.back_buffer_size(), Some((64, 36)));

        // no client area (minimised): nothing is shown or configured, and
        // the presents are held apart
        win::resize(window, 0, 0);
        let start = Instant::now();
        present(&mut g, BLUE, 1, 4);
        assert!(start.elapsed() + Duration::from_millis(2) >= IDLE * 3);
        assert_eq!(config(&g), Some((640, 360, w::PresentMode::Fifo, 2)));
        assert_eq!(probed(&g).mean, [0, 255, 0]);

        // back, without vertical sync: no FIFO
        win::resize(window, 200, 100);
        present(&mut g, BLUE, 0, 3);
        let offered = g
            .dev
            .as_ref()
            .and_then(|d| d.present.caps.as_ref())
            .map(|c| c.present_modes.clone())
            .expect("the surface's capabilities");
        let uncapped = mode(0, None, &offered);
        eprintln!("{api:?} offers {offered:?}: {uncapped:?} for sync interval 0");
        if api == w::Backends::DX12 {
            assert_ne!(uncapped, w::PresentMode::Fifo);
        }
        assert_eq!(config(&g), Some((200, 100, uncapped, latency(uncapped))));
        let p = probed(&g);
        assert_eq!((p.size, p.mean, p.lit), ((200, 100), [0, 0, 255], 1000));

        // a lost surface: made again, and it shows frames again
        assert!(g.problems().is_empty(), "{:?}", g.problems());
        for _ in 0..LOST_BEFORE_REMAKE {
            g.surface_stale(true);
        }
        assert_eq!(config(&g), None);
        present(&mut g, RED, 1, 3);
        assert_eq!(config(&g), Some((200, 100, w::PresentMode::Fifo, 2)));
        let p = probed(&g);
        assert_eq!((p.size, p.mean, p.lit), ((200, 100), [255, 0, 0], 1000));

        // the game's ResizeBuffers(0, 0): the window's client size, as DXGI
        g.release(2);
        assert_eq!(g.resize_buffers(1, 0, 0, 0), Some((200, 100)));
        assert_eq!(g.back_buffer(1), S_OK);
        assert_eq!(g.back_buffer_size(), Some((200, 100)));
        assert_eq!(g.create(2, &rtv), S_OK);
        present(&mut g, GREEN, 1, 2);
        assert_eq!(probed(&g).mean, [0, 255, 0]);

        // the only problem on the way: the surface lost on purpose
        let problems = g.problems();
        assert_eq!(problems.len(), 1, "{problems:?}");
        drop(g);
        // SAFETY: the test's window, never shown.
        unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging as wm;
            assert_eq!(wm::IsWindowVisible(hwnd(window)), 0);
            wm::DestroyWindow(hwnd(window));
        }
    }

    #[test]
    fn the_window_shows_frames_on_direct3d_12() {
        the_window_shows_frames(w::Backends::DX12, b"ffx-rust-test-present-dx12\0");
    }

    #[test]
    fn the_window_shows_frames_on_vulkan() {
        the_window_shows_frames(w::Backends::VULKAN, b"ffx-rust-test-present-vulkan\0");
    }
    /// Research probe (results/29-hdr.md): what a back end says about HDR on
    /// this PC's display: the surface's formats and color spaces, the
    /// display's HDR figures, and whether configuring each HDR pair works.
    /// Prints; asserts nothing about the display (run with `--ignored
    /// --nocapture`).
    fn hdr_probe(api: w::Backends, class_name: &'static [u8]) {
        let window = win::hidden_window(class_name, 640, 360);
        let handle: Arc<dyn GfxWindow> = Arc::new(Win32Window::new(hwnd(window)));
        let desc = w::InstanceDescriptor {
            backends: api,
            ..w::InstanceDescriptor::new_without_display_handle()
        }
        .with_display_handle(Box::new(Handle(handle.clone())));
        let instance = w::Instance::new(desc);
        let Ok(surface) = create_surface(&instance, &handle) else {
            eprintln!("{api:?}: no surface");
            return;
        };
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&w::RequestAdapterOptions {
            power_preference: w::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
            apply_limit_buckets: false,
        })) else {
            eprintln!("{api:?}: no adapter");
            return;
        };
        eprintln!("{api:?}: {:?}", adapter.get_info());
        let caps = surface.get_capabilities(&adapter);
        eprintln!("  formats (Auto): {:?}", caps.formats);
        for fc in &caps.format_capabilities {
            eprintln!("  {:?}: {:?}", fc.format, fc.color_spaces);
        }
        eprintln!(
            "  present modes {:?}, alpha {:?}",
            caps.present_modes, caps.alpha_modes
        );
        eprintln!("  display: {:?}", surface.display_hdr_info(&adapter));
        let Ok((device, _queue)) =
            pollster::block_on(adapter.request_device(&w::DeviceDescriptor {
                label: Some("hdr probe"),
                required_limits: adapter.limits(),
                ..Default::default()
            }))
        else {
            eprintln!("  no device");
            return;
        };
        for (format, space) in [
            (w::TextureFormat::Bgra8Unorm, w::SurfaceColorSpace::Srgb),
            (
                w::TextureFormat::Rgba16Float,
                w::SurfaceColorSpace::ExtendedSrgbLinear,
            ),
            (
                w::TextureFormat::Rgb10a2Unorm,
                w::SurfaceColorSpace::Bt2100Pq,
            ),
            (
                w::TextureFormat::Rgb10a2Unorm,
                w::SurfaceColorSpace::Bt2100Hlg,
            ),
            (
                w::TextureFormat::Rgba16Float,
                w::SurfaceColorSpace::ExtendedSrgb,
            ),
        ] {
            let listed = space
                .to_color_spaces()
                .is_some_and(|b| caps.color_spaces(format).contains(b));
            if !listed {
                eprintln!("  {format:?} + {space:?}: not listed");
                continue;
            }
            let scope = device.push_error_scope(w::ErrorFilter::Validation);
            surface.configure(
                &device,
                &w::SurfaceConfiguration {
                    usage: w::TextureUsages::RENDER_ATTACHMENT,
                    format,
                    color_space: space,
                    width: 640,
                    height: 360,
                    present_mode: w::PresentMode::Fifo,
                    desired_maximum_frame_latency: 2,
                    alpha_mode: alpha_mode(&caps.alpha_modes),
                    view_formats: vec![],
                },
            );
            let error = pollster::block_on(scope.pop());
            eprintln!("  {format:?} + {space:?}: listed, configure -> {error:?}");
        }
        // SAFETY: the test's window, never shown.
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd(window)) };
    }

    #[test]
    #[ignore = "research probe: prints what the display and back ends say about HDR"]
    fn hdr_probe_direct3d_12() {
        hdr_probe(w::Backends::DX12, b"ffx-rust-test-hdr-dx12\0");
    }

    #[test]
    #[ignore = "research probe: prints what the display and back ends say about HDR"]
    fn hdr_probe_vulkan() {
        hdr_probe(w::Backends::VULKAN, b"ffx-rust-test-hdr-vulkan\0");
    }
}
