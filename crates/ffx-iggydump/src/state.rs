//! Draw-state stage: `iggy_setup_fill_style` (`0x10093070`) builds the
//! render state of every shape fill. Its three call sites are redirected
//! here; the original runs, then the port (`ffx_iggy_draw::state`) is fed the
//! same inputs and the state bytes are compared. The texture cache's answer
//! for a bitmap (`0x10045c20`, call site `0x1009339f`) is recorded as an
//! input to the port. The setup takes eight cdecl arguments (the decompile shows seven):
//! player, state, fill, morph ratio, colour transform, two culling pointers and
//! the culling rect (unset in every movie here).

use std::ffi::c_void;
use std::sync::Mutex;

use ffx_iggy_draw::state::{ColorXform, Level, Lookup, Paint, fill_style};

type W = usize;

const SETUP: usize = 0x1009_3070;
const SITES: [usize; 3] = [0x1003_cf84, 0x1003_dc25, 0x1007_cc30];
const CACHE: usize = 0x1004_5c20;
const CACHE_SITE: usize = 0x1009_339f;
const SMOOTH: usize = 0x100d_26bc;
const IDENTITY: usize = 0x100c_8518;
const CULL: [usize; 2] = [0x1d0c, 0x1d10];

static DELTA: Mutex<usize> = Mutex::new(0);
static LOOKUP: Mutex<Option<Lookup>> = Mutex::new(None);

unsafe extern "system" {
    fn VirtualProtect(addr: *mut c_void, size: usize, prot: u32, old: *mut u32) -> i32;
}

type SetupFn = unsafe extern "C" fn(W, W, W, f32, W, W, W, W);
type CacheFn = unsafe extern "C" fn(W, W, W, W, W, W, f32, f32) -> W;

unsafe fn patch(site: usize, hook: usize) {
    let new = hook.wrapping_sub(site + 5) as i32;
    let mut old = 0;
    // SAFETY: four bytes of a call operand inside the DLL's code.
    unsafe {
        VirtualProtect((site + 1) as *mut c_void, 4, 0x40, &raw mut old);
        std::ptr::write_unaligned((site + 1) as *mut i32, new);
        VirtualProtect((site + 1) as *mut c_void, 4, old, &raw mut old);
    }
}

/// Redirects the setup calls and the bitmap cache call inside the setup.
///
/// # Safety
/// `delta` is the load address minus the image base of the game's `iggy_w32.dll`.
pub unsafe fn install(delta: usize) {
    *DELTA.lock().unwrap() = delta;
    for (k, s) in SITES.iter().enumerate() {
        let a = s.wrapping_add(delta);
        // SAFETY: a `call rel32` to the setup function.
        unsafe {
            let b = std::slice::from_raw_parts(a as *const u8, 5);
            let rel = i32::from_le_bytes([b[1], b[2], b[3], b[4]]);
            if b[0] == 0xe8 && (a + 5).wrapping_add(rel as usize) == SETUP.wrapping_add(delta) {
                patch(a, [hook0 as usize, hook1 as usize, hook2 as usize][k]);
                eprintln!("hook: setup_fill_style call at {s:#x}");
            }
        }
    }
    let a = CACHE_SITE.wrapping_add(delta);
    // SAFETY: a `call rel32` to the texture cache.
    unsafe {
        let b = std::slice::from_raw_parts(a as *const u8, 5);
        let rel = i32::from_le_bytes([b[1], b[2], b[3], b[4]]);
        if b[0] == 0xe8 && (a + 5).wrapping_add(rel as usize) == CACHE.wrapping_add(delta) {
            patch(a, hook_cache as usize);
        }
    }
}

unsafe extern "C" fn hook_cache(p: W, info: W, kind: W, flag: W, w: W, h: W, f0: f32, f1: f32) -> W {
    let delta = *DELTA.lock().unwrap();
    let orig: CacheFn = unsafe { std::mem::transmute(CACHE.wrapping_add(delta)) };
    let r = unsafe { orig(p, info, kind, flag, w, h, f0, f1) };
    // SAFETY: the out words of the caller's locals.
    unsafe {
        *LOOKUP.lock().unwrap() = Some(Lookup {
            tex: r as u32,
            flag: *(flag as *const i32),
            w: *(w as *const i32),
            h: *(h as *const i32),
        });
    }
    r
}

unsafe fn rd<T: Copy>(p: W) -> T {
    // SAFETY: the caller passes a live address.
    unsafe { std::ptr::read_unaligned(p as *const T) }
}

unsafe fn mat(p: W) -> [f32; 6] {
    // SAFETY: six floats.
    unsafe { rd(p) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn hook_setup(site: usize, player: W, state: W, fill: W, ratio: f32, cx: W, a6: W, a7: W, a8: W) {
    let delta = *DELTA.lock().unwrap();
    let orig: SetupFn = unsafe { std::mem::transmute(SETUP.wrapping_add(delta)) };
    *LOOKUP.lock().unwrap() = None;
    if std::env::var_os("IGGYDUMP_TRACE").is_some() {
        eprintln!("setup site {site} player {player:x} state {state:x} fill {fill:x} ratio {ratio} cx {cx:x} a6 {a6:x} a7 {a7:x} a8 {a8:x}");
    }
    // Inputs before the call (the call rewrites the fill's texture handle).
    // SAFETY: Iggy's player, level block and fill record.
    let (level, paint, cxf, smooth_off, culled) = unsafe {
        let idx: i32 = rd(player + 0x1d04);
        let lb = player.wrapping_add(0x1a14).wrapping_add((idx as usize).wrapping_mul(0x1c));
        let level = Level {
            test: rd(lb + 5),
            write: rd(lb + 6),
            scissor_on: rd(lb + 8),
            scissor: rd(lb + 0xc),
        };
        let kind: u8 = rd(fill);
        let info: W = rd(fill + 0x38);
        let paint = match kind {
            0 => Some(Paint::Solid {
                c0: rd(fill + 8),
                c1: rd(fill + 0xc),
            }),
            0x10 | 0x12 | 0x13 => Some(Paint::Gradient {
                kind,
                wrap: rd(info),
                focal: rd(info + 4),
                tex: 0,
                m0: mat(fill + 8),
                m1: mat(fill + 0x20),
            }),
            0x40..=0x43 => Some(Paint::Bitmap {
                kind,
                p: rd(rd::<W>(fill + 0x38) + 0x1c),
                m0: mat(fill + 8),
                m1: mat(fill + 0x20),
            }),
            _ => None,
        };
        let cxf = (cx != 0).then(|| ColorXform {
            has_add: rd::<u8>(cx + 1) != 0,
            has_mul: rd::<u8>(cx + 2) != 0,
            mul: rd(cx + 4),
        });
        let smooth_off = rd::<u32>(SMOOTH.wrapping_add(delta)) == 0;
        let culled = CULL.iter().any(|o| rd::<u32>(player + o) != 0);
        (level, paint, cxf, smooth_off, culled)
    };
    // SAFETY: the original, same arguments.
    unsafe { orig(player, state, fill, ratio, cx, a6, a7, a8) };
    let lookup = LOOKUP.lock().unwrap().take().unwrap_or_default();
    let Some(mut paint) = paint else {
        crate::hooks::tally("draw-state", false);
        return;
    };
    let tex_after: u32 = unsafe { rd(fill + 4) };
    if let Paint::Gradient { tex, .. } = &mut paint {
        *tex = tex_after;
    }
    let want = fill_style(&level, &paint, ratio, cxf.as_ref(), lookup, smooth_off);
    // SAFETY: the state block the original just wrote.
    let got: Vec<u8> = unsafe { std::slice::from_raw_parts(state as *const u8, ffx_iggy_draw::state::LEN).to_vec() };
    let wb = want.to_bytes();
    let bad: Vec<usize> = (0..wb.len()).filter(|&i| want.valid(i) && wb[i] != got[i]).collect();
    // The pointer fields.
    let add_ptr: W = unsafe { rd(state + 0x18) };
    let add_ok = if want.add { add_ptr == cx + 0x14 } else { add_ptr == 0 };
    let inv: W = unsafe { rd(state + 0x28) };
    let ok = bad.is_empty() && add_ok && inv == IDENTITY.wrapping_add(delta) && !culled;
    crate::hooks::tally("draw-state", ok);
    let kind = match &paint {
        Paint::Solid { .. } => "solid",
        Paint::Gradient { .. } => "gradient",
        Paint::Bitmap { .. } => "bitmap",
    };
    crate::hooks::tally(&format!("draw-state-{kind}"), ok);
    if !ok {
        crate::hooks::line(format!(
            "{{\"f\":\"DrawStateMismatch\",\"site\":{site},\"kind\":\"{kind}\",\"bad\":{bad:?},\"add\":{add_ok},\"culled\":{culled},\"got\":{:?},\"want\":{:?}}}",
            &got[..0x80],
            wb
        ));
    }
}

macro_rules! site_hook {
    ($name:ident, $k:expr) => {
        unsafe extern "C" fn $name(p: W, s: W, f: W, r: f32, c: W, a6: W, a7: W, a8: W) {
            unsafe { hook_setup($k, p, s, f, r, c, a6, a7, a8) }
        }
    };
}
site_hook!(hook0, 0);
site_hook!(hook1, 1);
site_hook!(hook2, 2);
