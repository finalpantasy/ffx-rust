//! Captures for the filter stages. Two call-site redirects (cdecl
//! forwarders): `0x1003cd90` (the `FilterQuad` wrapper: records the float
//! rect, then `dump::g_filter_quad` compares its floor/ceil integers) and
//! `0x1007e8c0` (the blur rect growth, compared with
//! `ffx_iggy_draw::filter::grow_rect`).

use std::ffi::c_void;
use std::sync::Mutex;

use ffx_iggy_draw::filter::grow_rect;

type W = u32;
const BASE: usize = 0x1000_0000;
const QUAD: usize = 0x1003_cd90;
const GROW: usize = 0x1007_e8c0;
const QUAD_SITES: [usize; 8] = [
    0x1001_976e, 0x1003_d689, 0x1003_d6d4, 0x1003_d722, 0x1003_d770, 0x1003_d7cf,
    0x1007_eab9, 0x1007_ed7f,
];
const QUAD_SITE_EXTRA: usize = 0x1007_f050;
/// `0x1003cea0` is a forwarder (`push ebp; pop ebp; jmp 0x1003cd90`).
const FWD: usize = 0x1003_cea0;
const FWD_SITES: [usize; 2] = [0x1001_994b, 0x1007_ce2e];
const GROW_SITES: [usize; 6] = [
    0x1001_5609, 0x1001_5635, 0x1001_5688, 0x1001_56c1, 0x1001_5711, 0x1007_eaa5,
];

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualProtect(addr: *mut c_void, size: usize, prot: u32, old: *mut u32) -> i32;
}

static ORIG_QUAD: Mutex<usize> = Mutex::new(0);
static ORIG_GROW: Mutex<usize> = Mutex::new(0);
/// The float rect of the `0x1003cd90` call in progress.
pub static RECT: Mutex<Option<[f32; 4]>> = Mutex::new(None);

unsafe fn redirect(site: usize, target: usize, new: usize) -> bool {
    // SAFETY: five bytes of the DLL's code.
    let b = unsafe { std::slice::from_raw_parts(site as *const u8, 5) };
    let rel = i32::from_le_bytes([b[1], b[2], b[3], b[4]]);
    if b[0] != 0xe8 || (site + 5).wrapping_add(rel as usize) != target {
        eprintln!("hook: no call to {target:#x} at {site:#x}");
        return false;
    }
    let rel = new.wrapping_sub(site + 5) as i32;
    let mut old = 0;
    // SAFETY: the call's operand.
    unsafe {
        VirtualProtect((site + 1) as *mut c_void, 4, 0x40, &raw mut old);
        std::ptr::write_unaligned((site + 1) as *mut i32, rel);
        VirtualProtect((site + 1) as *mut c_void, 4, old, &raw mut old);
    }
    true
}

/// # Safety
/// `module` is the loaded `iggy_w32.dll`.
pub unsafe fn install(module: *mut c_void) {
    let d = (module as usize).wrapping_sub(BASE);
    *ORIG_QUAD.lock().unwrap() = QUAD + d;
    *ORIG_GROW.lock().unwrap() = GROW + d;
    let mut n = 0;
    for s in QUAD_SITES.iter().chain([&QUAD_SITE_EXTRA]) {
        // SAFETY: as above.
        n += usize::from(unsafe { redirect(s + d, QUAD + d, hook_quad as usize) });
    }
    for s in FWD_SITES {
        // SAFETY: as above.
        n += usize::from(unsafe { redirect(s + d, FWD + d, hook_quad as usize) });
    }
    for s in GROW_SITES {
        // SAFETY: as above.
        n += usize::from(unsafe { redirect(s + d, GROW + d, hook_grow as usize) });
    }
    eprintln!("hook: {n} filter call sites redirected");
}

unsafe extern "C" fn hook_quad(p: W, st: W, rect: *const f32) -> W {
    // SAFETY: four floats.
    let r = unsafe { [*rect, *rect.add(1), *rect.add(2), *rect.add(3)] };
    *RECT.lock().unwrap() = Some(r);
    let f: unsafe extern "C" fn(W, W, *const f32) -> W =
        // SAFETY: the DLL's own function.
        unsafe { std::mem::transmute(*ORIG_QUAD.lock().unwrap()) };
    // SAFETY: forwards the caller's arguments.
    let ret = unsafe { f(p, st, rect) };
    *RECT.lock().unwrap() = None;
    ret
}

unsafe extern "C" fn hook_grow(p: W, out: *mut f32, inp: *const f32, bx: f32, by: f32, passes: i32) -> W {
    // SAFETY: the player's two scale floats, four floats in, four out.
    let (sc, i) = unsafe {
        (
            [
                *((p as usize + 0x19e4) as *const f32),
                *((p as usize + 0x19e8) as *const f32),
            ],
            [*inp, *inp.add(1), *inp.add(2), *inp.add(3)],
        )
    };
    let f: unsafe extern "C" fn(W, *mut f32, *const f32, f32, f32, i32) -> W =
        // SAFETY: the DLL's own function.
        unsafe { std::mem::transmute(*ORIG_GROW.lock().unwrap()) };
    // SAFETY: forwards the caller's arguments.
    let ret = unsafe { f(p, out, inp, bx, by, passes) };
    // SAFETY: four floats out.
    let o = unsafe { [*out, *out.add(1), *out.add(2), *out.add(3)] };
    let want = grow_rect(i, sc, bx, by, passes);
    let ok = (0..4).all(|k| want[k].to_bits() == o[k].to_bits());
    crate::hooks::tally("filter-grow", ok);
    if !ok {
        eprintln!("filter-grow miss: in {i:?} scale {sc:?} b {bx} {by} passes {passes} got {o:?} want {want:?}");
    }
    ret
}
