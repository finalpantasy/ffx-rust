//! Capture of `gr_strokepath_10057eb0` (the morph line strokes drawn in
//! screen space): the call at `0x1007d019` is redirected to a cdecl
//! forwarder that records the inputs, runs the port
//! (`ffx_iggy_draw::screen`) and queues its nodes; the draws the original
//! then makes (through its callback, `0x1007c340`) are compared against
//! that queue in `hooks::compare_inline`.

use std::ffi::c_void;
use std::fmt::Write as _;
use std::sync::Mutex;

use ffx_iggy_draw::Segment;
use ffx_iggy_draw::screen::{LineStyle, ScreenPath};

use crate::hooks::{bytes, f32s, iggy_morph_end, iggy_shape, line};

type W = u32;

const BASE: usize = 0x1000_0000;
const CALL_SITE: usize = 0x1007_d019;
const TARGET: usize = 0x1005_7eb0;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualProtect(addr: *mut c_void, size: usize, prot: u32, old: *mut u32) -> i32;
}

static ORIG: Mutex<usize> = Mutex::new(0);
/// The port's nodes for the call in progress, front first; `None` when the
/// port failed (reason kept).
pub static QUEUE: Mutex<Vec<Result<Segment, String>>> = Mutex::new(Vec::new());
/// Calls so far (labels the lines).
static CALLS: Mutex<u32> = Mutex::new(0);

/// Redirects the call at `0x1007d019`.
///
/// # Safety
/// `module` is the loaded `iggy_w32.dll`.
pub unsafe fn install(module: *mut c_void) {
    let delta = (module as usize).wrapping_sub(BASE);
    let a = CALL_SITE.wrapping_add(delta);
    let target = TARGET.wrapping_add(delta);
    // SAFETY: five bytes of the DLL's code.
    let b = unsafe { std::slice::from_raw_parts(a as *const u8, 5) };
    let rel = i32::from_le_bytes([b[1], b[2], b[3], b[4]]);
    if b[0] != 0xe8 || (a + 5).wrapping_add(rel as usize) != target {
        eprintln!("hook: no call to 0x10057eb0 at 0x1007d019");
        return;
    }
    *ORIG.lock().unwrap() = target;
    let new = (hook as usize).wrapping_sub(a + 5) as i32;
    let mut old = 0;
    // SAFETY: the call's operand.
    unsafe {
        VirtualProtect((a + 1) as *mut c_void, 4, 0x40, &raw mut old);
        std::ptr::write_unaligned((a + 1) as *mut i32, new);
        VirtualProtect((a + 1) as *mut c_void, 4, old, &raw mut old);
    }
    eprintln!("hook: call at 0x1007d019 -> screen path");
}

type PathFn = unsafe extern "C" fn(W, W, W, W, W, W, f32, W, W, W, W, W) -> W;

fn fl(v: &[f32]) -> String {
    v.iter()
        .map(|x| format!("{x:?}"))
        .collect::<Vec<_>>()
        .join(",")
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
unsafe extern "C" fn hook(
    a1: W,
    player: W,
    m2: W,
    tr: W,
    table: W,
    sh: W,
    ratio: f32,
    end: W,
    aa: W,
    a10: W,
    cb: W,
    ctx: W,
) -> W {
    let f: PathFn = unsafe { std::mem::transmute(*ORIG.lock().unwrap()) };
    let call = {
        let mut c = CALLS.lock().unwrap();
        *c += 1;
        *c
    };
    let m = unsafe { f32s(m2, 4) };
    let t = unsafe { f32s(tr, 2) };
    let tb = unsafe { f32s(table, 4) };
    let tol = unsafe { *((player as usize + 0x192c) as *const f32) };
    let (start, _) = unsafe { iggy_shape(sh) };
    let recs = unsafe { *((sh as usize + 0x10) as *const W) };
    let line_styles: Vec<u16> = (0..start.edges.len())
        .map(|i| unsafe { *((recs as usize + i * 0x18 + 0x16) as *const u16) })
        .collect();
    let ends = if end == 0 {
        Vec::new()
    } else {
        unsafe { iggy_morph_end(end, &start) }
    };
    let ls = unsafe { *((sh as usize + 0x1c) as *const W) };
    let styles: Vec<LineStyle> = if ls == 0 {
        Vec::new()
    } else {
        let n = unsafe { *(ls as *const W) } as usize;
        (0..n)
            .map(|i| LineStyle {
                raw: unsafe { bytes(ls + 4 + (i * 0x4c) as W, 0x4c) },
            })
            .collect()
    };
    let p = ScreenPath {
        start,
        line_styles,
        end: ends,
        ratio,
        m: [m[0], m[1], m[2], m[3]],
        t: [t[0], t[1]],
        table: [tb[0], tb[1], tb[2], tb[3]],
        styles,
        aa,
        a10,
        tol,
    };
    let port = ffx_iggy_draw::screen::stroke(&p);
    {
        let mut q = QUEUE.lock().unwrap();
        q.clear();
        match &port {
            Ok(segs) => q.extend(segs.iter().cloned().map(Ok)),
            Err(e) => q.push(Err(e.to_string())),
        }
    }
    let edges = p
        .start
        .edges
        .iter()
        .zip(&p.line_styles)
        .map(|(e, l)| {
            format!(
                "[{},{:?},{:?},{:?},{:?},{},{},{l}]",
                e.kind as u8, e.x, e.y, e.cx, e.cy, e.fill0, e.fill1
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let ends = p
        .end
        .iter()
        .map(|a| {
            format!(
                "[{}]",
                a.iter()
                    .map(|e| format!(
                        "[{},{:?},{:?},{:?},{:?}]",
                        e.kind as u8, e.x, e.y, e.cx, e.cy
                    ))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let styles = p
        .styles
        .iter()
        .map(|s| {
            format!(
                "\"{}\"",
                s.raw.iter().fold(String::new(), |mut o, b| {
                    let _ = write!(o, "{b:02x}");
                    o
                })
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    line(format!(
        "{{\"f\":\"screen-call\",\"call\":{call},\"a1\":{a1},\"m\":[{}],\"t\":[{}],\"table\":[{}],\"ratio\":{ratio:?},\"aa\":{aa},\"a10\":{a10},\"tol\":{tol:?},\"edges\":[{edges}],\"end\":[{ends}],\"styles\":[{styles}]}}",
        fl(&m),
        fl(&t),
        fl(&tb)
    ));
    let r = unsafe { f(a1, player, m2, tr, table, sh, ratio, end, aa, a10, cb, ctx) };
    let left = QUEUE.lock().unwrap().len();
    if left > 0 {
        line(format!(
            "{{\"f\":\"screen-left\",\"call\":{call},\"nodes\":{left}}}"
        ));
    }
    r
}

/// A screen-space draw against the front of the port's queue.
pub fn compare(n: u32, vtx: &[u8], idx: &[u8]) -> bool {
    let next = {
        let mut q = QUEUE.lock().unwrap();
        if q.is_empty() {
            None
        } else {
            Some(q.remove(0))
        }
    };
    let call = *CALLS.lock().unwrap();
    let (ok, why) = match next {
        None => (false, "no port node".to_owned()),
        Some(Err(e)) => (false, format!("not ported: {e}")),
        Some(Ok(s)) => {
            let (v, i) = (s.vertex_bytes(), s.index_bytes());
            if v == vtx && i == idx {
                (true, "match".to_owned())
            } else if v != vtx {
                let k = v.iter().zip(vtx).position(|(a, b)| a != b);
                (
                    false,
                    format!(
                        "vertices: first diff byte {k:?} (vertex {:?}), {} vs {} vertices",
                        k.map(|k| k / 16),
                        v.len() / 16,
                        vtx.len() / 16
                    ),
                )
            } else {
                let k = i.iter().zip(idx).position(|(a, b)| a != b);
                (
                    false,
                    format!(
                        "indices: first diff at index {:?}, {} vs {}",
                        k.map(|k| k / 2),
                        i.len() / 2,
                        idx.len() / 2
                    ),
                )
            }
        }
    };
    let verts = vtx
        .chunks_exact(16)
        .map(|c| ffx_iggy_draw::StrokeVertex::from_bytes(c).json())
        .collect::<Vec<_>>()
        .join(",");
    let ix = idx
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]).to_string())
        .collect::<Vec<_>>()
        .join(",");
    line(format!(
        "{{\"f\":\"screen-draw\",\"draw\":{n},\"call\":{call},\"port\":{why:?},\"v\":[{verts}],\"i\":[{ix}]}}"
    ));
    ok
}
