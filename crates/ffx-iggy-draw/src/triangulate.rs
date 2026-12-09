//! Interior triangulation (`triangulate_ears.c`): `swf_triangulate_10048170`
//! and its ear clipper `0x10046ab0`.
//!
//! `0x10048170` drops each polyline's closing duplicate, takes the winding
//! of the whole set (sum of `cur.y * prev.x - cur.x * prev.y`), marks the
//! polylines wound the other way as holes and bridges them into an outer
//! polyline (`0x10047f90`, `0x10047da0`), then copies every
//! outer polyline with more than 2 points into one vertex array and ear
//! clips each (`0x10046ab0`) with its first vertex as the index base.

// Exact float equality is the original's test (repeated points).
#![allow(clippy::float_cmp)]

use crate::Polyline;
use crate::stroke::NotPorted;

type P = [f32; 2];

/// One ear-clipper node (8 bytes in the original: vertex, reflex slot,
/// prev, next).
#[derive(Clone, Copy)]
struct Node {
    v: usize,
    reflex: bool,
    prev: usize,
    next: usize,
}

/// The turn at `c` between `p` and `n` as the clipper writes it:
/// `(p.y - n.y) * (c.x - n.x) - (c.y - n.y) * (p.x - n.x)`.
fn turn(p: P, c: P, n: P) -> f32 {
    (p[1] - n[1]) * (c[0] - n[0]) - (c[1] - n[1]) * (p[0] - n[0])
}

/// `0x10046190`: whether the segments `s0 -> s1` and `q2 -> q1` cross
/// (strictly), after a bounding-box rejection.
fn crosses(s0: P, s1: P, q1: P, q2: P) -> bool {
    let ox = (s0[0] <= q2[0] || s1[0] <= q2[0] || s0[0] <= q1[0] || s1[0] <= q1[0])
        && (q2[0] <= s0[0] || q2[0] <= s1[0] || q1[0] <= s0[0] || q1[0] <= s1[0]);
    let oy = (s0[1] <= q2[1] || s1[1] <= q2[1] || s0[1] <= q1[1] || s1[1] <= q1[1])
        && (q2[1] <= s0[1] || q2[1] <= s1[1] || q1[1] <= s0[1] || q1[1] <= s1[1]);
    if !(ox && oy) {
        return false;
    }
    // x87 at double precision, except `s1.x - s0.x`, stored as `f32`.
    // Registers: `esi` = `s0`, `eax` = `s1`, `ecx` = `q1`, `edx` = `q2`.
    let d = |a: f32, b: f32| f64::from(a) - f64::from(b);
    #[allow(clippy::cast_possible_truncation)]
    let ex = f64::from(d(s1[0], s0[0]) as f32);
    let den = d(s1[1], s0[1]) * d(q1[0], q2[0]) - d(q1[1], q2[1]) * ex;
    let gx = d(q2[0], s0[0]);
    let a = d(q1[0], q2[0]) * d(q2[1], s0[1]) - d(q1[1], q2[1]) * gx;
    let g = d(q2[1], s0[1]) * ex - gx * d(s1[1], s0[1]);
    if den >= 0.0 {
        0.0 < a && a < den && g > 0.0 && g < den
    } else {
        a < 0.0 && den < a && g < 0.0 && den < g
    }
}

struct Clipper<'a> {
    pts: &'a [P],
    nodes: Vec<Node>,
    n: usize,
    head: usize,
    base: u16,
    out: &'a mut Vec<u16>,
    grid: Option<Grid>,
}

/// The reflex-point grid of `0x100465d0` / `0x100466d0`, used once there
/// are 4 or more reflex nodes: an ear only tests the reflex nodes in the
/// cells its bounding box covers (with 0.004 cell padding).
struct Grid {
    o: [f32; 2],
    s: [f32; 2],
    cell: Vec<[i32; 2]>,
}

const PAD: f32 = 0.004;
const NUDGE: f32 = 0.005;

/// `floor(((o + v) * s + pad) + 0.005)`, x87 at double precision.
#[allow(clippy::cast_possible_truncation)]
fn grid_cell(o: f32, v: f32, s: f32, pad: f32) -> i32 {
    let t = (f64::from(o) + f64::from(v)) * f64::from(s);
    let t = if pad == 0.0 { t } else { t + f64::from(pad) };
    (t + f64::from(NUDGE)).floor() as i32
}

impl Clipper<'_> {
    fn p(&self, node: usize) -> P {
        self.pts[self.nodes[node].v]
    }

    fn node_turn(&self, c: usize) -> f32 {
        let nd = self.nodes[c];
        turn(self.p(nd.prev), self.p(c), self.p(nd.next))
    }

    /// `0x10046330`: reflex node `r` inside the ear at `c` (edges within
    /// `|area| * 1e-4`), not counting `r` on the ear's prev or next point.
    /// The edge tests are x87 (double precision); the coincident-vertex
    /// walk is SSE `f32`.
    #[allow(clippy::many_single_char_names)]
    fn inside(&self, c: usize, r: usize) -> bool {
        let nd = self.nodes[c];
        let (pv, cu, nx, rp) = (self.p(nd.prev), self.p(c), self.p(nd.next), self.p(r));
        let d = |a: f32, b: f32| f64::from(a) - f64::from(b);
        let eps = -((d(pv[1], nx[1]) * d(cu[0], nx[0]) - d(cu[1], nx[1]) * d(pv[0], nx[0])).abs()
            * 0.0001);
        let e = |a: P, b: P| d(a[0], b[0]) * d(rp[1], b[1]) - d(a[1], b[1]) * d(rp[0], b[0]);
        if !(eps <= e(cu, nx) && eps <= e(pv, cu) && eps <= e(nx, pv)) {
            return false;
        }
        if rp == nx || rp == pv {
            return false;
        }
        if rp == cu {
            // Two nodes on one point (a hole bridge): `r` counts only when
            // both loops it splits the polygon into wind negatively.
            let mut a1 = 0.0f32;
            let mut u = c;
            while u != r {
                let n = self.nodes[u].next;
                let (a, b) = (self.p(u), self.p(n));
                a1 += b[1] * a[0] - a[1] * b[0];
                u = n;
            }
            let mut a2 = 0.0f32;
            let mut u = r;
            while u != c {
                let n = self.nodes[u].next;
                let (a, b) = (self.p(u), self.p(n));
                a2 += b[1] * a[0] - a[1] * b[0];
                u = n;
            }
            if 0.0 <= (cu[1] * rp[0] - cu[0] * rp[1]) + a1 {
                return false;
            }
            if 0.0 <= (rp[1] * cu[0] - rp[0] * cu[1]) + a2 {
                return false;
            }
        }
        true
    }

    /// `0x10046890`: emit `(next, c, prev)` (plus base), update the
    /// neighbours' reflex marks (cleared when their turn exceeds 0.001),
    /// unlink `c`.
    fn cut(&mut self, c: usize) {
        let nd = self.nodes[c];
        #[allow(clippy::cast_possible_truncation)]
        let idx = |v: usize, base: u16| (v as u16).wrapping_add(base);
        self.out.push(idx(self.nodes[nd.next].v, self.base));
        self.out.push(idx(nd.v, self.base));
        self.out.push(idx(self.nodes[nd.prev].v, self.base));
        self.nodes[c].reflex = false;
        let nx = nd.next;
        if self.nodes[nx].reflex
            && turn(self.p(nd.prev), self.p(nx), self.p(self.nodes[nx].next)) > 0.001
        {
            self.nodes[nx].reflex = false;
        }
        let pv = nd.prev;
        if self.nodes[pv].reflex
            && turn(self.p(self.nodes[pv].prev), self.p(pv), self.p(nd.next)) > 0.001
        {
            self.nodes[pv].reflex = false;
        }
        self.nodes[pv].next = nd.next;
        self.nodes[nd.next].prev = nd.prev;
        if self.head == c {
            self.head = nd.next;
        }
        self.n -= 1;
    }

    fn close(&self, u: usize) -> bool {
        let nd = self.nodes[u];
        let (a, b) = (self.p(nd.next), self.p(nd.prev));
        (a[0] - b[0]).abs() < 0.001 && (a[1] - b[1]).abs() < 0.001
    }

    fn is_ear(&self, c: usize) -> bool {
        let nd = self.nodes[c];
        let range = self.grid.as_ref().map(|g| {
            let tri = [self.p(c), self.p(nd.next), self.p(nd.prev)];
            let mut lo = tri[0];
            let mut hi = tri[0];
            for q in &tri[1..] {
                for k in 0..2 {
                    if q[k] < lo[k] {
                        lo[k] = q[k];
                    }
                    if hi[k] < q[k] {
                        hi[k] = q[k];
                    }
                }
            }
            let l = [0, 1].map(|k| grid_cell(g.o[k], lo[k], g.s[k], -PAD));
            let h = [0, 1].map(|k| grid_cell(g.o[k], hi[k], g.s[k], PAD));
            (l, h)
        });
        for r in 0..self.nodes.len() {
            if self.nodes[r].reflex
                && r != c
                && r != nd.prev
                && r != nd.next
                && range.is_none_or(|(l, h)| {
                    let cl = self.grid.as_ref().map_or([0, 0], |g| g.cell[r]);
                    (0..2).all(|k| l[k] <= cl[k] && cl[k] <= h[k])
                })
                && self.inside(c, r)
            {
                return false;
            }
        }
        true
    }
}

/// `0x10046ab0`: ear clipping of one outer polygon (`tol` = one pixel in
/// shape units, the `1 / (scale * p5)` of buildFills).
#[allow(clippy::too_many_lines, clippy::many_single_char_names)]
fn ear_clip(pts: &[P], tol: f32, base: u16, out: &mut Vec<u16>) -> Result<(), NotPorted> {
    let orig_n = pts.len();
    let mut n = orig_n;
    if n > 0 && pts[n - 1] == pts[0] {
        n -= 1;
    }
    if n > 0x7ffe {
        return Err(NotPorted("polygon over 0x7ffe points"));
    }
    let mut area = 0.0f32;
    let mut j = n.wrapping_sub(1);
    for i in 0..n {
        area += pts[i][1] * pts[j][0] - pts[i][0] * pts[j][1];
        j = i;
    }
    let nodes = (0..n)
        .map(|k| Node {
            v: if area > 0.0 { n - 1 - k } else { k },
            reflex: false,
            prev: if k == 0 { n - 1 } else { k - 1 },
            next: if k + 1 >= n { 0 } else { k + 1 },
        })
        .collect();
    let mut c = Clipper {
        pts,
        nodes,
        n,
        head: 0,
        base,
        out,
        grid: None,
    };
    // Clean-up passes: exact repeats, then points within `tol` of the next
    // one whose removal does not cross (`0x10046190`), until nothing goes.
    let mut cur = 0usize;
    loop {
        let mut changed = false;
        for _ in 0..c.n {
            let nx = c.nodes[cur].next;
            if c.p(nx) == c.p(cur) {
                let nn = c.nodes[nx].next;
                c.nodes[cur].next = nn;
                c.nodes[nn].prev = cur;
                c.n -= 1;
                changed = true;
            } else {
                cur = nx;
            }
        }
        for _ in 0..c.n {
            let nx = c.nodes[cur].next;
            if c.n < 5 {
                cur = nx;
                continue;
            }
            let (a, b) = (c.p(nx), c.p(cur));
            if tol <= (a[0] - b[0]).abs() || tol <= (a[1] - b[1]).abs() {
                cur = nx;
                continue;
            }
            let nn = c.nodes[nx].next;
            if crosses(c.p(nx), c.p(nn), c.p(cur), c.p(c.nodes[cur].prev)) {
                c.nodes[cur].next = nn;
                c.nodes[nn].prev = cur;
                c.n -= 1;
                changed = true;
            } else {
                cur = nx;
            }
        }
        if !changed {
            break;
        }
    }
    c.head = cur;
    // Reflex (or nearly straight) nodes: turn < 0.001.
    let mut u = cur;
    let mut reflex = 0usize;
    for _ in 0..c.n {
        if c.node_turn(u) < 0.001 {
            c.nodes[u].reflex = true;
            reflex += 1;
        }
        u = c.nodes[u].next;
    }
    if reflex >= 4 {
        // `0x100465d0`: bounds of the remaining nodes, `clamp(trunc(sqrt(
        // reflex)), 4, 32)` cells a side, scale `(cells / extent) * 0.99`.
        let mut lo = c.p(cur);
        let mut hi = lo;
        let mut u = cur;
        for _ in 1..c.n {
            u = c.nodes[u].next;
            let q = c.p(u);
            for k in 0..2 {
                if q[k] < lo[k] {
                    lo[k] = q[k];
                }
                if hi[k] < q[k] {
                    hi[k] = q[k];
                }
            }
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_precision_loss,
            clippy::cast_possible_wrap
        )]
        let cells = ((reflex as f64).sqrt() as i32).clamp(4, 32) as f32;
        let s = [0, 1].map(|k| {
            if lo[k] == hi[k] {
                0.0
            } else {
                (cells / (hi[k] - lo[k])) * 0.99
            }
        });
        let o = [-lo[0], -lo[1]];
        let cell = (0..c.nodes.len())
            .map(|r| {
                let q = c.p(r);
                [0, 1].map(|k| grid_cell(o[k], q[k], s[k], 0.0))
            })
            .collect();
        c.grid = Some(Grid { o, s, cell });
    }
    // Degenerate spikes (prev and next within 0.001) go first.
    let mut u = c.head;
    let mut left = c.n;
    while left != 0 {
        if c.close(u) {
            c.cut(u);
            if c.n < 4 {
                break;
            }
        } else {
            left -= 1;
        }
        u = c.nodes[u].prev;
    }
    let mut at = c.head;
    loop {
        if c.n < 3 {
            return Ok(());
        }
        let mut last = c.head;
        let mut ear = None;
        let mut x = at;
        for _ in 0..c.n {
            if c.node_turn(x) >= 0.0 {
                last = x;
                if c.is_ear(x) {
                    ear = Some(x);
                    break;
                }
            }
            x = c.nodes[x].next;
        }
        let e = ear.unwrap_or(last);
        c.cut(e);
        let mut p = c.nodes[e].prev;
        while c.n > 3 && c.close(p) {
            c.cut(p);
            p = c.nodes[p].prev;
        }
        if orig_n > 3 {
            let mut q = c.nodes[p].next;
            if c.close(q) {
                if c.n >= 4 {
                    loop {
                        if !c.close(q) {
                            break;
                        }
                        c.cut(q);
                        q = c.nodes[q].next;
                        if c.n <= 3 {
                            break;
                        }
                    }
                    p = c.nodes[q].prev;
                } else {
                    p = c.nodes[q].prev;
                }
            }
        }
        at = p;
    }
}

/// The interior mesh: the outer polygons' points concatenated and the u16
/// triangle indices, as `swf_triangulate_10048170` leaves them in the
/// record (`+8` vertices, `+0xc` indices).
///
/// # Errors
/// [`NotPorted`] when a polygon has more than 0x7ffe points.
pub fn triangulate(polys: &[Polyline], tol: f32) -> Result<(Vec<P>, Vec<u16>), NotPorted> {
    let mut polys: Vec<Vec<P>> = polys.iter().map(|p| p.points.clone()).collect();
    for p in &mut polys {
        if p.len() > 1 && p[p.len() - 1] == p[0] {
            p.pop();
        }
    }
    let area = |p: &[P]| {
        let mut a = 0.0f32;
        let mut j = p.len().wrapping_sub(1);
        for i in 0..p.len() {
            a += p[i][1] * p[j][0] - p[i][0] * p[j][1];
            j = i;
        }
        a
    };
    let mut total = 0.0f32;
    for p in &polys {
        let mut j = p.len().wrapping_sub(1);
        for i in 0..p.len() {
            total += p[i][1] * p[j][0] - p[i][0] * p[j][1];
            j = i;
        }
    }
    let positive = total > 0.0;
    // find-holes: a hole is wound against the total; it keeps its first
    // point of least x.
    let mut recs: Vec<Rec> = polys
        .into_iter()
        .map(|p| {
            let a = area(&p);
            let hole = (positive && a < 0.0) || (!positive && a > 0.0);
            let mut min = 0;
            if hole {
                for k in 1..p.len() {
                    if p[k][0] < p[min][0] {
                        min = k;
                    }
                }
            }
            Rec { pts: p, hole, min }
        })
        .collect();
    if recs.iter().any(|r| r.hole) {
        msvc_qsort(&mut recs, |a, b| {
            let (x, y) = (a.key(), b.key());
            if x < y { -1 } else { i32::from(y < x) }
        });
    }
    // invert-holes: bridge each hole into the polygon whose crossing left
    // of the hole's point is the largest x.
    for i in 0..recs.len() {
        if !(recs[i].hole && recs[i].pts.len() > 2) {
            continue;
        }
        let h = recs[i].pts[recs[i].min];
        let mut best = -1e20f64;
        let mut cand = None;
        for (j, r) in recs.iter().enumerate() {
            if !r.hole
                && let Some(x) = left_crossing(&r.pts, h)
                && best < x
            {
                best = x;
                cand = Some(j);
            }
        }
        match cand {
            None => recs[i].hole = false,
            Some(j) => {
                let hole = std::mem::take(&mut recs[i].pts);
                let hm = recs[i].min;
                bridge(&mut recs[j].pts, &hole, hm, positive);
                recs[i].pts = hole;
            }
        }
    }
    let mut verts = Vec::new();
    let mut idx = Vec::new();
    for r in recs.iter().filter(|r| !r.hole && r.pts.len() > 2) {
        #[allow(clippy::cast_possible_truncation)]
        let base = verts.len() as u16;
        verts.extend_from_slice(&r.pts);
        ear_clip(&r.pts, tol, base, &mut idx)?;
    }
    Ok((verts, idx))
}

/// One polyline record of `0x10048170` (16 bytes: count, points, hole
/// flag, index of the least-x point).
struct Rec {
    pts: Vec<P>,
    hole: bool,
    min: usize,
}

impl Rec {
    /// The sort key of comparator `0x10048070`: `pts[min].x`.
    fn key(&self) -> f32 {
        self.pts.get(self.min).map_or(0.0, |p| p[0])
    }
}

/// The MSVC CRT `qsort` (median of three, `shortsort` selection sort at 8
/// or fewer elements): its order of equal keys is part of the output.
#[allow(clippy::too_many_lines)]
fn msvc_qsort<T>(v: &mut [T], cmp: impl Fn(&T, &T) -> i32) {
    fn shortsort<T>(v: &mut [T], lo: usize, mut hi: usize, cmp: &impl Fn(&T, &T) -> i32) {
        while hi > lo {
            let mut max = lo;
            for p in lo + 1..=hi {
                if cmp(&v[p], &v[max]) > 0 {
                    max = p;
                }
            }
            v.swap(max, hi);
            hi -= 1;
        }
    }
    if v.len() < 2 {
        return;
    }
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let (mut lo, mut hi) = (0usize, v.len() - 1);
    loop {
        let size = hi - lo + 1;
        if size <= 8 {
            shortsort(v, lo, hi, &cmp);
        } else {
            let mut mid = lo + size / 2;
            if cmp(&v[lo], &v[mid]) > 0 {
                v.swap(lo, mid);
            }
            if cmp(&v[lo], &v[hi]) > 0 {
                v.swap(lo, hi);
            }
            if cmp(&v[mid], &v[hi]) > 0 {
                v.swap(mid, hi);
            }
            let (mut loguy, mut higuy) = (lo, hi);
            loop {
                if mid > loguy {
                    loop {
                        loguy += 1;
                        if !(loguy < mid && cmp(&v[loguy], &v[mid]) <= 0) {
                            break;
                        }
                    }
                }
                if mid <= loguy {
                    loop {
                        loguy += 1;
                        if !(loguy <= hi && cmp(&v[loguy], &v[mid]) <= 0) {
                            break;
                        }
                    }
                }
                loop {
                    higuy -= 1;
                    if !(higuy > mid && cmp(&v[higuy], &v[mid]) > 0) {
                        break;
                    }
                }
                if higuy < loguy {
                    break;
                }
                v.swap(loguy, higuy);
                if mid == higuy {
                    mid = loguy;
                }
            }
            higuy += 1;
            if mid < higuy {
                loop {
                    higuy -= 1;
                    if !(higuy > mid && cmp(&v[higuy], &v[mid]) == 0) {
                        break;
                    }
                }
            }
            if mid >= higuy {
                loop {
                    higuy -= 1;
                    if !(higuy > lo && cmp(&v[higuy], &v[mid]) == 0) {
                        break;
                    }
                }
            }
            if higuy - lo >= hi - loguy {
                if lo < higuy {
                    stack.push((lo, higuy));
                }
                if loguy < hi {
                    lo = loguy;
                    continue;
                }
            } else {
                if loguy < hi {
                    stack.push((loguy, hi));
                }
                if lo < higuy {
                    hi = higuy;
                    continue;
                }
            }
        }
        match stack.pop() {
            Some((l, h)) => (lo, hi) = (l, h),
            None => return,
        }
    }
}

/// The x87 crossing `x` of edge `pp -> pk` at height `h.y` (53-bit).
fn cross_x(pk: P, pp: P, h: P) -> f64 {
    let d = |a: f32, b: f32| f64::from(a) - f64::from(b);
    d(pp[0], pk[0]) * d(h[1], pk[1]) / d(pp[1], pk[1]) + f64::from(pk[0])
}

/// `0x10047f90`: the largest crossing `x < h.x` of a horizontal line
/// through `h` with the polygon's edges, if any.
fn left_crossing(pts: &[P], h: P) -> Option<f64> {
    let mut best = -1e20f64;
    let mut found = false;
    let mut prev = pts.len().wrapping_sub(1);
    for (k, &pk) in pts.iter().enumerate() {
        let pp = pts[prev];
        let take = if h[1] >= pk[1] && pp[1] >= h[1] {
            pk[1] != pp[1]
        } else {
            pk[1] >= h[1] && h[1] >= pp[1]
        };
        if take {
            let x = cross_x(pk, pp, h);
            if f64::from(h[0]) > x && x > best {
                best = x;
                found = true;
            }
        }
        prev = k;
    }
    found.then_some(best)
}

/// `0x10047cc0`: the start (previous) index of the edge of `outer` with
/// the largest crossing left of `h`; only edges going one way (`flag`).
fn bridge_edge(outer: &[P], h: P, flag: bool) -> usize {
    let mut best = -1e20f64;
    let mut res = 0;
    let mut prev = outer.len().wrapping_sub(1);
    for (k, &pk) in outer.iter().enumerate() {
        let pp = outer[prev];
        let take = if h[1] >= pk[1] && pp[1] >= h[1] {
            pk[1] != pp[1] && flag
        } else {
            pk[1] >= h[1] && h[1] >= pp[1] && !flag
        };
        if take {
            let x = cross_x(pk, pp, h);
            if f64::from(h[0]) > x && x > best {
                best = x;
                res = prev;
            }
        }
        prev = k;
    }
    res
}

/// `0x10047c10`: whether the segment `pt -> other` crosses an edge of
/// `poly` that does not end at `pt`.
fn hits(poly: &[P], pt: P, other: P) -> bool {
    let mut prev = poly.len().wrapping_sub(1);
    for (k, &pk) in poly.iter().enumerate() {
        let pp = poly[prev];
        if pt != pk && pt != pp && crosses(pt, other, pp, pk) {
            return true;
        }
        prev = k;
    }
    false
}

/// `0x10047da0`: bridge hole `hole` (its point `hm`) into `outer`. Tries
/// the outer vertices around the crossing edge outwards, then every pair.
fn bridge(outer: &mut Vec<P>, hole: &[P], hm: usize, flag: bool) -> bool {
    let h = hole[hm];
    let n = outer.len();
    let mut b = bridge_edge(outer, h, flag);
    let mut s = b + 1;
    if s == n {
        s = 0;
    }
    let ok = |outer: &[P], v: usize| {
        outer[v][0] <= h[0] && !hits(outer, outer[v], h) && !hits(hole, h, outer[v])
    };
    if s != b {
        loop {
            if ok(outer, s) {
                join(outer, s, hole, hm, flag);
                return true;
            }
            if ok(outer, b) {
                join(outer, b, hole, hm, flag);
                return true;
            }
            b = if b == 0 { n - 1 } else { b - 1 };
            if s == b {
                break;
            }
            s += 1;
            if s == n {
                s = 0;
            }
            if s == b {
                break;
            }
        }
    }
    for j in 0..hole.len() {
        for k in 0..n {
            if !hits(outer, outer[k], hole[j]) && !hits(hole, hole[j], outer[k]) {
                join(outer, k, hole, j, flag);
                return true;
            }
        }
    }
    false
}

/// `0x10047a20`: among the copies of `outer[i]` (earlier bridges repeat
/// points), take the one whose corner faces `hole[j]`, then splice
/// (`0x10047910`): `outer[..=i] hole[j..] hole[..=j] outer[i..]`.
#[allow(clippy::many_single_char_names)]
fn join(outer: &mut Vec<P>, i: usize, hole: &[P], j: usize, flag: bool) {
    let n = outer.len();
    let h = hole[j];
    let mut at = i;
    let (mut pp, mut p) = (n.wrapping_sub(2) % n.max(1), n - 1);
    for k in 0..n {
        let (a, q, c) = (outer[pp], outer[p], outer[k]);
        if q == outer[i] && a != c {
            let ax = a[0] - q[0];
            let cx = c[0] - q[0];
            let (ay, cy) = (a[1] - q[1], c[1] - q[1]);
            let hx = h[0] - q[0];
            let hy = h[1] - q[1];
            let hit = if cy * ax - ay * cx > 0.001 {
                if hy * cx - cy * hx > 0.001 || ay * hx - hy * ax > 0.001 {
                    flag
                } else {
                    !flag
                }
            } else if cy * hx - hy * cx > 0.001 || hy * ax - ay * hx > 0.001 {
                !flag
            } else {
                flag
            };
            if hit {
                at = p;
                break;
            }
        }
        pp = p;
        p = k;
    }
    let mut v = Vec::with_capacity(n + hole.len() + 2);
    v.extend_from_slice(&outer[..=at]);
    v.extend_from_slice(&hole[j..]);
    v.extend_from_slice(&hole[..=j]);
    v.extend_from_slice(&outer[at..]);
    *outer = v;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poly(p: &[P]) -> Polyline {
        Polyline {
            points: p.to_vec(),
            ..Polyline::default()
        }
    }

    #[test]
    fn rectangle_matches_vb1_interior_order() {
        // vb1's interior: indices 14,13,16 14,16,15 with base 13.
        let r = poly(&[[206.15, 155.0], [206.15, 0.0], [0.0, 0.0], [0.0, 155.0]]);
        let (v, i) = triangulate(&[r], 0.25).unwrap();
        assert_eq!(v.len(), 4);
        assert_eq!(i, [1, 0, 3, 1, 3, 2]);
    }

    #[test]
    fn concave_polygon_gives_n_minus_2_triangles() {
        let l = poly(&[
            [0.0, 0.0],
            [0.0, 10.0],
            [10.0, 10.0],
            [10.0, 8.0],
            [2.0, 8.0],
            [2.0, 0.0],
        ]);
        let (_, i) = triangulate(&[l], 0.01).unwrap();
        assert_eq!(i.len(), 3 * 4);
    }

    #[test]
    fn square_hole_is_bridged() {
        let outer = poly(&[[0.0, 0.0], [0.0, 10.0], [10.0, 10.0], [10.0, 0.0]]);
        let hole = poly(&[[3.0, 3.0], [6.0, 3.0], [6.0, 6.0], [3.0, 6.0]]);
        let (v, i) = triangulate(&[outer, hole], 0.01).unwrap();
        // One polygon: 4 + 4 points plus the two bridge copies.
        assert_eq!(v.len(), 10);
        assert_eq!(i.len(), 3 * 8);
        assert!(v.contains(&[3.0, 3.0]));
    }

    #[test]
    fn msvc_qsort_sorts() {
        let mut v: Vec<i32> = (0..40).map(|k| (k * 17 + 5) % 23).collect();
        let mut w = v.clone();
        msvc_qsort(&mut v, |a, b| a.cmp(b) as i32);
        w.sort_unstable();
        assert_eq!(v, w);
    }

    #[test]
    fn segments_cross() {
        assert!(crosses([0.0, 0.0], [2.0, 2.0], [0.0, 2.0], [2.0, 0.0]));
        assert!(!crosses([0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]));
    }
}
