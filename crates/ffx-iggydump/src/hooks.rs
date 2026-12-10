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
/// `swf_drawable_makeVertexBuffer_10028c20` (3,220 bytes): its call to buildFills.
const MAKE_VB: (usize, usize) = (0x1002_8c20, 0x1002_98b4);

static ORIG: Mutex<[usize; 3]> = Mutex::new([0; 3]);
static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Per-movie tallies: (stage, matched, total).
static TALLY: Mutex<Vec<(String, u32, u32)>> = Mutex::new(Vec::new());

pub(crate) fn line(s: String) {
    LINES.lock().unwrap().push(s);
}

pub(crate) fn tally(stage: &str, ok: bool) {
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
    let mk = MAKE_VB.0.wrapping_add(delta);
    let targets = [
        (lo, hi, targets[0].0, targets[0].1),
        (lo, hi, targets[1].0, targets[1].1),
        (
            mk,
            MAKE_VB.1.wrapping_add(delta),
            BUILD_FILLS.0.wrapping_add(delta),
            hook_build_fills as usize,
        ),
    ];
    unsafe { crate::text::install(delta) };
    unsafe { crate::state::install(delta) };
    let mut orig = ORIG.lock().unwrap();
    for (k, &(lo, hi, target, hook)) in targets.iter().enumerate() {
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
                    ["stroke", "triangulate", "buildFills"][k]
                );
            }
            a += 1;
        }
    }
}

pub(crate) unsafe fn f32s(p: W, n: usize) -> Vec<f32> {
    // SAFETY: caller passes a live array of n floats.
    unsafe { std::slice::from_raw_parts(p as *const f32, n).to_vec() }
}

pub(crate) unsafe fn bytes(p: W, n: usize) -> Vec<u8> {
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
    match &port {
        Ok(segs) => {
            let inv = ffx_iggy_draw::stroke::inverse(&mat);
            let mut segs = segs.clone();
            for s in &mut segs {
                ffx_iggy_draw::stroke::map_back(s, &mat, &inv);
            }
            part(Part::Fringe(segs));
        }
        Err(_) => part(Part::Failed),
    }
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
            part(Part::Interior(v.clone(), i.clone()));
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
            part(Part::Failed);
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

/// One stage output of the port, kept until `MakeVertexBufferEnd` to check
/// the whole buffer.
enum Part {
    /// AA mesh segments, mapped back to shape space.
    Fringe(Vec<ffx_iggy_draw::Segment>),
    /// Interior points and their local triangle indices.
    Interior(Vec<[f32; 2]>, Vec<u16>),
    Failed,
}

static PARTS: Mutex<Vec<Part>> = Mutex::new(Vec::new());

fn part(p: Part) {
    PARTS.lock().unwrap().push(p);
}

/// Appends vertices and indices (rebased) to a buffer under assembly.
/// Indices are rebased on the vertices since `rec`, the record's start.
fn append(bv: &mut Vec<u8>, bi: &mut Vec<u8>, verts: &[StrokeVertex], idx: &[u16], rec: usize) {
    #[allow(clippy::cast_possible_truncation)]
    let base = ((bv.len() - rec) / 16) as u16;
    bv.extend(verts.iter().flat_map(StrokeVertex::to_bytes));
    bi.extend(idx.iter().flat_map(|i| i.wrapping_add(base).to_le_bytes()));
}

/// The port's whole buffer from the stage outputs since the last one:
/// per stage call in call order (`fringe_first` = false) or every fringe
/// before every interior.
fn assemble(parts: &[Part], fringe_first: bool) -> (Vec<u8>, Vec<u8>) {
    let (mut bv, mut bi) = (Vec::new(), Vec::new());
    // Indices restart at 0 with each fill record (its interior ends it).
    let mut rec = 0;
    for pass in 0..2 {
        for p in parts {
            match p {
                Part::Fringe(segs) if !fringe_first || pass == 0 => {
                    for s in segs {
                        append(&mut bv, &mut bi, &s.vertices, &s.indices, rec);
                    }
                }
                // A record without a fringe (no AA band): bare float2.
                Part::Interior(v, i) if !fringe_first && bv.len() == rec => {
                    #[allow(clippy::cast_possible_truncation)]
                    let base = ((bv.len() - rec) / 8) as u16;
                    bv.extend(
                        v.iter()
                            .flat_map(|p| [p[0].to_le_bytes(), p[1].to_le_bytes()])
                            .flatten(),
                    );
                    bi.extend(i.iter().flat_map(|k| k.wrapping_add(base).to_le_bytes()));
                    rec = bv.len();
                }
                Part::Interior(v, i) if !fringe_first || pass == 1 => {
                    let verts: Vec<StrokeVertex> = v
                        .iter()
                        .map(|p| StrokeVertex {
                            x: p[0],
                            y: p[1],
                            aa: 32,
                            ..StrokeVertex::default()
                        })
                        .collect();
                    append(&mut bv, &mut bi, &verts, i, rec);
                    if !fringe_first {
                        rec = bv.len();
                    }
                }
                _ => {}
            }
        }
        if !fringe_first {
            break;
        }
    }
    (bv, bi)
}

/// Compares a finished vertex buffer (`MakeVertexBufferEnd`) with the
/// port's fringe + interior for the stage calls since the last buffer;
/// `None` when no stage call fed it. Tallies `buffer`.
pub fn compare_buffer(vb: u32, vtx: &[u8], idx: &[u8]) -> Option<bool> {
    compare_from_swf(vb, vtx, idx);
    let parts = std::mem::take(&mut *PARTS.lock().unwrap());
    if parts.is_empty() {
        return None;
    }
    let verdict = if parts.iter().any(|p| matches!(p, Part::Failed)) {
        "a stage is not ported".to_owned()
    } else if assemble(&parts, false) == (vtx.to_vec(), idx.to_vec()) {
        "match (call order)".to_owned()
    } else if assemble(&parts, true) == (vtx.to_vec(), idx.to_vec()) {
        "match (fringe first)".to_owned()
    } else {
        let (mv, mi) = assemble(&parts, false);
        if mv == vtx {
            format!("indices: {}", first_diff(&mi, idx))
        } else {
            let k = mv
                .chunks_exact(16)
                .zip(vtx.chunks_exact(16))
                .position(|(a, b)| a != b);
            let show = |b: &[u8], k: Option<usize>| {
                k.and_then(|k| b.chunks_exact(16).nth(k))
                    .map_or_else(|| "-".to_owned(), |c| StrokeVertex::from_bytes(c).json())
            };
            format!(
                "vertices: {} vs {}, first diff vertex {k:?}: mine {} orig {}",
                mv.len() / 16,
                vtx.len() / 16,
                show(&mv, k),
                show(vtx, k)
            )
        }
    };
    let ok = verdict.starts_with("match");
    tally("buffer", ok);
    line(format!(
        "{{\"f\":\"buffer\",\"vb\":{vb},\"parts\":{},\"port\":{verdict:?}}}",
        parts.len()
    ));
    Some(ok)
}

/// The current movie's shapes and glyphs as edge lists (`set_movie`).
static MOVIE: Mutex<Vec<(String, ffx_iggy_draw::shape::Shape)>> = Mutex::new(Vec::new());
/// The current movie's morph shapes (start, end arrays).
static MORPHS: Mutex<Vec<crate::swfshape::Morph>> = Mutex::new(Vec::new());
/// The port's buffers built from the SWF for the buildFills calls since the
/// last `MakeVertexBufferEnd` (`Err` with the reason when one failed).
static FROM_SWF: Mutex<Vec<Result<Vec<ffx_iggy_draw::shape::FillMesh>, String>>> =
    Mutex::new(Vec::new());

/// Parses the movie about to play: its shapes and glyphs are what the
/// end-to-end check builds the buffers from.
pub fn set_movie(data: &[u8]) {
    crate::text::set_movie(data);
    reset_inline();
    let mut c = crate::swfshape::candidates(data);
    c.extend(crate::swfshape::bitmaps(data));
    *MOVIE.lock().unwrap() = c;
    *MORPHS.lock().unwrap() = crate::swfshape::morphs(data);
}

type FillsFn = unsafe extern "C" fn(W, W, W, W, f32, f32, f32, f32, W, W, W) -> W;

/// Iggy's edge records of the shape `swf_drawable_buildFills_10027aa0` gets
/// (argument 3: `+0x10` records, `+0x14` count, `+0x18` the fill styles,
/// count first, 0x3c bytes each, type byte at `+4`).
pub(crate) unsafe fn iggy_shape(sh: W) -> (ffx_iggy_draw::shape::Shape, usize) {
    use ffx_iggy_draw::shape::{Edge, EdgeKind, Shape};
    let w = unsafe { std::slice::from_raw_parts((sh as usize + 0x10) as *const W, 3) };
    let (recs, n, styles) = (w[0], w[1] as usize, w[2]);
    let mut edges = Vec::with_capacity(n);
    for i in 0..n {
        let r = unsafe { bytes(recs + (i * 0x18) as W, 0x18) };
        let f = |o: usize| f32::from_le_bytes([r[o], r[o + 1], r[o + 2], r[o + 3]]);
        let h = |o: usize| u16::from_le_bytes([r[o], r[o + 1]]);
        let kind = match r[0x10] {
            1 => EdgeKind::Move,
            2 => EdgeKind::Line,
            3 => EdgeKind::Curve,
            k => {
                line(format!("{{\"f\":\"shape\",\"odd_kind\":{k},\"at\":{i}}}"));
                EdgeKind::Move
            }
        };
        edges.push(Edge {
            kind,
            x: f(0),
            y: f(4),
            cx: f(8),
            cy: f(0xc),
            fill0: h(0x12),
            fill1: h(0x14),
        });
    }
    let count = if styles == 0 {
        0
    } else {
        unsafe { *(styles as *const W) as usize }
    };
    let fill_types = (0..count)
        .map(|i| unsafe { *((styles as usize + i * 0x3c + 4) as *const u8) })
        .collect();
    (
        Shape {
            edges,
            fill_types,
            bitmap_chars: Vec::new(),
        },
        count,
    )
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_lines)]
unsafe extern "C" fn hook_build_fills(
    player: W,
    p2: W,
    sh: W,
    mat: W,
    p5: f32,
    sx: f32,
    sy: f32,
    p8: f32,
    p9: W,
    p10: W,
    out: W,
) -> W {
    use ffx_iggy_draw::shape::{Params, Shape};
    let f: FillsFn = unsafe { std::mem::transmute(ORIG.lock().unwrap()[2]) };
    let (cap, styles) = unsafe { iggy_shape(sh) };
    let m = unsafe { f32s(mat, 6) };
    let pl = |o: usize| unsafe { *((player as usize + o) as *const W) };
    let tol = f32::from_bits(pl(0x192c));
    let aa = pl(0x193c) as i32;
    let cull = [pl(0x1d0c), pl(0x1d10), pl(0x1d14)];
    let aa_width = unsafe { *((ORIG.lock().unwrap()[0] - STROKE + 0x100c_8068) as *const f32) };
    flush_orphans();
    let r = unsafe { f(player, p2, sh, mat, p5, sx, sy, p8, p9, p10, out) };
    // Each fill's character (`+0x3c`) type byte `+0x14`: buildFills skips
    // the AA band of a bitmap rectangle only when it is 4 (`0x10027d8c`).
    let bmchar: Vec<i32> = {
        let st = unsafe { *((sh as usize + 0x18) as *const W) };
        (0..styles)
            .map(|i| unsafe {
                if !(0x40..=0x43).contains(&cap.fill_types[i]) {
                    return -1;
                }
                let c = *((st as usize + i * 0x3c + 0x3c) as *const W);
                if c == 0 {
                    -1
                } else {
                    i32::from(*((c as usize + 0x14) as *const u8))
                }
            })
            .collect()
    };
    let params = Params {
        matrix: Matrix {
            a: m[0],
            b: m[1],
            c: m[2],
            d: m[3],
            tx: m[4],
            ty: m[5],
        },
        p5,
        sx,
        sy,
        tolerance: tol,
        aa_level: aa,
        aa_width,
    };
    // The SWF shape whose records Iggy built this from.
    let mut movie = MOVIE.lock().unwrap();
    let found: Option<(String, Shape)> = movie
        .iter()
        .find(|(_, s)| crate::swfshape::same_edges(&s.edges, &cap.edges))
        .cloned();
    let mut note = String::new();
    let res = if cull[0] != 0 {
        Err(format!("path not ported: p9 {p9} p10 {p10} cull {cull:?}"))
    } else if p9 != 0 {
        drop(movie);
        let r = unsafe { morph_from_swf(&cap, p9, p8, &params, &mut note) };
        movie = MOVIE.lock().unwrap();
        r
    } else if let Some((label, s)) = &found {
        note.clone_from(label);
        if s.fill_types != cap.fill_types {
            use std::fmt::Write as _;
            let _ = write!(
                note,
                " fill types swf {:?} iggy {:?}",
                s.fill_types, cap.fill_types
            );
        }
        ffx_iggy_draw::shape::tessellate(s, &params).map_err(|e| e.to_string())
    } else if cap.edges.len() <= 5
        && cap.edges.iter().all(|e| {
            matches!(
                e.kind,
                ffx_iggy_draw::shape::EdgeKind::Move | ffx_iggy_draw::shape::EdgeKind::Line
            )
        })
        && !cap.edges.is_empty()
    {
        // A rectangle Iggy built at run time (a scaled bitmap or box that
        // is in no SWF shape): the records are its own input.
        "runtime rect".clone_into(&mut note);
        tally("runtime-rect", true);
        ffx_iggy_draw::shape::tessellate(&cap, &params).map_err(|e| e.to_string())
    } else {
        // Nearest: the same record count, first differing record.
        let near = movie
            .iter()
            .filter(|(_, s)| s.edges.len() == cap.edges.len())
            .map(|(l, s)| {
                let k = s
                    .edges
                    .iter()
                    .zip(&cap.edges)
                    .position(|(a, b)| crate::swfshape::first_diff(a, b).is_some())
                    .unwrap_or(0);
                (k, l, s)
            })
            .max_by_key(|e| e.0);
        Err(match near {
            Some((k, l, s)) => format!(
                "no SWF shape matches; nearest {l} differs at record {k} ({:?}): swf {:?} iggy {:?}",
                crate::swfshape::first_diff(&s.edges[k], &cap.edges[k]),
                s.edges[k],
                cap.edges[k]
            ),
            None => format!(
                "no SWF shape has {} records; first {:?}",
                cap.edges.len(),
                cap.edges.first()
            ),
        })
    };
    drop(movie);
    if (found.is_none() && p9 == 0) || res.is_err() {
        use ffx_iggy_draw::shape::EdgeKind;
        let recs: Vec<String> = cap
            .edges
            .iter()
            .map(|e| match e.kind {
                EdgeKind::Move => format!("M {} {} [{} {}]", e.x, e.y, e.fill0, e.fill1),
                EdgeKind::Line => format!("L {} {} [{} {}]", e.x, e.y, e.fill0, e.fill1),
                EdgeKind::Curve => {
                    format!(
                        "Q {} {} {} {} [{} {}]",
                        e.cx, e.cy, e.x, e.y, e.fill0, e.fill1
                    )
                }
            })
            .collect();
        line(format!(
            "{{\"f\":\"iggy-shape\",\"fills\":{:?},\"recs\":{:?}}}",
            cap.fill_types, recs
        ));
    }
    line(format!(
        "{{\"f\":\"buildFills\",\"m\":[{}],\"p5\":{p5:?},\"sx\":{sx:?},\"sy\":{sy:?},\"p8\":{p8:?},\"p9\":{p9},\"p10\":{p10},\"aa\":{aa},\"tol\":{tol:?},\"styles\":{styles},\"bmchar\":{bmchar:?},\"records\":{},\"swf\":{note:?},\"err\":{:?}}}",
        fl(&m),
        cap.edges.len(),
        res.as_ref().err().cloned().unwrap_or_default()
    ));
    if p9 == 0 {
        FROM_SWF.lock().unwrap().push(res);
    } else {
        // A morph gets no MakeVertexBuffer: Iggy draws it inline
        // (`DrawIndexedTriangles` with buffer 0), so its records go to the
        // inline pool and its stage calls leave the next buffer alone.
        tally("morph-built", res.is_ok());
        PARTS.lock().unwrap().clear();
        to_inline(&note, res);
    }
    r
}

/// Per-record buffers the port built that no `MakeVertexBufferEnd` took
/// (morphs, and buildFills calls whose buffer never came): candidates for
/// the inline draws.
/// (label, vertex bytes, index bytes).
type Built = (String, Vec<u8>, Vec<u8>);
static INLINE: Mutex<Vec<Built>> = Mutex::new(Vec::new());

fn to_inline(label: &str, res: Result<Vec<ffx_iggy_draw::shape::FillMesh>, String>) {
    let Ok(meshes) = res else { return };
    let mut pool = INLINE.lock().unwrap();
    for (k, m) in meshes.iter().enumerate() {
        // Drawn as two draws: the fringe (format 1) and the interior as bare
        // float2 (format 0), each with its own indices from 0.
        let fringe = ffx_iggy_draw::shape::FillMesh {
            fringe: m.fringe.clone(),
            aa: true,
            ..Default::default()
        };
        let interior = ffx_iggy_draw::shape::FillMesh {
            interior: m.interior.clone(),
            indices: m.indices.clone(),
            ..Default::default()
        };
        for (part, mm) in [("fringe", fringe), ("interior", interior)] {
            let (v, i) = ffx_iggy_draw::shape::buffer(std::slice::from_ref(&mm));
            if !v.is_empty() {
                pool.push((format!("{label} record {k} {part}"), v, i));
            }
        }
    }
}

/// Moves what an earlier buildFills left (no buffer followed it) to the
/// inline pool; called as each buildFills starts, since
/// `swf_drawable_makeVertexBuffer_10028c20` makes one call per buffer.
fn flush_orphans() {
    let left = std::mem::take(&mut *FROM_SWF.lock().unwrap());
    PARTS.lock().unwrap().clear();
    for r in left {
        to_inline("orphan", r);
    }
}

/// An inline draw (buffer 0) against the inline pool: tallies `inline`
/// when the pool has an entry with these exact vertex and index bytes.
pub fn compare_inline(n: u32, fmt: i32, vtx: &[u8], idx: &[u8]) {
    // Screen-space draws (AA 8 and 19, offsets 0, from `0x1007d019` ->
    // `gr_strokepath_10057eb0`) are not buildFills meshes: compared with
    // the screen-path port's queue (`crate::screen`).
    if fmt == 1
        && vtx
            .chunks_exact(16)
            .any(|c| i16::from_le_bytes([c[8], c[9]]) == 19)
    {
        let ok = crate::screen::compare(n, vtx, idx);
        tally("screen-path", ok);
        return;
    }
    let pool = INLINE.lock().unwrap();
    if pool.is_empty() {
        return;
    }
    let hit = pool.iter().find(|(_, v, i)| v == vtx && i == idx);
    let near = pool
        .iter()
        .find(|(_, v, _)| v.len() == vtx.len())
        .map(|(l, v, i)| {
            let k = v
                .chunks_exact(8)
                .zip(vtx.chunks_exact(8))
                .position(|(a, b)| a != b);
            format!("{l}: vertex diff at {k:?}, indices equal {}", i == idx)
        });
    tally("inline", hit.is_some());
    line(format!(
        "{{\"f\":\"inline\",\"draw\":{n},\"fmt\":{fmt},\"nv\":{},\"port\":{:?}}}",
        vtx.len() / if fmt == 0 { 8 } else { 16 },
        hit.map_or_else(
            || format!("no match; same size: {near:?}"),
            |h| format!("match {}", h.0)
        )
    ));
}

/// Clears the inline pool (a new movie).
pub fn reset_inline() {
    INLINE.lock().unwrap().clear();
}

/// The end-to-end check: the buffer the port builds from the SWF for the
/// buildFills calls since the last buffer, against `MakeVertexBufferEnd`.
fn compare_from_swf(vb: u32, vtx: &[u8], idx: &[u8]) {
    let calls = std::mem::take(&mut *FROM_SWF.lock().unwrap());
    if calls.is_empty() {
        return;
    }
    let mut meshes = Vec::new();
    let mut err = None;
    for c in calls {
        match c {
            Ok(m) => meshes.extend(m),
            Err(e) => err = Some(e),
        }
    }
    let verdict = if let Some(e) = err {
        e
    } else {
        let (mv, mi) = ffx_iggy_draw::shape::buffer(&meshes);
        if mv == vtx && mi == idx {
            "match".to_owned()
        } else if mv == vtx {
            format!("indices: {}", first_diff(&mi, idx))
        } else {
            let k = mv
                .chunks_exact(16)
                .zip(vtx.chunks_exact(16))
                .position(|(a, b)| a != b);
            let show = |b: &[u8], k: Option<usize>| {
                k.and_then(|k| b.chunks_exact(16).nth(k))
                    .map_or_else(|| "-".to_owned(), |c| StrokeVertex::from_bytes(c).json())
            };
            format!(
                "vertices: {} vs {}, first diff vertex {k:?}: mine {} orig {}",
                mv.len() / 16,
                vtx.len() / 16,
                show(&mv, k),
                show(vtx, k)
            )
        }
    };
    tally("from-swf", verdict == "match");
    line(format!(
        "{{\"f\":\"from-swf\",\"vb\":{vb},\"port\":{verdict:?}}}"
    ));
}

/// Iggy's end shape for a morph (buildFills argument 9): arrays 0x28 bytes
/// apart from `+0x10` (records, count), read as far as the start records
/// walk them (`ffx_iggy_draw::shape::morph`).
pub(crate) unsafe fn iggy_morph_end(
    p9: W,
    start: &ffx_iggy_draw::shape::Shape,
) -> Vec<Vec<ffx_iggy_draw::shape::Edge>> {
    use ffx_iggy_draw::shape::{Edge, EdgeKind};
    let read = |k: usize| -> Vec<Edge> {
        let w =
            unsafe { std::slice::from_raw_parts((p9 as usize + 0x10 + k * 0x28) as *const W, 2) };
        (0..w[1] as usize)
            .map(|i| {
                let r = unsafe { bytes(w[0] + (i * 0x18) as W, 0x18) };
                let f = |o: usize| f32::from_le_bytes([r[o], r[o + 1], r[o + 2], r[o + 3]]);
                let h = |o: usize| u16::from_le_bytes([r[o], r[o + 1]]);
                Edge {
                    kind: match r[0x10] {
                        2 => EdgeKind::Line,
                        3 => EdgeKind::Curve,
                        _ => EdgeKind::Move,
                    },
                    x: f(0),
                    y: f(4),
                    cx: f(8),
                    cy: f(0xc),
                    fill0: h(0x12),
                    fill1: h(0x14),
                }
            })
            .collect()
    };
    // Walk as the polygonalizer does; read each array it reaches.
    let mut arrays = vec![read(0)];
    let (mut arr, mut idx) = (0usize, 1usize);
    let left = start
        .edges
        .iter()
        .filter(|e| e.kind != EdgeKind::Move)
        .count();
    for (n, _) in start
        .edges
        .iter()
        .filter(|e| e.kind != EdgeKind::Move)
        .enumerate()
    {
        idx += 1;
        if idx == arrays[arr].len() {
            arr += 1;
            idx = 1;
            if n + 1 < left || start.edges.last().is_some_and(|e| e.kind == EdgeKind::Move) {
                arrays.push(read(arr));
            }
        }
    }
    arrays
}

/// A morph's buffer from the SWF: the `DefineMorphShape` whose start is
/// Iggy's shape, its end checked against Iggy's end arrays, at Iggy's ratio.
unsafe fn morph_from_swf(
    cap: &ffx_iggy_draw::shape::Shape,
    p9: W,
    ratio: f32,
    params: &ffx_iggy_draw::shape::Params,
    note: &mut String,
) -> Result<Vec<ffx_iggy_draw::shape::FillMesh>, String> {
    let morphs = MORPHS.lock().unwrap();
    let Some(m) = morphs
        .iter()
        .find(|m| crate::swfshape::same_edges(&m.start.edges, &cap.edges))
    else {
        let near: Vec<String> = morphs
            .iter()
            .filter(|m| m.start.edges.len() == cap.edges.len())
            .filter_map(|m| {
                let k = m
                    .start
                    .edges
                    .iter()
                    .zip(&cap.edges)
                    .position(|(a, b)| crate::swfshape::first_diff(a, b).is_some())?;
                Some(format!(
                    "{} at {k} ({:?}): swf {:?} iggy {:?}",
                    m.label,
                    crate::swfshape::first_diff(&m.start.edges[k], &cap.edges[k]),
                    m.start.edges[k],
                    cap.edges[k]
                ))
            })
            .collect();
        return Err(format!(
            "morph: no DefineMorphShape start matches ({} records); {}",
            cap.edges.len(),
            near.join("; ")
        ));
    };
    note.clone_from(&m.label);
    // The end arrays Iggy holds against the SWF's, points and controls.
    let iggy: Vec<Vec<ffx_iggy_draw::shape::Edge>> = unsafe { iggy_morph_end(p9, &m.start) };
    for (k, (a, b)) in m.end.iter().zip(&iggy).enumerate() {
        let same = a.len() == b.len()
            && a.iter().zip(b).all(|(p, q)| {
                p.x.to_bits() == q.x.to_bits()
                    && p.y.to_bits() == q.y.to_bits()
                    && (p.kind != ffx_iggy_draw::shape::EdgeKind::Curve
                        || (p.cx.to_bits() == q.cx.to_bits() && p.cy.to_bits() == q.cy.to_bits()))
                    && p.kind == q.kind
            });
        if !same {
            return Err(format!(
                "morph {}: end array {k} differs: swf {:?} iggy {:?}",
                m.label,
                a.iter().take(3).collect::<Vec<_>>(),
                b.iter().take(3).collect::<Vec<_>>()
            ));
        }
    }
    let s = ffx_iggy_draw::shape::morph(&m.start, &m.end, ratio);
    ffx_iggy_draw::shape::tessellate(&s, params).map_err(|e| e.to_string())
}

// ---- mask stage: stencil words and ClearStencilBits (`ffx_iggy_draw::mask`) ----

static MASK_EVENTS: Mutex<Vec<ffx_iggy_draw::mask::Event>> = Mutex::new(Vec::new());

/// One GDraw call that carries stencil state (a draw, or `ClearStencilBits`).
pub fn mask_event(e: ffx_iggy_draw::mask::Event) {
    MASK_EVENTS.lock().unwrap().push(e);
}

/// Replays the frame's stencil stream through the mask-slot model; tallies
/// `mask-alloc`, `mask-clear` and `mask-test`, and keeps the per-movie raw
/// counts (`mask-draws`: draws that write or test a mask).
pub fn mask_frame() {
    let ev = std::mem::take(&mut *MASK_EVENTS.lock().unwrap());
    let t = ffx_iggy_draw::mask::replay(&ev);
    for (name, (m, n)) in [
        ("mask-alloc", t.alloc),
        ("mask-clear", t.clear),
        ("mask-test", t.test),
    ] {
        for k in 0..n {
            tally(name, k < m);
        }
    }
}
