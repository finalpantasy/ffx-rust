//! Screen-space strokes of morph line styles: `gr_strokepath_10057eb0`
//! (called from `0x1007d019`), the `screen-path` draws.
//!
//! Input as the caller passes it: Iggy's start shape (edge records with the
//! line style word `+0x16`), the end shape's arrays and the ratio, the 2x2
//! at `[ebp - 0x140]` and translation at `[ebp - 0x130]` of the caller, the
//! scale table (state `+0x78`) and the line styles (0x4c bytes each).

use crate::shape::{self, Edge, EdgeKind, Shape};
use crate::stroke::{self, NotPorted};
use crate::{Segment, StrokeVertex};

/// One line style record (0x4c bytes, shape `+0x1c`, count first).
#[derive(Clone, Debug, PartialEq)]
pub struct LineStyle {
    pub raw: Vec<u8>,
}

impl LineStyle {
    fn f(&self, o: usize) -> f32 {
        f32::from_le_bytes([
            self.raw[o],
            self.raw[o + 1],
            self.raw[o + 2],
            self.raw[o + 3],
        ])
    }
    /// Start width (`+0x40`), pixels.
    #[must_use]
    pub fn width(&self) -> f32 {
        self.f(0x40)
    }
    /// End width (`+0x44`).
    #[must_use]
    pub fn end_width(&self) -> f32 {
        self.f(0x44)
    }
    /// Miter limit (`+0x3c`).
    #[must_use]
    pub fn miter(&self) -> f32 {
        self.f(0x3c)
    }
}

/// Everything one `0x10057eb0` call reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScreenPath {
    pub start: Shape,
    /// Line style (1-based, 0 none) of each start edge (`+0x16`).
    pub line_styles: Vec<u16>,
    pub end: Vec<Vec<Edge>>,
    pub ratio: f32,
    /// `[a, b, c, d]`: `x' = b y + tx + a x`, `y' = d y + ty + c x`.
    pub m: [f32; 4],
    pub t: [f32; 2],
    /// Scale table (state `+0x78`).
    pub table: [f32; 4],
    pub styles: Vec<LineStyle>,
    /// Argument 9 (state `+0x10`, AA on).
    pub aa: u32,
    /// Argument 10 (state `+0xc`).
    pub a10: u32,
    /// Flattening tolerance (player `+0x192c`).
    pub tol: f32,
}

/// The nodes `0x10057eb0` hands its callback, in order.
///
/// Ported for closed outlines of straight edges (one node per stroke).
///
/// # Errors
/// [`NotPorted`] for curves, open strokes and degenerate edges.
pub fn stroke(p: &ScreenPath) -> Result<Vec<Segment>, NotPorted> {
    let sh = shape::morph(&p.start, &p.end, p.ratio);
    let m = p.m;
    let screen = |e: &Edge| {
        [
            m[1] * e.y + p.t[0] + m[0] * e.x,
            m[3] * e.y + p.t[1] + m[2] * e.x,
        ]
    };
    let tol = p.tol * p.tol;
    let mut out = Vec::new();
    let mut i = 0;
    while i < sh.edges.len() {
        let ls = p.line_styles.get(i).copied().unwrap_or(0);
        if sh.edges[i].kind == EdgeKind::Move || ls == 0 {
            i += 1;
            continue;
        }
        if i == 0 {
            return Err(NotPorted("stroke without a start point"));
        }
        let mut j = i;
        while j < sh.edges.len()
            && sh.edges[j].kind != EdgeKind::Move
            && p.line_styles.get(j).copied() == Some(ls)
        {
            j += 1;
        }
        let style = p
            .styles
            .get(usize::from(ls) - 1)
            .ok_or(NotPorted("line style out of range"))?;
        let edges: Vec<Edge> = sh.edges[i - 1..j].to_vec();
        out.push(closed_outline(p, style, &edges, &screen, tol)?);
        i = j;
    }
    Ok(out)
}

/// The vertex handles a corner leaves for the edge quads: centre, and the
/// `p - n` / `p + n` offsets of the incoming and outgoing edges.
#[derive(Clone, Copy)]
struct Corner {
    c: usize,
    m_in: usize,
    m_out: usize,
    p_in: usize,
    p_out: usize,
    /// Regions for the curve leaving / arriving at this corner.
    out_region: Option<Region>,
    in_region: Option<Region>,
}

/// The corner region of `0x100541e8` / `0x10054738`: two half-planes (both
/// `ax * x + ay * y + c < 0`) near a mitered corner. An offset point of a curve
/// inside it reuses the corner's miter handle instead of a new vertex
/// (`0x10050b20`). `m_side`: the miter is on the `p - n` side.
#[derive(Clone, Copy)]
struct Region {
    m_side: bool,
    planes: [[f32; 3]; 2],
    handle: usize,
}

impl Region {
    fn contains(&self, p: [f32; 2]) -> bool {
        self.planes
            .iter()
            .all(|l| 0.0 > l[1] * p[1] + l[0] * p[0] + l[2])
    }
}

type Regions = [Option<Region>; 2];

fn put(s: &mut Segment, p: [f32; 2], aa: i16) -> usize {
    s.vertices.push(StrokeVertex {
        x: p[0],
        y: p[1],
        aa,
        ox: 0,
        oy: 0,
        pad: 0,
    });
    s.vertices.len() - 1
}

fn tri(s: &mut Segment, a: usize, b: usize, c: usize) {
    #[allow(clippy::cast_possible_truncation)]
    s.indices.extend([a as u16, b as u16, c as u16]);
}

/// The quads of one edge, `x` the corner on one end (its `m`/`p` handles
/// for the edge), `y` the other.
fn quads(s: &mut Segment, xc: usize, xm: usize, xp: usize, yc: usize, ym: usize, yp: usize) {
    tri(s, xm, yc, xc);
    tri(s, xm, ym, yc);
    tri(s, xc, yp, xp);
    tri(s, xc, yc, yp);
}

#[allow(
    clippy::too_many_lines,
    clippy::many_single_char_names,
    clippy::float_cmp
)]
fn closed_outline(
    p: &ScreenPath,
    style: &LineStyle,
    edges: &[Edge],
    screen: &dyn Fn(&Edge) -> [f32; 2],
    tol: f32,
) -> Result<Segment, NotPorted> {
    // `0x10054ac0` drops an edge whose end equals the previous end (a curve
    // too when its control equals both) and turns a curve whose control
    // equals its end or the previous end into a line.
    let mut kept: Vec<Edge> = Vec::with_capacity(edges.len());
    for e in edges {
        let Some(prev) = kept.last().map(screen) else {
            kept.push(*e);
            continue;
        };
        let pt = screen(e);
        let mut e = *e;
        if e.kind == EdgeKind::Curve {
            let c = screen(&Edge {
                x: e.cx,
                y: e.cy,
                ..e
            });
            if c == pt || c == prev {
                e.kind = EdgeKind::Line;
            }
        }
        if e.kind != EdgeKind::Curve && pt == prev {
            continue;
        }
        kept.push(e);
    }
    let edges = &kept[..];
    let first = (edges[0].x, edges[0].y);
    let last = edges[edges.len() - 1];
    if (last.x, last.y) != first || edges.len() < 4 {
        return Err(NotPorted("open screen path"));
    }
    let b = style.raw[0x4b];
    let scale = p.table[usize::from(b & 1) + 2 * usize::from(b >> 1 & 1)];
    let w = stroke::line_width(style.width(), scale, 1.0, p.aa != 0, style.miter());
    #[allow(clippy::cast_possible_truncation)]
    let (aa_c, aa_e) = (w.aa_center as i16, w.aa_edge as i16);
    let hw = w.hw;
    // State +8 (`0x10057c50`): style byte 0 nonzero copies argument 10;
    // else 1 unless argument 10 is 0 and the colour is opaque (`+0xb`
    // 0xff). Set, the inner side of a corner is mitered.
    let miter_on = if style.raw[0] != 0 {
        p.a10 != 0
    } else {
        !(p.a10 == 0 && style.raw[0xb] == 0xff)
    };
    let pts: Vec<[f32; 2]> = edges[..edges.len() - 1].iter().map(screen).collect();
    let n = pts.len();
    // Edge k runs from pts[k] to pts[k + 1]; its control point when it is a
    // curve whose control is off both ends (`0x10054ac0` drops it otherwise).
    let ctrl: Vec<Option<[f32; 2]>> = (0..n)
        .map(|k| {
            let e = &edges[k + 1];
            if e.kind != EdgeKind::Curve {
                return None;
            }
            let c = screen(&Edge {
                x: e.cx,
                y: e.cy,
                ..*e
            });
            (c != pts[k] && c != pts[(k + 1) % n]).then_some(c)
        })
        .collect();
    let dir = |k: usize| {
        let a = pts[k % n];
        let b = pts[(k + 1) % n];
        [b[0] - a[0], b[1] - a[1]]
    };
    // Tangents leaving pts[k] along edge k and arriving at pts[k + 1].
    let dir_out = |k: usize| match ctrl[k % n] {
        Some(c) => [c[0] - pts[k % n][0], c[1] - pts[k % n][1]],
        None => dir(k),
    };
    let dir_in = |k: usize| match ctrl[k % n] {
        Some(c) => {
            let b = pts[(k + 1) % n];
            [b[0] - c[0], b[1] - c[1]]
        }
        None => dir(k),
    };
    if (0..n).any(|k| dir(k) == [0.0, 0.0]) {
        return Err(NotPorted("zero-length edge"));
    }
    let mut seg = Segment::default();
    let mut corners: Vec<Corner> = Vec::with_capacity(n);
    for k in (1..n).chain(std::iter::once(0)) {
        let pt = pts[k];
        let din = dir_in(k + n - 1);
        let dout = dir_out(k);
        let (m_in, p_in) = stroke::offsets(pt, din[0], din[1], hw);
        let (m_out, p_out) = stroke::offsets(pt, dout[0], dout[1], hw);
        // Turn test as in the fill band: the arc goes on the `p - n` side
        // when true.
        let minus_arc = dout[0] * din[1] <= dout[1] * din[0];
        let (s_in, s_out, a, bb) = if minus_arc {
            (p_in, p_out, m_out, m_in)
        } else {
            (m_in, m_out, p_out, p_in)
        };
        let (cin, cout) = (ctrl[(k + n - 1) % n].is_some(), ctrl[k % n].is_some());
        let neg = [-din[0], -din[1]];
        // The meeting point, the flag of `0x1004e880` (set: no corner region)
        // and the two directions it was built from (state `+0x8c..+0x80`).
        let miter_full = if !miter_on {
            None
        } else if cin && cout {
            // Two curve neighbours (`0x1004fd60`): the offset curves'
            // control points (`0x1004eb60`), then where the two offset
            // curves meet (`0x1004f800`); either failing falls back to the
            // one-curve call of `0x1004fe74`.
            let (ia, ib) = ((k + n - 1) % n, (k + 1) % n);
            let (ca, cb) = (
                ctrl[ia].unwrap_or_default(),
                ctrl[k % n].unwrap_or_default(),
            );
            let far = |q: [f32; 2], d: [f32; 2]| {
                let (m, p) = stroke::offsets(q, d[0], d[1], hw);
                if minus_arc { p } else { m }
            };
            // The far end of the incoming edge is the previous corner's vertex
            // on this side (state `+0x2c`/`+0x34` of the edge record, stored
            // at the end of that join); for the first corner there is none yet.
            let far_a = match corners.last() {
                Some(pc) => {
                    let v = &seg.vertices[if minus_arc { pc.p_out } else { pc.m_out }];
                    [v.x, v.y]
                }
                None => far(pts[ia], [ca[0] - pts[ia][0], ca[1] - pts[ia][1]]),
            };
            let far_b = far(pts[ib], [pts[ib][0] - cb[0], pts[ib][1] - cb[1]]);
            let sub = |u: [f32; 2], v: [f32; 2]| [u[0] - v[0], u[1] - v[1]];
            // State null in `0x1004eb60`: no nearness test (p5 infinite).
            let oa = stroke::intersect(s_in, sub(ca, pt), far_a, sub(pts[ia], ca), f32::INFINITY);
            let ob = stroke::intersect(s_out, sub(cb, pt), far_b, sub(pts[ib], cb), f32::INFINITY);
            let hit = oa
                .zip(ob)
                .and_then(|(oa, ob)| quad_hit([s_in, oa, far_a], [s_out, ob, far_b], 0))
                .map(|(p, d1, d2)| (p, false, d1, d2));
            hit.or_else(|| {
                stroke::intersect_flag(s_in, neg, s_out, dout, f32::INFINITY)
                    .map(|(p, f)| (p, f, neg, dout))
            })
        } else if cin != cout {
            // One curve neighbour: `0x1004fd60` goes to `0x1004fe74`, which
            // calls `0x1004e880` with the incoming direction negated.
            stroke::intersect_flag(s_in, neg, s_out, dout, f32::INFINITY)
                .map(|(p, f)| (p, f, neg, dout))
        } else {
            stroke::intersect_flag(s_in, din, s_out, dout, f32::INFINITY)
                .map(|(p, f)| (p, f, din, dout))
        };
        let miter = miter_full.map(|m| m.0);
        if miter_on && miter.is_none() && ctrl[k % n].is_none() && ctrl[(k + n - 1) % n].is_none() {
            return Err(NotPorted("nearly straight corner"));
        }
        if miter_on && miter.is_none() {
            // A curve neighbour: the join calls `0x1004fd60`, not
            // `0x1004e880` (0x100519d4). Both curves: offset-curve
            // intersection (`0x1004eb60`, `0x1004f800`); one curve:
            // `0x1004e880` with one direction negated (0x1004fe74). Neither
            // is ported, so this branch (midpoints, then the centre) is a
            // placeholder that does not match the capture.
            let mid = |u: [f32; 2], v: [f32; 2]| [(u[0] + v[0]) * 0.5, (u[1] + v[1]) * 0.5];
            let hm = put(&mut seg, mid(m_in, m_out), aa_e);
            let hp = put(&mut seg, mid(p_in, p_out), aa_e);
            let c = put(&mut seg, pt, aa_c);
            let corner = Corner {
                c,
                m_in: hm,
                m_out: hm,
                p_in: hp,
                p_out: hp,
                out_region: None,
                in_region: None,
            };
            if let Some(pc) = corners.last().copied() {
                let e = (k + n - 1) % n;
                let (a, b) = ((pc.c, pc.m_out, pc.p_out), (c, hm, hp));
                match ctrl[e] {
                    Some(cp) => {
                        curve(
                            &mut seg,
                            tol,
                            hw,
                            (aa_c, aa_e),
                            a,
                            [pts[e], cp, pts[k]],
                            Some(b),
                            &[None, None],
                        );
                    }
                    None => quads(&mut seg, a.0, a.1, a.2, b.0, b.1, b.2),
                }
            }
            corners.push(corner);
            continue;
        }
        let c = put(&mut seg, pt, aa_c);
        let (hs_in, hs_out) = if let Some(mp) = miter {
            let h = put(&mut seg, mp, aa_e);
            (h, h)
        } else {
            if miter_on {
                return Err(NotPorted("nearly straight corner"));
            }
            (put(&mut seg, s_in, aa_e), put(&mut seg, s_out, aa_e))
        };
        let ha = put(&mut seg, a, aa_e);
        let hb = put(&mut seg, bb, aa_e);
        // The arc runs out-to-in when the turn is on the `p - n` side, in-to-out
        // on the other (the `m` call site of `0x100516d0`).
        let (from, to, n1, n2) = if minus_arc {
            ((a, ha), (bb, hb), [-dout[0], -dout[1]], din)
        } else {
            ((bb, hb), (a, ha), din, [-dout[0], -dout[1]])
        };
        round(&mut seg, tol, hw, from, to, (pt, c), n1, n2, aa_e);
        let (out_reg, in_reg) = match miter_full {
            Some((mp, false, d1, d2)) if miter_on => {
                let m_side = !minus_arc;
                let h = hs_out;
                let out = cout.then(|| {
                    let (ax, ay) = if m_side {
                        (-d1[1], d1[0])
                    } else {
                        (d1[1], -d1[0])
                    };
                    Region {
                        m_side,
                        planes: [
                            [ax, ay, -(mp[1] * ay + mp[0] * ax)],
                            [din[0], din[1], -(mp[0] * din[0] + mp[1] * din[1])],
                        ],
                        handle: h,
                    }
                });
                let inn = cin.then(|| {
                    let (ax, ay) = if m_side {
                        (d2[1], -d2[0])
                    } else {
                        (-d2[1], d2[0])
                    };
                    let (bx, by) = (-dout[0], -dout[1]);
                    Region {
                        m_side,
                        planes: [
                            [ax, ay, -(ay * mp[1] + mp[0] * ax)],
                            [bx, by, -(bx * pt[0] + pt[1] * by)],
                        ],
                        handle: h,
                    }
                });
                (out, inn)
            }
            _ => (None, None),
        };
        let corner = if minus_arc {
            Corner {
                c,
                m_in: hb,
                m_out: ha,
                p_in: hs_in,
                p_out: hs_out,
                out_region: out_reg,
                in_region: in_reg,
            }
        } else {
            Corner {
                c,
                m_in: hs_in,
                m_out: hs_out,
                p_in: hb,
                p_out: ha,
                out_region: out_reg,
                in_region: in_reg,
            }
        };
        if let Some(pc) = corners.last().copied() {
            let e = (k + n - 1) % n;
            let (a, b) = (
                (pc.c, pc.m_out, pc.p_out),
                (corner.c, corner.m_in, corner.p_in),
            );
            match ctrl[e] {
                Some(cp) => {
                    curve(
                        &mut seg,
                        tol,
                        hw,
                        (aa_c, aa_e),
                        a,
                        [pts[e], cp, pts[k]],
                        Some(b),
                        &[pc.out_region, corner.in_region],
                    );
                }
                None => quads(&mut seg, a.0, a.1, a.2, b.0, b.1, b.2),
            }
        }
        corners.push(corner);
    }
    let (f, l) = (corners[0], corners[n - 1]);
    match ctrl[0] {
        Some(cp) => {
            curve(
                &mut seg,
                tol,
                hw,
                (aa_c, aa_e),
                (l.c, l.m_out, l.p_out),
                [pts[0], cp, pts[1 % n]],
                Some((f.c, f.m_in, f.p_in)),
                &[l.out_region, f.in_region],
            );
        }
        None => quads(&mut seg, f.c, f.m_in, f.p_in, l.c, l.m_out, l.p_out),
    }
    Ok(seg)
}

/// `0x1004f040`, a round join from `a` to `b` around the centre: one
/// triangle when `|a - b|^2 <= tol`, else a cubic through the arc's
/// midpoint, its tangents `n1` at `a` and `n2` at `b`, emitted by
/// [`cubic`].
#[allow(clippy::too_many_arguments, clippy::many_single_char_names)]
#[allow(clippy::neg_cmp_op_on_partial_ord, clippy::float_cmp)]
fn round(
    s: &mut Segment,
    tol: f32,
    hw: f32,
    (a, ha): ([f32; 2], usize),
    (b, hb): ([f32; 2], usize),
    (c, hc): ([f32; 2], usize),
    n1: [f32; 2],
    n2: [f32; 2],
    aa: i16,
) {
    let dy = a[1] - b[1];
    let dx = a[0] - b[0];
    if !(tol < dy * dy + dx * dx) {
        tri(s, hc, ha, hb);
        return;
    }
    // x87 (53-bit): only the reciprocal length is rounded to f32.
    #[allow(clippy::cast_possible_truncation)]
    let inv = |x: f32, y: f32| {
        (1.0 / (f64::from(x) * f64::from(x) + f64::from(y) * f64::from(y)).sqrt()) as f32
    };
    let i1 = inv(n1[0], n1[1]);
    let u1 = [n1[0] * i1, n1[1] * i1];
    let i2 = inv(n2[0], n2[1]);
    let u2 = [n2[0] * i2, n2[1] * i2];
    if n1 == n2 {
        return;
    }
    let sx = b[0] + a[0];
    let sy = b[1] + a[1];
    let vx = (sx + u2[0] + u1[0]) * 0.5 - c[0];
    let vy = (sy + u2[1] + u1[1]) * 0.5 - c[1];
    let iv = inv(vy, vx);
    let (nx, ny) = (iv * vx, iv * vy);
    let k = 8.0_f32 / 3.0;
    let ddx = ((hw * nx + c[0]) - sx * 0.5) * k;
    let ddy = ((hw * ny + c[1]) - sy * 0.5) * k;
    let det = u2[1] * u1[0] - u2[0] * u1[1];
    if det == 0.0 {
        tri(s, hc, ha, hb);
        return;
    }
    let id = 1.0 / det;
    let t1 = (ddx * u2[1] - ddy * u2[0]) * id;
    let t2 = (ddy * u1[0] - ddx * u1[1]) * id;
    let lim = hw * 1.25;
    if t1 > lim || t2 > lim || 0.0 > t1 || 0.0 > t2 {
        tri(s, hc, ha, hb);
        return;
    }
    let l = (t1 + t2) * 0.5;
    let p1 = [u1[0] * l + a[0], u1[1] * l + a[1]];
    let p2 = [u2[0] * l + b[0], u2[1] * l + b[1]];
    cubic(s, tol, hc, [a, p1, p2, b], ha, hb, aa);
}

/// `0x1004ebe0`: splits the cubic at t = 1/2 (16 levels at most) until the
/// midpoint is within `tol` (squared) of the chord's, emitting each
/// piece's end and the fan triangle `(centre, previous, end)`.
#[allow(clippy::many_single_char_names)]
fn cubic(s: &mut Segment, tol: f32, hc: usize, q: [[f32; 2]; 4], ha: usize, hb: usize, aa: i16) {
    let [mut p0, mut p1, mut p2, mut p3] = q;
    let mut stack: Vec<[[f32; 2]; 4]> = Vec::new();
    let mut prev = ha;
    loop {
        let mx = ((p2[0] + p1[0]) * 3.0 + p3[0] + p0[0]) * 0.125;
        let my = ((p2[1] + p1[1]) * 3.0 + p3[1] + p0[1]) * 0.125;
        let ey = (p3[1] + p0[1]) * 0.5 - my;
        let ex = (p3[0] + p0[0]) * 0.5 - mx;
        if ey * ey + ex * ex > tol && stack.len() < 16 {
            let h = |u: [f32; 2], v: [f32; 2]| [(u[0] + v[0]) * 0.5, (u[1] + v[1]) * 0.5];
            let a = h(p1, p0);
            let c = h(p3, p2);
            let b = h(p2, p1);
            let ab = h(a, b);
            let bc = h(c, b);
            let m = [mx, my];
            stack.push([m, bc, c, p3]);
            p1 = a;
            p2 = ab;
            p3 = m;
            continue;
        }
        let h = if stack.is_empty() { hb } else { put(s, p3, aa) };
        tri(s, hc, prev, h);
        prev = h;
        match stack.pop() {
            Some(n) => [p0, p1, p2, p3] = n,
            None => break,
        }
    }
}

/// `0x10050b20`: the body of a curve edge between two corners. Splits the
/// quadratic at t = 1/2 while its midpoint `(c * 2 + p2 + p0) / 4` is more
/// than `tol` (squared) from the chord's; each leaf whose end has no handle
/// yet emits its midpoint (the `p - n` and `p + n` offsets of the tangent
/// `mid - (p0 + c) / 2`, AA edge, then the centre), and every leaf ends
/// with the edge quads from its start handles to its end handles. Handles
/// are `(centre, p - n, p + n)`.
#[allow(clippy::many_single_char_names, clippy::too_many_arguments)]
fn curve(
    s: &mut Segment,
    tol: f32,
    hw: f32,
    aa: (i16, i16),
    a: (usize, usize, usize),
    q: [[f32; 2]; 3],
    b: Option<(usize, usize, usize)>,
    regs: &Regions,
) -> (usize, usize, usize) {
    let [p0, c, p2] = q;
    let mx = (c[0] * 2.0 + p2[0] + p0[0]) * 0.25;
    let my = (c[1] * 2.0 + p2[1] + p0[1]) * 0.25;
    let ey = (p2[1] + p0[1]) * 0.5 - my;
    let ex = (p2[0] + p0[0]) * 0.5 - mx;
    if ey * ey + ex * ex > tol {
        let l = [(p0[0] + c[0]) * 0.5, (p0[1] + c[1]) * 0.5];
        let r = [(c[0] + p2[0]) * 0.5, (c[1] + p2[1]) * 0.5];
        let m = curve(s, tol, hw, aa, a, [p0, l, [mx, my]], None, regs);
        return curve(s, tol, hw, aa, m, [[mx, my], r, p2], b, regs);
    }
    let b = b.unwrap_or_else(|| {
        let tx = mx - (p0[0] + c[0]) * 0.5;
        let ty = my - (p0[1] + c[1]) * 0.5;
        let (m, p) = stroke::offsets([mx, my], tx, ty, hw);
        // An offset point inside a corner region reuses its handle (`0x10050c49`,
        // `0x10050f9e`); `m` tries the first region, then the second.
        let pick = |pt: [f32; 2], m_side: bool| {
            regs.iter()
                .flatten()
                .find(|r| r.m_side == m_side && r.contains(pt))
                .map(|r| r.handle)
        };
        let hm = pick(m, true).unwrap_or_else(|| put(s, m, aa.1));
        let hp = pick(p, false).unwrap_or_else(|| put(s, p, aa.1));
        let hc = put(s, [mx, my], aa.0);
        (hc, hm, hp)
    });
    quads(s, a.0, a.1, a.2, b.0, b.1, b.2);
    b
}

/// Meeting point and the two end tangents.
type Hit = ([f32; 2], [f32; 2], [f32; 2]);

/// `0x1004f800`: where the quadratics `a` and `b` meet. Both are split at
/// t = 1/2; a half pair is entered when its bounding boxes (grown by
/// `0x100b430c` = 0.1) overlap, in the order (right, right), (left, right),
/// (right, left), (left, left). At depth 12 the answer is the mean of the
/// two end points.
#[allow(clippy::many_single_char_names)]
fn quad_hit(a: [[f32; 2]; 3], b: [[f32; 2]; 3], depth: u32) -> Option<Hit> {
    if depth == 12 {
        // Also the end tangents of both pieces (`out + 8..0x14`).
        return Some((
            [(a[2][0] + b[2][0]) * 0.5, (a[2][1] + b[2][1]) * 0.5],
            [a[2][0] - a[1][0], a[2][1] - a[1][1]],
            [b[2][0] - b[1][0], b[2][1] - b[1][1]],
        ));
    }
    let mid = |u: [f32; 2], v: [f32; 2]| [(u[0] + v[0]) * 0.5, (u[1] + v[1]) * 0.5];
    let split = |q: [[f32; 2]; 3]| {
        let l = mid(q[0], q[1]);
        let r = mid(q[1], q[2]);
        let m = mid(r, l);
        ([q[0], l, m], [m, r, q[2]])
    };
    let bbox = |q: [[f32; 2]; 3]| {
        let mut o = [[f32::INFINITY, f32::NEG_INFINITY]; 2];
        for p in q {
            for (i, v) in p.iter().enumerate() {
                o[i][0] = o[i][0].min(*v);
                o[i][1] = o[i][1].max(*v);
            }
        }
        o
    };
    let near = |p: [[f32; 2]; 2], q: [[f32; 2]; 2]| {
        p[0][1] + 0.1 >= q[0][0]
            && q[0][1] + 0.1 >= p[0][0]
            && p[1][1] + 0.1 >= q[1][0]
            && q[1][1] + 0.1 >= p[1][0]
    };
    let (al, ar) = split(a);
    let (bl, br) = split(b);
    for (p, q) in [(ar, br), (al, br), (ar, bl), (al, bl)] {
        #[allow(clippy::collapsible_if)]
        if near(bbox(p), bbox(q)) {
            if let Some(h) = quad_hit(p, q, depth + 1) {
                return Some(h);
            }
        }
    }
    None
}
