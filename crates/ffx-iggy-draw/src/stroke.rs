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
    // x87 code (53-bit precision control, the Win32 default); only the
    // normal is rounded to f32.
    let (wide_x, wide_y) = (f64::from(dx), f64::from(dy));
    let f = (1.0 / (wide_x * wide_x + wide_y * wide_y).sqrt()) * f64::from(hw);
    #[allow(clippy::cast_possible_truncation)]
    let nx = -(wide_y * f) as f32;
    #[allow(clippy::cast_possible_truncation)]
    let ny = (wide_x * f) as f32;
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

/// `0x1004e880`: where the line `a + d1 * t` meets `b + d2 * u`, or `None`
/// when the directions are within about 1 degree of each other (same
/// sense), the cross product is 0, or the two start points are within
/// 0.125 px (times `p5`) on both axes (state `+0x1c` set, `+0x7c` = `p5`).
#[allow(clippy::many_single_char_names)]
fn intersect(a: [f32; 2], d1: [f32; 2], b: [f32; 2], d2: [f32; 2], p5: f32) -> Option<[f32; 2]> {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let dot = d2[1] * d1[1] + d2[0] * d1[0];
    if dot > 0.0 {
        // x87: squares and products in extended precision, `0x100b42f0`.
        let sq = |v: f32| f64::from(v) * f64::from(v);
        let lim = (sq(d1[0]) + sq(d1[1])) * (sq(d2[1]) + sq(d2[0])) * 0.999_694_023_409;
        if sq(dot) >= lim {
            return None;
        }
    }
    let cross = d2[1] * d1[0] - d1[1] * d2[0];
    if cross == 0.0 {
        return None;
    }
    let near = |p: f32, q: f32| f64::from((p - q).abs()) * f64::from(p5) < 0.125;
    if near(a[0], b[0]) && near(a[1], b[1]) {
        return None;
    }
    let r = 1.0 / cross;
    let t = (d2[1] * dx - d2[0] * dy) * r;
    let u = (d1[1] * dx - d1[0] * dy) * r;
    if !t.is_finite() {
        return None;
    }
    Some(if t > -1.0 {
        [d1[0] * t + a[0], t * d1[1] + a[1]]
    } else if u < 1.0 {
        [d2[0] * u + b[0], d2[1] * u + b[1]]
    } else if d2[1] * d2[1] + d2[0] * d2[0] <= d1[0] * d1[0] + d1[1] * d1[1] {
        [d2[0] * 0.999 + b[0], d2[1] * 0.999 + b[1]]
    } else {
        [a[0] - d1[0] * 0.999, a[1] - d1[1] * 0.999]
    })
}

/// Vertex indices a corner leaves for the edge quads: outside of the
/// incoming / outgoing edge, fill side of the incoming / outgoing edge.
#[derive(Clone, Copy)]
struct Corner {
    oi: usize,
    oo: usize,
    ii: usize,
    io: usize,
}

/// The AA mesh in screen space, as `gr_strokepath_build_10058bb0` returns
/// it (before [`map_back`]), for closed polylines with the default join
/// (style byte `+0x4a` = 1, bevel).
///
/// Per corner `p` (`0x100516d0`), with `p - n` outside (AA 8) and `p + n`
/// on the fill side (AA 24) for the incoming and outgoing edges
/// (`0x1004e750`):
/// - the turn test `out.x * in.y <= out.y * in.x` picks the side;
/// - the two fill-side (or, turning the other way, outside) offset lines
///   are intersected (`0x1004e880`); no intersection (nearly straight):
///   two vertices at the midpoints, outside first, no corner triangle;
/// - else the miter vertex, then the bevel's two vertices on the other
///   side (outgoing, incoming) and the corner triangle;
/// - then the quad of the edge that led to the corner.
///
/// The start point is not joined (four vertices: incoming outside and fill
/// side, outgoing outside and fill side); its two edges come last.
///
/// # Errors
/// [`NotPorted`] for polylines with fewer than 3 points.
#[allow(clippy::too_many_lines)]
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
    // One node for all polylines (indices continue across them).
    let mut seg = Segment::default();
    for poly in polys {
        let n = poly.points.len();
        if n < 3 {
            return Err(NotPorted("polyline with fewer than 3 points"));
        }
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
            [b[0] - a[0], b[1] - a[1]]
        };
        let tri = |s: &mut Segment, a: usize, b: usize, c: usize| {
            #[allow(clippy::cast_possible_truncation)]
            s.indices.extend([a as u16, b as u16, c as u16]);
        };
        let quad = |s: &mut Segment, a: Corner, b: Corner| {
            tri(s, a.oo, b.ii, a.io);
            tri(s, a.oo, b.oi, b.ii);
        };
        let mut prev: Option<Corner> = None;
        let mut first: Option<Corner> = None;
        for (k, &p) in pts.iter().enumerate().skip(1) {
            let din = edge(k - 1);
            let dout = edge(k);
            let (o_in, i_in) = offsets(p, din[0], din[1], hw);
            let (o_out, i_out) = offsets(p, dout[0], dout[1], hw);
            let b = seg.vertices.len();
            let fill_side = dout[0] * din[1] <= dout[1] * din[0];
            let c = if fill_side {
                intersect(i_in, din, i_out, dout, p5).map(|x| (x, o_out, o_in, AA_INNER, AA_OUTER))
            } else {
                intersect(o_in, din, o_out, dout, p5).map(|x| (x, i_out, i_in, AA_OUTER, AA_INNER))
            };
            let corner = if let Some((miter, bo, bi, aa_m, aa_b)) = c {
                seg.vertices.push(vtx(p, miter, aa_m, scale));
                seg.vertices.push(vtx(p, bo, aa_b, scale));
                seg.vertices.push(vtx(p, bi, aa_b, scale));
                if fill_side {
                    tri(&mut seg, b + 1, b + 2, b);
                } else {
                    tri(&mut seg, b, b + 1, b + 2);
                }
                if fill_side {
                    Corner {
                        oi: b + 2,
                        oo: b + 1,
                        ii: b,
                        io: b,
                    }
                } else {
                    Corner {
                        oi: b,
                        oo: b,
                        ii: b + 2,
                        io: b + 1,
                    }
                }
            } else {
                let mo = [(o_in[0] + o_out[0]) * 0.5, (o_in[1] + o_out[1]) * 0.5];
                let mi = [(i_in[0] + i_out[0]) * 0.5, (i_in[1] + i_out[1]) * 0.5];
                seg.vertices.push(vtx(p, mo, AA_OUTER, scale));
                seg.vertices.push(vtx(p, mi, AA_INNER, scale));
                Corner {
                    oi: b,
                    oo: b,
                    ii: b + 1,
                    io: b + 1,
                }
            };
            if let Some(pc) = prev {
                quad(&mut seg, pc, corner);
            } else {
                first = Some(corner);
            }
            prev = Some(corner);
        }
        let p = pts[0];
        let din = edge(n - 1);
        let dout = edge(0);
        let (o_in, i_in) = offsets(p, din[0], din[1], hw);
        let (o_out, i_out) = offsets(p, dout[0], dout[1], hw);
        let b = seg.vertices.len();
        seg.vertices.push(vtx(p, o_in, AA_OUTER, scale));
        seg.vertices.push(vtx(p, i_in, AA_INNER, scale));
        seg.vertices.push(vtx(p, o_out, AA_OUTER, scale));
        seg.vertices.push(vtx(p, i_out, AA_INNER, scale));
        let start = Corner {
            oi: b,
            oo: b + 2,
            ii: b + 1,
            io: b + 3,
        };
        if let (Some(pc), Some(fc)) = (prev, first) {
            quad(&mut seg, pc, start);
            quad(&mut seg, start, fc);
        }
    }
    Ok(vec![seg])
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

#[cfg(test)]
mod tests {
    use super::*;

    fn square() -> Polyline {
        Polyline {
            points: vec![[10.0, 10.0], [10.0, 0.0], [0.0, 0.0], [0.0, 10.0]],
            flag: 0,
            extra: 8,
        }
    }

    #[test]
    fn square_band_layout() {
        let m = Matrix {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        };
        let segs = aa_mesh(&m, 1.0, AA_WIDTH, &[square()], false).unwrap();
        assert_eq!(segs.len(), 1);
        let s = &segs[0];
        // Three joined corners of 3 vertices, the start corner of 4.
        assert_eq!(s.vertices.len(), 13);
        assert_eq!(s.indices.len(), 33);
        let aa: Vec<i16> = s.vertices.iter().map(|v| v.aa).collect();
        assert_eq!(aa, [24, 8, 8, 24, 8, 8, 24, 8, 8, 8, 24, 8, 24]);
        // Every vertex sits on a corner; the band is all in the offsets.
        for v in &s.vertices {
            assert!([0.0f32, 10.0].iter().any(|c| c.to_bits() == v.x.to_bits()));
            assert!(v.ox.abs() <= 32 && v.oy.abs() <= 32);
        }
        assert_eq!(&s.indices[..6], &[1, 2, 0, 4, 5, 3]);
    }

    #[test]
    fn nearly_straight_corner_has_two_vertices() {
        let m = Matrix {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        };
        let p = Polyline {
            points: vec![[0.0, 0.0], [5.0, 0.001], [10.0, 0.0], [5.0, 10.0]],
            ..Polyline::default()
        };
        let s = &aa_mesh(&m, 1.0, AA_WIDTH, &[p], true).unwrap()[0];
        // 2 (straight) + 3 + 3 joined corners, 4 at the start.
        assert_eq!(s.vertices.len(), 12);
    }

    #[test]
    fn intersect_rejects_parallel_and_close() {
        assert_eq!(
            intersect([0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 0.0], 1.0),
            None
        );
        assert_eq!(
            intersect([0.0, 0.0], [1.0, 0.0], [0.1, 0.1], [0.0, 1.0], 1.0),
            None
        );
        assert_eq!(
            intersect([0.0, 0.0], [1.0, 0.0], [2.0, 1.0], [0.0, -1.0], 1.0),
            Some([2.0, 0.0])
        );
    }

    #[test]
    fn map_back_inverts_the_matrix() {
        let m = Matrix {
            a: 2.0,
            b: 0.0,
            c: 0.0,
            d: 4.0,
            tx: 1.0,
            ty: 3.0,
        };
        let mut s = Segment {
            vertices: vec![StrokeVertex {
                x: 5.0,
                y: 11.0,
                ..StrokeVertex::default()
            }],
            indices: vec![],
        };
        map_back(&mut s, &m, &inverse(&m));
        assert_eq!((s.vertices[0].x, s.vertices[0].y), (2.0, 2.0));
    }
}
