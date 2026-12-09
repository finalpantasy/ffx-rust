//! The AA edge band (`gr_strokepath.c`, profiler zone
//! `iggy_compute_aa_mesh`).
//!
//! `gr_strokepath_build_10058bb0(player, player, m2x2, translation, p5,
//! polylines, count, 1, flip)` transforms each polyline to screen space
//! (`x = a*px + b*py + tx`, `y = c*px + d*py + ty`), walks it backwards
//! (`flip` xor the matrix determinant's sign decides the direction) through
//! the point adder `0x10054ac0` and closes it with `0x10056130`; the
//! half-width is `(DAT_100c8068 / p5) * 0.5` and the AA offset scale
//! `32 / half-width`. The result is a list of segments (vertex arrays in
//! screen space) that `swf_drawable_buildFills_10027aa0` maps back to shape
//! space through the inverse 2x2 ([`map_back`]).

use crate::{Matrix, Polyline, Segment, StrokeVertex};

/// Why the port cannot (yet) produce a stage's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotPorted(pub &'static str);

impl std::fmt::Display for NotPorted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for NotPorted {}

/// `DAT_100c8068`, the AA band width in pixels (`.data`, 1.35).
pub const AA_WIDTH: f32 = 1.35;

/// AA level of the vertices on the fill side of the band.
const AA_INNER: i16 = 24;
/// AA level of the vertices outside the fill.
const AA_OUTER: i16 = 8;

/// `0x1004e750` with state `+0x14` clear: the two offset points of `p` for
/// the edge direction `(dx, dy)`, `(p - n, p + n)` with
/// `n = (-(dy * f), f * dx)`, `f = (1 / sqrt(dy^2 + dx^2)) * hw`.
fn offsets(p: [f32; 2], dx: f32, dy: f32, hw: f32) -> ([f32; 2], [f32; 2]) {
    let f = (1.0 / (dy * dy + dx * dx).sqrt()) * hw;
    let nx = -(dy * f);
    let ny = f * dx;
    ([p[0] - nx, p[1] - ny], [nx + p[0], ny + p[1]])
}

/// One vertex at `p` whose AA offset points at `q`: `0x100516d0` stores
/// `(int)((q - p) * scale)` clamped to int16 (truncation, no rounding).
fn vtx(p: [f32; 2], q: [f32; 2], aa: i16, scale: f32) -> StrokeVertex {
    #[allow(clippy::cast_possible_truncation)]
    let t = |d: f32| ((d * scale) as i32).clamp(-0x8000, 0x7fff) as i16;
    StrokeVertex {
        x: p[0],
        y: p[1],
        aa,
        ox: t(q[0] - p[0]),
        oy: t(q[1] - p[1]),
        pad: 0,
    }
}

/// The AA mesh in screen space, as `gr_strokepath_build_10058bb0` returns
/// it (before [`map_back`]).
///
/// Ported so far: closed polylines whose every corner is a convex right
/// angle between an axis-aligned horizontal and vertical edge (the case
/// `box*.swf` shape 3 takes through `0x10054ac0` -> `0x100516d0` and the
/// close `0x10056130`). Per corner, three vertices (inner miter, AA 24;
/// outer along the outgoing edge's normal, then along the incoming one,
/// AA 8) and the triangle `outer_out, outer_in, inner`, then the quad of
/// the edge that led to it; the start corner is not joined (four
/// vertices: incoming outer, inner, outgoing outer, inner) and its two
/// edges come last.
///
/// # Errors
/// [`NotPorted`] for any other polyline (curves, diagonal edges, concave
/// corners, open paths): those take join branches of `0x100516d0` /
/// `0x10054d20` not read yet.
pub fn aa_mesh(
    m: &Matrix,
    p5: f32,
    aa_width: f32,
    polys: &[Polyline],
    flip: bool,
) -> Result<Vec<Segment>, NotPorted> {
    let hw = (aa_width / p5) * 0.5;
    let scale = 32.0 / hw;
    let screen = |p: [f32; 2]| {
        let cy = p[0] * m.c;
        [p[1] * m.b + m.tx + p[0] * m.a, m.d * p[1] + m.ty + cy]
    };
    let backward = if m.d * m.a - m.c * m.b >= 0.0 {
        !flip
    } else {
        flip
    };
    let mut out = Vec::new();
    for poly in polys {
        let n = poly.points.len();
        if n < 3 {
            return Err(NotPorted("polyline with fewer than 3 points"));
        }
        // Visit order: start point, then the rest (backward or forward).
        let mut order = vec![0usize];
        if backward {
            order.extend((1..n).rev());
        } else {
            order.extend(1..n);
        }
        let pts: Vec<[f32; 2]> = order.iter().map(|&i| screen(poly.points[i])).collect();
        let edge = |i: usize| {
            let a = pts[i % n];
            let b = pts[(i + 1) % n];
            (b[0] - a[0], b[1] - a[1])
        };
        for i in 0..n {
            let (dx, dy) = edge(i);
            if (dx == 0.0) == (dy == 0.0) {
                return Err(NotPorted(
                    "diagonal or zero-length edge (join branches of 0x100516d0)",
                ));
            }
            let (ex, ey) = edge(i + 1);
            if (dx == 0.0) == (ex == 0.0) || dx * ey - dy * ex <= 0.0 {
                return Err(NotPorted(
                    "collinear or concave corner (0x100516d0 / 0x10054d20)",
                ));
            }
        }
        let mut seg = Segment::default();
        let tri = |s: &mut Segment, a: usize, b: usize, c: usize| {
            #[allow(clippy::cast_possible_truncation)]
            s.indices.extend([a as u16, b as u16, c as u16]);
        };
        // Corners 1..n-1 (the point reached by edge k-1), each joined.
        for (k, &p) in pts.iter().enumerate().skip(1) {
            let (ix, iy) = edge(k - 1);
            let (ox, oy) = edge(k);
            let (in_out, in_in) = offsets(p, ix, iy, hw);
            let (out_out, out_in) = offsets(p, ox, oy, hw);
            // The inner miter of a right angle: x from the vertical edge's
            // inner point, y from the horizontal one's.
            let inner = if ix == 0.0 {
                [in_in[0], out_in[1]]
            } else {
                [out_in[0], in_in[1]]
            };
            let b = seg.vertices.len();
            seg.vertices.push(vtx(p, inner, AA_INNER, scale));
            seg.vertices.push(vtx(p, out_out, AA_OUTER, scale));
            seg.vertices.push(vtx(p, in_out, AA_OUTER, scale));
            tri(&mut seg, b + 1, b + 2, b);
            if k > 1 {
                tri(&mut seg, b - 2, b, b - 3);
                tri(&mut seg, b - 2, b + 2, b);
            }
        }
        // The start corner, not joined.
        let p = pts[0];
        let (ix, iy) = edge(n - 1);
        let (ox, oy) = edge(0);
        let (in_out, in_in) = offsets(p, ix, iy, hw);
        let (out_out, out_in) = offsets(p, ox, oy, hw);
        let b = seg.vertices.len();
        seg.vertices.push(vtx(p, in_out, AA_OUTER, scale));
        seg.vertices.push(vtx(p, in_in, AA_INNER, scale));
        seg.vertices.push(vtx(p, out_out, AA_OUTER, scale));
        seg.vertices.push(vtx(p, out_in, AA_INNER, scale));
        // Edge into the start corner, then the first edge.
        tri(&mut seg, b - 2, b + 1, b - 3);
        tri(&mut seg, b - 2, b, b + 1);
        tri(&mut seg, b + 2, 0, b + 3);
        tri(&mut seg, b + 2, 2, 0);
        out.push(seg);
    }
    Ok(out)
}

/// The inverse 2x2 `swf_drawable_buildFills_10027aa0` builds (record
/// `+0x30..+0x3c`): identity when the matrix is singular.
#[must_use]
pub fn inverse(m: &Matrix) -> [f32; 4] {
    let det = m.a * m.d - m.b * m.c;
    if det == 0.0 {
        return [1.0, 0.0, 0.0, 1.0];
    }
    let r = 1.0 / det;
    [m.d * r, -m.b * r, -m.c * r, m.a * r]
}

/// Maps a segment back to shape space in place, as the loop after the
/// stroker call in `swf_drawable_buildFills_10027aa0`:
/// `x' = (y - ty) * i[1] + (x - tx) * i[0]`, `y' = (y - ty) * i[3] + (x - tx) * i[2]`.
pub fn map_back(seg: &mut Segment, m: &Matrix, inv: &[f32; 4]) {
    for v in &mut seg.vertices {
        let (x, y) = (v.x, v.y);
        v.x = (y - m.ty) * inv[1] + (x - m.tx) * inv[0];
        v.y = (y - m.ty) * inv[3] + (x - m.tx) * inv[2];
    }
}
