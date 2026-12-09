//! Stage capture: the calls `swf_drawable_buildFills_10027aa0` makes to the
//! AA-mesh stroker (`gr_strokepath_build_10058bb0`) and the triangulator
//! (`swf_triangulate_10048170`) are redirected (their `call rel32` in the
//! loaded image) to cdecl forwarders that record each call's inputs and
//! outputs, then hand them to the pure-Rust port (`ffx-iggy-draw`) and
//! compare byte for byte.

use std::ffi::c_void;
use std::sync::Mutex;

use ffx_iggy_draw::{Matrix, Polyline, StrokeVertex};

type W = u32;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualProtect(addr: *mut c_void, size: usize, prot: u32, old: *mut u32) -> i32;
}

/// Image base the addresses below are written for.
const BASE: usize = 0x1000_0000;
const BUILD_FILLS: (usize, usize) = (0x1002_7aa0, 0x1002_81a0);
const STROKE: usize = 0x1005_8bb0;
const TRIANGULATE: usize = 0x1004_8170;

static ORIG: Mutex<[usize; 2]> = Mutex::new([0; 2]);
static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Per-movie tallies: (stage, matched, total).
static TALLY: Mutex<Vec<(String, u32, u32)>> = Mutex::new(Vec::new());

fn line(s: String) {
    LINES.lock().unwrap().push(s);
}

fn tally(stage: &str, ok: bool) {
    let mut t = TALLY.lock().unwrap();
    if let Some(e) = t.iter_mut().find(|e| e.0 == stage) {
        e.1 += u32::from(ok);
        e.2 += 1;
    } else {
        t.push((stage.to_owned(), u32::from(ok), 1));
    }
}

/// Lines recorded since the last call (one JSON object per stage call).
pub fn take_lines() -> Vec<String> {
    std::mem::take(&mut *LINES.lock().unwrap())
}

/// `stage matched/total` for every stage since the last call.
pub fn take_tally() -> String {
    let t = std::mem::take(&mut *TALLY.lock().unwrap());
    t.iter()
        .map(|(s, m, n)| format!("{s} {m}/{n} match"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Redirects the stroker and triangulator calls inside buildFills.
///
/// # Safety
/// `module` is the loaded `iggy_w32.dll` (sha256 in `docs/formats/iggy-draw.md`).
pub unsafe fn install(module: *mut c_void) {
    let delta = (module as usize).wrapping_sub(BASE);
    let lo = BUILD_FILLS.0.wrapping_add(delta);
    let hi = BUILD_FILLS.1.wrapping_add(delta);
    let targets = [
        (STROKE.wrapping_add(delta), hook_stroke as usize),
        (TRIANGULATE.wrapping_add(delta), hook_triangulate as usize),
    ];
    let mut orig = ORIG.lock().unwrap();
    for (k, &(target, hook)) in targets.iter().enumerate() {
        orig[k] = target;
        let mut a = lo;
        while a + 5 <= hi {
            // SAFETY: inside the DLL's code section.
            let b = unsafe { std::slice::from_raw_parts(a as *const u8, 5) };
            let rel = i32::from_le_bytes([b[1], b[2], b[3], b[4]]);
            if b[0] == 0xe8 && (a + 5).wrapping_add(rel as usize) == target {
                let new = hook.wrapping_sub(a + 5) as i32;
                let mut old = 0;
                // SAFETY: four bytes of the call's operand.
                unsafe {
                    VirtualProtect((a + 1) as *mut c_void, 4, 0x40, &raw mut old);
                    std::ptr::write_unaligned((a + 1) as *mut i32, new);
                    VirtualProtect((a + 1) as *mut c_void, 4, old, &raw mut old);
                }
                eprintln!(
                    "hook: call at {:#x} -> {}",
                    a.wrapping_sub(delta),
                    ["stroke", "triangulate"][k]
                );
            }
            a += 1;
        }
    }
}

unsafe fn f32s(p: W, n: usize) -> Vec<f32> {
    // SAFETY: caller passes a live array of n floats.
    unsafe { std::slice::from_raw_parts(p as *const f32, n).to_vec() }
}

unsafe fn bytes(p: W, n: usize) -> Vec<u8> {
    if p == 0 || n == 0 {
        return Vec::new();
    }
    // SAFETY: caller passes a live array of n bytes.
    unsafe { std::slice::from_raw_parts(p as *const u8, n).to_vec() }
}

/// The 16-byte polyline records (count, points, flag, extra).
unsafe fn polylines(p: W, n: W) -> Vec<Polyline> {
    (0..n as usize)
        .map(|i| {
            // SAFETY: n records of 4 words.
            let w = unsafe { std::slice::from_raw_parts((p as *const W).add(i * 4), 4) };
            let pts = unsafe { f32s(w[1], w[0] as usize * 2) };
            Polyline {
                points: pts.chunks_exact(2).map(|c| [c[0], c[1]]).collect(),
                flag: w[2],
                extra: w[3],
            }
        })
        .collect()
}

fn fl(v: &[f32]) -> String {
    v.iter()
        .map(|x| format!("{x:?}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn first_diff(a: &[u8], b: &[u8]) -> String {
    match a.iter().zip(b).position(|(x, y)| x != y) {
        Some(i) => format!("byte {i} (vertex {}, field byte {})", i / 16, i % 16),
        None => format!("lengths {} vs {}", a.len(), b.len()),
    }
}

type StrokeFn = unsafe extern "C" fn(W, W, W, W, f32, W, W, W, W) -> W;
type TriFn = unsafe extern "C" fn(W, W, W, W, W, W, W, W, f32) -> W;

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_lines)]
unsafe extern "C" fn hook_stroke(
    player: W,
    player2: W,
    m2: W,
    tr: W,
    p5: f32,
    lines: W,
    n: W,
    p8: W,
    flip: W,
) -> W {
    let f: StrokeFn = unsafe { std::mem::transmute(ORIG.lock().unwrap()[0]) };
    let m = unsafe { f32s(m2, 4) };
    let t = unsafe { f32s(tr, 2) };
    let tol = unsafe { *((player as usize + 0x192c) as *const f32) };
    // DAT_100c8068, the AA band width (.data), read live.
    let aa_width = unsafe { *((ORIG.lock().unwrap()[0] - STROKE + 0x100c_8068) as *const f32) };
    let polys = unsafe { polylines(lines, n) };
    let r = unsafe { f(player, player2, m2, tr, p5, lines, n, p8, flip) };
    // Output: a list of nodes: word 0 next, 2 indices (u16), 3 vertices
    // (16 bytes each, screen space), 4 index count, 5 vertex count.
    let mut got = Vec::new();
    let mut nodes = Vec::new();
    let mut p = r;
    while p != 0 {
        let w = unsafe { std::slice::from_raw_parts(p as *const W, 8).to_vec() };
        let nv = w[5] as usize;
        let vtx = unsafe { bytes(w[3], nv * 16) };
        // Word 2 the u16 indices, word 4 their count.
        let idx = unsafe { bytes(w[2], w[4] as usize * 2) };
        nodes.push(format!(
            "{{\"w\":[{}],\"v\":[{}],\"i\":[{}]}}",
            w.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(","),
            vtx.chunks_exact(16)
                .map(|c| StrokeVertex::from_bytes(c).json())
                .collect::<Vec<_>>()
                .join(","),
            idx.chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]).to_string())
                .collect::<Vec<_>>()
                .join(",")
        ));
        got.push((vtx, idx));
        p = w[0];
    }
    let mat = Matrix {
        a: m[0],
        b: m[1],
        c: m[2],
        d: m[3],
        tx: t[0],
        ty: t[1],
    };
    let port = ffx_iggy_draw::stroke::aa_mesh(&mat, p5, aa_width, &polys, flip != 0);
    let mut mine_json = String::new();
    let verdict = match port {
        Ok(segs) => {
            mine_json = segs
                .iter()
                .map(|s| {
                    format!(
                        "{{\"v\":[{}],\"i\":[{}]}}",
                        s.vertices
                            .iter()
                            .map(StrokeVertex::json)
                            .collect::<Vec<_>>()
                            .join(","),
                        s.indices
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(",")
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            let mine: Vec<(Vec<u8>, Vec<u8>)> = segs
                .iter()
                .map(|s| (s.vertex_bytes(), s.index_bytes()))
                .collect();
            if mine == got {
                tally("stroke", true);
                "match".to_owned()
            } else {
                tally("stroke", false);
                let i = mine.iter().zip(&got).position(|(a, b)| a != b).unwrap_or(0);
                match (mine.get(i), got.get(i)) {
                    (Some(a), Some(b)) if a.0 != b.0 => {
                        format!("segment {i} vertices: {}", first_diff(&a.0, &b.0))
                    }
                    (Some(a), Some(b)) => {
                        format!("segment {i} indices: {}", first_diff(&a.1, &b.1))
                    }
                    _ => format!("segment count {} vs {}", mine.len(), got.len()),
                }
            }
        }
        Err(e) => {
            tally("stroke", false);
            format!("not ported: {e}")
        }
    };
    line(format!(
        "{{\"f\":\"stroke\",\"m\":[{}],\"t\":[{}],\"p5\":{p5:?},\"tol\":{tol:?},\"p8\":{p8},\"flip\":{flip},\"polys\":[{}],\"out\":[{}],\"port\":{verdict:?},\"mine\":[{mine_json}]}}",
        fl(&m),
        fl(&t),
        polys
            .iter()
            .map(|p| format!(
                "{{\"flag\":{},\"x\":{},\"p\":[{}]}}",
                p.flag,
                p.extra,
                fl(&p.points.concat())
            ))
            .collect::<Vec<_>>()
            .join(","),
        nodes.join(",")
    ));
    r
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C" fn hook_triangulate(
    a1: W,
    a2: W,
    lines: W,
    n: W,
    edges: W,
    out_v: W,
    out_i: W,
    out_n: W,
    inv_scale: f32,
) -> W {
    let f: TriFn = unsafe { std::mem::transmute(ORIG.lock().unwrap()[1]) };
    let polys = unsafe { polylines(lines, n) };
    // edges = record + 8: record +0x18 the edge segments, +0x1c their count.
    let (seg_p, seg_n) = unsafe {
        (
            *((edges as usize + 0x10) as *const W),
            *((edges as usize + 0x14) as *const u16),
        )
    };
    let segs: Vec<[W; 4]> = (0..seg_n as usize)
        .map(|i| unsafe { *((seg_p as usize + i * 16) as *const [W; 4]) })
        .collect();
    let r = unsafe { f(a1, a2, lines, n, edges, out_v, out_i, out_n, inv_scale) };
    let (vp, ip, cnt) = unsafe {
        (
            *(out_v as *const W),
            *(out_i as *const W),
            *(out_n as *const W),
        )
    };
    // Outputs: record +8 (`edges`) the vertex array, `out_n` its count;
    // `out_v` the u16 index array, `out_i` its length.
    let vtx_p = unsafe { *(edges as *const W) };
    let got_v = if vtx_p == 0 {
        Vec::new()
    } else {
        unsafe { f32s(vtx_p, cnt as usize * 2) }
    };
    let got_i: Vec<u16> = if vp == 0 || ip > 0x10_0000 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(vp as *const u16, ip as usize).to_vec() }
    };
    let verdict = match ffx_iggy_draw::triangulate::triangulate(&polys, inv_scale) {
        Ok((v, i)) => {
            let mine_v: Vec<f32> = v.concat();
            let vb = |x: &[f32]| x.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<u8>>();
            let ok = vb(&mine_v) == vb(&got_v) && i == got_i;
            tally("triangulate", ok);
            if ok {
                "match".to_owned()
            } else if vb(&mine_v) != vb(&got_v) {
                let k = mine_v
                    .iter()
                    .zip(&got_v)
                    .position(|(a, b)| a.to_bits() != b.to_bits());
                format!(
                    "vertices: first diff float {k:?}, lengths {} vs {}",
                    mine_v.len(),
                    got_v.len()
                )
            } else {
                let k = i.iter().zip(&got_i).position(|(a, b)| a != b);
                format!(
                    "indices: first diff {k:?}, lengths {} vs {}; mine [{}]",
                    i.len(),
                    got_i.len(),
                    i.iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(",")
                )
            }
        }
        Err(e) => {
            tally("triangulate", false);
            format!("not ported: {e}")
        }
    };
    line(format!(
        "{{\"f\":\"triangulate\",\"port\":{verdict:?},\"ov\":[{}],\"oi\":[{}],\"inv_scale\":{inv_scale:?},\"r\":{r},\"polys\":[{}],\"segs\":[{}],\"vp\":{vp},\"ip\":{ip},\"n\":{cnt}}}",
        fl(&got_v),
        got_i
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(","),
        polys
            .iter()
            .map(|p| format!(
                "{{\"flag\":{},\"x\":{},\"p\":[{}]}}",
                p.flag,
                p.extra,
                fl(&p.points.concat())
            ))
            .collect::<Vec<_>>()
            .join(","),
        segs.iter()
            .map(|s| format!("[{},{},{},{}]", s[0], s[1], s[2], s[3]))
            .collect::<Vec<_>>()
            .join(",")
    ));
    r
}
