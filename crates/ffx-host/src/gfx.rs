//! The game's Direct3D 11 device and DXGI (docs/host.md, "D3D11 and
//! DXGI").
//!
//! `D3D11CreateDeviceAndSwapChain` makes the device, its immediate
//! context, the swap chain and (on demand) the DXGI factory, adapter,
//! output and device as COM objects in the arena ([`crate::com`]). Every
//! method call lands in [`method`], which reads the game's arguments from
//! the arena, keeps what the API would know (resource descriptions,
//! contents of mappable resources, the context's bound state), records
//! the call, and hands the decoded call to a [`Backend`]:
//!
//! - [`Null`]: no device (the Linux check): objects are plausible
//!   stand-ins, reads give back what was written;
//! - `D3d11` (Windows, `crate::d3d11`): the real device, every call
//!   forwarded with its arguments marshalled out of the arena.
//!
//! Whatever the back end, the layer records the stream the hook's capture
//! writes (`ffx_gfx`, `docs/draw.md` and `docs/drawdiff.md`): objects as
//! they are made, and per `Present` a frame of draws with everything they
//! had bound, clears, copies and buffer updates. Every call also goes into
//! a text log (`Gfx::log`), and calls the layer doesn't handle are listed
//! (`Gfx::unhandled`), as missing imports are.

// One arm per method as `d3d11.h` declares them (many answer `S_OK`), and
// the methods' argument words as `a[i]`, `this` first.
#![allow(clippy::match_same_arms, clippy::many_single_char_names)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ffx_bridge::Mem as _;
use ffx_gfx::{Cmd, Element, Msg, StateKind, Subresource, ViewKind};

use crate::com::{
    self, Com, DXGI_ERROR_NOT_FOUND, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, E_OUTOFMEMORY,
    E_POINTER, S_FALSE, S_OK,
};
use crate::com_methods::{CLASSES, Returns, class};
use crate::exec::{Exec, Shared, Stop};
use crate::table::{Args, Ret};

pub mod async_backend;
mod composite;
pub mod gate;
pub mod overlay;
pub(crate) mod present_viewport;
pub mod split;
pub mod trace;
#[cfg(feature = "gfx-wgpu")]
pub mod wgpu;
mod wire;

/// `D3D_FEATURE_LEVEL_11_0`.
pub const FEATURE_LEVEL_11_0: u32 = 0xb000;
/// `DI_NOTATTACHED` (`S_FALSE`: the device is not attached).
const DI_NOTATTACHED: u32 = S_FALSE;
/// The most lines the text log keeps (the counts go on).
const LOG_LINES: usize = 50_000;
/// `Present`s a released object stays in the layer's tables before
/// [`Gfx::forget_released`] drops it (about 12 s at 144 flips/s).
const FORGET_GRACE: u32 = 1800;
/// The most objects one `Present` forgets: a map load releases about
/// 12,400 in a few seconds, and each costs about 3 us (tables, `Com`, the
/// heap), so what is due beyond this waits for the next `Present` and no
/// frame carries the whole bill.
const FORGET_BATCH: usize = 256;

/// The shared slot ([`crate::exec::Shared::gfx`]): the layer once the
/// device exists.
#[derive(Default)]
pub struct Slot {
    gfx: Mutex<Option<Gfx>>,
    config: Mutex<Config>,
    /// The COM method stubs ([`Slot::set_stubs`]): the address of the first
    /// and how many there are, for [`direct`] to tell a call to one.
    stubs: (AtomicU32, AtomicU32),
}

impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("gfx::Slot")
    }
}

impl Slot {
    /// The layer (`None` before the device).
    pub fn lock(&self) -> MutexGuard<'_, Option<Gfx>> {
        self.gfx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The layer when no other thread holds it (`None`: one does).
    pub fn try_lock(&self) -> Option<MutexGuard<'_, Option<Gfx>>> {
        match self.gfx.try_lock() {
            Ok(g) => Some(g),
            Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    /// The COM method stubs are the `count` bytes from `first`, one per
    /// vtable slot in the order of [`CLASSES`] ([`crate::com::Com::new`]).
    pub(crate) fn set_stubs(&self, first: u32, count: usize) {
        self.stubs
            .1
            .store(u32::try_from(count).unwrap_or(0), Ordering::Relaxed);
        self.stubs.0.store(first, Ordering::Release);
    }

    /// The vtable slot (its index in [`CLASSES`]' order) whose stub is at
    /// `addr`; `None` for any other address.
    #[inline]
    fn stub_index(&self, addr: u32) -> Option<usize> {
        let first = self.stubs.0.load(Ordering::Acquire);
        let n = self.stubs.1.load(Ordering::Relaxed);
        let i = addr.wrapping_sub(first);
        (i < n).then_some(i as usize)
    }

    /// Sets how the layer will run (before the device is made).
    pub fn configure(&self, config: Config) {
        if let Ok(mut c) = self.config.lock() {
            *c = config;
        }
    }

    /// How the layer runs.
    #[must_use]
    pub fn config(&self) -> Config {
        self.config.lock().map(|c| c.clone()).unwrap_or_default()
    }
}

/// Which back end a run uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Choice {
    /// The platform's (`crate::platform::Platform::graphics`): the real
    /// device on Windows, the null one headless.
    #[default]
    Default,
    /// The recording null device everywhere.
    Null,
    /// The wgpu back end (`FFX_HOST_GFX=wgpu`) on the platform's window,
    /// or offscreen; the null device in a build without it (feature
    /// `gfx-wgpu`).
    Wgpu,
}

/// A lost graphics device asked the run to stop.
static STOP_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Asks the run to stop (from the back end's device-lost callback).
pub fn request_stop() {
    STOP_REQUESTED.store(true, std::sync::atomic::Ordering::Release);
}

/// Whether the back end asked the run to stop; the main loop ends it as
/// for `WM_CLOSE`.
#[must_use]
pub fn stop_requested() -> bool {
    STOP_REQUESTED.load(std::sync::atomic::Ordering::Acquire)
}

/// The thread of the lost-device message box, if any.
static STOP_BOX: std::sync::Mutex<Option<std::thread::JoinHandle<()>>> =
    std::sync::Mutex::new(None);

/// Keeps `h` (a message box) to be waited for before the run exits.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn hold_stop_for(h: std::thread::JoinHandle<()>) {
    if let Ok(mut b) = STOP_BOX.lock() {
        *b = Some(h);
    }
}

/// Waits for the message box of a lost device, if one was shown.
pub fn wait_stop_box() {
    let h = STOP_BOX.lock().ok().and_then(|mut b| b.take());
    if let Some(h) = h {
        let _ = h.join();
    }
}

/// The wgpu back end on `window` (offscreen with none): a platform's
/// [`crate::platform::Platform::graphics`] off Windows, and
/// [`Choice::Wgpu`]. In a build without the `gfx-wgpu` feature, the null
/// device (with a note).
#[must_use]
#[cfg_attr(not(feature = "gfx-wgpu"), allow(clippy::needless_pass_by_value))]
pub fn wgpu_backend(
    window: Option<std::sync::Arc<dyn crate::platform::GfxWindow>>,
) -> Box<dyn Backend> {
    #[cfg(feature = "gfx-wgpu")]
    {
        Box::new(wgpu::Wgpu::new(window))
    }
    #[cfg(not(feature = "gfx-wgpu"))]
    {
        let _ = window;
        crate::log::note(
            "gfx: wgpu asked for, built without it (feature gfx-wgpu): the null device",
        );
        Box::new(Null::default())
    }
}

/// Whether the wgpu back end runs on its own thread
/// ([`async_backend::AsyncBackend`]): on by default, off with
/// `FFX_HOST_ASYNC_BACKEND=0` ([`async_backend_env_on`]). Never with another
/// back end, a gate capture, a trace on file, a run that stops after some
/// presents (the replays' and the gates' way), or VR.
fn async_backend_wanted(config: &Config, name: &str) -> bool {
    async_backend_allowed(
        config,
        name,
        async_backend_env_on(std::env::var("FFX_HOST_ASYNC_BACKEND").ok().as_deref()),
        std::env::var_os("FFX_HOST_GFX_TRACE").is_some_and(|v| !v.is_empty()),
        crate::xr::requested().is_some(),
    )
}

/// `FFX_HOST_ASYNC_BACKEND`'s value: off for `0`, `off`, `false` or `no`
/// (any case, surrounding blanks ignored); on when unset, empty or anything
/// else.
fn async_backend_env_on(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        let v = v.trim();
        ["0", "off", "false", "no"]
            .iter()
            .any(|off| v.eq_ignore_ascii_case(off))
    })
}

/// [`async_backend_wanted`] with the environment read: the variable's
/// verdict (`env_on`), a trace on file (`trace`) and a VR request (`vr`).
fn async_backend_allowed(config: &Config, name: &str, env_on: bool, trace: bool, vr: bool) -> bool {
    env_on
        && name == "wgpu"
        && !config.gate
        && config.stop_after_presents.is_none()
        && !trace
        && !vr
}

/// `backend` on a worker thread when [`async_backend_wanted`].
fn on_worker_if_wanted(
    backend: Box<dyn Backend>,
    config: &Config,
    shared: &Arc<Shared>,
) -> Box<dyn Backend> {
    if !async_backend_wanted(config, backend.name()) {
        return backend;
    }
    crate::log::note("gfx: the back end runs on a render worker thread");
    Box::new(async_backend::AsyncBackend::new(
        backend,
        Arc::downgrade(shared),
    ))
}

/// How the layer runs ([`crate::Options::gfx`]).
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// The back end.
    pub backend: Choice,
    /// End the run (a milestone) after this many `Present` calls.
    pub stop_after_presents: Option<u32>,
    /// Keep no recording (`capture.ffxgfx`): `ffx-rust` without
    /// `--gfx-out` or `FFX_HOST_GFX_RECORD=1`. The recording grows by every
    /// frame's draws (1.8 GB on the boot to the title, about 6 GB of the
    /// process in menu-grid's harness run).
    pub no_record: bool,
    /// Keep what the harness's gate captures need (`gfxcapture <dir> hash
    /// frames N now`, [`gate`]): `FFX_HOST_GFX_CAPTURE=1`.
    pub gate: bool,
}

/// `DXGI_SWAP_CHAIN_DESC`, word by word as the game passes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapChainDesc(pub [u32; 15]);

impl SwapChainDesc {
    /// The back buffer's width.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.0[0]
    }
    /// The back buffer's height.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.0[1]
    }
    /// The back buffer's DXGI format.
    #[must_use]
    pub fn format(&self) -> u32 {
        self.0[4]
    }
    /// The window.
    #[must_use]
    pub fn window(&self) -> u32 {
        self.0[11]
    }
    /// The back buffer as a `D3D11_TEXTURE2D_DESC`.
    #[must_use]
    pub fn back_buffer(&self) -> [u32; 11] {
        let s = &self.0;
        // width, height, mips, array, format, samples, quality, usage
        // DEFAULT, bind RENDER_TARGET | SHADER_RESOURCE (DXGI_USAGE_*
        // render target output / shader input), CPU 0, misc 0
        let mut bind = 0;
        if s[9] & 0x20 != 0 {
            bind |= 0x20;
        }
        if s[9] & 0x10 != 0 {
            bind |= 0x08;
        }
        [s[0], s[1], 1, 1, s[4], s[7], s[8], 0, bind, 0, 0]
    }
}

/// An object to make, decoded from the game's arguments.
#[derive(Debug, Clone)]
pub enum Create<'a> {
    /// `CreateBuffer`.
    Buffer {
        /// `D3D11_BUFFER_DESC`.
        desc: [u32; 6],
        /// The initial contents.
        init: Option<&'a [u8]>,
    },
    /// `CreateTexture1D/2D/3D`.
    Texture {
        /// 1, 2 or 3.
        dims: u8,
        /// The description's words (`D3D11_TEXTURE*D_DESC`).
        desc: &'a [u32],
        /// The initial contents per subresource (row pitch, depth pitch,
        /// bytes).
        init: &'a [(u32, u32, Vec<u8>)],
    },
    /// `Create*View`.
    View {
        /// The view's class ([`class::SRV`], ...).
        class: usize,
        /// The resource.
        resource: u32,
        /// The description's bytes, when given.
        desc: Option<&'a [u8]>,
    },
    /// `Create*Shader`: `b'v'`, `b'p'`, `b'g'`, `b'h'`, `b'd'`, `b'c'`.
    Shader {
        /// The stage.
        stage: u8,
        /// The DXBC.
        bytecode: &'a [u8],
    },
    /// `CreateInputLayout`.
    Layout {
        /// The elements, raw (`D3D11_INPUT_ELEMENT_DESC` with the names
        /// read out).
        elements: &'a [Element],
        /// The vertex shader's DXBC it is checked against.
        bytecode: &'a [u8],
    },
    /// `Create*State`.
    State {
        /// Which.
        kind: StateKind,
        /// The description's bytes.
        desc: &'a [u8],
    },
    /// `CreateQuery` / `CreatePredicate`: `D3D11_QUERY_DESC`.
    Query([u32; 2]),
}

/// A context call, decoded. Objects are their game handles; the back end
/// maps them to its own.
#[derive(Debug, Clone)]
pub enum Op<'a> {
    /// `IASetInputLayout`.
    InputLayout(u32),
    /// `IASetVertexBuffers(start, buffers, strides, offsets)`.
    VertexBuffers(u32, &'a [u32], &'a [u32], &'a [u32]),
    /// `IASetIndexBuffer(buffer, format, offset)`.
    IndexBuffer(u32, u32, u32),
    /// `IASetPrimitiveTopology`.
    Topology(u32),
    /// `xSSetShader(stage, shader)`.
    Shader(u8, u32),
    /// `xSSetConstantBuffers(1)(stage, start, buffers, first constants,
    /// constant counts)`.
    ConstantBuffers(u8, u32, &'a [u32], Option<(&'a [u32], &'a [u32])>),
    /// `xSSetShaderResources(stage, start, views)`.
    Resources(u8, u32, &'a [u32]),
    /// `xSSetSamplers(stage, start, samplers)`.
    Samplers(u8, u32, &'a [u32]),
    /// `OMSetRenderTargets(views, depth)`.
    Targets(&'a [u32], u32),
    /// `OMSetBlendState(state, factor, mask)`.
    Blend(u32, [f32; 4], u32),
    /// `OMSetDepthStencilState(state, reference)`.
    Depth(u32, u32),
    /// `RSSetState`.
    Raster(u32),
    /// `RSSetViewports`.
    Viewports(&'a [[f32; 6]]),
    /// `RSSetScissorRects`.
    Scissors(&'a [[i32; 4]]),
    /// One of the four draws.
    Draw(ffx_gfx::DrawKind, [u32; 5]),
    /// `ClearRenderTargetView`.
    ClearTarget(u32, [f32; 4]),
    /// `ClearDepthStencilView(view, flags, depth, stencil)`.
    ClearDepth(u32, u32, f32, u8),
    /// `CopyResource(dst, src)`.
    Copy(u32, u32),
    /// `ResolveSubresource(dst, dst sub, src, src sub, format)`: a
    /// multisampled target into a plain one (MSAA, settings-msaa).
    Resolve([u32; 5]),
    /// `CopySubresourceRegion(dst, sub, x, y, z, src, sub, box)`.
    CopyRegion([u32; 7], Option<[u32; 6]>),
    /// `UpdateSubresource(dst, sub, box, data, row pitch, depth pitch)`.
    Update(u32, u32, Option<[u32; 6]>, &'a [u8], u32, u32),
    /// The CPU's writes to a mapped subresource, at `Unmap` (resource,
    /// subresource, row pitch, depth pitch, bytes), and for a buffer's
    /// discarding map the runs of the bytes on pages the game wrote since
    /// the `Map` (offset, length; the arena's write watch): the rest is
    /// undefined after a `WRITE_DISCARD`, so only they need to go up.
    /// `None`: every byte.
    Unmapped(u32, u32, u32, u32, &'a [u8], Option<&'a [(u32, u32)]>),
    /// `Begin(query)`.
    Begin(u32),
    /// `End(query)`.
    End(u32),
    /// `GenerateMips(view)`.
    GenerateMips(u32),
    /// `ClearState`.
    ClearState,
    /// `Flush`.
    Flush,
}

/// A back end: makes the objects and runs the calls.
pub trait Backend: Send {
    /// Its name, for the report.
    fn name(&self) -> &'static str;
    /// Connects blocking backend work to the executor's stop signal and budget.
    fn attach_run(&mut self, _shared: &Arc<Shared>) {}
    /// The device and the swap chain (`D3D11CreateDeviceAndSwapChain`):
    /// an `HRESULT`.
    fn create_device(&mut self, desc: &SwapChainDesc, flags: u32) -> u32;
    /// The swap chain's back buffer, as object `id`.
    fn back_buffer(&mut self, id: u32) -> u32;
    /// `IDXGISwapChain::ResizeBuffers` with the game's `width`, `height`
    /// and `format` (0: as DXGI, the window's client size, the format kept):
    /// the back buffer `id` takes the new size, and the next `GetBuffer`
    /// hands out the new one. Returns the size it took, `None` for a back
    /// end that keeps its buffer (D3D11 on its fixed window, the null
    /// device: the layer then keeps the old behaviour, only its own copy
    /// of the description changes).
    fn resize_buffers(
        &mut self,
        _id: u32,
        _width: u32,
        _height: u32,
        _format: u32,
    ) -> Option<(u32, u32)> {
        None
    }
    /// `IDXGIFactory::MakeWindowAssociation(window, flags)` on the back
    /// end's real swap chain: an `HRESULT`. The game passes
    /// `DXGI_MWA_NO_ALT_ENTER` (`PRendererD3D11_createDeviceAndSwapChain`);
    /// without it DXGI's own Alt+Enter switched the swap chain to exclusive
    /// full screen behind the game's back, and the game froze. Nothing to
    /// do for a back end without a DXGI swap chain.
    fn window_association(&mut self, _window: u32, _flags: u32) -> u32 {
        S_OK
    }
    /// Makes object `id`: an `HRESULT`.
    fn create(&mut self, id: u32, what: &Create<'_>) -> u32;
    /// The game's last reference to `id` went.
    fn release(&mut self, id: u32);
    /// A context call.
    fn op(&mut self, op: &Op<'_>);
    /// Reads subresource `sub` of `id` (a mapped read: a staging
    /// resource) into `out` at `row` bytes a row; `false`: nothing to
    /// read (the layer keeps its copy).
    fn read(&mut self, id: u32, sub: u32, row: u32, out: &mut [u8]) -> bool;
    /// A query's data (`GetData`): `S_OK`, or `S_FALSE` not yet.
    fn query_data(&mut self, id: u32, out: &mut [u8]) -> u32;
    /// `Present(sync, flags)`.
    fn present(&mut self, sync: u32, flags: u32) -> u32;
    /// VR (`crate::xr`): hands the frame's world and UI to the `OpenXR`
    /// session before [`Backend::present`]. Only the wgpu back end has one.
    fn xr_present(&mut self, _frame: &crate::xr::Frame) {}
    /// The back buffer's size, when the back end has a real one (the mods'
    /// overlay lays itself out on it).
    fn back_buffer_size(&self) -> Option<(u32, u32)> {
        None
    }
    /// Whether presenting centers an aspect-preserving viewport on the client area.
    fn preserves_present_aspect(&self) -> bool {
        false
    }
    /// The back buffer as it is now, BGRA rows (the harness's `shot`);
    /// `None` without a real one.
    fn back_buffer_image(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        None
    }
    /// A 2D texture's contents as the hook's gate capture reads them back
    /// (`read_texture_all`: a staging copy of `desc`, then for each slice
    /// `max(desc[2], 1)` subresources `mip + slice x mips` at their row
    /// pitch, `pitch x rows` bytes each); `None` without a real device.
    fn read_texture(&mut self, _id: u32, _desc: &[u32; 11]) -> Option<Vec<Subresource>> {
        None
    }
    /// The real object behind `id` (its address), when the back end
    /// makes one: D3D11 hands out one state object for the descriptions
    /// it counts as the same, as `FFX.exe`'s device does, and gate
    /// captures follow it ([`gate::Store::state_object`]); `None` without
    /// a real device.
    fn object(&self, _id: u32) -> Option<usize> {
        None
    }
}

/// The recording null device: no GPU, every object a stand-in.
#[derive(Debug, Default)]
pub struct Null {
    queries: HashMap<u32, u32>,
    clock: u64,
}

impl Backend for Null {
    fn name(&self) -> &'static str {
        "null (recording)"
    }
    fn create_device(&mut self, _: &SwapChainDesc, _: u32) -> u32 {
        S_OK
    }
    fn back_buffer(&mut self, _: u32) -> u32 {
        S_OK
    }
    fn create(&mut self, id: u32, what: &Create<'_>) -> u32 {
        if let Create::Query(d) = what {
            self.queries.insert(id, d[0]);
        }
        S_OK
    }
    fn release(&mut self, _: u32) {}
    fn op(&mut self, _: &Op<'_>) {}
    fn read(&mut self, _: u32, _: u32, _: u32, _: &mut [u8]) -> bool {
        false
    }
    fn query_data(&mut self, id: u32, out: &mut [u8]) -> u32 {
        out.fill(0);
        match self.queries.get(&id) {
            // EVENT: done
            Some(0) => put(out, 0, &1u32.to_le_bytes()),
            // TIMESTAMP: a 1 GHz clock, a millisecond a query
            Some(2) => {
                self.clock += 1_000_000;
                put(out, 0, &self.clock.to_le_bytes());
            }
            // TIMESTAMP_DISJOINT: 1 GHz, not disjoint
            Some(3) => put(out, 0, &1_000_000_000u64.to_le_bytes()),
            _ => {}
        }
        S_OK
    }
    fn present(&mut self, _: u32, _: u32) -> u32 {
        S_OK
    }
}

fn put(out: &mut [u8], at: usize, b: &[u8]) {
    let n = b.len().min(out.len().saturating_sub(at));
    out[at..at + n].copy_from_slice(&b[..n]);
}

/// A buffer or texture.
#[derive(Debug, Clone)]
struct Resource {
    /// 0 buffer, 1–3 a texture's dimensions.
    dims: u8,
    /// The description's words.
    desc: Vec<u32>,
    /// Each subresource: offset into the copy, row pitch, depth pitch,
    /// bytes.
    subs: Vec<(u32, u32, u32, u32)>,
    /// The arena copy of the contents (`Map` hands it out), 0 until
    /// needed.
    copy: u32,
    /// The size of the copy.
    size: u32,
    /// What the stream last saw of a non-constant buffer (for the
    /// changed span of `UpdateBuffer`).
    seen: Vec<u8>,
}

impl Resource {
    fn is_constant_buffer(&self) -> bool {
        self.dims == 0 && self.desc[2] & 0x4 != 0
    }

    /// A dynamic vertex or index buffer (`D3D11_USAGE_DYNAMIC`, not a
    /// constant buffer): a gate capture's ring.
    fn is_dynamic(&self) -> bool {
        self.dims == 0 && !self.is_constant_buffer() && self.desc.get(1) == Some(&2)
    }
}

/// A hash-mode gate capture's notes on the frame in progress: its `t`
/// lines and draw counters ([`Gfx::gate_targets_leave`]).
#[derive(Debug, Default)]
struct HashRec {
    lines: Vec<String>,
    draws: u32,
    since_rt: u32,
    dumps: u32,
}

/// A view: its class, resource and description words.
#[derive(Debug, Clone)]
struct View {
    resource: u32,
    desc: Vec<u8>,
    /// A render target view (the mods' overlay draws on the back buffer's).
    rtv: bool,
}

/// What is bound on the immediate context (as the hook's layer keeps
/// it, `ffx-hook` `gfx::Bound`).
#[derive(Debug, Clone)]
struct Bound {
    vs: u32,
    ps: u32,
    gs: u32,
    layout: u32,
    topology: u32,
    vertex: [(u32, u32, u32); 32],
    index: (u32, u32, u32),
    vs_cb: [(u32, u32, u32); 14],
    ps_cb: [(u32, u32, u32); 14],
    vs_srv: [u32; 128],
    ps_srv: [u32; 128],
    vs_sampler: [u32; 16],
    ps_sampler: [u32; 16],
    rtv: [u32; 8],
    dsv: u32,
    blend: u32,
    blend_factor: [f32; 4],
    sample_mask: u32,
    depth: u32,
    stencil_ref: u32,
    raster: u32,
    viewport: [f32; 6],
    scissor: [i32; 4],
}

impl Default for Bound {
    fn default() -> Self {
        Self {
            vs: 0,
            ps: 0,
            gs: 0,
            layout: 0,
            topology: 0,
            vertex: [(0, 0, 0); 32],
            index: (0, 0, 0),
            vs_cb: [(0, 0, 0); 14],
            ps_cb: [(0, 0, 0); 14],
            vs_srv: [0; 128],
            ps_srv: [0; 128],
            vs_sampler: [0; 16],
            ps_sampler: [0; 16],
            rtv: [0; 8],
            dsv: 0,
            blend: 0,
            blend_factor: [1.0; 4],
            sample_mask: u32::MAX,
            depth: 0,
            stencil_ref: 0,
            raster: 0,
            viewport: [0.0; 6],
            scissor: [0; 4],
        }
    }
}

/// An open `Map`.
#[derive(Debug, Clone, Copy)]
struct Mapping {
    kind: u32,
    /// A buffer's `WRITE_DISCARD` map whose writes the arena watches
    /// ([`crate::arena::Arena::watch`]).
    watched: bool,
}

/// `D3D11_MAP_WRITE_DISCARD`.
const MAP_WRITE_DISCARD: u32 = 4;

/// Queries presentation availability.
const DXGI_PRESENT_TEST: u32 = 1;

/// Counts write-eligible commands targeting the swap-chain back buffer.
///
/// The first present after arming is a baseline boundary: writes before it
/// may belong to a partial frame and are discarded. Later writes count only
/// when their interval reaches present; stopping drops the incomplete
/// interval. This observes commands, not changed pixels or scanout.
#[derive(Debug, Default)]
struct FreshWrites {
    active: bool,
    first_present: Option<Instant>,
    elapsed: Duration,
    pending_commands: u64,
    write_commands: u64,
    measured_presents: u64,
    fresh_presents: u64,
}

/// A completed write-eligibility window from fresh start|stop.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FreshReport {
    /// Complete presents measured after the baseline boundary.
    pub(crate) measured_presents: u64,
    /// Measured presents with at least one write-eligible command.
    pub(crate) fresh_presents: u64,
    /// Write-eligible commands in complete measured intervals.
    pub(crate) write_commands: u64,
    /// Time between the baseline present and the last complete interval.
    pub(crate) elapsed: Duration,
}

impl FreshWrites {
    fn start(&mut self) -> bool {
        if self.active {
            return false;
        }
        *self = Self {
            active: true,
            ..Self::default()
        };
        true
    }
    fn write(&mut self) {
        if self.active {
            self.pending_commands = self.pending_commands.saturating_add(1);
        }
    }
    fn present(&mut self, now: Instant) {
        if !self.active {
            return;
        }
        if let Some(start) = self.first_present {
            self.elapsed = now.saturating_duration_since(start);
            self.measured_presents = self.measured_presents.saturating_add(1);
            self.write_commands = self.write_commands.saturating_add(self.pending_commands);
            if self.pending_commands > 0 {
                self.fresh_presents = self.fresh_presents.saturating_add(1);
            }
        } else {
            self.first_present = Some(now);
        }
        self.pending_commands = 0;
    }
    fn stop(&mut self) -> Option<FreshReport> {
        if !self.active {
            return None;
        }
        let report = FreshReport {
            measured_presents: self.measured_presents,
            fresh_presents: self.fresh_presents,
            write_commands: self.write_commands,
            elapsed: self.elapsed,
        };
        *self = Self::default();
        Some(report)
    }
}

/// Discarding maps of buffers upload only the pages written
/// ([`Op::Unmapped`]) unless `FFX_HOST_UNMAP_ALL=1`.
fn watch_discards() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("FFX_HOST_UNMAP_ALL").map_or(true, |v| v != "1"))
}

/// An immediate-context method, as [`Gfx::context_call`] runs it: the
/// stage (`b'v'`, `b'p'`, ...) for the per-stage setters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctx {
    InputLayout,
    VertexBuffers,
    IndexBuffer,
    Topology,
    Shader(u8),
    /// The stage, and whether the method takes the ranges (`...1`).
    ConstantBuffers(u8, bool),
    ShaderResources(u8),
    Samplers(u8),
    Targets,
    Blend,
    Depth,
    Raster,
    Viewports,
    Scissors,
    Draw(ffx_gfx::DrawKind),
    ClearTarget,
    ClearDepth,
    CopyResource,
    CopyRegion,
    Update,
    Map,
    Unmap,
    Begin,
    End,
    GetData,
    GenerateMips,
    Resolve,
    ClearState,
    Flush,
    GetTargets,
    /// Answers 0.
    Zero,
    /// Does nothing.
    Nothing,
    /// Not handled: listed.
    Unhandled,
}

impl Ctx {
    /// The method `name` of `ID3D11DeviceContext` (or `...1`).
    fn of(name: &str) -> Self {
        use ffx_gfx::DrawKind as K;
        let stage = name.as_bytes().first().map_or(0, u8::to_ascii_lowercase);
        match name {
            "IASetInputLayout" => Self::InputLayout,
            "IASetVertexBuffers" => Self::VertexBuffers,
            "IASetIndexBuffer" => Self::IndexBuffer,
            "IASetPrimitiveTopology" => Self::Topology,
            "VSSetShader" | "PSSetShader" | "GSSetShader" | "HSSetShader" | "DSSetShader"
            | "CSSetShader" => Self::Shader(stage),
            "VSSetConstantBuffers"
            | "PSSetConstantBuffers"
            | "GSSetConstantBuffers"
            | "HSSetConstantBuffers"
            | "DSSetConstantBuffers"
            | "CSSetConstantBuffers"
            | "VSSetConstantBuffers1"
            | "PSSetConstantBuffers1"
            | "GSSetConstantBuffers1"
            | "HSSetConstantBuffers1"
            | "DSSetConstantBuffers1"
            | "CSSetConstantBuffers1" => Self::ConstantBuffers(stage, name.ends_with('1')),
            "VSSetShaderResources"
            | "PSSetShaderResources"
            | "GSSetShaderResources"
            | "HSSetShaderResources"
            | "DSSetShaderResources"
            | "CSSetShaderResources" => Self::ShaderResources(stage),
            "VSSetSamplers" | "PSSetSamplers" | "GSSetSamplers" | "HSSetSamplers"
            | "DSSetSamplers" | "CSSetSamplers" => Self::Samplers(stage),
            "OMSetRenderTargets" | "OMSetRenderTargetsAndUnorderedAccessViews" => Self::Targets,
            "OMSetBlendState" => Self::Blend,
            "OMSetDepthStencilState" => Self::Depth,
            "RSSetState" => Self::Raster,
            "RSSetViewports" => Self::Viewports,
            "RSSetScissorRects" => Self::Scissors,
            "Draw" => Self::Draw(K::Plain),
            "DrawIndexed" => Self::Draw(K::Indexed),
            "DrawInstanced" => Self::Draw(K::Instanced),
            "DrawIndexedInstanced" => Self::Draw(K::IndexedInstanced),
            "ClearRenderTargetView" => Self::ClearTarget,
            "ClearDepthStencilView" => Self::ClearDepth,
            "CopyResource" => Self::CopyResource,
            "CopySubresourceRegion" | "CopySubresourceRegion1" => Self::CopyRegion,
            "UpdateSubresource" | "UpdateSubresource1" => Self::Update,
            "Map" => Self::Map,
            "Unmap" => Self::Unmap,
            "Begin" => Self::Begin,
            "End" => Self::End,
            "GetData" => Self::GetData,
            "GenerateMips" => Self::GenerateMips,
            "ResolveSubresource" => Self::Resolve,
            "ClearState" => Self::ClearState,
            "Flush" => Self::Flush,
            "OMGetRenderTargets" => Self::GetTargets,
            "GetType" | "GetContextFlags" | "GetResourceMinLOD" => Self::Zero,
            "SetPredication"
            | "SetResourceMinLOD"
            | "DiscardResource"
            | "DiscardView"
            | "SOSetTargets"
            | "Dispatch"
            | "DispatchIndirect"
            | "CSSetUnorderedAccessViews" => Self::Nothing,
            _ => Self::Unhandled,
        }
    }
}

/// How [`method`] runs a vtable slot: found once per slot ([`routes`]), so
/// a call compares no names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// `IDirectInput8A::EnumDevices`: outside the layer's lock.
    EnumDevices,
    /// `IDirectInputDevice8A::EnumObjects`: outside the lock too.
    EnumObjects,
    AddRef,
    Release,
    /// An immediate-context method.
    Context(Ctx),
    /// By the interface's and the method's names ([`Gfx::call`]): the
    /// creations, DXGI, `DirectInput`, `Present`.
    Named,
}

impl Route {
    /// As [`Gfx::call`]'s arms come: `IUnknown`'s, then the context's (no
    /// arm before them takes a context method: the one that matches any
    /// interface is `GetDesc`, which the context has none of).
    fn of(iface: &str, name: &str) -> Self {
        match (iface, name) {
            ("IDirectInput8A", "EnumDevices") => Self::EnumDevices,
            ("IDirectInputDevice8A", "EnumObjects") => Self::EnumObjects,
            ("IUnknown", "AddRef") => Self::AddRef,
            ("IUnknown", "Release") => Self::Release,
            ("ID3D11DeviceContext" | "ID3D11DeviceContext1", m) if m != "GetDesc" => {
                Self::Context(Ctx::of(m))
            }
            _ => Self::Named,
        }
    }
}

/// A vtable slot that [`direct`] serves: the methods that take the layer's
/// lock and nothing else of the executor (an immediate-context method,
/// `AddRef`, `Release`).
#[derive(Clone, Copy)]
struct Direct {
    route: Route,
    /// Its `Interface::Method` ([`Routes::names`]).
    counter: u16,
    class: u16,
    name: &'static str,
    returns: Returns,
}

/// Every vtable slot's route and counter.
struct Routes {
    /// Each class's first slot in `slots`.
    base: Vec<usize>,
    /// Per slot: the route, and its `Interface::Method` in `names`.
    slots: Vec<(Route, u16)>,
    /// Per slot: what [`direct`] needs of it, for the routes it serves.
    direct: Vec<Option<Direct>>,
    /// Every `Interface::Method`, sorted (a name many classes share is
    /// here once: `IUnknown::AddRef`).
    names: Vec<String>,
}

fn routes() -> &'static Routes {
    static ROUTES: std::sync::OnceLock<Routes> = std::sync::OnceLock::new();
    ROUTES.get_or_init(|| {
        let mut names: Vec<String> = CLASSES
            .iter()
            .flat_map(|c| c.2.iter().map(|m| format!("{}::{}", m.0, m.1)))
            .collect();
        names.sort();
        names.dedup();
        let mut base = Vec::with_capacity(CLASSES.len());
        let mut slots = Vec::new();
        let mut direct = Vec::new();
        for (class, c) in CLASSES.iter().enumerate() {
            base.push(slots.len());
            for m in c.2 {
                let name = format!("{}::{}", m.0, m.1);
                let i = u16::try_from(names.binary_search(&name).unwrap_or(0)).unwrap_or(0);
                let route = Route::of(m.0, m.1);
                slots.push((route, i));
                direct.push(match route {
                    Route::AddRef | Route::Release | Route::Context(_) => Some(Direct {
                        route,
                        counter: i,
                        class: u16::try_from(class).unwrap_or(0),
                        name: m.1,
                        returns: m.3,
                    }),
                    _ => None,
                });
            }
        }
        Routes {
            base,
            slots,
            direct,
            names,
        }
    })
}

/// Calls per method (`Interface::Method`): `counts["IDXGISwapChain::Present"]`.
#[derive(Debug, Clone)]
pub struct Counts(Vec<u64>);

impl Counts {
    fn new() -> Self {
        Self(vec![0; routes().names.len()])
    }

    /// The methods called so far with their counts, by name.
    #[must_use]
    pub fn by_name(&self) -> BTreeMap<String, u64> {
        routes()
            .names
            .iter()
            .zip(&self.0)
            .filter(|(_, n)| **n > 0)
            .map(|(m, n)| (m.clone(), *n))
            .collect()
    }
}

impl std::ops::Index<&str> for Counts {
    type Output = u64;

    /// The calls of `Interface::Method` (0 for one never called).
    ///
    /// # Panics
    /// When no interface has the method.
    fn index(&self, name: &str) -> &u64 {
        let i = routes()
            .names
            .binary_search_by(|n| n.as_str().cmp(name))
            .unwrap_or_else(|_| panic!("no method {name}"));
        &self.0[i]
    }
}

/// Up to `N` words of the game's (a setter's array), without the heap.
struct Words<const N: usize> {
    w: [u32; N],
    n: usize,
}

impl<const N: usize> Words<N> {
    /// Reads `n` words from `at` (none when `at` is 0), `N` at most.
    fn read(mem: &impl ffx_bridge::Mem, at: u32, n: u32) -> Self {
        let mut w = [0u32; N];
        let n = if at == 0 { 0 } else { (n as usize).min(N) };
        for (i, x) in w[..n].iter_mut().enumerate() {
            *x = mem.read(at + 4 * i as u32);
        }
        Self { w, n }
    }
}

impl<const N: usize> std::ops::Deref for Words<N> {
    type Target = [u32];

    fn deref(&self) -> &[u32] {
        &self.w[..self.n]
    }
}

/// The layer: the objects, the bound state, the stream and the log.
pub struct Gfx {
    com: Com,
    backend: Box<dyn Backend>,
    config: Config,
    /// The device.
    pub device: u32,
    /// The immediate context.
    pub context: u32,
    /// The swap chain.
    pub swap_chain: u32,
    back_buffer: u32,
    factory: u32,
    adapter: u32,
    output: u32,
    dxgi_device: u32,
    desc: SwapChainDesc,
    fixed_start_size: Option<(u32, u32)>,
    flags: u32,
    resources: HashMap<u32, Resource>,
    views: HashMap<u32, View>,
    /// Shaders, layouts, states, queries: their description bytes.
    descs: HashMap<u32, Vec<u8>>,
    maps: HashMap<(u32, u32), Mapping>,
    /// Resources released to no reference whose arena copy is still to be
    /// given back, and the `Present` count then ([`Gfx::free_released`]).
    released: Vec<(u32, u32)>,
    /// Every object released to no reference, oldest first, with the
    /// `Present` count then: [`Gfx::forget_released`] drops them from the
    /// tables once they are old enough (only when nothing keeps a recording
    /// or a gate store, see [`Gfx::forgets`]).
    forgettable: std::collections::VecDeque<(u32, u32)>,
    /// How many objects [`Gfx::forget_released`] has dropped so far.
    forgotten: u64,
    /// `Release` and `AddRef` calls on an object the layer does not know
    /// (forgotten, or never made): a game that releases an object twice or
    /// keeps a pointer past its last `Release` shows here.
    stale: u64,
    bound: Bound,
    cmds: Vec<Cmd>,
    /// `Present` calls so far.
    pub presents: u32,
    /// The opt-in host diagnostic for back-buffer write eligibility.
    fresh: FreshWrites,
    stream: Vec<u8>,
    log: Vec<String>,
    /// Calls per method (`Interface::Method`).
    pub counts: Counts,
    /// Methods the layer doesn't handle, as first called.
    pub unhandled: BTreeSet<String>,
    /// Draws, clears and copies per frame, the frame being made last.
    pub frame_sizes: Vec<(u32, u32, u32)>,
    /// The objects of Iggy's composite ([`Gfx::composite`]).
    composite: composite::Objects,
    /// The objects of the mods' overlay ([`overlay`]).
    overlay: overlay::Objects,
    /// The world/UI split for VR ([`split`]).
    split: split::Split,
    /// What gate captures need ([`Config::gate`]).
    gate: Option<gate::Store>,
    /// This frame's `CopyTexture`s that came from region copies and
    /// resolves (indices into `cmds`): the hook's capture records only
    /// `CopyResource`, so gate captures leave these out.
    region_copies: Vec<usize>,
    /// A hash-mode gate capture's notes on this frame (reset at each
    /// `Present`).
    hash: HashRec,
    /// `FFX_HOST_GFX_SHOTS`: the folder and every how many `Present`s
    /// ([`trace`]).
    shots: Option<(std::path::PathBuf, u32)>,
    /// `FFX_HOST_GFX_FRAMEHASH`: a line per `Present` ([`trace`]).
    frame_hash: Option<trace::FrameHash>,
}

impl std::fmt::Debug for Gfx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gfx")
            .field("backend", &self.backend.name())
            .field("presents", &self.presents)
            .finish_non_exhaustive()
    }
}

/// Reads `n` words from `at` (none when `at` is 0).
fn words(mem: &impl ffx_bridge::Mem, at: u32, n: u32) -> Vec<u32> {
    if at == 0 {
        return Vec::new();
    }
    (0..n.min(4096)).map(|i| mem.read(at + 4 * i)).collect()
}

/// Reads `n` bytes from `at`.
fn bytes(mem: &impl ffx_bridge::Mem, at: u32, n: u32) -> Vec<u8> {
    let mut v = vec![0u8; n as usize];
    if at != 0 {
        mem.read_bytes(at, &mut v);
    }
    v
}

/// `n` bytes of the game's memory at `at` for a reader that only looks:
/// borrowed in place when mapped and clear of `avoid` (the range the
/// caller writes meanwhile), else [`bytes`] in `spare` (zeros for no or an
/// unmapped source).
fn source<'a>(
    mem: crate::arena::ArenaRef<'a>,
    at: u32,
    n: u32,
    avoid: (u32, u32),
    spare: &'a mut Vec<u8>,
) -> &'a [u8] {
    let (lo, len) = avoid;
    let clear = len == 0 || at.saturating_add(n) <= lo || at >= lo.saturating_add(len);
    if at != 0
        && n != 0
        && clear
        && let Some(s) = mem.0.slice(at, n)
    {
        return s;
    }
    *spare = bytes(&mem, at, n);
    spare
}

/// A NUL-terminated string.
fn c_string(mem: &impl ffx_bridge::Mem, at: u32) -> String {
    let mut s = Vec::new();
    if at == 0 {
        return String::new();
    }
    for i in 0..256 {
        let b: u8 = mem.read(at + i);
        if b == 0 {
            break;
        }
        s.push(b);
    }
    String::from_utf8_lossy(&s).into_owned()
}

/// A `D3D11_BOX` (6 words) or none.
fn read_box(mem: &impl ffx_bridge::Mem, at: u32) -> Option<[u32; 6]> {
    (at != 0).then(|| mem.read(at))
}

/// Bytes per block and the block's width (1, or 4 for block-compressed
/// formats) of a DXGI format.
#[must_use]
pub fn format_block(format: u32) -> (u32, u32) {
    match format {
        1..=4 => (16, 1),
        5..=8 => (12, 1),
        9..=22 => (8, 1),
        23..=47 | 67..=69 | 87..=93 => (4, 1),
        48..=59 | 85 | 86 | 115 => (2, 1),
        60..=65 => (1, 1),
        70..=72 | 79..=81 => (8, 4),
        73..=78 | 82..=84 | 94..=99 => (16, 4),
        _ => (4, 1),
    }
}

/// Each subresource of a texture (`dims`, its description words): row
/// pitch, rows of blocks, depth, in D3D11's order (mip fastest, then
/// array slice).
fn texture_subs(dims: u8, d: &[u32]) -> Vec<(u32, u32, u32)> {
    let (w, h, depth, mips, array, format) = match dims {
        1 => (d[0], 1, 1, d[1], d[2], d[3]),
        2 => (d[0], d[1], 1, d[2], d[3], d[4]),
        _ => (d[0], d[1], d[2], d[3], 1, d[4]),
    };
    let full = 32 - w.max(h).max(depth).max(1).leading_zeros();
    let mips = if mips == 0 { full } else { mips.min(full) };
    let (block, bw) = format_block(format);
    let mut out = Vec::new();
    for _ in 0..array.max(1) {
        for m in 0..mips {
            let mw = (w >> m).max(1);
            let mh = (h >> m).max(1);
            let md = (depth >> m).max(1);
            let row = mw.div_ceil(bw) * block;
            let rows = mh.div_ceil(bw);
            out.push((row, rows, md));
        }
    }
    out
}

/// How often the game read an immutable buffer kept without an arena
/// copy (`Map`, `CopyResource` from it): the harness's `heap` (`uncopied`).
static UNCOPIED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A buffer's description and its bytes now (its arena copy).
fn buffer_now(
    mem: &impl ffx_bridge::Mem,
    resources: &HashMap<u32, Resource>,
    id: u32,
) -> Option<(ffx_gfx::BufferDesc, Vec<u8>)> {
    let r = resources.get(&id).filter(|r| r.dims == 0)?;
    let desc: ffx_gfx::BufferDesc = r.desc.get(..6)?.try_into().ok()?;
    Some((desc, bytes(mem, r.copy, r.size)))
}

/// The dynamic vertex and index buffers' bytes now (`D3D11_USAGE_DYNAMIC`,
/// not constant buffers). `seen`: they become what the stream last saw
/// of them, so the capture's `UpdateBuffer`s start from them (without the
/// recording, which keeps its own).
fn rings(
    mem: &impl ffx_bridge::Mem,
    resources: &mut HashMap<u32, Resource>,
    seen: bool,
) -> Vec<(u32, Vec<u8>)> {
    resources
        .iter_mut()
        .filter(|(_, r)| r.is_dynamic())
        .map(|(&id, r)| {
            let now = bytes(mem, r.copy, r.size);
            if seen {
                r.seen.clone_from(&now);
            }
            (id, now)
        })
        .collect()
}

/// `g_Camera`: the active camera channel; its look-at point and eye.
const G_CAMERA: u32 = 0x0231_1430;
const CAMERA_LOOK_AT: u32 = 0x50;
const CAMERA_EYE: u32 = 0x61c + 0x50;

/// What the game shows, as the hook's `world::msg`: the scene (the last
/// `.ebp` the game opened, `crate::harness::scene`) and the camera
/// channel's eye and look-at point in the renderer's space (x and y
/// negated).
fn world(e: &Exec) -> Msg {
    let mem = e.mem();
    let arena = e.shared().arena();
    let read3 = |at: u32| -> Option<[f32; 3]> {
        if !arena.is_mapped(at, 12) {
            return None;
        }
        let v = [0, 4, 8].map(|o| mem.read::<f32>(at + o));
        v.iter()
            .all(|x| x.is_finite() && x.abs() < 1e7)
            .then_some([-v[0], -v[1], v[2]])
    };
    let camera = arena
        .is_mapped(G_CAMERA, 4)
        .then(|| mem.read::<u32>(G_CAMERA))
        .filter(|&c| c != 0)
        .and_then(|c| Some((read3(c + CAMERA_EYE)?, read3(c + CAMERA_LOOK_AT)?)));
    Msg::World {
        scene: crate::harness::scene(),
        camera,
    }
}

/// One argument word as a float.
fn f(w: u32) -> f32 {
    f32::from_bits(w)
}

impl Gfx {
    /// The render modes for the decorated fixed client. The starting size
    /// stays available even after switching away from a custom resolution.
    fn fixed_display_sizes(&self) -> Option<Vec<(u32, u32)>> {
        let initial = self.fixed_start_size?;
        if !crate::window::decorated_fixed_client(self.desc.window()) {
            return None;
        }
        let mut sizes = vec![(1280, 720), (1920, 1080), (2560, 1440), (3840, 2160)];
        if !sizes.contains(&initial) {
            sizes.push(initial);
        }
        Some(sizes)
    }

    /// The layer over a new device and swap chain: makes the objects, asks
    /// the back end for its device.
    ///
    /// # Errors
    /// When the COM stub region can't be mapped.
    pub fn new(e: &Exec, config: Config, desc: SwapChainDesc, flags: u32) -> crate::Result<Self> {
        // from here on a mod's request for VR comes too late
        crate::xr::device_made();
        // the wgpu back end's window: the game's own while its client size
        // is fixed (the picture keeps that size, `present_viewport`)
        let wgpu_window = || {
            let platform = crate::platform::get();
            if crate::window::fixed_client_size(desc.window()).is_some() {
                platform.gfx_window_for(desc.window())
            } else {
                platform.gfx_window()
            }
        };
        let mut backend: Box<dyn Backend> = match config.backend {
            Choice::Null => Box::new(Null::default()),
            // VR runs on the wgpu back end's Vulkan (crate::xr): on Windows,
            // a run that asked for it gets that instead of the D3D11 device
            Choice::Default
                if cfg!(all(windows, feature = "xr")) && crate::xr::requested().is_some() =>
            {
                wgpu_backend(wgpu_window())
            }
            Choice::Default => crate::platform::get().graphics(),
            Choice::Wgpu => wgpu_backend(wgpu_window()),
        };
        backend.attach_run(e.shared());
        // the back end on its own thread, where that is wanted
        let backend = on_worker_if_wanted(backend, &config, e.shared());
        // `FFX_HOST_GFX_TRACE`: every back-end call on file too ([`trace`])
        let backend = match std::env::var_os("FFX_HOST_GFX_TRACE").filter(|v| !v.is_empty()) {
            Some(path) => match trace::Tee::create(std::path::Path::new(&path)) {
                Ok(out) => Box::new(trace::Tee::wrap(backend, out)),
                Err(e) => {
                    crate::log::note(&format!("gfx trace {}: {e}", path.display()));
                    backend
                }
            },
            None => backend,
        };
        // VR runs on the wgpu back end's Vulkan only (crate::xr)
        if backend.name() != "wgpu" && crate::xr::status() == crate::xr::Status::Requested {
            crate::xr::set_status(
                crate::xr::Status::Unavailable,
                &format!(
                    "VR needs the wgpu back end (FFX_HOST_GFX=wgpu), not {}",
                    backend.name()
                ),
            );
        }
        let mut com = Com::new(e, method)?;
        let device = com.create(e, class::DEVICE);
        let context = com.create(e, class::CONTEXT);
        let swap_chain = com.create(e, class::SWAP_CHAIN);
        let back_buffer = com.create(e, class::TEXTURE2D);
        let gate = config.gate.then(gate::Store::default);
        let mut g = Self {
            com,
            backend,
            config,
            device,
            context,
            swap_chain,
            back_buffer,
            factory: 0,
            adapter: 0,
            output: 0,
            dxgi_device: 0,
            desc,
            fixed_start_size: crate::window::fixed_client_size(desc.window()),
            flags,
            resources: HashMap::new(),
            views: HashMap::new(),
            descs: HashMap::new(),
            maps: HashMap::new(),
            released: Vec::new(),
            forgettable: std::collections::VecDeque::new(),
            forgotten: 0,
            stale: 0,
            bound: Bound::default(),
            cmds: Vec::new(),
            presents: 0,
            fresh: FreshWrites::default(),
            stream: Vec::new(),
            log: Vec::new(),
            counts: Counts::new(),
            unhandled: BTreeSet::new(),
            frame_sizes: vec![(0, 0, 0)],
            composite: composite::Objects::default(),
            overlay: overlay::Objects::default(),
            split: split::Split::default(),
            gate,
            region_copies: Vec::new(),
            hash: HashRec::default(),
            shots: trace::shots_from_env(),
            frame_hash: trace::FrameHash::from_env(),
        };
        let bb = desc.back_buffer();
        g.resources.insert(
            back_buffer,
            Resource {
                dims: 2,
                desc: bb.to_vec(),
                subs: Vec::new(),
                copy: 0,
                size: 0,
                seen: Vec::new(),
            },
        );
        Ok(g)
    }

    /// The back end's name.
    #[must_use]
    pub fn backend_name(&self) -> &'static str {
        self.backend.name()
    }

    /// The recorded stream (`capture.ffxgfx`): every object message, then
    /// a frame per `Present`, and the frame in progress.
    #[must_use]
    pub fn stream(&self) -> Vec<u8> {
        let mut out = self.stream.clone();
        if !self.cmds.is_empty() {
            Msg::Frame(self.frame()).write(&mut out);
        }
        out
    }

    /// The back buffer as BGRA rows (`None` on the null device): the
    /// harness's screenshots between two `Present`s (`crate::harness`).
    pub fn back_buffer_image(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        // VR's split: what the window will show (`split`)
        self.split_window_image()
    }

    /// The text log: one line per call (the first [`LOG_LINES`]).
    #[must_use]
    pub fn log(&self) -> &[String] {
        &self.log
    }

    /// Live objects per interface.
    #[must_use]
    pub fn census(&self) -> Vec<(&'static str, usize)> {
        self.com.census()
    }

    fn frame(&self) -> ffx_gfx::Frame {
        ffx_gfx::Frame {
            number: self.presents,
            width: self.desc.width(),
            height: self.desc.height(),
            cmds: self.cmds.clone(),
        }
    }

    fn emit(&mut self, m: &Msg) {
        if let Some(g) = self.gate.as_mut() {
            g.object(m, |d| texture_subs(2, d));
        }
        if !self.config.no_record {
            m.write(&mut self.stream);
        }
    }

    /// Whether the layer keeps its recording ([`Config::no_record`]).
    #[must_use]
    pub fn records(&self) -> bool {
        !self.config.no_record
    }

    /// What the layer holds, for statistics (the harness's `heap`): its
    /// tables' sizes, the COM objects ever made and those still
    /// referenced, and the arena copies (count and bytes) of resources
    /// still referenced (`copies`) and released (`dead`), of both the
    /// immutable buffers' (`imm`), how often the game read an immutable
    /// buffer kept without one (`uncopied`), and the released resources
    /// whose copy waits to be given back (`waiting`).
    #[must_use]
    pub fn held(&self) -> String {
        let (objects, live) = self.com.counts();
        // (count, bytes) of copies: live, dead, immutable buffers'
        let mut c = [(0u32, 0u64); 3];
        let mut seen = 0usize;
        for (id, r) in &self.resources {
            seen += r.seen.len();
            if r.copy == 0 {
                continue;
            }
            let dead = self.com.get(*id).is_some_and(|o| o.refs == 0);
            let immutable = r.dims == 0 && r.desc.get(1) == Some(&1);
            for (i, on) in [!dead, dead, immutable].into_iter().enumerate() {
                if on {
                    c[i].0 += 1;
                    c[i].1 += u64::from(r.size.max(16));
                }
            }
        }
        format!(
            "resources {} views {} descs {} objects {objects} live {live} copies {} copy_bytes {} \
             dead {} dead_bytes {} imm {} imm_bytes {} seen_bytes {seen} uncopied {} waiting {} \
             forgetting {} forgotten {} stale {}",
            self.resources.len(),
            self.views.len(),
            self.descs.len(),
            c[0].0,
            c[0].1,
            c[1].0,
            c[1].1,
            c[2].0,
            c[2].1,
            UNCOPIED.load(std::sync::atomic::Ordering::Relaxed),
            self.released.len(),
            self.forgettable.len(),
            self.forgotten,
            self.stale,
        )
    }

    /// Hands `h` out through `out` with a reference (`GetDevice`,
    /// `GetImmediateContext`, ...).
    fn hand_out(&mut self, e: &Exec, h: u32, out: u32) -> u32 {
        if out == 0 {
            return E_POINTER;
        }
        if h != 0 {
            self.com.add_ref(h);
        }
        e.mem().write(out, h);
        if h == 0 { E_NOINTERFACE } else { S_OK }
    }

    fn factory(&mut self, e: &Exec) -> u32 {
        if self.factory == 0 {
            self.factory = self.com.create(e, class::FACTORY);
        }
        self.factory
    }

    fn adapter(&mut self, e: &Exec) -> u32 {
        if self.adapter == 0 {
            self.adapter = self.com.create(e, class::ADAPTER);
        }
        self.adapter
    }

    fn output(&mut self, e: &Exec) -> u32 {
        if self.output == 0 {
            self.output = self.com.create(e, class::OUTPUT);
        }
        self.output
    }

    fn dxgi_device(&mut self, e: &Exec) -> u32 {
        if self.dxgi_device == 0 {
            self.dxgi_device = self.com.create(e, class::DXGI_DEVICE);
        }
        self.dxgi_device
    }

    /// `QueryInterface(this, riid, ppv)`.
    fn query_interface(&mut self, e: &Exec, this: u32, class: usize, riid: u32, out: u32) -> u32 {
        let mem = e.mem();
        let iid = com::read_guid(&mem, riid);
        let name = com::iid_name(iid);
        let target = match name {
            Some(n) if com::implements(class, n) => this,
            Some("IDXGIDevice" | "IDXGIDevice1") if class == class::DEVICE => self.dxgi_device(e),
            Some("ID3D11Device" | "ID3D11Device1") if class == class::DXGI_DEVICE => self.device,
            _ => 0,
        };
        self.note(&format!(
            "  QueryInterface {} -> {}",
            name.map_or_else(|| com::iid_text(iid), str::to_string),
            if target == 0 { "E_NOINTERFACE" } else { "S_OK" }
        ));
        if out == 0 {
            return E_POINTER;
        }
        if target == 0 {
            e.mem().write(out, 0u32);
            return E_NOINTERFACE;
        }
        self.hand_out(e, target, out)
    }

    fn note(&mut self, line: &str) {
        if self.log.len() < LOG_LINES {
            self.log.push(line.to_string());
        }
    }

    /// Makes object `class` for a `Create*` call: the back end's
    /// `HRESULT`, the handle through `out`.
    fn make(&mut self, e: &Exec, class: usize, what: &Create<'_>, out: u32) -> (u32, u32) {
        if out == 0 {
            // a validation call (D3D11 returns S_FALSE without creating)
            return (S_FALSE, 0);
        }
        let h = self.com.create(e, class);
        if h == 0 {
            return (E_OUTOFMEMORY, 0);
        }
        crate::perf::sync_call("create");
        let hr = self.backend.create(h, what);
        if hr >> 31 != 0 {
            e.mem().write(out, 0u32);
            return (hr, 0);
        }
        e.mem().write(out, h);
        (S_OK, h)
    }

    /// Takes back the object [`Gfx::make`] made at `h` when the heap has no
    /// room for its copy: `E_OUTOFMEMORY`, no object through `out`.
    fn unmake(&mut self, e: &Exec, h: u32, out: u32) -> u32 {
        self.backend.release(h);
        self.com.release(h);
        e.mem().write(out, 0u32);
        E_OUTOFMEMORY
    }

    /// `CreateBuffer(this, desc, init, out)`.
    fn create_buffer(&mut self, e: &Exec, a: &[u32]) -> u32 {
        let mem = e.mem();
        if a[1] == 0 {
            return E_INVALIDARG;
        }
        let desc: [u32; 6] = mem.read(a[1]);
        let init = (a[2] != 0).then(|| bytes(&mem, mem.read(a[2]), desc[0]));
        let what = Create::Buffer {
            desc,
            init: init.as_deref(),
        };
        let (hr, h) = self.make(e, class::BUFFER, &what, a[3]);
        if h != 0 {
            // an immutable buffer (`D3D11_USAGE_IMMUTABLE`) can be neither
            // mapped nor updated: its bytes are the back end's, and the
            // layer keeps an arena copy only for the recording or a gate
            // capture's snapshots (w4-heap: nothing gave these copies
            // back, and every map change left its models' in the heap).
            // Its first bytes stay in `seen`: the game maps some of them
            // all the same, and [`Gfx::map`] answers with a copy then
            let keep = desc[1] != 1 || !self.config.no_record || self.gate.is_some();
            let copy = if keep { e.alloc(desc[0].max(16)) } else { 0 };
            if keep && copy == 0 {
                // the heap is full: no buffer
                return self.unmake(e, h, a[3]);
            }
            if let Some(b) = init.as_ref().filter(|_| keep) {
                e.mem().write_bytes(copy, b);
            }
            let cb = desc[2] & 0x4 != 0;
            self.resources.insert(
                h,
                Resource {
                    dims: 0,
                    desc: desc.to_vec(),
                    subs: vec![(0, desc[0], desc[0], desc[0])],
                    copy,
                    size: desc[0],
                    seen: if cb {
                        Vec::new()
                    } else {
                        init.clone().unwrap_or_default()
                    },
                },
            );
            self.emit(&Msg::Buffer {
                id: h,
                desc,
                data: init.unwrap_or_default(),
            });
        }
        hr
    }

    /// `CreateTexture{1,2,3}D(this, desc, init, out)`.
    fn create_texture(&mut self, e: &Exec, dims: u8, a: &[u32]) -> u32 {
        let mem = e.mem();
        if a[1] == 0 {
            return E_INVALIDARG;
        }
        let n = match dims {
            1 => 9,
            2 => 11,
            _ => 10,
        };
        let desc = words(&mem, a[1], n);
        let layout = texture_subs(dims, &desc);
        let mut init = Vec::new();
        if a[2] != 0 {
            for (i, &(row, rows, depth)) in layout.iter().enumerate() {
                let at = a[2] + 12 * u32::try_from(i).unwrap_or(0);
                let [p, pitch, slice]: [u32; 3] = mem.read(at);
                let pitch = if pitch == 0 { row } else { pitch };
                let slice = if slice == 0 { pitch * rows } else { slice };
                let size = slice * (depth - 1) + pitch * (rows - 1) + row;
                init.push((pitch, slice, bytes(&mem, p, size)));
            }
        }
        let class = match dims {
            1 => class::TEXTURE1D,
            2 => class::TEXTURE2D,
            _ => class::TEXTURE3D,
        };
        let what = Create::Texture {
            dims,
            desc: &desc,
            init: &init,
        };
        let (hr, h) = self.make(e, class, &what, a[3]);
        if h != 0 {
            let mut subs = Vec::new();
            let mut size = 0u32;
            for &(row, rows, depth) in &layout {
                let slice = row * rows;
                subs.push((size, row, slice, slice * depth));
                size = size.saturating_add(slice * depth);
            }
            if dims == 2 {
                self.emit(&Msg::Texture {
                    id: h,
                    desc: desc.clone().try_into().unwrap_or([0; 11]),
                    subresources: init
                        .iter()
                        .map(|(pitch, _, data)| Subresource {
                            row_pitch: *pitch,
                            data: data.clone(),
                        })
                        .collect(),
                });
            }
            let mut r = Resource {
                dims,
                desc,
                subs,
                copy: 0,
                size,
                seen: Vec::new(),
            };
            // the contents only when the CPU can map it
            let usage = match dims {
                1 => 4,
                2 => 7,
                _ => 5,
            };
            if r.desc.get(usage).is_some_and(|&u| u >= 2) {
                r.copy = e.alloc(size.max(16));
                if r.copy == 0 {
                    // the heap is full: no texture
                    return self.unmake(e, h, a[3]);
                }
                let mut mem = e.mem();
                for (i, (pitch, slice, data)) in init.iter().enumerate() {
                    let (off, row, rslice, _) = r.subs[i];
                    copy_rows(
                        &mut mem,
                        r.copy + off,
                        row,
                        rslice,
                        data,
                        *pitch,
                        *slice,
                        layout[i],
                    );
                }
            }
            self.resources.insert(h, r);
        }
        hr
    }

    /// `Create{ShaderResource,RenderTarget,DepthStencil,UnorderedAccess}View(this, resource, desc, out)`.
    fn create_view(&mut self, e: &Exec, class: usize, a: &[u32]) -> u32 {
        let mem = e.mem();
        let n = match class {
            class::RTV => 20,
            _ => 24,
        };
        let desc = (a[2] != 0).then(|| bytes(&mem, a[2], n));
        let what = Create::View {
            class,
            resource: a[1],
            desc: desc.as_deref(),
        };
        let (hr, h) = self.make(e, class, &what, a[3]);
        if h != 0 {
            self.com.add_ref(a[1]);
            let kind = match class {
                class::RTV => Some(ViewKind::RenderTarget),
                class::DSV => Some(ViewKind::DepthStencil),
                class::SRV => Some(ViewKind::ShaderResource),
                _ => None,
            };
            let words_of = desc.as_ref().map(|d| {
                let mut w = [0u32; 6];
                for (i, c) in d.chunks(4).enumerate().take(6) {
                    w[i] = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                }
                w
            });
            if let Some(kind) = kind {
                self.emit(&Msg::View {
                    id: h,
                    kind,
                    resource: a[1],
                    desc: words_of,
                });
            }
            self.views.insert(
                h,
                View {
                    resource: a[1],
                    desc: desc.unwrap_or_default(),
                    rtv: class == class::RTV,
                },
            );
        }
        hr
    }

    /// `Create*Shader(this, code, len, linkage, out)` (and the
    /// stream-output geometry shader: `out` last).
    fn create_shader(&mut self, e: &Exec, stage: u8, a: &[u32], out: u32) -> u32 {
        let mem = e.mem();
        let code = bytes(&mem, a[1], a[2]);
        let class = match stage {
            b'v' => class::VERTEX_SHADER,
            b'p' => class::PIXEL_SHADER,
            b'g' => class::GEOMETRY_SHADER,
            b'h' => class::HULL_SHADER,
            b'd' => class::DOMAIN_SHADER,
            _ => class::COMPUTE_SHADER,
        };
        let what = Create::Shader {
            stage,
            bytecode: &code,
        };
        let (hr, h) = self.make(e, class, &what, out);
        if h != 0 {
            if matches!(stage, b'v' | b'p') {
                self.emit(&Msg::Shader {
                    id: h,
                    kind: stage,
                    bytecode: code.clone(),
                });
            }
            self.descs.insert(h, code);
        }
        hr
    }

    /// `CreateInputLayout(this, elements, n, code, len, out)`.
    fn create_layout(&mut self, e: &Exec, a: &[u32]) -> u32 {
        let mem = e.mem();
        let elements: Vec<Element> = (0..a[2].min(32))
            .map(|i| {
                let w: [u32; 7] = mem.read(a[1] + 28 * i);
                Element {
                    semantic: c_string(&mem, w[0]),
                    index: w[1],
                    format: w[2],
                    slot: w[3],
                    offset: w[4],
                    per_instance: w[5] != 0,
                    step: w[6],
                }
            })
            .collect();
        let code = bytes(&mem, a[3], a[4]);
        let what = Create::Layout {
            elements: &elements,
            bytecode: &code,
        };
        let (hr, h) = self.make(e, class::INPUT_LAYOUT, &what, a[5]);
        if h != 0 {
            self.emit(&Msg::Layout { id: h, elements });
        }
        hr
    }

    /// `Create{Blend,DepthStencil,Rasterizer,Sampler}State(this, desc, out)`.
    fn create_state(&mut self, e: &Exec, kind: StateKind, a: &[u32]) -> u32 {
        let mem = e.mem();
        let (n, class) = match kind {
            StateKind::Blend => (264, class::BLEND),
            StateKind::Depth => (52, class::DEPTH),
            StateKind::Raster => (40, class::RASTER),
            StateKind::Sampler => (52, class::SAMPLER),
        };
        if a[1] == 0 {
            return E_INVALIDARG;
        }
        let desc = bytes(&mem, a[1], n);
        let what = Create::State { kind, desc: &desc };
        let (hr, h) = self.make(e, class, &what, a[2]);
        if h != 0 {
            self.emit(&Msg::State {
                id: h,
                kind,
                desc: desc.clone(),
            });
            if let Some(g) = self.gate.as_mut() {
                g.state_object(h, self.backend.object(h));
            }
            self.descs.insert(h, desc);
        }
        hr
    }

    /// `CreateQuery/CreatePredicate(this, desc, out)`.
    fn create_query(&mut self, e: &Exec, a: &[u32]) -> u32 {
        let mem = e.mem();
        if a[1] == 0 {
            return E_INVALIDARG;
        }
        let d: [u32; 2] = mem.read(a[1]);
        let (hr, h) = self.make(e, class::QUERY, &Create::Query(d), a[2]);
        if h != 0 {
            self.descs
                .insert(h, d.iter().flat_map(|w| w.to_le_bytes()).collect());
        }
        hr
    }

    /// Writes a stored description (`GetDesc(this, out)`).
    fn get_desc(&self, e: &Exec, this: u32, out: u32) {
        if out == 0 {
            return;
        }
        let mut mem = e.mem();
        if let Some(r) = self.resources.get(&this) {
            for (i, w) in r.desc.iter().enumerate() {
                mem.write(out + 4 * u32::try_from(i).unwrap_or(0), *w);
            }
        } else if let Some(v) = self.views.get(&this) {
            mem.write_bytes(out, &v.desc);
        } else if let Some(d) = self.descs.get(&this) {
            mem.write_bytes(out, d);
        }
    }

    /// The window of constant buffer (`buffer`, first, count) a draw sees.
    fn window(&self, e: &Exec, (b, first, num): (u32, u32, u32)) -> Vec<u8> {
        let Some(r) = self.resources.get(&b) else {
            return Vec::new();
        };
        let (start, len) = if num == 0 {
            (0, r.size)
        } else {
            (first * 16, num * 16)
        };
        let mut v = vec![0u8; len as usize];
        if r.copy != 0 && start < r.size {
            let n = len.min(r.size - start);
            e.mem().read_bytes(r.copy + start, &mut v[..n as usize]);
        }
        v
    }

    /// Arms the diagnostic, skipping the next present as a baseline.
    pub(crate) fn fresh_start(&mut self) -> Result<(), &'static str> {
        if self.fresh.start() {
            Ok(())
        } else {
            Err("already running")
        }
    }

    /// Stops the diagnostic and returns only complete measured intervals.
    pub(crate) fn fresh_stop(&mut self) -> Option<FreshReport> {
        self.fresh.stop()
    }

    fn is_back_buffer_rtv(&self, id: u32) -> bool {
        self.views
            .get(&id)
            .is_some_and(|view| view.rtv && view.resource == self.back_buffer)
    }

    fn draw(&mut self, e: &Exec, kind: ffx_gfx::DrawKind, p: [u32; 5]) {
        use ffx_gfx::DrawKind as K;
        // the draw's record (its constant buffers' bytes, its bindings)
        // only for the recording or a gate capture (m5-perf1: copying every
        // bound constant buffer at every draw was a tenth of the headless
        // boot's CPU); the frame's draw count goes on
        if self.config.no_record && self.gate.is_none() {
            if let Some(s) = self.frame_sizes.last_mut() {
                s.0 += 1;
            }
            return;
        }
        let (count, instances, start, base, first) = match kind {
            K::Indexed => (p[0], 1, p[1], p[2], 0),
            K::Plain => (p[0], 1, p[1], 0, 0),
            K::IndexedInstanced => (p[0], p[1], p[2], p[3], p[4]),
            K::Instanced => (p[0], p[1], p[2], 0, p[3]),
        };
        let b = &self.bound;
        let cbs = |list: &[(u32, u32, u32); 14]| -> Vec<(u8, Vec<u8>)> {
            list.iter()
                .enumerate()
                .filter(|(_, c)| c.0 != 0)
                .map(|(i, c)| (u8::try_from(i).unwrap_or(0), self.window(e, *c)))
                .collect()
        };
        let slots = |list: &[u32]| -> Vec<(u8, u32)> {
            list.iter()
                .enumerate()
                .filter(|(_, v)| **v != 0)
                .map(|(i, v)| (u8::try_from(i).unwrap_or(0), *v))
                .collect()
        };
        let d = ffx_gfx::Draw {
            kind,
            count,
            instances,
            start,
            base: i32::from_ne_bytes(base.to_ne_bytes()),
            first_instance: first,
            topology: b.topology,
            layout: b.layout,
            vs: b.vs,
            ps: b.ps,
            vertex: b
                .vertex
                .iter()
                .enumerate()
                .filter(|(_, v)| v.0 != 0)
                .map(|(i, v)| (u8::try_from(i).unwrap_or(0), v.0, v.1, v.2))
                .collect(),
            index: b.index,
            vs_cb: cbs(&b.vs_cb),
            ps_cb: cbs(&b.ps_cb),
            vs_srv: slots(&b.vs_srv),
            ps_srv: slots(&b.ps_srv),
            vs_samplers: slots(&b.vs_sampler),
            ps_samplers: slots(&b.ps_sampler),
            blend: b.blend,
            blend_factor: b.blend_factor,
            sample_mask: b.sample_mask,
            depth: b.depth,
            stencil_ref: b.stencil_ref,
            raster: b.raster,
            viewport: b.viewport,
            scissor: b.scissor,
            rtv: slots(&b.rtv),
            dsv: b.dsv,
        };
        self.cmds.push(Cmd::Draw(Box::new(d)));
        self.hash.draws += 1;
        self.hash.since_rt += 1;
        if let Some(s) = self.frame_sizes.last_mut() {
            s.0 += 1;
        }
    }

    /// The stream's `UpdateBuffer` for a non-constant buffer whose
    /// contents changed: the changed span.
    fn buffer_changed(&mut self, e: &Exec, id: u32) {
        // the recording reads `UpdateBuffer`, and so does a gate capture
        // while it waits for its presents: its frames carry the dynamic
        // buffers' updates over their bytes at the window's start (the
        // draws read the rings' bytes as the game wrote them for the
        // draw; without them, what the rings held at the window's start:
        // m5 gates, 2026-11-15). Otherwise no copy and compare of the
        // whole buffer at every unmap (m5-perf1: 11 % of the headless
        // boot's CPU, and most of its memcpy and memset).
        let capturing = self.gate.as_ref().is_some_and(|g| g.wants().is_some());
        if self.config.no_record && !capturing {
            return;
        }
        let Some(r) = self.resources.get_mut(&id) else {
            return;
        };
        if r.dims != 0 || r.is_constant_buffer() || r.copy == 0 {
            return;
        }
        // without the recording, the dynamic ones only (the gate's rings)
        if self.config.no_record && !r.is_dynamic() {
            return;
        }
        let now = bytes(&e.mem(), r.copy, r.size);
        if r.seen.len() != now.len() {
            r.seen = vec![0; now.len()];
        }
        let first = now.iter().zip(&r.seen).position(|(a, b)| a != b);
        let last = now.iter().zip(&r.seen).rposition(|(a, b)| a != b);
        if let (Some(lo), Some(hi)) = (first, last) {
            let data = now[lo..=hi].to_vec();
            r.seen = now;
            self.cmds.push(Cmd::UpdateBuffer {
                id,
                offset: u32::try_from(lo).unwrap_or(0),
                data,
            });
        }
    }

    /// `Map(this, resource, sub, type, flags, out)`.
    fn map(&mut self, e: &Exec, a: &[u32]) -> u32 {
        let (id, sub, kind, out) = (a[1], a[2], a[3], a[5]);
        let Some(r) = self.resources.get_mut(&id) else {
            return E_INVALIDARG;
        };
        if r.copy == 0 {
            r.copy = e.alloc(r.size.max(16));
            if r.copy == 0 {
                return E_OUTOFMEMORY;
            }
            // an immutable buffer kept without a copy
            // ([`Gfx::create_buffer`]; D3D11 refuses this `Map`, the layer
            // has always answered it): its first bytes, as its copy had
            if r.dims == 0 && r.desc.get(1) == Some(&1) && !r.seen.is_empty() {
                e.mem().write_bytes(r.copy, &r.seen);
                if UNCOPIED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
                    crate::log::note(&format!(
                        "gfx: Map (type {kind}) of immutable buffer {id:#x}, {:x?}",
                        r.desc
                    ));
                }
            }
        }
        let Some(&(off, row, slice, size)) = r.subs.get(sub as usize) else {
            return E_INVALIDARG;
        };
        let (copy, dims) = (r.copy, r.dims);
        // READ, READ_WRITE: what the GPU has
        if kind == 1 || kind == 3 {
            let mut buf = bytes(&e.mem(), copy + off, size);
            crate::perf::sync_call("map_read");
            if self.backend.read(id, sub, row, &mut buf) {
                e.mem().write_bytes(copy + off, &buf);
            }
        }
        if out != 0 {
            let mut mem = e.mem();
            mem.write(out, copy + off);
            mem.write(out + 4, if dims == 0 { size } else { row });
            mem.write(out + 8, if dims == 0 { size } else { slice });
        }
        // a buffer's discarding map: the bytes not written are undefined,
        // so the unmap sends only the pages written from here on
        let watched = kind == MAP_WRITE_DISCARD
            && dims == 0
            && watch_discards()
            && e.arena().watch(copy + off, size);
        self.maps.insert((id, sub), Mapping { kind, watched });
        S_OK
    }

    /// `Unmap(this, resource, sub)`.
    fn unmap(&mut self, e: &Exec, a: &[u32]) {
        let (id, sub) = (a[1], a[2]);
        let Some(m) = self.maps.remove(&(id, sub)) else {
            return;
        };
        if m.kind == 1 {
            return;
        }
        let Some(r) = self.resources.get(&id) else {
            return;
        };
        let Some(&(off, row, slice, size)) = r.subs.get(sub as usize) else {
            return;
        };
        // the bytes where they are (m5-perf1: a copy of the whole
        // subresource at every unmap was most of the layer's time)
        let arena = Arc::clone(e.arena());
        let owned;
        let data = match (r.copy != 0)
            .then(|| arena.slice(r.copy + off, size))
            .flatten()
        {
            Some(d) => d,
            None => {
                owned = bytes(&e.mem(), r.copy + off, size);
                &owned[..]
            }
        };
        if r.dims == 2
            && row != 0
            && let Some(g) = self.gate.as_mut()
        {
            g.texture_rows(id, sub, 0, 0, data, row, row, size / row);
        }
        let spans = if m.watched {
            arena.written(r.copy + off, size)
        } else {
            None
        };
        self.backend
            .op(&Op::Unmapped(id, sub, row, slice, data, spans.as_deref()));
        self.buffer_changed(e, id);
    }

    /// `UpdateSubresource(this, dst, sub, box, data, row, depth)`.
    fn update(&mut self, e: &Exec, a: &[u32]) {
        let mem = e.mem();
        let (id, sub, bx, src, pitch, depth) = (a[1], a[2], read_box(&mem, a[3]), a[4], a[5], a[6]);
        if self.fresh.active && id == self.back_buffer {
            self.fresh.write();
        }
        let Some(r) = self.resources.get(&id) else {
            return;
        };
        if r.dims == 0 {
            // a buffer (most updates): its size and copy are all it needs
            let (size, copy) = (r.size, r.copy);
            let (lo, hi) = bx.map_or((0, size), |b| (b[0], b[3].min(size)));
            let n = hi.saturating_sub(lo);
            let mut spare = Vec::new();
            let data = source(
                mem,
                src,
                n,
                (copy + lo, if copy != 0 { n } else { 0 }),
                &mut spare,
            );
            self.backend
                .op(&Op::Update(id, sub, bx, data, pitch, depth));
            if copy != 0 {
                e.mem().write_bytes(copy + lo, data);
            }
            self.buffer_changed(e, id);
            return;
        }
        let r = r.clone();
        let Some(&(off, row, slice, _)) = r.subs.get(sub as usize) else {
            return;
        };
        let layout = texture_subs(r.dims, &r.desc);
        let (_, rows, d) = layout.get(sub as usize).copied().unwrap_or((row, 1, 1));
        // a box covers part of the subresource: its rows of blocks
        let (block, bw) = format_block(match r.dims {
            1 => r.desc[3],
            _ => r.desc[4],
        });
        let (brow, brows, bd) = bx.map_or((row, rows, d), |b| {
            (
                b[3].saturating_sub(b[0]).div_ceil(bw) * block,
                b[4].saturating_sub(b[1]).div_ceil(bw),
                b[5].saturating_sub(b[2]).max(1),
            )
        });
        let pitch = if pitch == 0 { brow } else { pitch };
        let size = depth * (bd - 1) + pitch * brows.saturating_sub(1) + brow;
        let mut spare = Vec::new();
        let dst = if r.copy != 0 && bx.is_none() {
            (r.copy + off, slice.saturating_mul(d))
        } else {
            (0, 0)
        };
        let data = source(mem, src, size, dst, &mut spare);
        self.backend
            .op(&Op::Update(id, sub, bx, data, pitch, depth));
        if r.copy != 0 && bx.is_none() {
            let mut m = e.mem();
            copy_rows(
                &mut m,
                r.copy + off,
                row,
                slice,
                data,
                pitch,
                depth,
                (row, rows, d),
            );
        }
        if r.dims == 2
            && let Some(g) = self.gate.as_mut()
        {
            // the box's corner in bytes and rows of blocks
            let (x, y) = bx.map_or((0, 0), |b| (b[0] / bw * block, b[1] / bw));
            g.texture_rows(id, sub, x, y, data, pitch, brow, brows);
        }
        // only the recording reads it (the gate's `object` skips it)
        if !self.config.no_record {
            self.emit(&Msg::UpdateTexture {
                id,
                subresource: sub,
                row_pitch: pitch,
                data: data.to_vec(),
            });
        }
    }

    fn present(&mut self, e: &mut Exec, a: &[u32]) -> u32 {
        // the mods' overlay is part of the frame shown (off under the harness)
        self.draw_overlay();
        // VR's split (crate::xr): the frame to the session, then the world
        // under the UI for the window (nothing without the split)
        self.split_present();
        let backend = &mut self.backend;
        crate::harness::on_present(|| backend.back_buffer_image());
        if let Some((dir, every)) = &self.shots
            && (self.presents + 1).is_multiple_of(*every)
            && let Some((w, h, bgra)) = self.backend.back_buffer_image()
        {
            let path = dir.join(format!("present-{:05}.png", self.presents + 1));
            if let Err(err) = trace::write_png(&path, w, h, &bgra) {
                crate::log::note(&format!("gfx shot {}: {err}", path.display()));
            }
        }
        if self.frame_hash.is_some()
            && a[2] & DXGI_PRESENT_TEST == 0
            && let Some((_, _, bgra)) = self.backend.back_buffer_image()
            && let Some(h) = &mut self.frame_hash
        {
            h.record(&bgra);
        }
        // a hash-mode gate capture's back buffer hash, before the flip
        // (the hook's `end_frame`)
        let back_hash = if self.gate.as_ref().is_some_and(gate::Store::hashing) {
            self.back_buffer_hash()
        } else {
            None
        };
        let hr = self.backend.present(a[1], a[2]);
        if self.fresh.active && hr == S_OK && a[2] & DXGI_PRESENT_TEST == 0 {
            self.fresh.present(Instant::now());
        }
        let f = self.frame();
        self.gate_present(e, &f, back_hash);
        self.hash = HashRec::default();
        self.emit(&Msg::Frame(f));
        self.cmds.clear();
        self.region_copies.clear();
        self.presents += 1;
        let mut bound = None;
        self.free_released(e, &mut bound);
        self.forget_released(e, &mut bound);
        self.frame_sizes.push((0, 0, 0));
        if self
            .config
            .stop_after_presents
            .is_some_and(|n| self.presents >= n)
        {
            e.end(Stop::Milestone(format!("Present {}", self.presents)));
        }
        hr
    }

    /// The mods' overlay (`crate::overlay`) over the finished frame, on the
    /// back buffer's render target view, before the back end presents.
    fn draw_overlay(&mut self) {
        if !crate::overlay::on() {
            return;
        }
        let bb = self.back_buffer;
        let on_bb = |id: &u32| {
            self.views
                .get(id)
                .is_some_and(|v| v.rtv && v.resource == bb)
        };
        // the one the game drew with last, else the newest
        let bound = self.bound.rtv[0];
        let Some(target) = Some(bound).filter(on_bb).or_else(|| {
            self.views
                .iter()
                .filter(|(_, v)| v.rtv && v.resource == bb)
                .map(|(&id, _)| id)
                .max()
        }) else {
            return;
        };
        let size = self
            .backend
            .back_buffer_size()
            .unwrap_or((self.desc.0[0], self.desc.0[1]));
        let aspect_fit = self.backend.preserves_present_aspect();
        crate::overlay::draw_with_aspect_fit(size, aspect_fit, |paint| {
            self.paint_overlay(target, size, paint);
        });
    }

    /// A gate capture's `Present` ([`gate::Store::present`]): this frame
    /// is taken when it shows the update the capture wants next; after the
    /// one before the window, the dynamic buffers' bytes are noted.
    fn gate_present(&mut self, e: &Exec, f: &ffx_gfx::Frame, back_hash: Option<u64>) {
        let Some(g) = self.gate.as_mut() else {
            return;
        };
        if g.wants().is_none() {
            return;
        }
        g.set_frame_hashes(std::mem::take(&mut self.hash.lines), back_hash);
        let mem = e.mem();
        let resources = &self.resources;
        let backend = &mut self.backend;
        let buffer = |id: u32| buffer_now(&mem, resources, id);
        let mut texture = |id: u32, desc: &ffx_gfx::TextureDesc| backend.read_texture(id, desc);
        let world = || world(e);
        let mut live = gate::Live {
            buffer: &buffer,
            texture: &mut texture,
            world: &world,
        };
        // as the hook's capture: no region copies or resolves
        let filtered;
        let f = if self.region_copies.is_empty() {
            f
        } else {
            let mut cmds = Vec::with_capacity(f.cmds.len());
            for (i, c) in f.cmds.iter().enumerate() {
                if !self.region_copies.contains(&i) {
                    cmds.push(c.clone());
                }
            }
            filtered = ffx_gfx::Frame { cmds, ..f.clone() };
            &filtered
        };
        let before = g.present(crate::harness::present_label(), f, &mut live);
        if before {
            let now = rings(&mem, &mut self.resources, self.config.no_record);
            if let Some(g) = self.gate.as_mut() {
                g.snapshot_rings(now.into_iter());
            }
        }
    }

    /// The back buffer's content hash, as the hook's capture hashes it
    /// (FNV-1a of the texel rows; `None` without a real device).
    fn back_buffer_hash(&mut self) -> Option<u64> {
        let (_, _, mut bytes) = self.backend.back_buffer_image()?;
        // the image is BGRA; the hook hashes the texels as the swap chain
        // holds them (R8G8B8A8, formats 27 to 32: red first)
        let format = self.resources.get(&self.back_buffer)?.desc.get(4).copied();
        if matches!(format, Some(27..=32)) {
            for px in bytes.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
        Some(gate::fnv(&bytes))
    }

    /// The game is about to bind other render targets: a hash-mode gate
    /// capture notes the contents of the current colour and depth targets
    /// if anything was drawn into them (`t <draw> <role> <hash>`, as the
    /// hook's `render_targets`; the role is the target's description
    /// without the hook's `#n`, which depends on every earlier use).
    fn gate_targets_leave(&mut self) {
        let hashing = self.gate.as_ref().is_some_and(gate::Store::hashing);
        if hashing && self.hash.since_rt > 0 && self.hash.dumps < 200 {
            for view in [self.bound.rtv[0], self.bound.dsv] {
                let Some(res) = self.views.get(&view).map(|v| v.resource) else {
                    continue;
                };
                let line = if res == self.back_buffer {
                    let h = self.back_buffer_hash().unwrap_or(0);
                    format!("t {} backbuffer {h:016x}", self.hash.draws)
                } else {
                    let desc = self.gate.as_ref().and_then(|g| g.texture_desc(res));
                    let (role, h) = match desc {
                        Some(d) => {
                            let h = if d[5] == 1 {
                                self.backend
                                    .read_texture(res, &d)
                                    .and_then(|subs| subs.into_iter().next())
                                    .map_or(0, |s| gate::target_hash(&d, &s))
                            } else {
                                0
                            };
                            (gate::role_base(&d), h)
                        }
                        None => ("untracked".to_string(), 0),
                    };
                    format!("t {} {role} {h:016x}", self.hash.draws)
                };
                self.hash.lines.push(line);
            }
            self.hash.dumps += 1;
        }
        self.hash.since_rt = 0;
    }

    /// The update the running gate capture wants next (its present is not
    /// held: `crate::harness::before_present_flip`).
    #[must_use]
    pub fn gate_wants(&self) -> Option<u32> {
        self.gate.as_ref().and_then(gate::Store::wants)
    }

    /// Arms a gate capture of the presents that show updates `first`..
    /// (the harness's `gfxcapture ... now`), noting the dynamic buffers'
    /// bytes as they are now (the present before the window may have been
    /// made already).
    ///
    /// # Errors
    /// The layer keeps no gate store (`FFX_HOST_GFX_CAPTURE=1`), or a
    /// capture is running.
    pub fn gate_arm(
        &mut self,
        mem: &impl ffx_bridge::Mem,
        opts: gate::Options,
        first: u32,
        reply: std::sync::mpsc::Sender<String>,
    ) -> Result<(), String> {
        let Some(g) = self.gate.as_mut() else {
            return Err("no gate store (start ffx-rust with FFX_HOST_GFX_CAPTURE=1)".into());
        };
        g.arm(opts, first, reply)?;
        g.snapshot_rings(rings(mem, &mut self.resources, self.config.no_record).into_iter());
        Ok(())
    }

    /// The ids the context holds: the resources behind its bound views, its
    /// bound buffers, and its bound shaders, layout, states and samplers
    /// (D3D11 keeps a bound object alive; the layer takes no reference, so
    /// these must not be forgotten, and their blocks not reused, while the
    /// game can still read them back through `*GetShader`, `OMGetBlendState`
    /// and the like).
    fn bound_ids(&self) -> std::collections::HashSet<u32> {
        let b = &self.bound;
        let views = b.vs_srv.iter().chain(&b.ps_srv).chain(&b.rtv);
        let mut bound: std::collections::HashSet<u32> = views
            .chain([&b.dsv])
            .filter_map(|v| self.views.get(v).map(|v| v.resource))
            .collect();
        bound.extend(b.vertex.iter().chain(&b.vs_cb).chain(&b.ps_cb).map(|s| s.0));
        bound.insert(b.index.0);
        bound.extend([b.vs, b.ps, b.gs, b.layout, b.blend, b.depth, b.raster]);
        bound.extend(b.vs_sampler.iter().chain(&b.ps_sampler));
        bound
    }

    /// [`Gfx::bound_ids`], built the first time one `Present` needs it and
    /// shared by [`Gfx::free_released`] and [`Gfx::forget_released`]: the
    /// context does not change between them.
    fn bound_cached<'a>(
        &self,
        cache: &'a mut Option<std::collections::HashSet<u32>>,
    ) -> &'a std::collections::HashSet<u32> {
        cache.get_or_insert_with(|| self.bound_ids())
    }

    /// Whether released objects may be dropped for good: not while the
    /// recording or a gate store names ids across the run.
    fn forgets(&self) -> bool {
        self.config.no_record && self.gate.is_none()
    }

    /// Drops objects released to no reference from every table (leak
    /// found by the soak lane: each map load left about 12,400 COM
    /// objects, 4,100 resources, 3,000 views and 3,400 descs behind, and
    /// 0.36 MB of the guest heap; in an A/B soak the process's private
    /// bytes per load fell from 10.3 MB to 4.9 MB with this, so about
    /// 4.9 MB per load is still unattributed, `docs/host.md`). The
    /// object's table entries go, and its 16-byte block goes back to the
    /// heap, [`FORGET_GRACE`] `Present`s after the last `Release`: the
    /// layer has always answered calls on a released object (a game may
    /// use a stale pointer for a frame or two, and its queued commands
    /// name ids until the `Present`); a real D3D11 would have freed the
    /// object at once, so a game that works there does not use one this
    /// late. Kept: an object that holds a reference again, a bound or
    /// mapped resource, a bound shader, layout, state or sampler (all
    /// tried again later: the layer takes no reference for what is bound,
    /// and a game reads bound objects back), the layer's own objects.
    /// Never with the recording or a gate store on ([`Gfx::forgets`]).
    fn forget_released(&mut self, e: &Exec, bound: &mut Option<std::collections::HashSet<u32>>) {
        if self.forgettable.is_empty() {
            return;
        }
        if !self.forgets() {
            self.forgettable.clear();
            return;
        }
        let now = self.presents;
        let due = |q: &std::collections::VecDeque<(u32, u32)>| {
            q.front()
                .is_some_and(|&(_, at)| now.wrapping_sub(at) >= FORGET_GRACE)
        };
        if !due(&self.forgettable) {
            return;
        }
        let own = [
            self.device,
            self.context,
            self.swap_chain,
            self.back_buffer,
            self.factory,
            self.adapter,
            self.output,
            self.dxgi_device,
        ];
        let mut later = Vec::new();
        let mut handled = 0;
        while handled < FORGET_BATCH && due(&self.forgettable) {
            let Some((id, _)) = self.forgettable.pop_front() else {
                break;
            };
            handled += 1;
            // referenced again through a stale pointer: not released
            if self.com.get(id).is_none_or(|o| o.refs != 0) || own.contains(&id) {
                continue;
            }
            if self.maps.keys().any(|k| k.0 == id) || self.bound_cached(bound).contains(&id) {
                later.push((id, now));
                continue;
            }
            if let Some(r) = self.resources.remove(&id)
                && r.copy != 0
            {
                e.release(r.copy);
            }
            self.views.remove(&id);
            self.descs.remove(&id);
            if self.com.forget(id) {
                e.release(id);
                self.forgotten += 1;
            }
        }
        self.forgettable.extend(later);
    }

    /// Gives the arena copies of released resources back to the heap
    /// (w4-heap: nothing did, and a map change left 14 MB of them there;
    /// the 512 MB heap lasted 33 map changes). Not for the recording or
    /// a gate store, which read copies by id later. A copy goes two
    /// `Present`s after its resource's last reference (with the first
    /// bytes the layer keeps of an immutable buffer), and only while
    /// the resource is neither bound (D3D11 keeps a bound resource alive,
    /// and a game may go on using it) nor mapped (the game holds a
    /// pointer into the copy); until then it waits here. The resource
    /// forgets the address, so nothing reads the block afterwards: a later
    /// `Map` of the stale object takes a new copy.
    fn free_released(&mut self, e: &Exec, bound: &mut Option<std::collections::HashSet<u32>>) {
        if self.released.is_empty() {
            return;
        }
        if !self.config.no_record || self.gate.is_some() {
            self.released.clear();
            return;
        }
        let now = self.presents;
        let mut waiting = Vec::new();
        for (id, at) in std::mem::take(&mut self.released) {
            // referenced again through a stale pointer: not released
            if self.com.get(id).is_none_or(|o| o.refs != 0) {
                continue;
            }
            if !self
                .resources
                .get(&id)
                .is_some_and(|r| r.copy != 0 || !r.seen.is_empty())
            {
                continue;
            }
            if now.wrapping_sub(at) < 2
                || self.maps.keys().any(|k| k.0 == id)
                || self.bound_cached(bound).contains(&id)
            {
                waiting.push((id, at));
                continue;
            }
            if let Some(r) = self.resources.get_mut(&id) {
                if r.copy != 0 {
                    e.release(std::mem::take(&mut r.copy));
                }
                r.seen = Vec::new();
            }
        }
        self.released = waiting;
    }

    /// A `Release` or `AddRef` on an object the layer does not know: counted
    /// (the harness's `heap` line, `stale`), named once in `unhandled`, and
    /// answered 0.
    fn stale_call(&mut self, method: &str) -> u32 {
        if self.stale == 0 {
            self.unhandled.insert(format!(
                "IUnknown::{method} on a forgotten or unknown object"
            ));
        }
        self.stale += 1;
        0
    }

    /// `IUnknown::AddRef`: the new count, 0 for an unknown object.
    fn add_ref(&mut self, this: u32) -> u32 {
        match self.com.add_ref(this) {
            0 => self.stale_call("AddRef"),
            n => n,
        }
    }

    /// `IUnknown::Release`: the new count; at 0 the back end's object goes,
    /// a view lets go of its resource, and the stream says so.
    fn release(&mut self, this: u32) -> u32 {
        if self.com.get(this).is_none() {
            // forgotten ([`Gfx::forget_released`]) or never made
            return self.stale_call("Release");
        }
        let n = self.com.release(this);
        if n == 0 {
            self.backend.release(this);
            self.split_released(this);
            crate::input::release(this);
            self.released.push((this, self.presents));
            let forgets = self.forgets();
            if forgets {
                self.forgettable.push_back((this, self.presents));
            }
            if let Some(v) = self.views.get(&this) {
                let r = v.resource;
                if self.com.release(r) == 0 {
                    self.released.push((r, self.presents));
                    if forgets {
                        self.forgettable.push_back((r, self.presents));
                    }
                }
            }
            if self.resources.contains_key(&this)
                || self.views.contains_key(&this)
                || self.descs.contains_key(&this)
            {
                self.emit(&Msg::Release { id: this });
            }
        }
        n
    }

    /// One method call: what it returns.
    #[allow(clippy::too_many_lines)] // one arm per method
    fn call(
        &mut self,
        e: &mut Exec,
        class: usize,
        iface: &str,
        name: &str,
        a: &[u32],
    ) -> Option<u32> {
        let this = a[0];
        if iface == "IDirectInputDevice8A"
            && let Some(hr) = crate::input::device_call(e, name, a)
        {
            // its real device (`crate::input`)
            return Some(hr);
        }
        let mut mem = e.mem();
        let hr = match (iface, name) {
            ("IUnknown", "QueryInterface") => self.query_interface(e, this, class, a[1], a[2]),
            // (`method` runs these two itself: `Route`)
            ("IUnknown", "AddRef") => self.add_ref(this),
            ("IUnknown", "Release") => self.release(this),
            // ID3D11DeviceChild
            ("ID3D11DeviceChild", "GetDevice") => {
                let d = self.device;
                self.hand_out(e, d, a[1]);
                return None;
            }
            ("ID3D11DeviceChild" | "IDXGIObject", "SetPrivateData" | "SetPrivateDataInterface") => {
                S_OK
            }
            ("ID3D11DeviceChild" | "IDXGIObject" | "ID3D11Device", "GetPrivateData") => {
                DXGI_ERROR_NOT_FOUND
            }
            ("ID3D11Device", "SetPrivateData" | "SetPrivateDataInterface") => S_OK,
            // ID3D11Resource
            ("ID3D11Resource", "GetType") => {
                let t = match class {
                    class::BUFFER => 1,
                    class::TEXTURE1D => 2,
                    class::TEXTURE2D => 3,
                    _ => 4,
                };
                if a[1] != 0 {
                    mem.write(a[1], t);
                }
                return None;
            }
            ("ID3D11Resource", "SetEvictionPriority") => return None,
            ("ID3D11Resource", "GetEvictionPriority") => 0,
            ("ID3D11View", "GetResource") => {
                let r = self.views.get(&this).map_or(0, |v| v.resource);
                self.hand_out(e, r, a[1]);
                return None;
            }
            (_, "GetDesc") if class < class::SWAP_CHAIN => {
                self.get_desc(e, this, a[1]);
                return None;
            }
            // ID3D11Device
            ("ID3D11Device", "CreateBuffer") => self.create_buffer(e, a),
            ("ID3D11Device", "CreateTexture1D") => self.create_texture(e, 1, a),
            ("ID3D11Device", "CreateTexture2D") => self.create_texture(e, 2, a),
            ("ID3D11Device", "CreateTexture3D") => self.create_texture(e, 3, a),
            ("ID3D11Device", "CreateShaderResourceView") => self.create_view(e, class::SRV, a),
            ("ID3D11Device", "CreateRenderTargetView") => self.create_view(e, class::RTV, a),
            ("ID3D11Device", "CreateDepthStencilView") => self.create_view(e, class::DSV, a),
            ("ID3D11Device", "CreateUnorderedAccessView") => self.create_view(e, class::UAV, a),
            ("ID3D11Device", "CreateInputLayout") => self.create_layout(e, a),
            ("ID3D11Device", "CreateVertexShader") => self.create_shader(e, b'v', a, a[4]),
            ("ID3D11Device", "CreatePixelShader") => self.create_shader(e, b'p', a, a[4]),
            ("ID3D11Device", "CreateGeometryShader") => self.create_shader(e, b'g', a, a[4]),
            ("ID3D11Device", "CreateGeometryShaderWithStreamOutput") => {
                self.create_shader(e, b'g', a, a[9])
            }
            ("ID3D11Device", "CreateHullShader") => self.create_shader(e, b'h', a, a[4]),
            ("ID3D11Device", "CreateDomainShader") => self.create_shader(e, b'd', a, a[4]),
            ("ID3D11Device", "CreateComputeShader") => self.create_shader(e, b'c', a, a[4]),
            ("ID3D11Device", "CreateBlendState") => self.create_state(e, StateKind::Blend, a),
            ("ID3D11Device", "CreateDepthStencilState") => {
                self.create_state(e, StateKind::Depth, a)
            }
            ("ID3D11Device", "CreateRasterizerState") => self.create_state(e, StateKind::Raster, a),
            ("ID3D11Device", "CreateSamplerState") => self.create_state(e, StateKind::Sampler, a),
            ("ID3D11Device", "CreateQuery" | "CreatePredicate") => self.create_query(e, a),
            ("ID3D11Device", "CheckFormatSupport") => {
                // every usage but the video ones
                if a[2] != 0 {
                    mem.write(a[2], 0x07ff_ffffu32);
                }
                S_OK
            }
            ("ID3D11Device", "CheckMultisampleQualityLevels") => {
                if a[3] != 0 {
                    mem.write(a[3], u32::from(matches!(a[2], 1 | 2 | 4 | 8)));
                }
                S_OK
            }
            ("ID3D11Device", "CheckFeatureSupport") => {
                // nothing optional: zeros
                if a[2] != 0 {
                    mem.write_bytes(a[2], &vec![0u8; a[3].min(256) as usize]);
                }
                S_OK
            }
            ("ID3D11Device", "GetFeatureLevel") => FEATURE_LEVEL_11_0,
            ("ID3D11Device", "GetCreationFlags") => self.flags,
            ("ID3D11Device", "GetDeviceRemovedReason") => S_OK,
            ("ID3D11Device", "SetExceptionMode") => S_OK,
            ("ID3D11Device", "GetExceptionMode") => 0,
            ("ID3D11Device", "GetImmediateContext") => {
                let c = self.context;
                self.hand_out(e, c, a[1]);
                return None;
            }
            // ID3D11DeviceContext (`method` runs these itself: `Route`)
            ("ID3D11DeviceContext" | "ID3D11DeviceContext1", m) => {
                return self.context_call(e, Ctx::of(m), m, a);
            }
            // IDXGISwapChain
            ("IDXGIObject", "GetParent") => {
                let p = match class {
                    class::SWAP_CHAIN | class::ADAPTER => self.factory(e),
                    class::OUTPUT | class::DXGI_DEVICE => self.adapter(e),
                    _ => 0,
                };
                self.hand_out(e, p, a[2])
            }
            ("IDXGIDeviceSubObject", "GetDevice") => {
                let d = self.device;
                self.hand_out(e, d, a[2])
            }
            ("IDXGISwapChain", "Present") => self.present(e, a),
            ("IDXGISwapChain", "GetBuffer") => {
                if a[1] == 0 {
                    let b = self.back_buffer;
                    crate::perf::sync_call("back_buffer");
                    let hr = self.backend.back_buffer(b);
                    if hr == S_OK {
                        self.hand_out(e, b, a[3])
                    } else {
                        hr
                    }
                } else {
                    DXGI_ERROR_NOT_FOUND
                }
            }
            ("IDXGISwapChain", "SetFullscreenState") => S_OK,
            ("IDXGISwapChain", "GetFullscreenState") => {
                if a[1] != 0 {
                    mem.write(a[1], 0u32);
                }
                if a[2] != 0 {
                    mem.write(a[2], 0u32);
                }
                S_OK
            }
            ("IDXGISwapChain", "GetDesc") => {
                if a[1] != 0 {
                    mem.write(a[1], self.desc.0);
                }
                S_OK
            }
            ("IDXGISwapChain", "ResizeBuffers") => {
                // (count, width, height, format, flags). A back end that
                // resizes its buffer (wgpu on a resizable window) says which
                // size it took (0 is the window's client size, as DXGI);
                // otherwise 0 keeps the size, as before.
                if let Some((w, h)) =
                    self.backend
                        .resize_buffers(self.back_buffer, a[2], a[3], a[4])
                {
                    self.desc.0[0] = w;
                    self.desc.0[1] = h;
                } else {
                    if a[2] != 0 {
                        self.desc.0[0] = a[2];
                    }
                    if a[3] != 0 {
                        self.desc.0[1] = a[3];
                    }
                }
                if a[4] != 0 {
                    self.desc.0[4] = a[4];
                }
                let bb = self.desc.back_buffer().to_vec();
                if let Some(r) = self.resources.get_mut(&self.back_buffer) {
                    r.desc = bb;
                }
                S_OK
            }
            ("IDXGISwapChain", "ResizeTarget") => {
                let Some(sizes) = self.fixed_display_sizes() else {
                    return Some(S_OK);
                };
                if a[1] == 0 {
                    return Some(E_INVALIDARG);
                }
                let [width, height]: [u32; 2] = mem.read(a[1]);
                let size = (width, height);
                if !sizes.contains(&size) {
                    E_INVALIDARG
                } else if crate::window::request_fixed_client_size(self.desc.window(), size) {
                    S_OK
                } else {
                    com::E_FAIL
                }
            }
            ("IDXGISwapChain", "GetContainingOutput") => {
                let o = self.output(e);
                self.hand_out(e, o, a[1])
            }
            ("IDXGISwapChain", "GetLastPresentCount") => {
                if a[1] != 0 {
                    mem.write(a[1], self.presents);
                }
                S_OK
            }
            // IDXGIFactory
            ("IDXGIFactory", "EnumAdapters") | ("IDXGIFactory1", "EnumAdapters1") => {
                if a[1] == 0 {
                    let ad = self.adapter(e);
                    self.hand_out(e, ad, a[2])
                } else {
                    DXGI_ERROR_NOT_FOUND
                }
            }
            ("IDXGIFactory", "MakeWindowAssociation") => {
                self.backend.window_association(a[1], a[2])
            }
            ("IDXGIFactory", "GetWindowAssociation") => {
                if a[1] != 0 {
                    mem.write(a[1], self.desc.window());
                }
                S_OK
            }
            ("IDXGIFactory1", "IsCurrent") => 1,
            // IDXGIAdapter
            ("IDXGIAdapter", "EnumOutputs") => {
                if a[1] == 0 {
                    let o = self.output(e);
                    self.hand_out(e, o, a[2])
                } else {
                    DXGI_ERROR_NOT_FOUND
                }
            }
            ("IDXGIAdapter", "GetDesc") | ("IDXGIAdapter1", "GetDesc1") => {
                adapter_desc(&mut mem, a[1], name == "GetDesc1");
                S_OK
            }
            // IDXGIOutput
            ("IDXGIOutput", "GetDesc") => {
                if a[1] != 0 {
                    // DeviceName[32] (WCHAR), DesktopCoordinates, attached,
                    // rotation IDENTITY, monitor
                    let mut d = [0u8; 100];
                    for (i, c) in "\\\\.\\DISPLAY1".encode_utf16().enumerate() {
                        d[2 * i..2 * i + 2].copy_from_slice(&c.to_le_bytes());
                    }
                    d[72..76].copy_from_slice(&1920u32.to_le_bytes());
                    d[76..80].copy_from_slice(&1080u32.to_le_bytes());
                    d[80..84].copy_from_slice(&1u32.to_le_bytes());
                    d[84..88].copy_from_slice(&1u32.to_le_bytes());
                    d[88..92].copy_from_slice(&0x0001_0001u32.to_le_bytes());
                    mem.write_bytes(a[1], &d[..92]);
                }
                S_OK
            }
            ("IDXGIOutput", "GetDisplayModeList") => {
                // (format, flags, &count, modes). The fixed window can render
                // at sizes that the monitor doesn't advertise.
                if a[3] != 0 {
                    let fixed = self.fixed_display_sizes();
                    // A real monitor lists every standard mode up to its size, so the Video page can show the 1280x720 the settings file asks for.
                    let sizes = fixed.as_deref().unwrap_or(&[(1280, 720), (1920, 1080)]);
                    let count = u32::try_from(sizes.len()).unwrap_or(1);
                    if a[4] != 0 {
                        let capacity: u32 = mem.read(a[3]);
                        if capacity >= count {
                            for (i, &(width, height)) in (0..count).zip(sizes) {
                                mem.write(a[4] + 28 * i, [width, height, 60, 1, a[1], 0, 0]);
                            }
                        } else if fixed.is_some() {
                            mem.write(a[3], count);
                            return Some(0x887a_0003); // DXGI_ERROR_MORE_DATA
                        }
                    }
                    mem.write(a[3], count);
                }
                S_OK
            }
            ("IDXGIOutput", "FindClosestMatchingMode") => {
                if a[2] != 0 {
                    let format: u32 = if a[1] == 0 { 0 } else { mem.read(a[1] + 16) };
                    let format = if format == 0 { 28 } else { format };
                    mem.write(a[2], [1920u32, 1080, 60, 1, format, 0, 0]);
                }
                S_OK
            }
            ("IDXGIOutput", "WaitForVBlank") => S_OK,
            // IDXGIDevice
            ("IDXGIDevice", "GetAdapter") => {
                let ad = self.adapter(e);
                self.hand_out(e, ad, a[1])
            }
            ("IDXGIDevice", "SetGPUThreadPriority") => S_OK,
            ("IDXGIDevice1", "SetMaximumFrameLatency") => S_OK,
            ("IDXGIDevice1", "GetMaximumFrameLatency") => {
                if a[1] != 0 {
                    mem.write(a[1], 3u32);
                }
                S_OK
            }
            // DirectInput: a keyboard and a mouse (EnumDevices: in
            // `method`), with the player's real devices behind them
            // (`crate::input`; else untouched)
            ("IDirectInput8A", "CreateDevice") => {
                if a[2] == 0 {
                    return Some(E_POINTER);
                }
                let iid = com::read_guid(&mem, a[1]);
                self.note(&format!("  DirectInput device {}", com::iid_text(iid)));
                let h = self.com.create(e, class::DINPUT_DEVICE);
                if let Err(hr) = crate::input::create_device(h, iid) {
                    self.com.release(h);
                    e.mem().write(a[2], 0u32);
                    return Some(hr);
                }
                e.mem().write(a[2], h);
                S_OK
            }
            ("IDirectInput8A", "GetDeviceStatus") => {
                crate::input::device_status(com::read_guid(&mem, a[1])).unwrap_or(DI_NOTATTACHED)
            }
            ("IDirectInput8A", "Initialize") => S_OK,
            (
                "IDirectInputDevice8A",
                "SetDataFormat"
                | "SetCooperativeLevel"
                | "SetProperty"
                | "Acquire"
                | "Unacquire"
                | "SetEventNotification"
                | "Poll",
            ) => S_OK,
            ("IDirectInputDevice8A", "GetDeviceState") => {
                if a[2] != 0 {
                    let mut state = vec![0u8; a[1].min(4096) as usize];
                    if state.len() == 256 {
                        // the keyboard: the socket harness and in-process replay
                        crate::input::synthetic_keyboard_state(e, &mut state);

                        // the restored chords (docs/restored-content.md), as on
                        // the real path in input.rs: a harness game reaches them
                        if crate::restored::any() {
                            crate::restored::poll_hotkeys(&mut state);
                        }
                    }
                    mem.write_bytes(a[2], &state);
                }
                S_OK
            }
            ("IDirectInputDevice8A", "GetDeviceData") => {
                if a[3] != 0 {
                    mem.write(a[3], 0u32);
                }
                S_OK
            }
            _ => {
                self.unhandled.insert(format!("{iface}::{name}"));
                return Some(E_NOTIMPL);
            }
        };
        Some(hr)
    }

    /// One immediate-context call.
    #[allow(clippy::too_many_lines)] // one arm per method
    fn context_call(&mut self, e: &Exec, what: Ctx, name: &str, a: &[u32]) -> Option<u32> {
        let mem = e.mem();
        match what {
            Ctx::InputLayout => {
                self.bound.layout = a[1];
                self.backend.op(&Op::InputLayout(a[1]));
            }
            Ctx::VertexBuffers => {
                let (start, n) = (a[1], a[2].min(32));
                let list = |at: u32| Words::<32>::read(&mem, at, n);
                let (b, s, o) = (list(a[3]), list(a[4]), list(a[5]));
                for i in 0..n as usize {
                    if let Some(slot) = self.bound.vertex.get_mut(start as usize + i) {
                        *slot = (
                            b.get(i).copied().unwrap_or(0),
                            s.get(i).copied().unwrap_or(0),
                            o.get(i).copied().unwrap_or(0),
                        );
                    }
                }
                self.backend.op(&Op::VertexBuffers(start, &b, &s, &o));
            }
            Ctx::IndexBuffer => {
                self.bound.index = (a[1], a[2], a[3]);
                self.backend.op(&Op::IndexBuffer(a[1], a[2], a[3]));
            }
            Ctx::Topology => {
                self.bound.topology = a[1];
                self.backend.op(&Op::Topology(a[1]));
            }
            Ctx::Shader(stage) => {
                match stage {
                    b'v' => self.bound.vs = a[1],
                    b'p' => self.bound.ps = a[1],
                    b'g' => self.bound.gs = a[1],
                    _ => {}
                }
                self.backend.op(&Op::Shader(stage, a[1]));
            }
            Ctx::ConstantBuffers(stage, with_ranges) => {
                let (start, n) = (a[1], a[2].min(14));
                let list = |at: u32| Words::<14>::read(&mem, at, n);
                let b = list(a[3]);
                let ranges = with_ranges.then(|| (list(a[4]), list(a[5])));
                let target = match stage {
                    b'v' => Some(&mut self.bound.vs_cb),
                    b'p' => Some(&mut self.bound.ps_cb),
                    _ => None,
                };
                if let Some(t) = target {
                    for i in 0..n as usize {
                        let (first, num) = ranges.as_ref().map_or((0, 0), |(f, c)| {
                            (
                                f.get(i).copied().unwrap_or(0),
                                c.get(i).copied().unwrap_or(0),
                            )
                        });
                        if let Some(slot) = t.get_mut(start as usize + i) {
                            *slot = (b.get(i).copied().unwrap_or(0), first, num);
                        }
                    }
                }
                let r = ranges.as_ref().map(|(f, c)| (&**f, &**c));
                self.backend.op(&Op::ConstantBuffers(stage, start, &b, r));
            }
            Ctx::ShaderResources(stage) => {
                let (start, n) = (a[1], a[2].min(128));
                let v = Words::<128>::read(&mem, a[3], n);
                let target = match stage {
                    b'v' => Some(&mut self.bound.vs_srv),
                    b'p' => Some(&mut self.bound.ps_srv),
                    _ => None,
                };
                if let Some(t) = target {
                    for (i, x) in v.iter().enumerate() {
                        if let Some(slot) = t.get_mut(start as usize + i) {
                            *slot = *x;
                        }
                    }
                }
                self.backend.op(&Op::Resources(stage, start, &v));
            }
            Ctx::Samplers(stage) => {
                let (start, n) = (a[1], a[2].min(16));
                let v = Words::<16>::read(&mem, a[3], n);
                let target = match stage {
                    b'v' => Some(&mut self.bound.vs_sampler),
                    b'p' => Some(&mut self.bound.ps_sampler),
                    _ => None,
                };
                if let Some(t) = target {
                    for (i, x) in v.iter().enumerate() {
                        if let Some(slot) = t.get_mut(start as usize + i) {
                            *slot = *x;
                        }
                    }
                }
                self.backend.op(&Op::Samplers(stage, start, &v));
            }
            Ctx::Targets => {
                // D3D11_KEEP_RENDER_TARGETS_AND_DEPTH_STENCIL: the UAVs only
                if a[1] != u32::MAX {
                    let v = Words::<8>::read(&mem, a[2], a[1].min(8));
                    self.gate_targets_leave();
                    self.bound.rtv = [0; 8];
                    self.bound.rtv[..v.len()].copy_from_slice(&v);
                    self.bound.dsv = a[3];
                    self.backend.op(&Op::Targets(&v, a[3]));
                }
            }
            Ctx::Blend => {
                let factor = if a[2] == 0 {
                    [1.0; 4]
                } else {
                    mem.read::<[f32; 4]>(a[2])
                };
                self.bound.blend = a[1];
                self.bound.blend_factor = factor;
                self.bound.sample_mask = a[3];
                // in the UI of a split frame, its derived state
                let blend = self.split_blend_for(a[1]);
                self.backend.op(&Op::Blend(blend, factor, a[3]));
            }
            Ctx::Depth => {
                self.bound.depth = a[1];
                self.bound.stencil_ref = a[2];
                self.backend.op(&Op::Depth(a[1], a[2]));
            }
            Ctx::Raster => {
                self.bound.raster = a[1];
                self.backend.op(&Op::Raster(a[1]));
            }
            Ctx::Viewports => {
                let n = a[1].min(16) as usize;
                let mut v = [[0f32; 6]; 16];
                for (i, x) in v[..n].iter_mut().enumerate() {
                    *x = mem.read(a[2] + 24 * i as u32);
                }
                let v = &v[..n];
                if let Some(first) = v.first() {
                    self.bound.viewport = *first;
                }
                self.backend.op(&Op::Viewports(v));
            }
            Ctx::Scissors => {
                let n = a[1].min(16) as usize;
                let mut v = [[0i32; 4]; 16];
                for (i, x) in v[..n].iter_mut().enumerate() {
                    *x = mem.read(a[2] + 16 * i as u32);
                }
                let v = &v[..n];
                if let Some(first) = v.first() {
                    self.bound.scissor = *first;
                }
                self.backend.op(&Op::Scissors(v));
            }
            Ctx::Draw(kind) => {
                use ffx_gfx::DrawKind as K;
                let mut p = [0u32; 5];
                for (i, w) in a[1..].iter().take(5).enumerate() {
                    p[i] = *w;
                }
                if self.fresh.active
                    && p[0] != 0
                    && (!matches!(kind, K::Instanced | K::IndexedInstanced) || p[1] != 0)
                    && self
                        .bound
                        .rtv
                        .iter()
                        .any(|&view| self.is_back_buffer_rtv(view))
                {
                    self.fresh.write();
                }
                self.draw(e, kind, p);
                self.split_before_draw();
                self.backend.op(&Op::Draw(kind, p));
                self.split_after_draw();
            }
            Ctx::ClearTarget => {
                if self.fresh.active && self.is_back_buffer_rtv(a[1]) {
                    self.fresh.write();
                }
                let color = if a[2] == 0 {
                    [0.0; 4]
                } else {
                    mem.read::<[f32; 4]>(a[2])
                };
                self.cmds.push(Cmd::ClearTarget { view: a[1], color });
                self.count_clear();
                self.backend.op(&Op::ClearTarget(a[1], color));
            }
            Ctx::ClearDepth => {
                let stencil = u8::try_from(a[4] & 0xff).unwrap_or(0);
                self.cmds.push(Cmd::ClearDepth {
                    view: a[1],
                    flags: a[2],
                    depth: f(a[3]),
                    stencil,
                });
                self.count_clear();
                self.backend
                    .op(&Op::ClearDepth(a[1], a[2], f(a[3]), stencil));
            }
            Ctx::CopyResource => {
                if self.fresh.active && a[1] == self.back_buffer {
                    self.fresh.write();
                }
                self.copy_contents(e, a[1], a[2]);
                self.texture_copied(a[1], a[2]);
                self.split_before_copy(a[2]);
                self.backend.op(&Op::Copy(a[1], a[2]));
            }
            Ctx::CopyRegion => {
                if self.fresh.active && a[1] == self.back_buffer {
                    self.fresh.write();
                }
                let bx = read_box(&mem, a[8]);
                self.region_copied(a[1], a[6]);
                self.split_before_copy(a[6]);
                self.backend.op(&Op::CopyRegion(
                    [a[1], a[2], a[3], a[4], a[5], a[6], a[7]],
                    bx,
                ));
            }
            Ctx::Update => self.update(e, a),
            Ctx::Map => return Some(self.map(e, a)),
            Ctx::Unmap => self.unmap(e, a),
            Ctx::Begin => self.backend.op(&Op::Begin(a[1])),
            Ctx::End => self.backend.op(&Op::End(a[1])),
            Ctx::GetData => {
                // (query, data, size, flags)
                let mut out = vec![0u8; a[3].min(64) as usize];
                crate::perf::sync_call("get_data");
                let hr = self.backend.query_data(a[1], &mut out);
                if a[2] != 0 {
                    e.mem().write_bytes(a[2], &out);
                }
                return Some(hr);
            }
            Ctx::GenerateMips => self.backend.op(&Op::GenerateMips(a[1])),
            Ctx::Resolve => {
                if self.fresh.active && a[1] == self.back_buffer {
                    self.fresh.write();
                }
                self.region_copied(a[1], a[3]);
                self.split_before_copy(a[3]);
                self.backend
                    .op(&Op::Resolve([a[1], a[2], a[3], a[4], a[5]]));
            }
            Ctx::ClearState => {
                self.bound = Bound::default();
                self.backend.op(&Op::ClearState);
            }
            Ctx::Flush => self.backend.op(&Op::Flush),
            Ctx::GetTargets => {
                // (num, views, depth): the bound views, each with a
                // reference, as the API hands them out
                // (`IggyPlayer_tickDraw_00a3d9f0` asks when its device
                // record has none)
                let (num, views, depth) = (a[1].min(8), a[2], a[3]);
                let bound = (self.bound.rtv, self.bound.dsv);
                if views != 0 {
                    for i in 0..num {
                        let v = bound.0[i as usize];
                        if v != 0 {
                            self.com.add_ref(v);
                        }
                        e.mem().write(views + 4 * i, v);
                    }
                }
                if depth != 0 {
                    if bound.1 != 0 {
                        self.com.add_ref(bound.1);
                    }
                    e.mem().write(depth, bound.1);
                }
            }
            Ctx::Zero => return Some(0),
            Ctx::Nothing => {}
            Ctx::Unhandled => {
                // a method the layer doesn't answer yet (the getters
                // among them): listed
                self.unhandled
                    .insert(format!("ID3D11DeviceContext::{name}"));
            }
        }
        None
    }

    fn count_clear(&mut self) {
        if let Some(s) = self.frame_sizes.last_mut() {
            s.1 += 1;
        }
    }

    /// A copy between textures goes into the stream (`CopyTexture`).
    /// [`Gfx::texture_copied`] for a region copy or a resolve (noted for
    /// gate captures: [`Gfx::region_copies`]).
    fn region_copied(&mut self, dst: u32, src: u32) {
        let before = self.cmds.len();
        self.texture_copied(dst, src);
        if self.cmds.len() > before {
            self.region_copies.push(before);
        }
    }

    fn texture_copied(&mut self, dst: u32, src: u32) {
        let tex = |id| self.resources.get(&id).is_some_and(|r| r.dims != 0);
        if tex(dst) && tex(src) {
            self.cmds.push(Cmd::CopyTexture { dst, src });
            if let Some(s) = self.frame_sizes.last_mut() {
                s.2 += 1;
            }
        }
    }

    /// `CopyResource` between two resources the layer keeps contents of.
    fn copy_contents(&mut self, e: &Exec, dst: u32, src: u32) {
        let (Some(d), Some(s)) = (self.resources.get(&dst), self.resources.get(&src)) else {
            return;
        };
        if d.copy != 0 && s.copy != 0 {
            let data = bytes(&e.mem(), s.copy, s.size.min(d.size));
            e.mem().write_bytes(d.copy, &data);
        } else if d.copy != 0 && s.dims == 0 && s.desc.get(1) == Some(&1) {
            // from an immutable buffer kept without a copy
            // ([`Gfx::create_buffer`]): its first bytes
            let n = s.seen.len().min(d.size as usize);
            e.mem().write_bytes(d.copy, &s.seen[..n]);
            UNCOPIED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// Copies one subresource's rows from `data` (at `pitch`/`slice`) into
/// the layer's copy (at `row`/`rslice`).
#[allow(clippy::too_many_arguments)] // two layouts
fn copy_rows(
    mem: &mut impl ffx_bridge::Mem,
    at: u32,
    row: u32,
    rslice: u32,
    data: &[u8],
    pitch: u32,
    slice: u32,
    (width, rows, depth): (u32, u32, u32),
) {
    let width = width.min(pitch) as usize;
    for z in 0..depth {
        for y in 0..rows {
            let src = (z * slice + y * pitch) as usize;
            if let Some(chunk) = data.get(src..src + width) {
                mem.write_bytes(at + z * rslice + y * row, chunk);
            }
        }
    }
}

/// `DXGI_ADAPTER_DESC(1)` of the null adapter.
fn adapter_desc(mem: &mut impl ffx_bridge::Mem, at: u32, one: bool) {
    if at == 0 {
        return;
    }
    // Description[128] (WCHAR), vendor, device, subsys, revision,
    // dedicated video, system, shared memory (SIZE_T), LUID, (flags)
    let mut d = vec![0u8; if one { 304 } else { 300 }];
    for (i, c) in "ffx-host null adapter".encode_utf16().enumerate() {
        d[2 * i..2 * i + 2].copy_from_slice(&c.to_le_bytes());
    }
    d[272..276].copy_from_slice(&0x1000_0000u32.to_le_bytes());
    d[280..284].copy_from_slice(&0x2000_0000u32.to_le_bytes());
    mem.write_bytes(at, &d);
}

/// Every COM method's trap ([`crate::com::Com::new`]): runs the call on
/// the layer, logs it, and returns as the method's declaration says.
pub fn method(e: &mut Exec, tag: u32, args: &Args) -> Ret {
    let Some((class, slot, &(iface, name, _, returns))) = com::method(tag) else {
        return Ret::eax(E_NOTIMPL);
    };
    let routes = routes();
    let (route, counter) = routes.slots[routes.base[class] + slot];
    match route {
        // calls back into the game, which creates the devices: outside
        // the layer's lock
        Route::EnumDevices => return crate::stand_ins::dinput_enum_devices(e, args),
        // the real device's objects to the game's callback, outside the
        // lock too
        Route::EnumObjects => return crate::input::enum_objects(e, args),
        _ => {}
    }
    crate::perf::count(crate::perf::Count::Methods, 1);
    let shared = Arc::clone(e.shared());
    let mut slot = lock_layer(&shared);
    let perf = crate::perf::span(crate::perf::Kind::D3d11);
    let Some(g) = slot.as_mut() else {
        return Ret::eax(E_NOTIMPL);
    };
    g.counts.0[usize::from(counter)] += 1;
    let mut padded = [0u32; 12];
    let a = padded_words(&mut padded, &args.stack);
    let r = match route {
        Route::AddRef => Some(g.add_ref(a[0])),
        Route::Release => Some(g.release(a[0])),
        Route::Context(c) => g.context_call(e, c, name, a),
        _ => g.call(e, class, iface, name, a),
    };
    log_call(g, class, name, &args.stack, r);
    let ret = method_ret(returns, r);
    // a `Present` that queued its frame for the render worker waits for
    // the frame before it here, with the layer's lock released
    drop(slot);
    drop(perf);
    async_backend::wait_for_pending_present();
    ret
}

/// The layer's lock, the wait for it kept apart in the frame time window
/// (the main and the render thread both call in here): a wait named
/// `gfx_lock`.
fn lock_layer(shared: &Shared) -> MutexGuard<'_, Option<Gfx>> {
    if crate::perf::on() {
        match shared.gfx.try_lock() {
            Some(slot) => slot,
            None => {
                let t = std::time::Instant::now();
                let slot = shared.gfx.lock();
                crate::perf::blocked("gfx_lock", 0, 0, false, t, t.elapsed());
                slot
            }
        }
    } else {
        shared.gfx.lock()
    }
}

/// The stack words, with zeros up to 12 (the longest method reads 10).
#[inline]
fn padded_words<'a>(padded: &'a mut [u32; 12], stack: &'a [u32]) -> &'a [u32] {
    if stack.len() >= padded.len() {
        stack
    } else {
        padded[..stack.len()].copy_from_slice(stack);
        padded
    }
}

/// The text log's line for one call (the first [`LOG_LINES`] calls).
fn log_call(g: &mut Gfx, class: usize, name: &str, stack: &[u32], r: Option<u32>) {
    if g.log.len() >= LOG_LINES {
        return;
    }
    let shown = &stack[1..];
    let line = match r {
        Some(v) => format!(
            "{}#{:x} {}::{name}({}) -> {v:#x}",
            g.presents,
            stack[0],
            CLASSES[class].1,
            hex_list(shown)
        ),
        None => format!(
            "{}#{:x} {}::{name}({})",
            g.presents,
            stack[0],
            CLASSES[class].1,
            hex_list(shown)
        ),
    };
    g.log.push(line);
}

/// What a method returns, as its declaration says.
#[inline]
fn method_ret(returns: Returns, r: Option<u32>) -> Ret {
    match returns {
        Returns::Hresult | Returns::Word => Ret::eax(r.unwrap_or(S_OK)),
        Returns::Float => Ret::st0(f64::from(f(r.unwrap_or(0)))),
        Returns::Void => Ret::VOID,
    }
}

/// The vtable slot [`direct`] serves for a call to `addr`: `Some` for the
/// stub of an immediate-context method, `AddRef` or `Release`; `None` for
/// any other address and for the methods that run on the generic path
/// ([`method`]).
#[inline]
pub(crate) fn direct_slot(slot: &Slot, addr: u32) -> Option<usize> {
    let i = slot.stub_index(addr)?;
    routes().direct.get(i)?.as_ref()?;
    direct_on().then_some(i)
}

/// Whether the direct path is on: it is, unless `FFX_HOST_GFX_DIRECT=0`
/// sends every COM call down the generic trap path (a diagnostic for
/// timing one against the other).
fn direct_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| direct_enabled(std::env::var("FFX_HOST_GFX_DIRECT").ok().as_deref()))
}

/// [`direct_on`] for the value of `FFX_HOST_GFX_DIRECT` (`None`: unset).
fn direct_enabled(var: Option<&str>) -> bool {
    var != Some("0")
}

#[cfg(test)]
thread_local! {
    /// The calls [`direct`] served on this thread.
    static DIRECT_CALLS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// [`method`] for the call to slot `index` ([`direct_slot`]) with the
/// stack words `stack` as they are: what `ffx_bridge::route` hands over
/// without building [`Args`] or looking the address up. The same lock,
/// counts, log and result; the executor is only read (its memory), so the
/// layer's lock is taken from the executor's own `Shared` with no `Arc`
/// clone.
pub(crate) fn direct(e: &Exec, index: usize, stack: &[u32]) -> Ret {
    let Some(&Some(d)) = routes().direct.get(index) else {
        return Ret::eax(E_NOTIMPL);
    };
    if stack.is_empty() {
        return Ret::eax(E_NOTIMPL);
    }
    #[cfg(test)]
    DIRECT_CALLS.with(|n| n.set(n.get() + 1));
    crate::perf::count(crate::perf::Count::Methods, 1);
    let mut slot = lock_layer(e.shared());
    let perf = crate::perf::span(crate::perf::Kind::D3d11);
    let Some(g) = slot.as_mut() else {
        return Ret::eax(E_NOTIMPL);
    };
    g.counts.0[usize::from(d.counter)] += 1;
    let mut padded = [0u32; 12];
    let a = padded_words(&mut padded, stack);
    let r = match d.route {
        Route::AddRef => Some(g.add_ref(a[0])),
        Route::Release => Some(g.release(a[0])),
        Route::Context(c) => g.context_call(e, c, d.name, a),
        _ => {
            // `routes().direct` holds only the three routes above
            debug_assert!(false, "direct: a route it does not serve");
            None
        }
    };
    log_call(g, usize::from(d.class), d.name, stack, r);
    let ret = method_ret(d.returns, r);
    // a `Present` that queued its frame for the render worker waits for
    // the frame before it here, with the layer's lock released
    drop(slot);
    drop(perf);
    async_backend::wait_for_pending_present();
    ret
}

fn hex_list(w: &[u32]) -> String {
    w.iter()
        .map(|v| format!("{v:#x}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `D3D11CreateDeviceAndSwapChain(adapter, driver, software, flags,
/// levels, n, sdk, &desc, &swap chain, &device, &level, &context)`: the
/// layer's device and swap chain.
pub fn create_device_and_swap_chain(e: &mut Exec, args: &Args) -> Ret {
    let a = |i: usize| args.stack.get(i).copied().unwrap_or(0);
    if a(7) == 0 {
        return Ret::eax(E_INVALIDARG);
    }
    let desc = SwapChainDesc(e.mem().read(a(7)));
    create(e, Some(desc), a(3), [a(8), a(9), a(10), a(11)])
}

/// `DirectInput8Create(instance, version, riid, &out, outer)`: the
/// `DirectInput` object, on the layer's COM objects (made with the
/// device, which the game creates first).
pub fn direct_input8_create(e: &mut Exec, args: &Args) -> Ret {
    let out = args.stack.get(3).copied().unwrap_or(0);
    let shared = Arc::clone(e.shared());
    let mut slot = shared.gfx.lock();
    let Some(g) = slot.as_mut() else {
        e.stats
            .milestones
            .push("DirectInput8Create before the D3D11 device: refused".into());
        crate::log::note_always("input: DirectInput8Create before the D3D11 device: refused");
        return Ret::eax(com::E_FAIL);
    };
    if out == 0 {
        return Ret::eax(E_POINTER);
    }
    let h = g.com.create(e, class::DINPUT);
    e.mem().write(out, h);
    g.note(&format!("DirectInput8Create -> {h:#x}"));
    crate::log::note_always(&format!(
        "input: DirectInput8Create -> {h:#x} (real devices: {})",
        crate::input::real()
    ));
    Ret::eax(S_OK)
}

/// `D3D11CreateDevice(adapter, driver, software, flags, levels, n, sdk,
/// &device, &level, &context)` asked for a device: the layer's device
/// (and a swap chain nobody asked for, never handed out).
pub fn create_device(e: &mut Exec, args: &Args) -> Ret {
    let a = |i: usize| args.stack.get(i).copied().unwrap_or(0);
    create(e, None, a(3), [0, a(7), a(8), a(9)])
}

fn create(e: &mut Exec, desc: Option<SwapChainDesc>, flags: u32, out: [u32; 4]) -> Ret {
    let shared = Arc::clone(e.shared());
    let mut slot = shared.gfx.lock();
    let config = shared.gfx.config();
    if slot.is_some() {
        // a second device: not on the game's path
        e.stats.milestones.push("a second D3D11 device".into());
        return Ret::eax(com::E_FAIL);
    }
    let d = desc.unwrap_or(SwapChainDesc([
        1920, 1080, 60, 1, 28, 0, 0, 1, 0, 0x20, 1, 0, 1, 0, 0,
    ]));
    let mut g = match Gfx::new(e, config, d, flags) {
        Ok(g) => g,
        Err(err) => {
            e.end(Stop::Failed(format!("gfx: {err}"), 0));
            return Ret::eax(com::E_FAIL);
        }
    };
    let hr = g.backend.create_device(&d, flags);
    if hr >> 31 != 0 {
        return Ret::eax(hr);
    }
    let mut mem = e.mem();
    let handles = [g.swap_chain, g.device, 0, g.context];
    for (i, &p) in out.iter().enumerate() {
        if p == 0 {
            continue;
        }
        if i == 2 {
            mem.write(p, FEATURE_LEVEL_11_0);
        } else {
            mem.write(p, handles[i]);
        }
    }
    g.note(&format!(
        "D3D11CreateDeviceAndSwapChain flags {flags:#x} desc {:x?} -> device {:#x} context {:#x} swap chain {:#x} ({})",
        d.0,
        g.device,
        g.context,
        g.swap_chain,
        g.backend.name()
    ));
    e.stats.milestones.push(format!(
        "D3D11 device and swap chain ({}, {} x {})",
        g.backend.name(),
        d.width(),
        d.height()
    ));
    *slot = Some(g);
    Ret::eax(S_OK)
}

/// The layer's part of the run's report: the back end, the frames, the
/// calls per method, the methods not handled, the live objects.
#[must_use]
pub fn report(exec: &Exec) -> String {
    use std::fmt::Write as _;
    let slot = exec.shared().gfx.lock();
    let Some(g) = slot.as_ref() else {
        return "gfx: no device\n".into();
    };
    let mut out = String::new();
    let counts = g.counts.by_name();
    let calls: u64 = counts.values().sum();
    let _ = writeln!(
        out,
        "gfx: {} back end, {} presents, {calls} calls, {} methods",
        g.backend_name(),
        g.presents,
        counts.len()
    );
    for (i, (d, c, k)) in g.frame_sizes.iter().enumerate() {
        if d + c + k > 0 {
            let _ = writeln!(
                out,
                "  frame {i}: {d} draws, {c} clears, {k} texture copies"
            );
        }
    }
    let _ = writeln!(out, "gfx calls:");
    for (m, n) in &counts {
        let _ = writeln!(out, "  {n:>8}  {m}");
    }
    let _ = writeln!(out, "gfx unhandled: {:?}", g.unhandled);
    let _ = writeln!(out, "gfx live objects: {:?}", g.census());
    out
}

/// Writes the layer's recording into `dir`: `capture.ffxgfx` (the
/// stream after `ffx_gfx::CAPTURE_MAGIC`, as the hook writes it) and
/// `calls.txt` (the text log).
///
/// # Errors
/// When a file can't be written.
pub fn write(exec: &Exec, dir: &std::path::Path) -> std::io::Result<()> {
    write_shared(exec.shared(), dir)
}

/// [`write`] from any thread (the harness's `gfxcapture`).
///
/// # Errors
/// When a file can't be written.
pub fn write_shared(shared: &crate::exec::Shared, dir: &std::path::Path) -> std::io::Result<()> {
    let slot = shared.gfx.lock();
    let Some(g) = slot.as_ref() else {
        return Ok(());
    };
    std::fs::create_dir_all(dir)?;
    let mut file = ffx_gfx::CAPTURE_MAGIC.to_vec();
    file.extend(g.stream());
    std::fs::write(dir.join("capture.ffxgfx"), file)?;
    let mut text = g.log().join("\n");
    text.push('\n');
    std::fs::write(dir.join("calls.txt"), text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::Conv;

    #[test]
    fn the_async_backend_variable_is_off_only_for_its_off_words() {
        for off in [
            "0", "off", "OFF", "Off", "false", "FALSE", "no", "No", " 0 ", "off\r",
        ] {
            assert!(
                !async_backend_env_on(Some(off)),
                "{off:?} should turn it off"
            );
        }
        assert!(async_backend_env_on(None));
        for on in ["", " ", "1", "on", "true", "yes", "2", "nope", "00", "offf"] {
            assert!(async_backend_env_on(Some(on)), "{on:?} should leave it on");
        }
    }

    #[test]
    fn the_render_worker_is_the_default_but_not_for_gates_replays_traces_or_vr() {
        let plain = Config::default();
        assert!(async_backend_allowed(&plain, "wgpu", true, false, false));
        assert!(!async_backend_allowed(&plain, "wgpu", false, false, false));
        assert!(!async_backend_allowed(
            &plain,
            "null (recording)",
            true,
            false,
            false
        ));
        let gate = Config {
            gate: true,
            ..Config::default()
        };
        assert!(!async_backend_allowed(&gate, "wgpu", true, false, false));
        let replay = Config {
            stop_after_presents: Some(300),
            ..Config::default()
        };
        assert!(!async_backend_allowed(&replay, "wgpu", true, false, false));
        assert!(!async_backend_allowed(&plain, "wgpu", true, true, false));
        assert!(!async_backend_allowed(&plain, "wgpu", true, false, true));
    }

    #[test]
    fn fresh_tracker_ignores_writes_before_its_first_complete_boundary() {
        let mut fresh = FreshWrites::default();
        assert!(fresh.start());
        fresh.write();
        let start = Instant::now();
        fresh.present(start); // baseline boundary: discard the partial interval
        fresh.write();
        fresh.present(start + Duration::from_millis(12));
        let report = fresh.stop().unwrap();
        assert_eq!(report.measured_presents, 1);
        assert_eq!(report.fresh_presents, 1);
        assert_eq!(report.write_commands, 1);
        assert_eq!(report.elapsed, Duration::from_millis(12));
    }

    #[test]
    fn fresh_tracker_counts_one_fresh_present_and_resets_after_stale_ones() {
        let mut fresh = FreshWrites::default();
        assert!(fresh.start());
        let start = Instant::now();
        fresh.present(start);
        fresh.present(start + Duration::from_millis(5));
        fresh.write();
        fresh.write();
        fresh.present(start + Duration::from_millis(20));
        fresh.present(start + Duration::from_millis(27));
        let report = fresh.stop().unwrap();
        assert_eq!(report.measured_presents, 3);
        assert_eq!(report.fresh_presents, 1);
        assert_eq!(report.write_commands, 2);
        assert_eq!(report.elapsed, Duration::from_millis(27));
    }

    #[test]
    fn fresh_tracker_is_idle_until_started_and_rejects_a_second_start() {
        let mut fresh = FreshWrites::default();
        fresh.write();
        fresh.present(Instant::now());
        assert!(fresh.stop().is_none());
        assert!(fresh.start());
        assert!(!fresh.start());
    }

    #[test]
    fn fresh_tracker_discards_partial_stop_and_restart_is_clean() {
        let mut fresh = FreshWrites::default();
        assert!(fresh.start());
        fresh.present(Instant::now());
        fresh.write(); // incomplete interval when stopped
        assert_eq!(fresh.stop(), Some(FreshReport::default()));

        assert!(fresh.start());
        let start = Instant::now();
        fresh.present(start);
        fresh.present(start + Duration::from_millis(6));
        let report = fresh.stop().unwrap();
        assert_eq!(report.measured_presents, 1);
        assert_eq!(report.fresh_presents, 0);
        assert_eq!(report.write_commands, 0);
        assert_eq!(report.elapsed, Duration::from_millis(6));
    }

    #[test]
    fn texture_subresources_follow_d3d11_order_and_block_sizes() {
        // 256 x 128 BC3, full chain, 2 slices
        let d = [256, 128, 0, 2, 77, 1, 0, 0, 8, 0, 0];
        let s = texture_subs(2, &d);
        assert_eq!(s.len(), 18);
        assert_eq!(s[0], (64 * 16, 32, 1));
        assert_eq!(s[8], (16, 1, 1)); // 1 x 1: one block
        assert_eq!(s[9], s[0]);
        // R8G8B8A8 64 x 64, one mip
        assert_eq!(
            texture_subs(2, &[64, 64, 1, 1, 28, 1, 0, 0, 8, 0, 0]),
            vec![(256, 64, 1)]
        );
    }

    /// render1 (2026-12-01): the immediate context's methods, `AddRef` and
    /// `Release` reach the layer from `ffx_bridge::route::call` on
    /// `direct`, with the words as they are. Run on an executor and on
    /// the reference one (which takes every call down the generic trap
    /// path), the same calls leave the same results, call counts, text
    /// log and bound state; a stopped thread unwinds its caller on both.
    /// Needs `FFX_GAME_DIR` (the arena of a booted image).
    #[test]
    fn the_direct_path_serves_a_com_call_as_the_trap_path_does() {
        use ffx_bridge::route::{self, Float, Raw};
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("FFX_GAME_DIR is not set; skipping");
            return;
        };
        let desc = SwapChainDesc([1280, 720, 60, 1, 0x1c, 0, 0, 1, 0, 0x20, 1, 0, 1, 0, 0]);
        let run = |reference: bool| {
            let mut e = crate::boot(&std::path::Path::new(&dir).join("FFX.exe")).unwrap();
            e.reference = reference;
            let config = Config {
                backend: Choice::Null,
                no_record: true,
                ..Config::default()
            };
            let g = Gfx::new(&e, config, desc, 0).unwrap();
            let (device, context) = (g.device, g.context);
            *e.shared().gfx.lock() = Some(g);
            // the stub of a method of `obj`'s class, from its vtable
            let stub = |e: &Exec, obj: u32, method: &str| -> u32 {
                let class = e.mem().read::<u32>(obj + 4) as usize;
                let slot = CLASSES[class].2.iter().position(|m| m.1 == method).unwrap();
                let vtable: u32 = e.mem().read(obj);
                e.mem().read(vtable + 4 * u32::try_from(slot).unwrap())
            };
            let at = e.alloc(64);
            e.mem().write(at, [0x10u32, 0x20]); // two buffers
            e.mem().write(at + 8, [16u32, 32]); // their strides
            e.mem().write(at + 16, [0u32, 4]); // their offsets
            let calls: Vec<(u32, Vec<u32>)> = vec![
                (stub(&e, context, "AddRef"), vec![context]),
                (
                    stub(&e, context, "IASetPrimitiveTopology"),
                    vec![context, 4],
                ),
                (
                    stub(&e, context, "IASetVertexBuffers"),
                    vec![context, 1, 2, at, at + 8, at + 16],
                ),
                (
                    stub(&e, context, "VSSetShader"),
                    vec![context, 0x1234, 0, 0],
                ),
                (stub(&e, context, "Release"), vec![context]),
                (stub(&e, device, "AddRef"), vec![device]),
                (stub(&e, device, "Release"), vec![device]),
                // a method that is not on the direct path: the generic one
                // on both
                (
                    stub(&e, device, "GetImmediateContext"),
                    vec![device, at + 32],
                ),
            ];
            DIRECT_CALLS.with(|n| n.set(0));
            let me: &mut dyn route::Router = &mut e;
            // SAFETY: the executor outlives the guard and is used only
            // through the router while it is set.
            let guard = unsafe { route::enter(std::ptr::NonNull::from(me)) };
            let raws: Vec<Raw> = calls
                .iter()
                .map(|(addr, words)| route::call(*addr, Conv::Stdcall, 0, 0, words, Float::None))
                .collect();
            drop(guard);
            let served = DIRECT_CALLS.with(std::cell::Cell::get);
            let state = |e: &Exec| {
                let slot = e.shared().gfx.lock();
                let g = slot.as_ref().unwrap();
                (
                    g.counts.by_name(),
                    g.log.clone(),
                    g.bound.topology,
                    g.bound.vs,
                    g.bound.vertex[..3].to_vec(),
                )
            };
            let after_calls = state(&e);
            // a stopped thread: the call unwinds its caller, the layer is
            // left alone
            e.end(Stop::Returned);
            let me: &mut dyn route::Router = &mut e;
            // SAFETY: as above.
            let guard = unsafe { route::enter(std::ptr::NonNull::from(me)) };
            let stopped = std::panic::catch_unwind(|| {
                route::call(calls[1].0, Conv::Stdcall, 0, 0, &[context, 5], Float::None)
            });
            drop(guard);
            let halted = stopped.is_err_and(|p| p.is::<crate::exec::Halted>());
            (raws, served, after_calls, state(&e), halted)
        };
        let new = run(false);
        let old = run(true);
        assert_eq!(new.0, old.0, "the results");
        assert_eq!(new.2, old.2, "the layer after the calls");
        assert_eq!(new.3, old.3, "the layer after the stop");
        assert!(new.4 && old.4, "the stopped thread unwinds its caller");
        // the five methods on the context and the device's `AddRef` and
        // `Release` went the short way, `GetImmediateContext` and the reference
        // executor's every call the long one
        assert_eq!((new.1, old.1), (7, 0));
        assert_eq!(new.2.0["ID3D11DeviceContext::IASetPrimitiveTopology"], 1);
        assert_eq!(new.2.2, 4);
    }

    /// The edges of the direct path, each against the reference executor
    /// (every call down the trap path): a float-returning method, a stack
    /// of twelve words and more, an empty stack, a layer that is not made
    /// (`E_NOTIMPL`), and a convention other than stdcall (declined, so
    /// the generic path serves it). Needs `FFX_GAME_DIR`.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn the_direct_path_agrees_with_the_trap_path_at_its_edges() {
        use ffx_bridge::route::{self, Float};
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("FFX_GAME_DIR is not set; skipping");
            return;
        };
        let desc = SwapChainDesc([1280, 720, 60, 1, 0x1c, 0, 0, 1, 0, 0x20, 1, 0, 1, 0, 0]);
        let run = |reference: bool, made: bool| {
            let mut e = crate::boot(&std::path::Path::new(&dir).join("FFX.exe")).unwrap();
            e.reference = reference;
            let config = Config {
                backend: Choice::Null,
                no_record: true,
                ..Config::default()
            };
            let g = Gfx::new(&e, config, desc, 0).unwrap();
            let context = g.context;
            if made {
                *e.shared().gfx.lock() = Some(g);
            }
            let stub = |e: &Exec, method: &str| -> u32 {
                let slot = CLASSES[class::CONTEXT]
                    .2
                    .iter()
                    .position(|m| m.1 == method)
                    .unwrap();
                let vtable: u32 = e.mem().read(context);
                e.mem().read(vtable + 4 * u32::try_from(slot).unwrap())
            };
            let long: Vec<u32> = [context, 0x1234, 0, 0]
                .into_iter()
                .chain((0..9).map(|i| 0x100 + i))
                .collect();
            // (address, convention, words, float)
            let mut calls = vec![
                (
                    stub(&e, "GetResourceMinLOD"),
                    Conv::Stdcall,
                    vec![context, 0x10],
                    Float::F32,
                ),
                (
                    stub(&e, "VSSetShader"),
                    Conv::Stdcall,
                    long[..12].to_vec(),
                    Float::None,
                ),
                (stub(&e, "VSSetShader"), Conv::Stdcall, long, Float::None),
                (
                    stub(&e, "IASetPrimitiveTopology"),
                    Conv::Stdcall,
                    vec![context, 4],
                    Float::None,
                ),
                (
                    stub(&e, "IASetPrimitiveTopology"),
                    Conv::Thiscall,
                    vec![context, 5],
                    Float::None,
                ),
                (
                    stub(&e, "IASetPrimitiveTopology"),
                    Conv::Cdecl,
                    vec![context, 6],
                    Float::None,
                ),
            ];
            if !made {
                // the layer's own `Gfx::new` did not store it: no layer
                calls.push((
                    stub(&e, "AddRef"),
                    Conv::Stdcall,
                    vec![context],
                    Float::None,
                ));
            }
            let mut empty = Vec::new();
            if !made {
                // an empty stack takes the generic path (which, with no
                // layer, answers before it reads a word)
                empty.push((
                    stub(&e, "IASetPrimitiveTopology"),
                    Conv::Stdcall,
                    vec![],
                    Float::None,
                ));
            }
            DIRECT_CALLS.with(|n| n.set(0));
            let me: &mut dyn route::Router = &mut e;
            // SAFETY: the executor outlives the guard and is used only
            // through the router while it is set.
            let guard = unsafe { route::enter(std::ptr::NonNull::from(me)) };
            let raws: Vec<_> = calls
                .iter()
                .chain(&empty)
                .map(|(addr, conv, words, float)| route::call(*addr, *conv, 0, 0, words, *float))
                .collect();
            drop(guard);
            let served = DIRECT_CALLS.with(std::cell::Cell::get);
            let after = e.shared().gfx.lock().as_ref().map(|g| {
                (
                    g.counts.by_name(),
                    g.log.clone(),
                    g.bound.topology,
                    g.bound.vs,
                )
            });
            // (as text: a NaN `ST0` is not equal to itself)
            (format!("{raws:?}"), served, after)
        };
        // with the layer: the five stdcall calls go the short way (the
        // thiscall and cdecl ones do not)
        let (new, old) = (run(false, true), run(true, true));
        assert_eq!(new.0, old.0, "the results");
        assert_eq!(new.2, old.2, "the layer after the calls");
        assert_eq!((new.1, old.1), (4, 0), "the calls served direct");
        // with no layer: `E_NOTIMPL` on both, the empty stack declined
        let (new, old) = (run(false, false), run(true, false));
        assert_eq!(new.0, old.0, "the results with no layer");
        assert!(new.0.starts_with(&format!("[Raw {{ eax: {E_NOTIMPL}")));
        assert_eq!((new.1, old.1), (5, 0), "the calls served direct");
    }

    /// `FFX_HOST_GFX_DIRECT=0` (and only `0`) turns the direct path off.
    /// The switch is read once per process, so the parse is what is tested.
    #[test]
    fn the_direct_switch_reads_zero_as_off() {
        assert!(direct_enabled(None));
        assert!(direct_enabled(Some("1")));
        assert!(direct_enabled(Some("")));
        assert!(!direct_enabled(Some("0")));
    }

    /// What a COM call costs through `ffx_bridge::route::call`: the direct
    /// path against the generic trap path (the reference executor), on
    /// the immediate context's state setters, best of five runs of
    /// 200,000 calls. Ignored (a timing, not a check): run it in a release
    /// build with `-- --ignored --nocapture`. Needs `FFX_GAME_DIR`.
    #[test]
    #[ignore = "a micro-benchmark"]
    fn bench_com_call_paths() {
        const N: u32 = 200_000;
        use ffx_bridge::route::{self, Float};
        use std::hint::black_box;
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("FFX_GAME_DIR is not set; skipping");
            return;
        };
        let desc = SwapChainDesc([1280, 720, 60, 1, 0x1c, 0, 0, 1, 0, 0x20, 1, 0, 1, 0, 0]);
        let mut e = crate::boot(&std::path::Path::new(&dir).join("FFX.exe")).unwrap();
        let config = Config {
            backend: Choice::Null,
            no_record: true,
            ..Config::default()
        };
        let g = Gfx::new(&e, config, desc, 0).unwrap();
        let context = g.context;
        *e.shared().gfx.lock() = Some(g);
        let stub = |e: &Exec, method: &str| -> u32 {
            let slot = CLASSES[class::CONTEXT]
                .2
                .iter()
                .position(|m| m.1 == method)
                .unwrap();
            let vtable: u32 = e.mem().read(context);
            e.mem().read(vtable + 4 * u32::try_from(slot).unwrap())
        };
        let calls = [
            (stub(&e, "IASetPrimitiveTopology"), vec![context, 4]),
            (stub(&e, "VSSetShader"), vec![context, 0x1234, 0, 0]),
            (
                stub(&e, "OMSetBlendState"),
                vec![context, 0, 0, 0xffff_ffff],
            ),
            (stub(&e, "RSSetState"), vec![context, 0]),
        ];
        for reference in [false, true, false, true] {
            e.reference = reference;
            let mut best = f64::MAX;
            for _ in 0..5 {
                let me: &mut dyn route::Router = &mut e;
                // SAFETY: the executor outlives the guard and is used only
                // through the router while it is set.
                let guard = unsafe { route::enter(std::ptr::NonNull::from(me)) };
                let t = Instant::now();
                for i in 0..N {
                    let (addr, words) = &calls[i as usize % calls.len()];
                    black_box(route::call(
                        black_box(*addr),
                        Conv::Stdcall,
                        black_box(context),
                        0,
                        black_box(words),
                        Float::None,
                    ));
                }
                best = best.min(t.elapsed().as_secs_f64() * 1e9 / f64::from(N));
                drop(guard);
            }
            println!(
                "bench com call {} {best:.1} ns",
                if reference { "generic" } else { "direct " }
            );
        }
    }

    /// The `UpdateBuffer`s of this frame so far: (buffer, offset, bytes).
    fn updates(g: &Gfx) -> Vec<(u32, u32, Vec<u8>)> {
        g.cmds
            .iter()
            .filter_map(|c| match c {
                Cmd::UpdateBuffer { id, offset, data } => Some((*id, *offset, data.clone())),
                _ => None,
            })
            .collect()
    }

    /// m5 gates (2026-11-15): without the recording (`ffx-rust.exe`'s
    /// default), a gate capture's frames carried no `UpdateBuffer`, so its
    /// draws read the rings as they were at the window's start (the
    /// previous frame's vertices, or the arena's fill where nothing had
    /// been written yet) and every scene gate failed on ring contents.
    /// While a capture waits for its presents, the dynamic buffers'
    /// changes go into the frame again, from their bytes at the window's
    /// start; other buffers and other times stay without the compare.
    /// Needs `FFX_GAME_DIR` (the arena of a booted image).
    #[test]
    fn a_gate_capture_carries_the_rings_updates() {
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("FFX_GAME_DIR is not set; skipping");
            return;
        };
        let e = crate::boot(&std::path::Path::new(&dir).join("FFX.exe")).unwrap();
        let config = Config {
            backend: Choice::Null,
            no_record: true,
            gate: true,
            ..Config::default()
        };
        let desc = SwapChainDesc([1280, 720, 60, 1, 0x1c, 0, 0, 1, 0, 0x20, 1, 0, 1, 0, 0]);
        let mut g = Gfx::new(&e, config, desc, 0).unwrap();
        let at = e.alloc(64);
        let make = |g: &mut Gfx, usage: u32, cpu: u32| -> u32 {
            e.mem().write(at, [64u32, usage, 1, cpu, 0, 0]);
            assert_eq!(g.create_buffer(&e, &[g.device, at, 0, at + 32]), S_OK);
            e.mem().read(at + 32)
        };
        let ring = make(&mut g, 2, 0x1_0000);
        let fixed = make(&mut g, 0, 0);
        // writes `bytes` at `offset` of the ring through a map
        let write = |g: &mut Gfx, offset: u32, bytes: &[u8]| {
            let out = at + 48;
            assert_eq!(g.map(&e, &[g.context, ring, 0, 5, 0, out]), S_OK);
            let p: u32 = e.mem().read(out);
            e.mem().write_bytes(p + offset, bytes);
            g.unmap(&e, &[g.context, ring, 0]);
        };
        // no capture: no compare, no update
        write(&mut g, 0, &[1; 8]);
        assert_eq!(updates(&g), Vec::new());
        let (tx, rx) = std::sync::mpsc::channel();
        let opts = gate::Options::parse(&["d", "hash", "frames", "1"]).unwrap();
        g.gate_arm(&e.mem(), opts, 5, tx).unwrap();
        // armed: the span changed since the window's start, nothing more
        write(&mut g, 16, &[2; 4]);
        write(&mut g, 16, &[2; 4]);
        assert_eq!(updates(&g), vec![(ring, 16, vec![2; 4])]);
        // a buffer that is not a ring: no update without the recording
        e.mem().write_bytes(at, &[3; 16]);
        g.update(&e, &[g.context, fixed, 0, 0, at, 0, 0]);
        assert_eq!(updates(&g).len(), 1);
        drop(rx);
    }

    /// w4-heap (2026-11-30): every `CreateBuffer` took a copy of the
    /// buffer from the game's heap and nothing gave it back, so each map
    /// change left its models' vertex and index buffers there. An
    /// immutable buffer now has no copy unless the recording or a gate
    /// store reads it: creating one moves the heap by its COM block
    /// alone. Other buffers keep theirs, with the first bytes. The game
    /// maps some immutable buffers all the same (D3D11 refuses; the layer
    /// has always answered): such a one gets its copy then, with the
    /// bytes it had, and gives it back when released.
    /// Needs `FFX_GAME_DIR` (the arena of a booted image).
    #[test]
    fn an_immutable_buffer_takes_no_heap_for_its_bytes() {
        const SIZE: u32 = 0x1_0010;
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("FFX_GAME_DIR is not set; skipping");
            return;
        };
        let desc = SwapChainDesc([1280, 720, 60, 1, 0x1c, 0, 0, 1, 0, 0x20, 1, 0, 1, 0, 0]);
        for gate in [false, true] {
            let e = crate::boot(&std::path::Path::new(&dir).join("FFX.exe")).unwrap();
            let config = Config {
                backend: Choice::Null,
                no_record: true,
                gate,
                ..Config::default()
            };
            let mut g = Gfx::new(&e, config, desc, 0).unwrap();
            let at = e.alloc(64);
            let init = e.alloc(SIZE);
            e.mem().write_bytes(init, &vec![7u8; SIZE as usize]);
            e.mem().write(at + 24, [init, 0u32, 0]);
            let used = || e.shared().heap.lock().unwrap().stats().0;
            let make = |g: &mut Gfx, usage: u32| -> u32 {
                e.mem().write(at, [SIZE, usage, 1, 0, 0, 0]);
                assert_eq!(g.create_buffer(&e, &[g.device, at, at + 24, at + 40]), S_OK);
                e.mem().read(at + 40)
            };
            let before = used();
            let fixed = make(&mut g, 1);
            let r = &g.resources[&fixed];
            if gate {
                // a gate capture snapshots it: the copy stays
                assert!(used() - before >= SIZE);
                assert_eq!(bytes(&e.mem(), r.copy, SIZE), vec![7u8; SIZE as usize]);
                continue;
            }
            assert_eq!((r.copy, r.seen.len()), (0, SIZE as usize));
            // its COM object's block at most
            assert!(used() - before <= 32, "{}", used() - before);
            // a default buffer: its copy, with the first bytes
            let plain = make(&mut g, 0);
            let copy = g.resources[&plain].copy;
            assert!(used() - before >= SIZE);
            assert_eq!(bytes(&e.mem(), copy, SIZE), vec![7u8; SIZE as usize]);
            // copying from the immutable one gives its bytes
            let before = used();
            e.mem().write_bytes(copy, &[9u8; 16]);
            g.copy_contents(&e, plain, fixed);
            assert_eq!(bytes(&e.mem(), copy, SIZE), vec![7u8; SIZE as usize]);
            assert_eq!(used(), before);
            // mapped: a copy from here on, with its bytes
            assert_eq!(g.map(&e, &[g.context, fixed, 0, 1, 0, at + 44]), S_OK);
            let p: u32 = e.mem().read(at + 44);
            assert_eq!(bytes(&e.mem(), p, SIZE), vec![7u8; SIZE as usize]);
            g.unmap(&e, &[g.context, fixed, 0]);
            assert!(used() - before >= SIZE);
            // released: the copy and the bytes go
            assert_eq!(g.release(fixed), 0);
            g.presents += 2;
            g.free_released(&e, &mut None);
            let r = &g.resources[&fixed];
            assert_eq!((r.copy, r.seen.len()), (0, 0));
            assert_eq!(e.alloc(SIZE), p);
        }
    }

    /// Leak fix (2026-12-02): a released object is dropped from every table
    /// and its block goes back to the heap, [`FORGET_GRACE`] presents after
    /// its last `Release`; not while it is bound or mapped, or holds a
    /// reference again, and never with the recording or a gate store on
    /// (they name ids across the run). Needs `FFX_GAME_DIR`.
    #[test]
    fn a_released_object_is_forgotten_after_the_grace_period() {
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("FFX_GAME_DIR is not set; skipping");
            return;
        };
        let desc = SwapChainDesc([1280, 720, 60, 1, 0x1c, 0, 0, 1, 0, 0x20, 1, 0, 1, 0, 0]);
        // (no_record, gate): only the first forgets
        for (no_record, gate) in [(true, false), (false, false), (true, true)] {
            let e = crate::boot(&std::path::Path::new(&dir).join("FFX.exe")).unwrap();
            let config = Config {
                backend: Choice::Null,
                no_record,
                gate,
                ..Config::default()
            };
            let mut g = Gfx::new(&e, config, desc, 0).unwrap();
            let forgets = no_record && !gate;
            let at = e.alloc(64);
            let make = |g: &mut Gfx| -> u32 {
                e.mem().write(at, [256u32, 2, 1, 0x1_0000, 0, 0]);
                assert_eq!(g.create_buffer(&e, &[g.device, at, 0, at + 32]), S_OK);
                e.mem().read(at + 32)
            };
            let free = || e.shared().heap.lock().unwrap().stats().3;
            let (gone, bound, kept, again) =
                (make(&mut g), make(&mut g), make(&mut g), make(&mut g));
            let live = g.com.counts().0;
            let before = free();
            g.bound.vertex[0] = (bound, 16, 0);
            for id in [gone, bound, again] {
                assert_eq!(g.release(id), 0);
            }
            assert_eq!(g.forgettable.len(), if forgets { 3 } else { 0 });
            // not yet: the tables still name it (a stale pointer works)
            g.presents += FORGET_GRACE - 1;
            g.forget_released(&e, &mut None);
            assert!(g.resources.contains_key(&gone) && g.com.get(gone).is_some());
            // the game takes a reference again through a stale pointer
            g.com.add_ref(again);
            g.presents += 1;
            g.forget_released(&e, &mut None);
            if !forgets {
                // recording or gate: everything stays, nothing is queued
                assert!(g.resources.contains_key(&gone) && g.com.get(gone).is_some());
                assert_eq!((g.com.counts().0, g.forgotten), (live, 0));
                continue;
            }
            assert!(!g.resources.contains_key(&gone));
            assert!(g.com.get(gone).is_none());
            assert_eq!(g.com.counts().0, live - 1);
            assert!(free() >= before, "the block is the heap's again");
            // bound: kept, tried again; a live or re-referenced one: kept
            assert!(g.resources.contains_key(&bound) && g.com.get(bound).is_some());
            assert!(g.resources.contains_key(&again) && g.com.get(again).is_some());
            assert!(g.resources.contains_key(&kept));
            assert_eq!(g.forgotten, 1);
            assert_eq!(g.forgettable.len(), 1, "the bound one waits");
            // unbound: it goes one grace period later
            g.bound.vertex[0] = (0, 0, 0);
            g.presents += FORGET_GRACE;
            g.forget_released(&e, &mut None);
            assert!(!g.resources.contains_key(&bound) && g.com.get(bound).is_none());
            assert!(g.forgettable.is_empty());
            // a stale Release or AddRef of a forgotten object: no panic, 0
            assert_eq!(g.release(gone), 0);
            assert_eq!(g.com.add_ref(gone), 0);
            assert!(g.forgettable.is_empty());
            // the heap hands the block out again: a new object under the
            // old id is a new object, not the forgotten one
            let mut seen = false;
            for _ in 0..64 {
                let id = make(&mut g);
                seen |= id == gone || id == bound;
                if seen {
                    assert_eq!(g.com.get(id).map(|o| o.refs), Some(1));
                    assert!(g.resources.contains_key(&id));
                    break;
                }
            }
        }
    }

    /// Leak fix, review round: the paths the buffer test leaves out. A view
    /// released before its resource (the resource goes with the view's
    /// reference), a mapped resource (waits until unmapped), a bound state
    /// or sampler id (waits until unbound, so its id is not reused under a
    /// game that can still read it back), the id of a forgotten state
    /// reused by a new object, and the count of calls on forgotten
    /// objects. Needs `FFX_GAME_DIR`.
    #[test]
    #[allow(clippy::too_many_lines)] // one scenario a path
    fn a_released_view_a_mapped_resource_and_a_bound_state_are_forgotten_late() {
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("FFX_GAME_DIR is not set; skipping");
            return;
        };
        let desc = SwapChainDesc([1280, 720, 60, 1, 0x1c, 0, 0, 1, 0, 0x20, 1, 0, 1, 0, 0]);
        let e = crate::boot(&std::path::Path::new(&dir).join("FFX.exe")).unwrap();
        let config = Config {
            backend: Choice::Null,
            no_record: true,
            ..Config::default()
        };
        let mut g = Gfx::new(&e, config, desc, 0).unwrap();
        let at = e.alloc(64);
        let state_desc = e.alloc(264);
        e.mem().write_bytes(state_desc, &[0u8; 264]);
        let make = |g: &mut Gfx| -> u32 {
            e.mem().write(at, [256u32, 2, 1, 0x1_0000, 0, 0]);
            assert_eq!(g.create_buffer(&e, &[g.device, at, 0, at + 32]), S_OK);
            e.mem().read(at + 32)
        };
        let make_view = |g: &mut Gfx, r: u32| -> u32 {
            assert_eq!(
                g.create_view(&e, class::SRV, &[g.device, r, 0, at + 36]),
                S_OK
            );
            e.mem().read(at + 36)
        };
        let make_state = |g: &mut Gfx| -> u32 {
            assert_eq!(
                g.create_state(&e, StateKind::Blend, &[g.device, state_desc, at + 40]),
                S_OK
            );
            e.mem().read(at + 40)
        };
        let gone = |g: &Gfx, id: u32| {
            !g.resources.contains_key(&id)
                && !g.views.contains_key(&id)
                && !g.descs.contains_key(&id)
                && g.com.get(id).is_none()
        };

        // view path: the game releases the resource first, then the view;
        // the resource lives on through the view's reference
        let (res, other) = (make(&mut g), make(&mut g));
        let view = make_view(&mut g, res);
        assert_eq!(g.release(res), 1);
        assert_eq!(g.release(view), 0);
        // the view's last Release took the resource's last reference
        assert_eq!(g.com.get(res).map(|o| o.refs), Some(0));
        assert!(g.forgettable.iter().any(|&(id, _)| id == view));
        assert!(g.forgettable.iter().any(|&(id, _)| id == res));
        g.presents += FORGET_GRACE - 1;
        g.forget_released(&e, &mut None);
        assert!(!gone(&g, view) && !gone(&g, res));
        g.presents += 1;
        g.forget_released(&e, &mut None);
        assert!(
            gone(&g, view) && gone(&g, res),
            "view and resource go together"
        );
        assert!(g.forgettable.is_empty());
        // a view that still holds its resource keeps it, whatever the game
        // released
        let view2 = make_view(&mut g, other);
        assert_eq!(g.release(other), 1);
        g.presents += FORGET_GRACE;
        g.forget_released(&e, &mut None);
        assert!(g.resources.contains_key(&other) && g.com.get(view2).is_some());

        // mapped: waits while mapped, goes once unmapped
        let mapped = make(&mut g);
        assert_eq!(g.map(&e, &[g.context, mapped, 0, 4, 0, at + 44]), S_OK);
        assert!(g.maps.keys().any(|k| k.0 == mapped));
        assert_eq!(g.release(mapped), 0);
        g.presents += FORGET_GRACE;
        g.forget_released(&e, &mut None);
        assert!(g.resources.contains_key(&mapped) && g.com.get(mapped).is_some());
        assert_eq!(g.forgettable.len(), 1, "the mapped one waits");
        g.unmap(&e, &[g.context, mapped, 0]);
        g.presents += FORGET_GRACE;
        g.forget_released(&e, &mut None);
        assert!(gone(&g, mapped));

        // a bound state and a bound sampler id: kept while bound
        let state = make_state(&mut g);
        g.bound.blend = state;
        let sampler_like = make_state(&mut g);
        g.bound.ps_sampler[3] = sampler_like;
        assert_eq!(g.release(state), 0);
        assert_eq!(g.release(sampler_like), 0);
        g.presents += FORGET_GRACE;
        g.forget_released(&e, &mut None);
        assert!(g.descs.contains_key(&state) && g.com.get(state).is_some());
        assert!(g.descs.contains_key(&sampler_like) && g.com.get(sampler_like).is_some());
        g.bound.blend = 0;
        g.bound.ps_sampler[3] = 0;
        g.presents += FORGET_GRACE;
        g.forget_released(&e, &mut None);
        assert!(gone(&g, state) && gone(&g, sampler_like));

        // calls on forgotten ids: 0, counted, named once
        assert_eq!(g.stale, 0);
        assert_eq!(g.release(state), 0);
        assert_eq!(g.add_ref(state), 0);
        assert_eq!(g.stale, 2);
        assert_eq!(
            g.unhandled
                .iter()
                .filter(|n| n.contains("forgotten or unknown"))
                .count(),
            1
        );

        // the block goes back to the heap: a new object under the id of a
        // forgotten state is a buffer, with none of the state's entries
        let mut seen = false;
        for _ in 0..64 {
            let id = make(&mut g);
            if id == state || id == sampler_like {
                assert_eq!(g.com.get(id).map(|o| o.refs), Some(1));
                assert!(g.resources.contains_key(&id));
                assert!(!g.descs.contains_key(&id), "no stale state description");
                seen = true;
                break;
            }
        }
        assert!(seen, "the heap reused a forgotten state's block");

        // a backlog goes FORGET_BATCH a Present
        let backlog: Vec<u32> = (0..FORGET_BATCH * 2 + 10).map(|_| make(&mut g)).collect();
        let before = g.forgotten;
        for &id in &backlog {
            assert_eq!(g.release(id), 0);
        }
        g.presents += FORGET_GRACE;
        g.forget_released(&e, &mut None);
        assert_eq!(g.forgotten - before, FORGET_BATCH as u64);
        g.forget_released(&e, &mut None);
        assert_eq!(g.forgotten - before, 2 * FORGET_BATCH as u64);
        g.forget_released(&e, &mut None);
        assert_eq!(g.forgotten - before, backlog.len() as u64);
        assert!(g.forgettable.is_empty());
    }

    /// Cost of the per-`Present` housekeeping with a steady stream of
    /// releases (a loading map releases about 12,400 objects over a few
    /// seconds): `cargo test ... -- --ignored --nocapture`. Needs
    /// `FFX_GAME_DIR`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn forget_and_free_released_cost_per_present() {
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("FFX_GAME_DIR is not set; skipping");
            return;
        };
        let desc = SwapChainDesc([1280, 720, 60, 1, 0x1c, 0, 0, 1, 0, 0x20, 1, 0, 1, 0, 0]);
        let e = crate::boot(&std::path::Path::new(&dir).join("FFX.exe")).unwrap();
        let config = Config {
            backend: Choice::Null,
            no_record: true,
            ..Config::default()
        };
        let mut g = Gfx::new(&e, config, desc, 0).unwrap();
        let at = e.alloc(64);
        let mut worst = std::time::Duration::ZERO;
        let mut total = std::time::Duration::ZERO;
        let frames = 3_000u32;
        for _ in 0..frames {
            // 100 objects a frame, as a loading map does at its busiest
            for _ in 0..100 {
                e.mem().write(at, [256u32, 2, 1, 0x1_0000, 0, 0]);
                assert_eq!(g.create_buffer(&e, &[g.device, at, 0, at + 32]), S_OK);
                let id: u32 = e.mem().read(at + 32);
                assert_eq!(g.release(id), 0);
            }
            g.presents += 1;
            let t = std::time::Instant::now();
            let mut bound = None;
            g.free_released(&e, &mut bound);
            g.forget_released(&e, &mut bound);
            let d = t.elapsed();
            total += d;
            worst = worst.max(d);
        }
        eprintln!(
            "housekeeping per Present over {frames} frames, 100 releases each: mean {:?}, worst {:?}; forgotten {}, queued {}",
            total / frames,
            worst,
            g.forgotten,
            g.forgettable.len()
        );
        // a whole map load at once: 12,400 releases come due together
        let ids: Vec<u32> = (0..12_400)
            .map(|_| {
                e.mem().write(at, [256u32, 2, 1, 0x1_0000, 0, 0]);
                assert_eq!(g.create_buffer(&e, &[g.device, at, 0, at + 32]), S_OK);
                let id: u32 = e.mem().read(at + 32);
                assert_eq!(g.release(id), 0);
                id
            })
            .collect();
        g.presents += FORGET_GRACE * 2;
        let (mut worst, mut n) = (std::time::Duration::ZERO, 0u32);
        let queued = g.forgettable.len();
        let total_start = std::time::Instant::now();
        while !g.forgettable.is_empty() {
            let t = std::time::Instant::now();
            g.forget_released(&e, &mut None);
            worst = worst.max(t.elapsed());
            n += 1;
        }
        eprintln!(
            "burst of {} ({queued} queued): {n} Presents, worst {:?}, all in {:?}",
            ids.len(),
            worst,
            total_start.elapsed()
        );
    }

    /// w4-heap (2026-11-30): a released resource's copy goes back to the
    /// heap, and nothing reads the block afterwards. It stays while the
    /// resource is bound (the game may still map it and must find its
    /// bytes), while it is mapped, and for two presents; then the block
    /// is the heap's, and maps, updates and copies of the stale object
    /// leave it alone. Needs `FFX_GAME_DIR` (the arena of a booted image).
    #[test]
    fn a_released_resources_copy_is_freed_and_never_read_again() {
        const SIZE: u32 = 0x2_0030;
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("FFX_GAME_DIR is not set; skipping");
            return;
        };
        let e = crate::boot(&std::path::Path::new(&dir).join("FFX.exe")).unwrap();
        let config = Config {
            backend: Choice::Null,
            no_record: true,
            ..Config::default()
        };
        let desc = SwapChainDesc([1280, 720, 60, 1, 0x1c, 0, 0, 1, 0, 0x20, 1, 0, 1, 0, 0]);
        let mut g = Gfx::new(&e, config, desc, 0).unwrap();
        let at = e.alloc(64);
        let make = |g: &mut Gfx, bind: u32| -> u32 {
            e.mem().write(at, [SIZE, 2, bind, 0x1_0000, 0, 0]);
            assert_eq!(g.create_buffer(&e, &[g.device, at, 0, at + 32]), S_OK);
            e.mem().read(at + 32)
        };
        // maps the buffer without overwriting: where its bytes are
        let map = |g: &mut Gfx, id: u32| -> u32 {
            assert_eq!(g.map(&e, &[g.context, id, 0, 5, 0, at + 48]), S_OK);
            e.mem().read(at + 48)
        };
        // a `Present`, as far as the copies go
        let present = |g: &mut Gfx| {
            g.presents += 1;
            g.free_released(&e, &mut None);
        };
        let free = || e.shared().heap.lock().unwrap().stats().3;
        let (ring, other, cb) = (make(&mut g, 1), make(&mut g, 1), make(&mut g, 4));
        let old = map(&mut g, ring);
        e.mem().write_bytes(old, &[5u8; 64]);
        g.unmap(&e, &[g.context, ring, 0]);
        let before = free();

        // released while bound and after: the copy stays, with its bytes
        g.bound.vertex[0] = (ring, 16, 0);
        assert_eq!(g.release(ring), 0);
        for _ in 0..4 {
            present(&mut g);
        }
        assert_eq!(map(&mut g, ring), old);
        assert_eq!(bytes(&e.mem(), old, 64), vec![5u8; 64]);
        // unbound but still mapped: it stays
        g.bound.vertex[0] = (0, 0, 0);
        present(&mut g);
        assert_eq!((g.resources[&ring].copy, free()), (old, before));
        g.unmap(&e, &[g.context, ring, 0]);
        present(&mut g);
        // neither bound nor mapped: the block is the heap's
        assert_eq!(g.resources[&ring].copy, 0);
        assert_eq!(free() - before, u64::from(SIZE));
        assert!(g.released.is_empty());

        // the heap hands the block out again: nothing of the layer's
        // touches it, whatever the game does with the stale object
        assert_eq!(e.alloc(SIZE), old);
        e.mem().write_bytes(old, &vec![0xeeu8; SIZE as usize]);
        e.mem().write_bytes(at, &[3u8; 16]);
        g.update(&e, &[g.context, ring, 0, 0, at, 0, 0]);
        g.copy_contents(&e, ring, other);
        g.copy_contents(&e, other, ring);
        g.unmap(&e, &[g.context, ring, 0]);
        g.bound.vertex[0] = (ring, 16, 0);
        g.draw(&e, ffx_gfx::DrawKind::Plain, [3, 0, 0, 0, 0]);
        let new = map(&mut g, ring);
        assert_ne!(new, old);
        e.mem().write_bytes(new, &[1u8; 64]);
        g.unmap(&e, &[g.context, ring, 0]);
        for _ in 0..3 {
            present(&mut g);
        }
        assert_eq!(bytes(&e.mem(), old, SIZE), vec![0xeeu8; SIZE as usize]);

        // a release within the last two presents waits; a constant buffer
        // bound to a shader stage waits as a bound vertex buffer does
        let copy = g.resources[&cb].copy;
        g.bound.ps_cb[2] = (cb, 0, 0);
        assert_eq!(g.release(cb), 0);
        for _ in 0..3 {
            present(&mut g);
        }
        assert_eq!(g.resources[&cb].copy, copy);
        g.bound.ps_cb[2] = (0, 0, 0);
        assert_eq!(g.release(other), 0);
        present(&mut g);
        assert_eq!(g.resources[&cb].copy, 0);
        assert_ne!(g.resources[&other].copy, 0);
        present(&mut g);
        assert_eq!(g.resources[&other].copy, 0);
    }

    #[test]
    fn the_back_buffer_is_the_swap_chains_description() {
        let d = SwapChainDesc([
            1280, 720, 60, 1, 0x1c, 0, 0, 1, 0, 0x20, 1, 0x10010, 1, 0, 2,
        ]);
        assert_eq!(
            d.back_buffer(),
            [1280, 720, 1, 1, 0x1c, 1, 0, 0, 0x20, 0, 0]
        );
        assert_eq!(d.window(), 0x10010);
    }

    /// The routes' table against the dispatch by name it replaced, slot
    /// by slot. Before the table, `method` compared the names for the two
    /// `DirectInput` enumerations, `Gfx::call` matched (interface, method)
    /// arm by arm, and its context arm handed the method's name to
    /// `context_call`, which matched it again. The expectations here are
    /// written out from those arms, not taken from `Route::of` or
    /// `Ctx::of`.
    #[test]
    fn every_slot_routes_as_its_names_did() {
        use ffx_gfx::DrawKind as K;
        // `context_call`'s arms, in their order
        let mut by_name: Vec<(String, Ctx)> = [
            ("IASetInputLayout", Ctx::InputLayout),
            ("IASetVertexBuffers", Ctx::VertexBuffers),
            ("IASetIndexBuffer", Ctx::IndexBuffer),
            ("IASetPrimitiveTopology", Ctx::Topology),
            ("OMSetRenderTargets", Ctx::Targets),
            ("OMSetRenderTargetsAndUnorderedAccessViews", Ctx::Targets),
            ("OMSetBlendState", Ctx::Blend),
            ("OMSetDepthStencilState", Ctx::Depth),
            ("RSSetState", Ctx::Raster),
            ("RSSetViewports", Ctx::Viewports),
            ("RSSetScissorRects", Ctx::Scissors),
            ("Draw", Ctx::Draw(K::Plain)),
            ("DrawIndexed", Ctx::Draw(K::Indexed)),
            ("DrawInstanced", Ctx::Draw(K::Instanced)),
            ("DrawIndexedInstanced", Ctx::Draw(K::IndexedInstanced)),
            ("ClearRenderTargetView", Ctx::ClearTarget),
            ("ClearDepthStencilView", Ctx::ClearDepth),
            ("CopyResource", Ctx::CopyResource),
            ("CopySubresourceRegion", Ctx::CopyRegion),
            ("CopySubresourceRegion1", Ctx::CopyRegion),
            ("UpdateSubresource", Ctx::Update),
            ("UpdateSubresource1", Ctx::Update),
            ("Map", Ctx::Map),
            ("Unmap", Ctx::Unmap),
            ("Begin", Ctx::Begin),
            ("End", Ctx::End),
            ("GetData", Ctx::GetData),
            ("GenerateMips", Ctx::GenerateMips),
            ("ResolveSubresource", Ctx::Resolve),
            ("ClearState", Ctx::ClearState),
            ("Flush", Ctx::Flush),
            ("OMGetRenderTargets", Ctx::GetTargets),
            ("GetType", Ctx::Zero),
            ("GetContextFlags", Ctx::Zero),
            ("GetResourceMinLOD", Ctx::Zero),
            ("SetPredication", Ctx::Nothing),
            ("SetResourceMinLOD", Ctx::Nothing),
            ("DiscardResource", Ctx::Nothing),
            ("DiscardView", Ctx::Nothing),
            ("SOSetTargets", Ctx::Nothing),
            ("Dispatch", Ctx::Nothing),
            ("DispatchIndirect", Ctx::Nothing),
            ("CSSetUnorderedAccessViews", Ctx::Nothing),
        ]
        .into_iter()
        .map(|(n, c)| (n.to_string(), c))
        .collect();
        // the per-stage setters: the stage was the name's first letter
        for (stage, letter) in [
            ("VS", b'v'),
            ("PS", b'p'),
            ("GS", b'g'),
            ("HS", b'h'),
            ("DS", b'd'),
            ("CS", b'c'),
        ] {
            by_name.extend([
                (format!("{stage}SetShader"), Ctx::Shader(letter)),
                (
                    format!("{stage}SetConstantBuffers"),
                    Ctx::ConstantBuffers(letter, false),
                ),
                (
                    format!("{stage}SetConstantBuffers1"),
                    Ctx::ConstantBuffers(letter, true),
                ),
                (
                    format!("{stage}SetShaderResources"),
                    Ctx::ShaderResources(letter),
                ),
                (format!("{stage}SetSamplers"), Ctx::Samplers(letter)),
            ]);
        }
        let by_name: BTreeMap<String, Ctx> = by_name.into_iter().collect();
        let routes = routes();
        assert_eq!(routes.base.len(), CLASSES.len());
        let (mut slots, mut handled) = (0, BTreeSet::new());
        for (class, c) in CLASSES.iter().enumerate() {
            for (slot, m) in c.2.iter().enumerate() {
                let (iface, name) = (m.0, m.1);
                // `method`'s two comparisons, then `call`'s arms down to
                // the context's: of the arms above it only `IUnknown`'s
                // and `(_, "GetDesc")` can meet a slot of the context's
                // (the others name interfaces the context has no slot of)
                let context = matches!(iface, "ID3D11DeviceContext" | "ID3D11DeviceContext1");
                let want = match (iface, name) {
                    ("IDirectInput8A", "EnumDevices") => Route::EnumDevices,
                    ("IDirectInputDevice8A", "EnumObjects") => Route::EnumObjects,
                    ("IUnknown", "AddRef") => Route::AddRef,
                    ("IUnknown", "Release") => Route::Release,
                    (_, "GetDesc") => Route::Named,
                    _ if context => {
                        let ctx = by_name.get(name).copied().unwrap_or(Ctx::Unhandled);
                        if ctx != Ctx::Unhandled {
                            handled.insert(name);
                        }
                        Route::Context(ctx)
                    }
                    _ => Route::Named,
                };
                let (route, counter) = routes.slots[routes.base[class] + slot];
                assert_eq!(route, want, "{} slot {slot}: {iface}::{name}", c.1);
                assert_eq!(
                    routes.names[usize::from(counter)],
                    format!("{iface}::{name}"),
                    "{} slot {slot}",
                    c.1
                );
                slots += 1;
            }
        }
        assert_eq!(slots, routes.slots.len());
        // every arm met a slot: none of the expectations went unused
        let unused: Vec<&String> = by_name
            .keys()
            .filter(|n| !handled.contains(n.as_str()))
            .collect();
        assert!(unused.is_empty(), "arms without a slot: {unused:?}");
        // the counts read by name as before
        let mut counts = Counts::new();
        assert!(counts.by_name().is_empty());
        let draw = routes
            .names
            .iter()
            .position(|n| n == "ID3D11DeviceContext::DrawIndexed")
            .expect("the method");
        counts.0[draw] += 2;
        assert_eq!(counts["ID3D11DeviceContext::DrawIndexed"], 2);
        assert_eq!(counts["ID3D11DeviceContext::Draw"], 0);
        assert_eq!(
            counts.by_name().into_iter().collect::<Vec<_>>(),
            [("ID3D11DeviceContext::DrawIndexed".to_string(), 2)]
        );
    }

    /// A back end that keeps the bytes of every `Op::Update`.
    type Seen = std::sync::Arc<std::sync::Mutex<Vec<(Vec<u8>, u32)>>>;

    struct Spy(Seen);

    impl Backend for Spy {
        fn name(&self) -> &'static str {
            "spy"
        }
        fn create_device(&mut self, _: &SwapChainDesc, _: u32) -> u32 {
            S_OK
        }
        fn back_buffer(&mut self, _: u32) -> u32 {
            S_OK
        }
        fn create(&mut self, _: u32, _: &Create<'_>) -> u32 {
            S_OK
        }
        fn release(&mut self, _: u32) {}
        fn op(&mut self, op: &Op<'_>) {
            if let Op::Update(_, _, _, data, pitch, _) = op {
                self.0.lock().unwrap().push((data.to_vec(), *pitch));
            }
        }
        fn read(&mut self, _: u32, _: u32, _: u32, _: &mut [u8]) -> bool {
            false
        }
        fn query_data(&mut self, _: u32, _: &mut [u8]) -> u32 {
            0
        }
        fn present(&mut self, _: u32, _: u32) -> u32 {
            S_OK
        }
    }

    /// w4-subres (2026-11-30): `UpdateSubresource` read the game's bytes
    /// through a zeroed `Vec` and cloned them again for the stream; now it
    /// reads them in place. The back end gets the same bytes, pitch and
    /// size as before, and the arena's copy the same rows (a box update:
    /// no copy; a pitch past the row: rows packed; no source: zeros).
    /// Needs `FFX_GAME_DIR` (the arena of a booted image).
    #[test]
    fn update_subresource_hands_on_the_games_bytes_unchanged() {
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("FFX_GAME_DIR is not set; skipping");
            return;
        };
        let e = crate::boot(&std::path::Path::new(&dir).join("FFX.exe")).unwrap();
        let config = Config {
            backend: Choice::Null,
            no_record: true,
            ..Config::default()
        };
        let desc = SwapChainDesc([1280, 720, 60, 1, 0x1c, 0, 0, 1, 0, 0x20, 1, 0, 1, 0, 0]);
        let mut g = Gfx::new(&e, config, desc, 0).unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        g.backend = Box::new(Spy(seen.clone()));
        // 64 x 4 R8G8B8A8, dynamic, CPU write: rows of 256 bytes
        let at = e.alloc(0x4000);
        e.mem()
            .write(at, [64u32, 4, 1, 1, 28, 1, 0, 2, 8, 0x1_0000, 0]);
        assert_eq!(g.create_texture(&e, 2, &[g.device, at, 0, at + 64]), S_OK);
        let id: u32 = e.mem().read(at + 64);
        let (off, row, ..) = g.resources[&id].subs[0];
        let copy = g.resources[&id].copy;
        assert_ne!(copy, 0);
        let src = at + 0x100;
        let pattern: Vec<u8> = (0..0x800u32)
            .map(|i| u8::try_from((i * 7 + 3) & 0xFF).unwrap())
            .collect();
        e.mem().write_bytes(src, &pattern);
        let copy_of = || {
            let mut v = vec![0u8; 1024];
            e.mem().read_bytes(copy + off, &mut v);
            v
        };
        let take = || std::mem::take(&mut *seen.lock().unwrap());
        // a box: columns 8..24, rows 1..3 (64 bytes a row, 2 rows)
        e.mem().write(at + 0x80, [8u32, 1, 0, 24, 3, 1]);
        g.update(&e, &[g.context, id, 0, at + 0x80, src, 320, 0]);
        assert_eq!(take(), [(pattern[..320 + 64].to_vec(), 320)]);
        assert_eq!(copy_of(), vec![0u8; 1024]);
        // the whole subresource, pitch 0: the row pitch
        g.update(&e, &[g.context, id, 0, 0, src, 0, 0]);
        assert_eq!(take(), [(pattern[..1024].to_vec(), row)]);
        assert_eq!(copy_of(), pattern[..1024]);
        // a pitch larger than the row: the rows packed in the copy
        g.update(&e, &[g.context, id, 0, 0, src, 320, 0]);
        assert_eq!(take(), [(pattern[..320 * 3 + 256].to_vec(), 320)]);
        let packed: Vec<u8> = (0..4)
            .flat_map(|r| pattern[r * 320..r * 320 + 256].to_vec())
            .collect();
        assert_eq!(copy_of(), packed);
        // no source, and one past the arena: zeros, as ever
        for bad in [0, 0xFFFF_F000] {
            g.update(&e, &[g.context, id, 0, 0, bad, 0, 0]);
            assert_eq!(take(), [(vec![0u8; 1024], row)]);
            assert_eq!(copy_of(), vec![0u8; 1024]);
        }
        // a buffer: the box's span in the copy, the bytes to the back end
        e.mem().write(at, [64u32, 2, 1, 0x1_0000, 0, 0]);
        assert_eq!(g.create_buffer(&e, &[g.device, at, 0, at + 32]), S_OK);
        let buf: u32 = e.mem().read(at + 32);
        let bcopy = g.resources[&buf].copy;
        assert_ne!(bcopy, 0);
        e.mem().write(at + 0x80, [16u32, 0, 0, 40, 1, 1]);
        g.update(&e, &[g.context, buf, 0, at + 0x80, src, 0, 0]);
        assert_eq!(take(), [(pattern[..24].to_vec(), 0)]);
        let mut got = vec![0u8; 64];
        e.mem().read_bytes(bcopy, &mut got);
        assert_eq!(&got[16..40], &pattern[..24]);
        assert_eq!(&got[..16], &[0u8; 16]);
    }
}
