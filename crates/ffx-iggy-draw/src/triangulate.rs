//! Interior triangulation (`triangulate_ears.c`): `swf_triangulate_10048170`
//! and its ear clipper `0x10046ab0`.
//!
//! `0x10048170` drops each polyline's closing duplicate, takes the winding
//! of the whole set (sum of `cur.y * prev.x - cur.x * prev.y`), marks the
//! polylines wound the other way as holes and bridges them into an outer
//! polyline (`0x10047f90`, `0x10047da0`; not ported), then copies every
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
    let ex = s1[0] - s0[0];
    let den = (s1[1] - s0[1]) * (q1[0] - q2[0]) - (q1[1] - q2[1]) * ex;
    let gx = q2[0] - s0[0];
    let a = (q2[1] - s0[1]) * (q1[0] - q2[0]) - (q1[1] - q2[1]) * gx;
    let g = (q2[1] - s0[1]) * ex - (s1[1] - s0[1]) * gx;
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
    fn inside(&self, c: usize, r: usize) -> Result<bool, NotPorted> {
        let nd = self.nodes[c];
        let (pv, cu, nx, rp) = (self.p(nd.prev), self.p(c), self.p(nd.next), self.p(r));
        let eps =
            -((cu[0] - nx[0]) * (pv[1] - nx[1]) - (cu[1] - nx[1]) * (pv[0] - nx[0])).abs() * 0.0001;
        let e = |a: P, b: P| (a[0] - b[0]) * (rp[1] - b[1]) - (a[1] - b[1]) * (rp[0] - b[0]);
        if !(eps <= e(cu, nx) && eps <= e(pv, cu) && eps <= e(nx, pv)) {
            return Ok(false);
        }
        if rp == nx || rp == pv {
            return Ok(false);
        }
        if rp == cu {
            return Err(NotPorted(
                "0x10046330 coincident-vertex winding walk (bridged holes)",
            ));
        }
        Ok(true)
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

    fn is_ear(&self, c: usize) -> Result<bool, NotPorted> {
        let nd = self.nodes[c];
        for r in 0..self.nodes.len() {
            if self.nodes[r].reflex
                && r != c
                && r != nd.prev
                && r != nd.next
                && self.inside(c, r)?
            {
                return Ok(false);
            }
        }
        Ok(true)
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
        area += (pts[i][1] * pts[j][0] - pts[i][0] * pts[j][1]);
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
    for _ in 0..c.n {
        if c.node_turn(u) < 0.001 {
            c.nodes[u].reflex = true;
        }
        u = c.nodes[u].next;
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
                if c.is_ear(x)? {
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
/// [`NotPorted`] when a polyline is a hole (bridging `0x10047da0`) or the
/// clipper reaches an unported branch.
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
            a += (p[i][1] * p[j][0] - p[i][0] * p[j][1]);
            j = i;
        }
        a
    };
    let mut total = 0.0f32;
    for p in &polys {
        let mut j = p.len().wrapping_sub(1);
        for i in 0..p.len() {
            total += (p[i][1] * p[j][0] - p[i][0] * p[j][1]);
            j = i;
        }
    }
    let positive = total > 0.0;
    for p in &polys {
        let a = area(p);
        if (positive && a < 0.0) || (!positive && a > 0.0) {
            return Err(NotPorted("hole bridging (0x10047f90, 0x10047da0)"));
        }
    }
    let mut verts = Vec::new();
    let mut idx = Vec::new();
    for p in polys.iter().filter(|p| p.len() > 2) {
        #[allow(clippy::cast_possible_truncation)]
        let base = verts.len() as u16;
        verts.extend_from_slice(p);
        ear_clip(p, tol, base, &mut idx)?;
    }
    Ok((verts, idx))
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
    fn segments_cross() {
        assert!(crosses([0.0, 0.0], [2.0, 2.0], [0.0, 2.0], [2.0, 0.0]));
        assert!(!crosses([0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]));
    }
}
