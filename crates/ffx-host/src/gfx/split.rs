//! The world/UI split for VR (`crate::xr`, docs/spira-vr.md "The
//! split"): each frame the layer keeps the world apart from the UI drawn
//! over it, so that at `Present`
//!
//! - a texture of the layer's own ([`WORLD`]) holds the world as it was
//!   just before the UI was drawn on it;
//! - the back buffer holds only the UI (and the mods' overlay) over
//!   transparent black, premultiplied;
//! - `Backend::xr_present` gets both ([`crate::xr::Frame`]);
//! - then, for the window, the world is drawn under the UI in the back
//!   buffer (blend `INV_DEST_ALPHA`, `ONE`: world x (1 - ui.a) + ui), so
//!   the desktop shows the game as without the split.
//!
//! Only while [`crate::xr::split_on`]; otherwise nothing here runs and the
//! back end sees the game's calls unchanged.
//!
//! **Where the UI starts.** `PhyreScene_render` (`0x00668930`,
//! docs/formats/postfx.md "Order") draws the world and its
//! post-processing into the post-process colour (pp `+0x8c`), then the UI
//! step: `PhyreScene_RenderMinimapStencil_00650340` (with the minimap) and
//! `PhyreScene_DrawNormalUI` (`0x00650cb0`, the Tk menus, windows, text,
//! the HUD and the minimap) into the same colour (or, while a movie
//! fades, into pp `+0x9c`); the screen fades after the UI; then
//! `PostProcessManager_copyBuffer` (`0x00692c40`, target 0) copies the
//! colour to the back buffer, and the Iggy menus are drawn there. The
//! host hooks the three ([`register`]); they run on the main thread, a
//! frame ahead of the render thread's draws, so they tag the render
//! commands queued next, and the render thread marks the frame
//! ([`Trigger`]) when it plays one. At the next draw the layer copies the
//! texture behind that draw's render target (`DrawNormalUI`, the minimap
//! stencil) or behind the copy's source (`copyBuffer` with no UI before
//! it) into [`WORLD`] and clears it to (0, 0, 0, 0). From there until
//! `Present` the game's blend states are swapped for derived ones whose
//! alpha factors give coverage ([`coverage_blend`]); the colours stay as
//! the game set them, so the UI comes out premultiplied.
//!
//! **The target afterwards.** The game may read that target again later
//! (the menu background is captured from it, a paused frame shows it
//! again), so once the copy to the back buffer has read it (a draw that
//! samples it) the world is drawn back under the UI there too, before
//! any copy of it: the target ends the frame as it would without the
//! split (up to rounding).
//!
//! The objects are the layer's own (ids from [`BASE`] up, below Iggy's
//! composite's `0xffff_ff00`), made on the back end directly and left
//! out of the recording, as the composite's and the overlay's are. The
//! shaders are `split.hlsl` beside this file, compiled with the Windows
//! SDK's `fxc` (`tools/host-composite-shaders.sh split` prints the arrays
//! below): `vs_4_0` / `ps_4_0`, `/O3`.
//!
//! `FFX_XR_DUMP=<dir>[,<every>]` writes every `<every>`-th split frame
//! (default 100), and each frame a harness `shot` takes, as PNGs: the
//! world, the UI (and its alpha as grey) and the desktop composite
//! (`present-NNNNN-{world,ui,ui-alpha,composite}.png`, `update-NNNNN-...`
//! for a shot's).

use std::collections::HashMap;
use std::path::PathBuf;

use super::{Create, Gfx, Op};
use crate::com_methods::class;
use crate::exec::{Exec, Next};
use crate::table::{Args, Link, Ret, Table};
use ffx_gfx::{DrawKind, StateKind};

/// The split's object ids.
const BASE: u32 = 0xffff_fe00;
const VS: u32 = BASE;
const PS: u32 = BASE + 1;
const BLEND: u32 = BASE + 2;
const RASTER: u32 = BASE + 3;
const SAMPLER: u32 = BASE + 4;
const CONSTANTS: u32 = BASE + 5;
/// The world's copy.
pub const WORLD: u32 = BASE + 6;
const WORLD_VIEW: u32 = BASE + 7;
/// The derived blend states: `DERIVED + n`.
const DERIVED: u32 = BASE + 0x10;
/// The most derived blend states at once.
const MAX_DERIVED: u32 = 0xe0;
// below Iggy's composite's ids (0xffff_ff00 up) and the overlay's
const _: () = assert!(DERIVED + MAX_DERIVED <= 0xffff_ff00);

/// `PhyreScene_DrawNormalUI(this)`.
const DRAW_NORMAL_UI: u32 = 0x0065_0cb0;
/// `PhyreScene_RenderMinimapStencil_00650340(this)`.
const MINIMAP_STENCIL: u32 = 0x0065_0340;
/// `PostProcessManager_copyBuffer(this; renderer, texture, target, wide,
/// unused, mode2)`: target 0 is the back buffer.
const COPY_BUFFER: u32 = 0x0069_2c40;
/// `Phyre_PRendering_PRenderRingBufferSegmented_allocate(ring; size)` ->
/// the block (the main thread's render commands, 0x48 bytes each).
const ALLOCATE: u32 = 0x0061_3e10;
/// A render command's size.
const COMMAND: u32 = 0x48;
/// `PRenderThread::handleNonRenderInstanceCommand(thread; context,
/// command, pass)` (render thread).
const OTHER_COMMAND: u32 = 0x0061_4c60;
/// `PRenderThread_runMeshCommand` / `2` (`cdecl(context, command + 8)`,
/// render thread).
const RUN_MESH: u32 = 0x0061_44f0;
const RUN_MESH2: u32 = 0x0061_4610;
/// How many render commands after a mark are tagged with it (the first
/// may be one the render thread plays inline, a target switch, or a mesh
/// it skips).
const TAGGED: u32 = 8;
/// The most tags kept (older ones go: a tag left unplayed must not match
/// a later command at the same ring address).
const MAX_TAGS: usize = 64;

/// `D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP`.
const STRIP: u32 = 5;

/// `D3D11_BLEND` values.
mod factor {
    pub const ZERO: u32 = 1;
    pub const ONE: u32 = 2;
    pub const SRC_COLOR: u32 = 3;
    pub const INV_SRC_COLOR: u32 = 4;
    pub const SRC_ALPHA: u32 = 5;
    pub const INV_SRC_ALPHA: u32 = 6;
    pub const DEST_ALPHA: u32 = 7;
    pub const INV_DEST_ALPHA: u32 = 8;
    pub const DEST_COLOR: u32 = 9;
    pub const INV_DEST_COLOR: u32 = 10;
    pub const SRC_ALPHA_SAT: u32 = 11;
    pub const BLEND_FACTOR: u32 = 14;
    pub const INV_BLEND_FACTOR: u32 = 15;
}
/// `D3D11_BLEND_OP_ADD`.
const OP_ADD: u32 = 1;

/// What marked the frame: where the UI's target is found at the next
/// draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// The UI draws next (`DrawNormalUI`, the minimap stencil): the
    /// draw's render target.
    Target,
    /// The colour is copied to the back buffer with no UI drawn into it
    /// (`copyBuffer`): the texture the copy reads.
    Source,
}

/// Where the frame stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    /// The world (no mark yet).
    #[default]
    World,
    /// Marked: the UI starts at the next draw.
    Pending(Trigger),
    /// The UI: the target's view and texture, its size, and whether the
    /// world was drawn back under the UI there.
    Ui {
        view: u32,
        resource: u32,
        size: (u32, u32),
        restored: bool,
    },
    /// The mark found no target it could split: the frame stays whole.
    Off,
}

/// The split's objects and the frame's state.
#[derive(Debug, Default)]
pub(super) struct Split {
    made: bool,
    failed: bool,
    phase: Phase,
    /// The world texture's width, height and format (0: none).
    world: (u32, u32, u32),
    /// The game's blend state -> the one bound in the UI (the derived
    /// state's id, or the game's own when nothing changes).
    derived: HashMap<u32, u32>,
    /// Derived ids given back.
    free: Vec<u32>,
    /// The next derived id never used.
    next: u32,
    /// The constants the buffer holds.
    constants: Option<[f32; 16]>,
    /// The views the marked frame was drawn with (from its tag).
    view: Option<crate::xr::FrameView>,
    /// `FFX_XR_DUMP`.
    dump: std::sync::OnceLock<Option<(PathBuf, u32)>>,
    /// `FFX_XR_LOG`: the frame's events, noted at `Present`.
    log: Option<Vec<String>>,
    /// A harness shot took this frame (its update): `Present` dumps the
    /// composite under the same name.
    shot: Option<u32>,
}

/// `FFX_XR_LOG=1`: a note per frame of what the split did.
fn logging() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("FFX_XR_LOG").is_some())
}

/// The hooks, when the split may run ([`wanted`]: the start-up path
/// installs them after the mods have loaded, `bin/ffx-rust.rs`; a run
/// without VR keeps its calls as they are, even in timing). Each does
/// nothing unless [`crate::xr::split_on`]. `PhyreScene_render` runs on the main thread
/// and only queues render commands, which the render thread plays a frame
/// later (docs/draw.md, "Where the map is drawn"): so the mark is made in
/// the command stream. A main-thread hook arms the tag; the next
/// [`TAGGED`] commands allocated get it; the render thread's command
/// handlers mark the frame in the layer when they play a tagged command,
/// before its draws (and so before the UI's first draw).
pub fn register(t: &mut Table) {
    if !wanted() {
        return;
    }
    for (addr, link) in [
        (DRAW_NORMAL_UI, Link::Rust(ui_starts)),
        (MINIMAP_STENCIL, Link::Rust(ui_starts)),
        (COPY_BUFFER, Link::Rust(copy_buffer)),
        (ALLOCATE, Link::Rust(allocate)),
        (OTHER_COMMAND, Link::Rust(other_command)),
        (RUN_MESH, Link::Rust(run_mesh)),
        (RUN_MESH2, Link::Rust(run_mesh)),
    ] {
        if !t.chain(addr, link) {
            crate::log::note(&format!("xr split: nothing at {addr:#010x} to hook"));
        }
    }
}

/// Whether the split may run in this process: `FFX_XR=split`, or a mod
/// asked for VR (`crate::xr::request`, in its `Load`, before the boot).
#[must_use]
pub fn wanted() -> bool {
    crate::xr::split_forced() || crate::xr::requested().is_some()
}

/// The armed tag: 0 none, else the trigger (1 target, 2 source) and the
/// commands still to tag (`<< 8`) and the batch (`<< 16`).
static ARMED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Whether any command carries a tag (the render thread's quick test).
static TAGGED_ANY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// A tagged command: its address, the trigger, the batch and the views
/// the main thread drew its frame with (the render thread plays the
/// command a frame later, when the main thread has the next frame's).
type Tag = (u32, Trigger, u32, crate::xr::FrameView);
/// The tagged commands.
static TAGS: std::sync::Mutex<std::collections::VecDeque<Tag>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
/// The batches armed so far.
static BATCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The newest batch the render thread played (tags of it and older ones
/// are spent).
static DONE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The armed batch's views, snapshot when it was armed.
static ARMED_VIEW: std::sync::Mutex<Option<crate::xr::FrameView>> = std::sync::Mutex::new(None);

/// Whether batch `b` is `done` or older (16-bit batch numbers, wrapping).
fn spent(b: u32, done: u32) -> bool {
    let newer = b.wrapping_sub(done) & 0xffff;
    newer == 0 || newer >= 0x8000
}

fn arm(t: Trigger) {
    use std::sync::atomic::Ordering::Relaxed;
    if !crate::xr::split_on() {
        return;
    }
    let batch = BATCH.fetch_add(1, Relaxed).wrapping_add(1) & 0xffff;
    let kind = match t {
        Trigger::Target => 1,
        Trigger::Source => 2,
    };
    if let Ok(mut v) = ARMED_VIEW.lock() {
        *v = Some(crate::xr::view());
    }
    ARMED.store(kind | (TAGGED << 8) | (batch << 16), Relaxed);
}

/// `DrawNormalUI`, the minimap stencil (main thread): the UI starts.
fn ui_starts(e: &mut Exec, args: &Args, next: Next) -> Ret {
    arm(Trigger::Target);
    next.call(e, args)
}

/// `copyBuffer` (main thread): to the back buffer (target 0), the frame's
/// colour goes there (with no UI before it, the UI starts empty).
fn copy_buffer(e: &mut Exec, args: &Args, next: Next) -> Ret {
    if args.stack.get(2) == Some(&0) {
        arm(Trigger::Source);
    }
    next.call(e, args)
}

/// The ring's allocation (main thread): an armed tag goes on the command.
fn allocate(e: &mut Exec, args: &Args, next: Next) -> Ret {
    use std::sync::atomic::Ordering::Relaxed;
    let r = next.call(e, args);
    let mut armed = ARMED.load(Relaxed);
    // a batch the render thread already played tags nothing more (its
    // leftovers would mark the next frame's world)
    if armed != 0 && spent(armed >> 16, DONE.load(Relaxed)) {
        let _ = ARMED.compare_exchange(armed, 0, Relaxed, Relaxed);
        armed = 0;
    }
    if armed != 0 && args.stack.first() == Some(&COMMAND) && r.eax != 0 {
        let left = (armed >> 8) & 0xff;
        ARMED.store(
            if left > 1 {
                (armed & !0xff00) | ((left - 1) << 8)
            } else {
                0
            },
            Relaxed,
        );
        let t = if armed & 0xff == 1 {
            Trigger::Target
        } else {
            Trigger::Source
        };
        let view = ARMED_VIEW
            .lock()
            .ok()
            .and_then(|v| *v)
            .unwrap_or_else(crate::xr::view);
        if let Ok(mut tags) = TAGS.lock() {
            tags.push_back((r.eax, t, armed >> 16, view));
            while tags.len() > MAX_TAGS {
                tags.pop_front();
            }
            TAGGED_ANY.store(true, Relaxed);
        }
    }
    r
}

/// A command the render thread plays: its tag, if any, marks the frame.
fn played(e: &Exec, command: u32) {
    use std::sync::atomic::Ordering::Relaxed;
    if !TAGGED_ANY.load(Relaxed) {
        return;
    }
    let hit = TAGS.lock().ok().and_then(|mut tags| {
        let at = tags.iter().position(|&(a, ..)| a == command)?;
        let (_, t, batch, view) = tags[at];
        // this batch is done, and every older one
        DONE.store(batch, Relaxed);
        tags.retain(|&(_, _, b, _)| !spent(b, batch));
        TAGGED_ANY.store(!tags.is_empty(), Relaxed);
        Some((t, view))
    });
    if let Some((t, view)) = hit
        && let Some(g) = e.shared().gfx.lock().as_mut()
    {
        g.split_mark(t, view);
    }
}

/// `handleNonRenderInstanceCommand(thread; context, command, pass)`.
fn other_command(e: &mut Exec, args: &Args, next: Next) -> Ret {
    played(e, args.stack.get(1).copied().unwrap_or(0));
    next.call(e, args)
}

/// `runMeshCommand(context, command + 8)`.
fn run_mesh(e: &mut Exec, args: &Args, next: Next) -> Ret {
    played(e, args.stack.get(1).map_or(0, |c| c.wrapping_sub(8)));
    next.call(e, args)
}

/// Alpha factors that make a blend's alpha the UI's coverage over
/// transparent black, for the colour's `src`, `dst` and `op`: the
/// destination's coverage is kept as much as the colour keeps the
/// destination's colour, and the source adds as much coverage as the
/// colour adds of its own. Additive light (`dst` `ONE`) adds none;
/// subtraction and multiplication (darkening the world) can't be shown
/// over a transparent layer and keep the coverage as it is.
#[must_use]
pub fn coverage_alpha(src: u32, dst: u32, op: u32) -> (u32, u32) {
    use factor::{
        BLEND_FACTOR, DEST_ALPHA, DEST_COLOR, INV_BLEND_FACTOR, INV_DEST_ALPHA, INV_DEST_COLOR,
        INV_SRC_ALPHA, INV_SRC_COLOR, ONE, SRC_ALPHA, SRC_ALPHA_SAT, SRC_COLOR, ZERO,
    };
    // subtraction, and a source that reads the destination (a multiply):
    // darkening, which can't be shown over a transparent layer, keeps the
    // coverage as it is
    if op != OP_ADD || matches!(src, DEST_ALPHA | DEST_COLOR | INV_DEST_COLOR) {
        return (ZERO, ONE);
    }
    let keep = match dst {
        ZERO => ZERO,
        INV_SRC_ALPHA => INV_SRC_ALPHA,
        INV_BLEND_FACTOR => INV_BLEND_FACTOR,
        // ONE, the colour factors, the destination's own
        _ => ONE,
    };
    if keep == ONE {
        // light, a multiply or a screen: no coverage of its own
        return (ZERO, ONE);
    }
    let add = match src {
        SRC_ALPHA | SRC_ALPHA_SAT | ONE | SRC_COLOR | INV_SRC_COLOR => ONE,
        BLEND_FACTOR => BLEND_FACTOR,
        INV_BLEND_FACTOR => INV_BLEND_FACTOR,
        INV_DEST_ALPHA => INV_DEST_ALPHA,
        _ => ZERO,
    };
    (add, keep)
}

/// A `D3D11_BLEND_DESC` (264 bytes) with each enabled target's alpha
/// factors from [`coverage_alpha`] and its alpha written; `None` when
/// nothing changes (blending off, or the factors already so).
#[must_use]
pub fn coverage_blend(desc: &[u8]) -> Option<Vec<u8>> {
    if desc.len() < 264 {
        return None;
    }
    let mut w: Vec<u32> = desc
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| u32::from_le_bytes(*b))
        .collect();
    let mut changed = false;
    // AlphaToCoverage, IndependentBlend, then 8 targets of 8 words:
    // enable, src, dst, op, src alpha, dst alpha, op alpha, write mask
    let targets = if w[1] == 0 { 1 } else { 8 };
    for t in 0..targets {
        let r = 2 + 8 * t;
        if w[r] == 0 {
            continue;
        }
        let (a, b) = coverage_alpha(w[r + 1], w[r + 2], w[r + 3]);
        // alpha written wherever colour is
        let mask = if w[r + 7] & 0x7 != 0 {
            w[r + 7] | 0x8
        } else {
            w[r + 7]
        };
        if (w[r + 4], w[r + 5], w[r + 6], w[r + 7]) != (a, b, OP_ADD, mask) {
            w[r + 4] = a;
            w[r + 5] = b;
            w[r + 6] = OP_ADD;
            w[r + 7] = mask;
            changed = true;
        }
    }
    changed.then(|| w.iter().flat_map(|x| x.to_le_bytes()).collect())
}

/// `D3D11_BLEND_DESC`: the world under the UI: colour `INV_DEST_ALPHA`,
/// `ONE`, add; the same for alpha; all channels.
fn blend_desc() -> Vec<u8> {
    let mut words = vec![0u32, 0];
    words.extend([1, 8, 2, 1, 8, 2, 1, 0xf]);
    words.extend(std::iter::repeat_n(0, 8 * 7));
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// `D3D11_RASTERIZER_DESC`: solid, no culling, depth clip, no scissor.
fn raster_desc() -> Vec<u8> {
    [3u32, 1, 0, 0, 0, 0, 1, 0, 0, 0]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect()
}

/// `D3D11_SAMPLER_DESC`: linear, clamped.
fn sampler_desc() -> Vec<u8> {
    let mut words = vec![0x15u32, 3, 3, 3, 0, 1, 1, 0, 0, 0, 0, 0];
    words.push(f32::MAX.to_bits());
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn ok(hr: u32) -> bool {
    hr >> 31 == 0
}

/// A typeless colour format's typed one (the world's view needs one).
fn typed(format: u32) -> u32 {
    match format {
        // R8G8B8A8, B8G8R8A8, R10G10B10A2, R16G16B16A16 typeless
        27 => 28,
        90 => 87,
        23 => 24,
        9 => 10,
        f => f,
    }
}

/// `FFX_XR_DUMP=<dir>[,<every>]`.
fn dump_from_env() -> Option<(PathBuf, u32)> {
    let v = std::env::var("FFX_XR_DUMP")
        .ok()
        .filter(|v| !v.is_empty())?;
    let (dir, every) = match v.rsplit_once(',').map(|(d, n)| (d, n.parse::<u32>())) {
        Some((d, Ok(n))) => (d.to_owned(), n),
        _ => (v, 100),
    };
    Some((PathBuf::from(dir), every.max(1)))
}

/// Tightly packed BGRA rows from a texture's rows (`pitch` bytes each) in
/// `format`; `None` for a format other than 8 bits per channel (RGBA or
/// BGRA, typeless, plain or sRGB).
fn bgra(format: u32, w: u32, h: u32, pitch: u32, data: &[u8]) -> Option<Vec<u8>> {
    if !matches!(format, 27..=32 | 87..=93) {
        return None;
    }
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        let at = y * pitch as usize;
        let Some(row) = data.get(at..at + (w * 4) as usize) else {
            break;
        };
        out.extend_from_slice(row);
    }
    // R8G8B8A8 (and sRGB): swap to BGRA
    if matches!(format, 27..=32) {
        for px in out.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }
    Some(out)
}

/// Where the game's own camera would see the target's point `(u, v)` (0..1,
/// v down) in the world texture, drawn with the camera turned by
/// `view.head` and the extent `view.render`; `None` outside it. The target
/// shows `view.game` straight ahead. `split.hlsl` does the same.
#[must_use]
pub fn world_uv(view: &crate::xr::FrameView, u: f32, v: f32) -> Option<[f32; 2]> {
    let (g, r) = (view.game, view.render);
    if !g.is_valid() || !r.is_valid() {
        return Some([u, v]);
    }
    let ray = [
        g.left + (g.right - g.left) * u,
        g.up + (g.down - g.up) * v,
        -1.0,
    ];
    let t = view.head.conjugate().rotate(ray);
    if t[2] > -1e-4 {
        return None;
    }
    let (px, py) = (t[0] / -t[2], t[1] / -t[2]);
    let uv = [
        (px - r.left) / (r.right - r.left),
        (r.up - py) / (r.up - r.down),
    ];
    uv.iter().all(|c| (0.0..=1.0).contains(c)).then_some(uv)
}

/// `ui` (BGRA, premultiplied, `size`) over the world (BGRA, `world_size`,
/// nearest texel) as the game's camera sees it ([`world_uv`]): world x
/// (1 - ui.a) + ui, opaque.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)] // pixel coordinates and 8-bit channels
fn compose(
    ui: &mut [u8],
    size: (u32, u32),
    world: &[u8],
    world_size: (u32, u32),
    view: &crate::xr::FrameView,
) {
    let (w, h) = (size.0 as usize, size.1 as usize);
    let (ww, wh) = (world_size.0 as usize, world_size.1 as usize);
    if ww == 0 || wh == 0 {
        return;
    }
    for y in 0..h {
        for x in 0..w {
            let Some(p) = ui.get_mut((y * w + x) * 4..(y * w + x) * 4 + 4) else {
                continue;
            };
            let at = world_uv(
                view,
                (x as f32 + 0.5) / w as f32,
                (y as f32 + 0.5) / h as f32,
            );
            let s = at
                .and_then(|[u, v]| {
                    let sx = ((u * ww as f32) as usize).min(ww - 1);
                    let sy = ((v * wh as f32) as usize).min(wh - 1);
                    world.get((sy * ww + sx) * 4..(sy * ww + sx) * 4 + 4)
                })
                .unwrap_or(&[0; 4]);
            let keep = 255 - u32::from(p[3]);
            for c in 0..3 {
                let v = (u32::from(s[c]) * keep + 127) / 255 + u32::from(p[c]);
                p[c] = v.min(255) as u8;
            }
            p[3] = 255;
        }
    }
}

fn write_png(path: &std::path::Path, w: u32, h: u32, bgra: &[u8]) {
    if let Err(err) = super::trace::write_png(path, w, h, bgra) {
        crate::log::note(&format!("xr split: {}: {err}", path.display()));
    }
}

impl Gfx {
    fn split_objects(&mut self) -> bool {
        if self.split.made {
            return true;
        }
        if self.split.failed {
            return false;
        }
        let b = &mut self.backend;
        let made = ok(b.create(
            VS,
            &Create::Shader {
                stage: b'v',
                bytecode: &VS_DXBC,
            },
        )) && ok(b.create(
            PS,
            &Create::Shader {
                stage: b'p',
                bytecode: &PS_DXBC,
            },
        )) && ok(b.create(
            BLEND,
            &Create::State {
                kind: StateKind::Blend,
                desc: &blend_desc(),
            },
        )) && ok(b.create(
            RASTER,
            &Create::State {
                kind: StateKind::Raster,
                desc: &raster_desc(),
            },
        )) && ok(b.create(
            SAMPLER,
            &Create::State {
                kind: StateKind::Sampler,
                desc: &sampler_desc(),
            },
        ));
        if !made {
            self.split.failed = true;
            crate::log::note("xr split: the back end could not make the split's objects");
            return false;
        }
        self.split.made = true;
        true
    }

    fn split_log(&mut self, line: impl FnOnce() -> String) {
        if logging() {
            self.split.log.get_or_insert_with(Vec::new).push(line());
        }
    }

    /// The world texture for a target of `w` x `h` in `format` (made again
    /// when those change).
    fn split_world(&mut self, w: u32, h: u32, format: u32) -> bool {
        let format = typed(format);
        if self.split.world == (w, h, format) {
            return true;
        }
        self.backend.release(WORLD_VIEW);
        self.backend.release(WORLD);
        self.split.world = (0, 0, 0);
        // 1 mip, 1 layer, 1 sample, DEFAULT, SHADER_RESOURCE
        let desc = [w, h, 1, 1, format, 1, 0, 0, 0x8, 0, 0];
        let made = ok(self.backend.create(
            WORLD,
            &Create::Texture {
                dims: 2,
                desc: &desc,
                init: &[],
            },
        )) && ok(self.backend.create(
            WORLD_VIEW,
            &Create::View {
                class: class::SRV,
                resource: WORLD,
                desc: None,
            },
        ));
        if made {
            self.split.world = (w, h, format);
        }
        made
    }

    /// A hook saw the UI start (or the copy to the back buffer).
    pub(super) fn split_mark(&mut self, t: Trigger, view: crate::xr::FrameView) {
        self.split_log(|| format!("mark {t:?}"));
        self.split.phase = match (self.split.phase, t) {
            (Phase::World, t) => {
                self.split.view = Some(view);
                Phase::Pending(t)
            }
            // DrawNormalUI drew nothing: the copy reads the colour
            (Phase::Pending(Trigger::Target), Trigger::Source) => Phase::Pending(Trigger::Source),
            (p, _) => p,
        };
    }

    /// Before a draw: a pending mark takes its target.
    pub(super) fn split_before_draw(&mut self) {
        if logging() {
            let rtv = self.bound.rtv[0];
            let res = self.views.get(&rtv).map_or(0, |v| v.resource);
            let blend = self.bound.blend;
            let srv = self
                .views
                .get(&self.bound.ps_srv[0])
                .map_or(0, |v| v.resource);
            self.split_log(|| format!("draw rt {res:#x} srv {srv:#x} blend {blend:#x}"));
        }
        let Phase::Pending(t) = self.split.phase else {
            return;
        };
        let view = match t {
            Trigger::Target => self.bound.rtv[0],
            Trigger::Source => {
                let src = self
                    .views
                    .get(&self.bound.ps_srv[0])
                    .map_or(0, |v| v.resource);
                // a render target view of it (the newest)
                self.views
                    .iter()
                    .filter(|(_, v)| v.rtv && v.resource == src && src != 0)
                    .map(|(&id, _)| id)
                    .max()
                    .unwrap_or(0)
            }
        };
        self.split.phase = Phase::Off;
        let srv = self.bound.ps_srv[0];
        self.split_log(|| format!("take {t:?} view {view:#x} (srv0 {srv:#x})"));
        if view == 0 || !crate::xr::split_on() || !self.split_objects() {
            return;
        }
        let Some(resource) = self.views.get(&view).map(|v| v.resource) else {
            return;
        };
        let Some(r) = self.resources.get(&resource) else {
            return;
        };
        if r.dims != 2 || r.desc.len() < 6 {
            return;
        }
        let (w, h, format, samples) = (r.desc[0], r.desc[1], r.desc[4], r.desc[5]);
        if !self.split_world(w, h, format) {
            return;
        }
        if samples > 1 {
            self.backend
                .op(&Op::Resolve([WORLD, 0, resource, 0, typed(format)]));
        } else {
            self.backend.op(&Op::Copy(WORLD, resource));
        }
        self.backend.op(&Op::ClearTarget(view, [0.0; 4]));
        self.split.phase = Phase::Ui {
            view,
            resource,
            size: (w, h),
            restored: false,
        };
        let blend = self.split_blend_for(self.bound.blend);
        self.backend.op(&Op::Blend(
            blend,
            self.bound.blend_factor,
            self.bound.sample_mask,
        ));
    }

    /// After a draw: one that read the UI's target (the copy to the back
    /// buffer) leaves it to the world drawn back under the UI.
    pub(super) fn split_after_draw(&mut self) {
        let Phase::Ui {
            resource,
            restored: false,
            ..
        } = self.split.phase
        else {
            return;
        };
        let reads = self
            .bound
            .ps_srv
            .iter()
            .filter(|&&v| v != 0)
            .any(|v| self.views.get(v).is_some_and(|v| v.resource == resource));
        if reads {
            self.split_log(|| "restore after a draw reading it".into());
            self.split_restore();
        }
    }

    /// Before a copy from `src`: the UI's target gets its world back
    /// first.
    pub(super) fn split_before_copy(&mut self, src: u32) {
        if let Phase::Ui {
            resource,
            restored: false,
            ..
        } = self.split.phase
            && resource == src
        {
            self.split_log(|| "restore before a copy of it".into());
            self.split_restore();
        }
    }

    /// The world drawn back under the UI in the UI's target.
    fn split_restore(&mut self) {
        let Phase::Ui {
            view,
            resource,
            size,
            ..
        } = self.split.phase
        else {
            return;
        };
        self.split.phase = Phase::Ui {
            view,
            resource,
            size,
            restored: true,
        };
        let frame = self.split.view.unwrap_or_else(crate::xr::view);
        self.split_draw_world(view, size, &frame);
    }

    /// The blend state bound for the game's `game` now: in the UI its
    /// derived one (made when first needed).
    pub(super) fn split_blend_for(&mut self, game: u32) -> u32 {
        if !matches!(self.split.phase, Phase::Ui { .. }) || game == 0 {
            return game;
        }
        if let Some(&id) = self.split.derived.get(&game) {
            return id;
        }
        let derived = self.descs.get(&game).and_then(|d| coverage_blend(d));
        let id = match derived {
            None => game,
            Some(desc) => {
                let id = self.split.free.pop().or_else(|| {
                    (self.split.next < MAX_DERIVED).then(|| {
                        self.split.next += 1;
                        DERIVED + self.split.next - 1
                    })
                });
                match id {
                    Some(id)
                        if ok(self.backend.create(
                            id,
                            &Create::State {
                                kind: StateKind::Blend,
                                desc: &desc,
                            },
                        )) =>
                    {
                        if logging() {
                            let w = |i: usize| {
                                let at = 4 * i;
                                self.descs.get(&game).map_or(0, |d| {
                                    u32::from_le_bytes([d[at], d[at + 1], d[at + 2], d[at + 3]])
                                })
                            };
                            crate::log::note(&format!(
                                "xr split: UI blend {game:#x}: colour {}/{}/{} alpha {}/{}/{} mask {:#x}",
                                w(3),
                                w(4),
                                w(5),
                                w(6),
                                w(7),
                                w(8),
                                w(9)
                            ));
                        }
                        id
                    }
                    Some(id) => {
                        self.split.free.push(id);
                        game
                    }
                    None => game,
                }
            }
        };
        self.split.derived.insert(game, id);
        id
    }

    /// The blend state to bind again for the game's bound one (the
    /// composite's and the overlay's rebinds).
    pub(super) fn split_bound_blend(&self) -> u32 {
        let game = self.bound.blend;
        if matches!(self.split.phase, Phase::Ui { .. }) {
            self.split.derived.get(&game).copied().unwrap_or(game)
        } else {
            game
        }
    }

    /// The game released `id`: its derived state goes too.
    pub(super) fn split_released(&mut self, id: u32) {
        if let Some(d) = self.split.derived.remove(&id)
            && d != id
        {
            self.backend.release(d);
            self.split.free.push(d);
        }
    }

    /// At `Present`, after the overlay: the frame to the VR session, then
    /// the world under the UI in the back buffer for the window.
    pub(super) fn split_present(&mut self) {
        let phase = std::mem::take(&mut self.split.phase);
        if !crate::xr::split_on() {
            return;
        }
        if let Some(events) = self.split.log.take() {
            crate::log::note(&format!(
                "xr split: present {} (update {:?}, shot {:?}): {} -> {phase:?}",
                self.presents + 1,
                crate::harness::present_label(),
                crate::harness::shot_due(),
                events.join(", ")
            ));
        }
        let marked = matches!(phase, Phase::Ui { .. });
        if let Phase::Ui {
            restored: false, ..
        } = phase
        {
            // (keep the phase for the restore's rebind)
            self.split.phase = phase;
            self.split_restore();
            self.split.phase = Phase::World;
        }
        if marked {
            // the game's blend back for the next frame's world
            self.backend.op(&Op::Blend(
                self.bound.blend,
                self.bound.blend_factor,
                self.bound.sample_mask,
            ));
        }
        // the views this frame was drawn with (the main thread has moved on)
        let view = self
            .split
            .view
            .take()
            .filter(|_| marked)
            .unwrap_or_else(crate::xr::view);
        self.backend.xr_present(&crate::xr::Frame {
            world: marked.then_some(WORLD),
            ui: self.back_buffer,
            view,
        });
        if !marked {
            return;
        }
        // every `every`-th present, and the frame a harness shot took
        // (its world and UI written then: `split_window_image`)
        let n = self.presents + 1;
        // a shot before the flip wrote the layers already; one at this
        // Present (no lockstep) takes the composite
        let early = self.split.shot.take();
        let shot = early.or_else(crate::harness::shot_due);
        let dump = self
            .split
            .dump
            .get_or_init(dump_from_env)
            .clone()
            .filter(|(_, every)| n.is_multiple_of(*every) || shot.is_some());
        let stem = |dir: &PathBuf, what: &str| match shot {
            Some(update) => dir.join(format!("update-{update:05}-{what}.png")),
            None => dir.join(format!("present-{n:05}-{what}.png")),
        };
        if let Some((dir, _)) = &dump
            && early.is_none()
        {
            self.split_dump_layers(&|what| stem(dir, what));
        }
        // the window: the world's part under the game's view, under the UI
        let bb = self.back_buffer;
        let target = Some(self.bound.rtv[0])
            .filter(|id| {
                self.views
                    .get(id)
                    .is_some_and(|v| v.rtv && v.resource == bb)
            })
            .or_else(|| {
                self.views
                    .iter()
                    .filter(|(_, v)| v.rtv && v.resource == bb)
                    .map(|(&id, _)| id)
                    .max()
            });
        if let Some(target) = target {
            let size = self
                .backend
                .back_buffer_size()
                .unwrap_or((self.desc.width(), self.desc.height()));
            self.split_draw_world(target, size, &view);
        }
        if let Some((dir, _)) = &dump
            && let Some((w, h, px)) = self.backend.back_buffer_image()
        {
            write_png(&stem(dir, "composite"), w, h, &px);
        }
    }

    /// The world texture as BGRA rows.
    fn split_world_image(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        let (w, h, format) = self.split.world;
        let desc = [w, h, 1, 1, format, 1, 0, 0, 0x8, 0, 0];
        let subs = self.backend.read_texture(WORLD, &desc)?;
        let s = subs.first()?;
        Some((w, h, bgra(format, w, h, s.row_pitch, &s.data)?))
    }

    /// Writes the world, the UI and the UI's alpha (`path(what)`); hands
    /// back the world and the UI.
    #[allow(clippy::type_complexity)] // two images
    fn split_dump_layers(
        &mut self,
        path: &dyn Fn(&str) -> PathBuf,
    ) -> (Option<(u32, u32, Vec<u8>)>, Option<(u32, u32, Vec<u8>)>) {
        let world = self.split_world_image();
        if let Some((w, h, px)) = &world {
            write_png(&path("world"), *w, *h, px);
        }
        let ui = self.backend.back_buffer_image();
        if let Some((w, h, px)) = &ui {
            write_png(&path("ui"), *w, *h, px);
            let grey: Vec<u8> = px
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[3], p[3], p[3], 255])
                .collect();
            write_png(&path("ui-alpha"), *w, *h, &grey);
        }
        (world, ui)
    }

    /// The image the window will show of the frame being drawn (the
    /// harness's screenshots, which are taken before `Present`): in a split
    /// frame the UI on the back buffer over the world, composed here on the
    /// CPU as `Present` will on the GPU (up to rounding; the GPU's goes
    /// into `FFX_XR_DUMP` as `update-NNNNN-composite.png`, with the layers
    /// of this frame).
    pub(super) fn split_window_image(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        if !matches!(self.split.phase, Phase::Ui { .. }) || !crate::xr::split_on() {
            return self.backend.back_buffer_image();
        }
        let label = crate::harness::present_label().unwrap_or(self.presents + 1);
        self.split.shot = Some(label);
        let (world, ui) = match self.split.dump.get_or_init(dump_from_env).clone() {
            Some((dir, _)) => {
                self.split_dump_layers(&|what| dir.join(format!("update-{label:05}-{what}.png")))
            }
            None => (self.split_world_image(), self.backend.back_buffer_image()),
        };
        let (w, h, mut px) = ui?;
        let Some((ww, wh, world)) = world else {
            return Some((w, h, px));
        };
        let view = self.split.view.unwrap_or_else(crate::xr::view);
        compose(&mut px, (w, h), &world, (ww, wh), &view);
        Some((w, h, px))
    }

    /// Draws the world texture's `crop` under what the render target view
    /// `target` (`size` pixels) holds, as the game's own camera sees it
    /// (`view`, [`world_uv`]; one texel per pixel when nothing was widened
    /// or turned and the sizes agree), then binds again what the game had
    /// bound.
    fn split_draw_world(&mut self, target: u32, size: (u32, u32), view: &crate::xr::FrameView) {
        if !self.split_objects() || self.split.world.0 == 0 {
            return;
        }
        let same = !view.game.is_valid()
            || !view.render.is_valid()
            || (view.game == view.render && view.head == crate::xr::Quat::IDENTITY);
        let load = same && (size.0, size.1) == (self.split.world.0, self.split.world.1);
        let full = crate::xr::Tangents {
            left: -1.0,
            right: 1.0,
            up: 1.0,
            down: -1.0,
        };
        let (game, render) = if view.game.is_valid() && view.render.is_valid() {
            (view.game, view.render)
        } else {
            (full, full)
        };
        let q = view.head.0;
        let constants = [
            game.left,
            game.right,
            game.up,
            game.down,
            render.left,
            render.right,
            render.up,
            render.down,
            q[0],
            q[1],
            q[2],
            q[3],
            if load { 1.0 } else { 0.0 },
            0.0,
            0.0,
            0.0,
        ];
        if self.split.constants != Some(constants) {
            let bytes: Vec<u8> = constants.iter().flat_map(|f| f.to_le_bytes()).collect();
            if self.split.constants.is_some() {
                self.backend
                    .op(&Op::Update(CONSTANTS, 0, None, &bytes, 0, 0));
            } else if !ok(self.backend.create(
                CONSTANTS,
                &Create::Buffer {
                    desc: [64, 0, 4, 0, 0, 0],
                    init: Some(&bytes),
                },
            )) {
                return;
            }
            self.split.constants = Some(constants);
        }
        #[allow(clippy::cast_precision_loss)] // target pixels
        let viewport = [0.0, 0.0, size.0 as f32, size.1 as f32, 0.0, 1.0];
        let b = &mut self.backend;
        b.op(&Op::Targets(&[target], 0));
        b.op(&Op::Viewports(&[viewport]));
        b.op(&Op::Raster(RASTER));
        b.op(&Op::Blend(BLEND, [1.0; 4], u32::MAX));
        b.op(&Op::Depth(0, 0));
        b.op(&Op::InputLayout(0));
        b.op(&Op::Topology(STRIP));
        b.op(&Op::Shader(b'v', VS));
        b.op(&Op::Shader(b'g', 0));
        b.op(&Op::Shader(b'p', PS));
        b.op(&Op::ConstantBuffers(b'p', 0, &[CONSTANTS], None));
        b.op(&Op::Resources(b'p', 0, &[WORLD_VIEW]));
        b.op(&Op::Samplers(b'p', 0, &[SAMPLER]));
        b.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        self.split_rebind();
    }

    /// Binds again what [`Gfx::split_draw_world`] changed.
    fn split_rebind(&mut self) {
        let blend = self.split_bound_blend();
        let s = &self.bound;
        let b = &mut self.backend;
        b.op(&Op::Resources(b'p', 0, &[s.ps_srv[0]]));
        b.op(&Op::Samplers(b'p', 0, &[s.ps_sampler[0]]));
        let (cb, first, num) = s.ps_cb[0];
        if first == 0 && num == 0 {
            b.op(&Op::ConstantBuffers(b'p', 0, &[cb], None));
        } else {
            b.op(&Op::ConstantBuffers(
                b'p',
                0,
                &[cb],
                Some((&[first], &[num])),
            ));
        }
        b.op(&Op::Depth(s.depth, s.stencil_ref));
        let n = s.rtv.iter().rposition(|&v| v != 0).map_or(0, |i| i + 1);
        b.op(&Op::Targets(&s.rtv[..n], s.dsv));
        b.op(&Op::Viewports(&[s.viewport]));
        b.op(&Op::Raster(s.raster));
        b.op(&Op::Blend(blend, s.blend_factor, s.sample_mask));
        b.op(&Op::InputLayout(s.layout));
        b.op(&Op::Topology(s.topology));
        b.op(&Op::Shader(b'v', s.vs));
        b.op(&Op::Shader(b'g', s.gs));
        b.op(&Op::Shader(b'p', s.ps));
    }
}

/// `split.hlsl`'s `vs_main`, `vs_4_0`.
#[rustfmt::skip]
const VS_DXBC: [u8; 688] = [
    0x44, 0x58, 0x42, 0x43, 0x1e, 0x60, 0x01, 0x06, 0x64, 0xab, 0xba, 0x51,
    0xbf, 0x64, 0x19, 0x10, 0x38, 0x3a, 0x4d, 0x2b, 0x01, 0x00, 0x00, 0x00,
    0xb0, 0x02, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x34, 0x00, 0x00, 0x00,
    0x80, 0x00, 0x00, 0x00, 0xb4, 0x00, 0x00, 0x00, 0x0c, 0x01, 0x00, 0x00,
    0x34, 0x02, 0x00, 0x00, 0x52, 0x44, 0x45, 0x46, 0x44, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x1c, 0x00, 0x00, 0x00, 0x00, 0x04, 0xfe, 0xff, 0x00, 0x81, 0x00, 0x00,
    0x1c, 0x00, 0x00, 0x00, 0x4d, 0x69, 0x63, 0x72, 0x6f, 0x73, 0x6f, 0x66,
    0x74, 0x20, 0x28, 0x52, 0x29, 0x20, 0x48, 0x4c, 0x53, 0x4c, 0x20, 0x53,
    0x68, 0x61, 0x64, 0x65, 0x72, 0x20, 0x43, 0x6f, 0x6d, 0x70, 0x69, 0x6c,
    0x65, 0x72, 0x20, 0x31, 0x30, 0x2e, 0x31, 0x00, 0x49, 0x53, 0x47, 0x4e,
    0x2c, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
    0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00,
    0x53, 0x56, 0x5f, 0x56, 0x65, 0x72, 0x74, 0x65, 0x78, 0x49, 0x44, 0x00,
    0x4f, 0x53, 0x47, 0x4e, 0x50, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x08, 0x00, 0x00, 0x00, 0x38, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0f, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x03, 0x0c, 0x00, 0x00, 0x53, 0x56, 0x5f, 0x50, 0x6f, 0x73, 0x69, 0x74,
    0x69, 0x6f, 0x6e, 0x00, 0x54, 0x45, 0x58, 0x43, 0x4f, 0x4f, 0x52, 0x44,
    0x00, 0xab, 0xab, 0xab, 0x53, 0x48, 0x44, 0x52, 0x20, 0x01, 0x00, 0x00,
    0x40, 0x00, 0x01, 0x00, 0x48, 0x00, 0x00, 0x00, 0x60, 0x00, 0x00, 0x04,
    0x12, 0x10, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00,
    0x67, 0x00, 0x00, 0x04, 0xf2, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x65, 0x00, 0x00, 0x03, 0x32, 0x20, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x68, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x07, 0x12, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0a, 0x10, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x40, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x56, 0x00, 0x00, 0x05, 0x12, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x32, 0x00, 0x00, 0x09, 0x12, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x40, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x40, 0x01, 0x40, 0x00, 0x00, 0x00, 0x00, 0x80, 0xbf,
    0x55, 0x00, 0x00, 0x07, 0x42, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0a, 0x10, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x40, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x56, 0x00, 0x00, 0x05, 0x22, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x2a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x32, 0x00, 0x00, 0x0a, 0x22, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x1a, 0x00, 0x10, 0x80, 0x41, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40, 0x01, 0x40, 0x00, 0x00,
    0x00, 0x00, 0x80, 0x3f, 0x36, 0x00, 0x00, 0x05, 0x32, 0x20, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x46, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x36, 0x00, 0x00, 0x08, 0xc2, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x02, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x3f, 0x3e, 0x00, 0x00, 0x01,
    0x53, 0x54, 0x41, 0x54, 0x74, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00,
];

/// `split.hlsl`'s `ps_main`, `ps_4_0`.
#[rustfmt::skip]
const PS_DXBC: [u8; 1812] = [
    0x44, 0x58, 0x42, 0x43, 0xac, 0x22, 0xf8, 0xd1, 0x81, 0x65, 0xa1, 0x03,
    0x3f, 0x16, 0x8d, 0xc7, 0x05, 0x6a, 0xf7, 0xee, 0x01, 0x00, 0x00, 0x00,
    0x14, 0x07, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x34, 0x00, 0x00, 0x00,
    0xa0, 0x01, 0x00, 0x00, 0xf8, 0x01, 0x00, 0x00, 0x2c, 0x02, 0x00, 0x00,
    0x98, 0x06, 0x00, 0x00, 0x52, 0x44, 0x45, 0x46, 0x64, 0x01, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x98, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
    0x1c, 0x00, 0x00, 0x00, 0x00, 0x04, 0xff, 0xff, 0x00, 0x81, 0x00, 0x00,
    0x39, 0x01, 0x00, 0x00, 0x7c, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x89, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00,
    0x04, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x0d, 0x00, 0x00, 0x00, 0x8f, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x6c, 0x69, 0x6e, 0x65, 0x61, 0x72, 0x5f, 0x63,
    0x6c, 0x61, 0x6d, 0x70, 0x00, 0x77, 0x6f, 0x72, 0x6c, 0x64, 0x00, 0x56,
    0x69, 0x65, 0x77, 0x73, 0x00, 0xab, 0xab, 0xab, 0x8f, 0x00, 0x00, 0x00,
    0x04, 0x00, 0x00, 0x00, 0xb0, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x01, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x18, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x28, 0x01, 0x00, 0x00,
    0x10, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x18, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2f, 0x01, 0x00, 0x00,
    0x20, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x18, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x34, 0x01, 0x00, 0x00,
    0x30, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x18, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x67, 0x61, 0x6d, 0x65,
    0x00, 0xab, 0xab, 0xab, 0x01, 0x00, 0x03, 0x00, 0x01, 0x00, 0x04, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x72, 0x65, 0x6e, 0x64,
    0x65, 0x72, 0x00, 0x68, 0x65, 0x61, 0x64, 0x00, 0x6d, 0x6f, 0x64, 0x65,
    0x00, 0x4d, 0x69, 0x63, 0x72, 0x6f, 0x73, 0x6f, 0x66, 0x74, 0x20, 0x28,
    0x52, 0x29, 0x20, 0x48, 0x4c, 0x53, 0x4c, 0x20, 0x53, 0x68, 0x61, 0x64,
    0x65, 0x72, 0x20, 0x43, 0x6f, 0x6d, 0x70, 0x69, 0x6c, 0x65, 0x72, 0x20,
    0x31, 0x30, 0x2e, 0x31, 0x00, 0xab, 0xab, 0xab, 0x49, 0x53, 0x47, 0x4e,
    0x50, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
    0x38, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0f, 0x03, 0x00, 0x00,
    0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x03, 0x03, 0x00, 0x00,
    0x53, 0x56, 0x5f, 0x50, 0x6f, 0x73, 0x69, 0x74, 0x69, 0x6f, 0x6e, 0x00,
    0x54, 0x45, 0x58, 0x43, 0x4f, 0x4f, 0x52, 0x44, 0x00, 0xab, 0xab, 0xab,
    0x4f, 0x53, 0x47, 0x4e, 0x2c, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x08, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0f, 0x00, 0x00, 0x00, 0x53, 0x56, 0x5f, 0x54, 0x61, 0x72, 0x67, 0x65,
    0x74, 0x00, 0xab, 0xab, 0x53, 0x48, 0x44, 0x52, 0x64, 0x04, 0x00, 0x00,
    0x40, 0x00, 0x00, 0x00, 0x19, 0x01, 0x00, 0x00, 0x59, 0x00, 0x00, 0x04,
    0x46, 0x8e, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
    0x5a, 0x00, 0x00, 0x03, 0x00, 0x60, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x58, 0x18, 0x00, 0x04, 0x00, 0x70, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x55, 0x55, 0x00, 0x00, 0x64, 0x20, 0x00, 0x04, 0x32, 0x10, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x62, 0x10, 0x00, 0x03,
    0x32, 0x10, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0x65, 0x00, 0x00, 0x03,
    0xf2, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x68, 0x00, 0x00, 0x02,
    0x03, 0x00, 0x00, 0x00, 0x31, 0x00, 0x00, 0x08, 0x12, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3f,
    0x0a, 0x80, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
    0x1f, 0x00, 0x04, 0x03, 0x0a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x1b, 0x00, 0x00, 0x05, 0x32, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x46, 0x10, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x36, 0x00, 0x00, 0x08,
    0xc2, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x2d, 0x00, 0x00, 0x07, 0xf2, 0x20, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x46, 0x0e, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x46, 0x7e, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3e, 0x00, 0x00, 0x01,
    0x15, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0a, 0x32, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x86, 0x80, 0x20, 0x80, 0x41, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xd6, 0x85, 0x20, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x32, 0x00, 0x00, 0x0a,
    0x32, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x10, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x46, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x86, 0x80, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x36, 0x00, 0x00, 0x05, 0x42, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x40, 0x00, 0x00, 0x00, 0x00, 0x80, 0xbf, 0x38, 0x00, 0x00, 0x09,
    0x72, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0x26, 0x09, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x46, 0x82, 0x20, 0x80, 0x41, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x32, 0x00, 0x00, 0x0c,
    0x72, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0x26, 0x89, 0x20, 0x80,
    0x41, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x46, 0x02, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x80,
    0x41, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x32, 0x00, 0x00, 0x0a,
    0x72, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0xf6, 0x8f, 0x20, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x96, 0x04, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x38, 0x00, 0x00, 0x09, 0x72, 0x00, 0x10, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x46, 0x02, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0x26, 0x89, 0x20, 0x80,
    0x41, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x32, 0x00, 0x00, 0x0c, 0x72, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x96, 0x84, 0x20, 0x80, 0x41, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x96, 0x04, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x46, 0x02, 0x10, 0x80, 0x41, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x32, 0x00, 0x00, 0x0c, 0x72, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x46, 0x02, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x40,
    0x00, 0x00, 0x00, 0x00, 0x46, 0x02, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x31, 0x00, 0x00, 0x07, 0x82, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x40, 0x00, 0x00, 0x17, 0xb7, 0xd1, 0xb8, 0x2a, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x1f, 0x00, 0x04, 0x03, 0x3a, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x36, 0x00, 0x00, 0x08, 0xf2, 0x20, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x02, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x3e, 0x00, 0x00, 0x01, 0x15, 0x00, 0x00, 0x01, 0x0e, 0x00, 0x00, 0x08,
    0x32, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0xa6, 0x0a, 0x10, 0x80, 0x41, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x09, 0x12, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0a, 0x80, 0x20, 0x80, 0x41, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x0a, 0xc2, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x06, 0x8c, 0x20, 0x80, 0x41, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x56, 0x89, 0x20, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0e, 0x00, 0x00, 0x07,
    0x12, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x2a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x09, 0x12, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x1a, 0x00, 0x10, 0x80, 0x41, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x2a, 0x80, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x0e, 0x00, 0x00, 0x07, 0x22, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x0a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3a, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x31, 0x00, 0x00, 0x0a, 0x32, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x46, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x02, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x00, 0x07,
    0x12, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1a, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x31, 0x00, 0x00, 0x0a, 0x62, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x02, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x3f,
    0x00, 0x00, 0x80, 0x3f, 0x00, 0x00, 0x00, 0x00, 0x06, 0x01, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x00, 0x07, 0x22, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x2a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x1a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x00, 0x07,
    0x12, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1a, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x1f, 0x00, 0x04, 0x03, 0x0a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x36, 0x00, 0x00, 0x08, 0xf2, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x02, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x3e, 0x00, 0x00, 0x01,
    0x15, 0x00, 0x00, 0x01, 0x45, 0x00, 0x00, 0x09, 0xf2, 0x20, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x46, 0x00, 0x10, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x46, 0x7e, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x60, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x3e, 0x00, 0x00, 0x01, 0x53, 0x54, 0x41, 0x54,
    0x74, 0x00, 0x00, 0x00, 0x26, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x12, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

#[cfg(test)]
mod tests {
    use super::factor::*;
    use super::*;
    use crate::xr::Tangents;

    fn desc(enable: u32, src: u32, dst: u32, op: u32, alpha: [u32; 3], mask: u32) -> Vec<u8> {
        let mut w = vec![
            0u32, 0, enable, src, dst, op, alpha[0], alpha[1], alpha[2], mask,
        ];
        w.extend(std::iter::repeat_n(0, 8 * 7));
        w.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    fn alpha_of(d: &[u8]) -> (u32, u32, u32, u32) {
        let w = |i: usize| u32::from_le_bytes([d[4 * i], d[4 * i + 1], d[4 * i + 2], d[4 * i + 3]]);
        (w(6), w(7), w(8), w(9))
    }

    #[test]
    fn the_uis_blends_get_coverage_in_alpha() {
        // the Tk font: SRC_ALPHA, INV_SRC_ALPHA; alpha ONE, ZERO
        let font = desc(1, SRC_ALPHA, INV_SRC_ALPHA, 1, [ONE, ZERO, 1], 0xf);
        let d = coverage_blend(&font).expect("changed");
        assert_eq!(alpha_of(&d), (ONE, INV_SRC_ALPHA, 1, 0xf));
        // the Tk menus: premultiplied colour
        let menu = desc(1, ONE, INV_SRC_ALPHA, 1, [ONE, ZERO, 1], 0xf);
        assert_eq!(
            alpha_of(&coverage_blend(&menu).expect("changed")),
            (ONE, INV_SRC_ALPHA, 1, 0xf)
        );
        // additive light adds no coverage
        let add = desc(1, SRC_ALPHA, ONE, 1, [ONE, ONE, 1], 0x7);
        assert_eq!(
            alpha_of(&coverage_blend(&add).expect("changed")),
            (ZERO, ONE, 1, 0xf)
        );
        // a fade by the blend factor
        assert_eq!(
            coverage_alpha(BLEND_FACTOR, INV_BLEND_FACTOR, 1),
            (BLEND_FACTOR, INV_BLEND_FACTOR)
        );
        // darkening (multiply, subtract) keeps the coverage
        assert_eq!(coverage_alpha(ZERO, SRC_COLOR, 1), (ZERO, ONE));
        assert_eq!(coverage_alpha(DEST_COLOR, ZERO, 1), (ZERO, ONE));
        assert_eq!(coverage_alpha(DEST_ALPHA, INV_SRC_ALPHA, 1), (ZERO, ONE));
        assert_eq!(coverage_alpha(ONE, ONE, 3), (ZERO, ONE));
    }

    #[test]
    fn blending_off_or_already_coverage_is_left_alone() {
        assert!(coverage_blend(&desc(0, ONE, ZERO, 1, [ONE, ZERO, 1], 0xf)).is_none());
        let over = desc(1, ONE, INV_SRC_ALPHA, 1, [ONE, INV_SRC_ALPHA, 1], 0xf);
        assert!(coverage_blend(&over).is_none());
        // a target written nowhere stays so
        let none = desc(1, ONE, INV_SRC_ALPHA, 1, [ONE, ZERO, 1], 0);
        assert_eq!(alpha_of(&coverage_blend(&none).expect("changed")).3, 0);
        assert!(coverage_blend(&[0u8; 12]).is_none());
    }

    #[test]
    fn the_window_is_the_world_under_the_premultiplied_ui() {
        // one pixel: no UI, half-covered grey, fully covered red
        let world = [200u8, 100, 50, 255].repeat(3);
        let mut ui = vec![0, 0, 0, 0, 64, 64, 64, 128, 0, 0, 255, 255];
        let whole = crate::xr::FrameView::default();
        compose(&mut ui, (3, 1), &world, (3, 1), &whole);
        assert_eq!(&ui[..4], &[200, 100, 50, 255]);
        assert_eq!(&ui[4..8], &[64 + 100, 64 + 50, 64 + 25, 255]);
        assert_eq!(&ui[8..], &[0, 0, 255, 255]);
        // the middle half of a 4x4 world (drawn twice as wide) on a 2x2 window
        let mut world = vec![0u8; 64];
        world[(4 + 1) * 4] = 9; // texel (1, 1)
        let mut ui = vec![0u8; 16];
        let game = Tangents::from_fovy(1.0, 1.0);
        let wide = crate::xr::FrameView {
            game,
            render: Tangents {
                left: game.left * 2.0,
                right: game.right * 2.0,
                up: game.up * 2.0,
                down: game.down * 2.0,
            },
            ..crate::xr::FrameView::default()
        };
        compose(&mut ui, (2, 2), &world, (4, 4), &wide);
        assert_eq!(ui[0], 9);
        assert_eq!(ui[4], 0);
    }

    #[test]
    fn the_game_camera_sees_its_view_within_the_drawn_one() {
        use crate::xr::{FrameView, Quat};
        let game = Tangents::from_fovy(1.0, 16.0 / 9.0);
        let same = FrameView {
            game,
            render: game,
            ..FrameView::default()
        };
        let near = |a: Option<[f32; 2]>, b: [f32; 2]| {
            a.is_some_and(|a| (a[0] - b[0]).abs() < 1e-5 && (a[1] - b[1]).abs() < 1e-5)
        };
        assert!(near(world_uv(&same, 0.3, 0.8), [0.3, 0.8]));
        // twice as wide and high, centred: the middle half
        let render = Tangents {
            left: game.left * 2.0,
            right: game.right * 2.0,
            up: game.up * 2.0,
            down: game.down * 2.0,
        };
        let wide = FrameView { render, ..same };
        assert!(near(world_uv(&wide, 0.0, 0.0), [0.25, 0.25]));
        assert!(near(world_uv(&wide, 1.0, 1.0), [0.75, 0.75]));
        // the camera turned 45 degrees left: straight ahead is now at the
        // drawn view's right edge (tangent 1 there)
        let (s, c) = std::f32::consts::FRAC_PI_8.sin_cos();
        let turned = FrameView {
            game: Tangents::from_fovy(1.0, 1.0),
            render: Tangents {
                left: -1.0,
                right: 1.0,
                up: 1.0,
                down: -1.0,
            },
            head: Quat([0.0, s, 0.0, c]),
            flat: false,
        };
        assert!(near(world_uv(&turned, 0.5, 0.5), [1.0, 0.5]));
        // a ray from the game's view behind the turned camera: nothing
        let behind = FrameView {
            head: Quat([0.0, 1.0, 0.0, 0.0]),
            ..turned
        };
        assert_eq!(world_uv(&behind, 0.5, 0.5), None);
        // no views: the texture as it is
        assert!(near(world_uv(&FrameView::default(), 0.2, 0.4), [0.2, 0.4]));
    }

    #[test]
    fn the_shaders_are_whole_dxbc_containers() {
        for code in [&VS_DXBC[..], &PS_DXBC[..]] {
            assert_eq!(&code[..4], b"DXBC");
            let size = u32::from_le_bytes([code[24], code[25], code[26], code[27]]);
            assert_eq!(size as usize, code.len());
        }
        assert_eq!(blend_desc().len(), 264);
        assert_eq!(raster_desc().len(), 40);
        assert_eq!(sampler_desc().len(), 52);
    }
}
