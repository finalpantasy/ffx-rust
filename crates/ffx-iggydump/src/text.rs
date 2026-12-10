//! Text stage: the glyph calls of Iggy's text-run loop `0x100740d0`.
//!
//! The loop walks a run node (size, pen start, y, then `(glyph, advance)`
//! pairs) and calls `0x1007db90` per glyph; the call site at `0x100741db`
//! is redirected here to record `(font, size, glyph, x, y)`.

use std::ffi::c_void;
use std::sync::Mutex;

type W = usize;
type GlyphFn = unsafe extern "C" fn(W, W, f32, W, f32, f32, W, W);

const RUN_LOOP: (usize, usize) = (0x1000_1000, 0x100a_a000);
/// Call sites of the glyph draw: the run loop and two text-field loops.
const SITES: [usize; 3] = [0x1007_41db, 0x1007_8bbb, 0x1007_9c3a];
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
            let Some(k) = SITES.iter().position(|s| s.wrapping_add(delta) == a) else {
                a += 1;
                continue;
            };
            let new = ([hook_glyph0 as usize, hook_glyph1 as usize, hook_glyph2 as usize][k]).wrapping_sub(a + 5) as i32;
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
#[allow(clippy::float_cmp)]
unsafe fn hook_glyph(
    site: usize,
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
    if let Some((adv, asc)) = advance(glyph & 0xffff) {
        let mut p = PREV.lock().unwrap();
        if let Some((ps, py, psz, px, pa)) = *p
            && ps == site
            && py == y
            && psz == size
            && x >= px // a pen that moves back starts a new run
        {
            let want = px + ffx_iggy_draw::text::advance_px(pa, size);
            crate::hooks::tally("text-x", want == x);
        }
        crate::hooks::tally("text-y", ffx_iggy_draw::text::baseline_px(asc, size) == y);
        *p = Some((site, y, size, x, adv));
    }
    crate::hooks::line(format!(
        "{{\"f\":\"TextGlyph\",\"site\":{site},\"font\":\"{font:x}\",\"size\":{size},\"glyph\":{},\"x\":{x},\"y\":{y},\"c\":{c},\"a8\":\"{a8:x}\"}}",
        glyph & 0xffff
    ));
    unsafe { f(player, font, size, glyph, x, y, xf, a8) };
}

macro_rules! site_hook {
    ($name:ident, $k:expr) => {
        #[allow(clippy::too_many_arguments)]
        unsafe extern "C" fn $name(p: W, font: W, size: f32, g: W, x: f32, y: f32, xf: W, a8: W) {
            unsafe { hook_glyph($k, p, font, size, g, x, y, xf, a8) }
        }
    };
}
site_hook!(hook_glyph0, 0);
site_hook!(hook_glyph1, 1);
site_hook!(hook_glyph2, 2);

/// Per font in the movie: its glyphs' advances (twips of a 20480 em).
static FONTS: Mutex<Vec<(u16, Vec<u16>)>> = Mutex::new(Vec::new());

/// Reads the movie's DefineFont2/3 advance tables.
pub fn set_movie(data: &[u8]) {
    use swf::Tag;
    let mut out = Vec::new();
    if let Ok(buf) = swf::decompress_swf(data)
        && let Ok(movie) = swf::parse_swf(&buf)
    {
        for t in &movie.tags {
            if let Tag::DefineFont2(f) = t {
                out.push((
                    f.layout.as_ref().map_or(0, |l| l.ascent),
                    f.glyphs.iter().map(|g| g.advance).collect(),
                ));
            }
        }
    }
    *FONTS.lock().unwrap() = out;
}

/// Advance of `glyph` in the movie's first font that has it.
fn advance(glyph: usize) -> Option<(u16, u16)> {
    FONTS
        .lock()
        .unwrap()
        .iter()
        .find_map(|(asc, f)| f.get(glyph).map(|a| (*a, *asc)))
}

/// Previous glyph of the run: (site, y, size, x, advance).
type Prev = (usize, f32, f32, f32, u16);
static PREV: Mutex<Option<Prev>> = Mutex::new(None);
