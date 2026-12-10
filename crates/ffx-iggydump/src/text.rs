//! Text stage: the glyph calls of Iggy's text-run loop `0x100740d0`.
//!
//! The loop walks a run node (size, pen start, y, then `(glyph, advance)`
//! pairs) and calls `0x1007db90` per glyph; the call site at `0x100741db`
//! is redirected here to record `(font, size, glyph, x, y)`.

use std::ffi::c_void;
use std::sync::Mutex;

type W = usize;
type GlyphFn = unsafe extern "C" fn(W, W, f32, W, f32, f32, W, W);

const RUN_LOOP: (usize, usize) = (0x1007_40d0, 0x1007_4270);
const GLYPH_DRAW: usize = 0x1007_db90;
/// The twip scale constant the loop multiplies by (`0x100abdbc`).
const TWIP_SCALE: usize = 0x100a_bdbc;

static ORIG: Mutex<usize> = Mutex::new(0);
static SCALE: Mutex<usize> = Mutex::new(0);

unsafe extern "system" {
    fn VirtualProtect(addr: *mut c_void, size: usize, prot: u32, old: *mut u32) -> i32;
}

/// Redirect the glyph call inside the run loop.
///
/// # Safety
/// `delta` is the load address minus the image base of the game's `iggy_w32.dll`.
pub unsafe fn install(delta: usize) {
    let target = GLYPH_DRAW.wrapping_add(delta);
    *ORIG.lock().unwrap() = target;
    *SCALE.lock().unwrap() = TWIP_SCALE.wrapping_add(delta);
    let (lo, hi) = (RUN_LOOP.0.wrapping_add(delta), RUN_LOOP.1.wrapping_add(delta));
    let mut a = lo;
    while a + 5 <= hi {
        // SAFETY: inside the DLL's code section.
        let b = unsafe { std::slice::from_raw_parts(a as *const u8, 5) };
        let rel = i32::from_le_bytes([b[1], b[2], b[3], b[4]]);
        if b[0] == 0xe8 && (a + 5).wrapping_add(rel as usize) == target {
            let new = (hook_glyph as usize).wrapping_sub(a + 5) as i32;
            let mut old = 0;
            // SAFETY: four bytes of the call's operand.
            unsafe {
                VirtualProtect((a + 1) as *mut c_void, 4, 0x40, &raw mut old);
                std::ptr::write_unaligned((a + 1) as *mut i32, new);
                VirtualProtect((a + 1) as *mut c_void, 4, old, &raw mut old);
            }
            eprintln!("hook: glyph call at {:#x}", a.wrapping_sub(delta));
        }
        a += 1;
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn hook_glyph(
    player: W,
    font: W,
    size: f32,
    glyph: W,
    x: f32,
    y: f32,
    xf: W,
    a8: W,
) {
    let f: GlyphFn = unsafe { std::mem::transmute(*ORIG.lock().unwrap()) };
    // SAFETY: the loop's constant.
    let c = unsafe { *(*SCALE.lock().unwrap() as *const f32) };
    crate::hooks::line(format!(
        "{{\"f\":\"TextGlyph\",\"font\":\"{font:x}\",\"size\":{size},\"glyph\":{},\"x\":{x},\"y\":{y},\"c\":{c},\"a8\":\"{a8:x}\"}}",
        glyph & 0xffff
    ));
    unsafe { f(player, font, size, glyph, x, y, xf, a8) };
}
