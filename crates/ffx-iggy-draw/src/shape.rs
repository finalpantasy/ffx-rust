//! The front stage: a shape's edge records to per-fill-style polylines
//! (`swf_polygonalize_10048e60`, `swf_polygonalize.c`), and the per-fill
//! driver `swf_drawable_buildFills_10027aa0` that runs the stroker and the
//! triangulator on them.
//!
//! The shape is Iggy's own edge list (records of 0x18 bytes: end point,
//! control point, kind byte at `+0x10`, fill style words at `+0x12` and
//! `+0x14`), built from a SWF `DefineShape` when the movie loads. Fill
//! styles are 1-based, 0 is "no fill".
//!
//! Read from the disassembly (`docs/formats/iggy-draw.md`, "Front stage").

use crate::flatten;
use crate::stroke::{self, NotPorted};
use crate::{Matrix, Polyline, Segment, StrokeVertex};

/// The kind byte of an edge record (`+0x10`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeKind {
    /// 1: start a new path at the point.
    Move,
    /// 2: straight edge to the point.
    Line,
    /// 3: quadratic curve through the control point to the point.
    Curve,
}

/// One 0x18-byte edge record.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Edge {
    pub kind: EdgeKind,
    /// End point (`+0`, `+4`).
    pub x: f32,
    pub y: f32,
    /// Control point (`+8`, `+0xc`), curves only.
    pub cx: f32,
    pub cy: f32,
    /// Fill style on side 0 (`+0x12`) and side 1 (`+0x14`), 1-based.
    pub fill0: u16,
    pub fill1: u16,
}

/// A shape as the polygonalizer reads it: the edge records and the fill
/// style types (the SWF fill type byte, `0x40..=0x43` bitmap fills), one
/// per style.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shape {
    pub edges: Vec<Edge>,
    pub fill_types: Vec<u8>,
}

/// The open polyline of one side (5 words: points, count, capacity, style,
/// reverse-on-flush).
#[derive(Default)]
struct Side {
    points: Vec<[f32; 2]>,
    style: u16,
    reverse: bool,
}

impl Side {
    /// `0x10048810` (when the reverse flag is set) then `0x10048790`: the
    /// open polyline goes to its style's list; the side is emptied.
    fn flush(&mut self, lists: &mut [Vec<Vec<[f32; 2]>>]) {
        let mut pts = std::mem::take(&mut self.points);
        if self.reverse {
            pts.reverse();
        }
        lists[usize::from(self.style)].push(pts);
        self.style = 0;
    }

    fn flush_if_open(&mut self, lists: &mut [Vec<Vec<[f32; 2]>>]) {
        if !self.points.is_empty() {
            self.flush(lists);
        }
    }

    /// `0x100488d0`: the edge `from -> to` with fill `style`.
    fn line(&mut self, lists: &mut [Vec<Vec<[f32; 2]>>], style: u16, from: [f32; 2], to: [f32; 2]) {
        if !self.points.is_empty() && style != self.style {
            self.flush(lists);
        }
        if style == 0 {
            return;
        }
        if self.points.is_empty() {
            self.style = style;
            self.points.push(from);
        }
        let last = self.points[self.points.len() - 1];
        // `ucomiss` on both coordinates: a NaN is never equal.
        #[allow(clippy::float_cmp)]
        let same = last[0] == to[0] && last[1] == to[1];
        if !same {
            self.points.push(to);
        }
    }

    /// `swf_polygonalize_quad_10048c50` on this side (its leaves call
    /// `0x100488d0` with the side's own style).
    fn quad(&mut self, p0: [f32; 2], c: [f32; 2], p2: [f32; 2], tol2: f32) {
        let mut b = flatten::Builder {
            points: std::mem::take(&mut self.points),
            style: u32::from(self.style),
            closed: Vec::new(),
        };
        flatten::quad(&mut b, u32::from(self.style), p0, c, p2, tol2, 0);
        self.points = b.points;
    }
}

/// `swf_polygonalize_10048e60` (the path taken when the player's culling
/// fields `+0x1d0c` / `+0x1d10` are clear and the 7th argument is 0): the
/// polylines of each fill style, `result[s - 1]` for style `s` in
/// `1..=styles`. Each record of the output is a joined chain (`0x10048990`);
/// `extra` is its point capacity, as the original leaves it.
#[must_use]
pub fn polygonalize(shape: &Shape, styles: usize, tol: f32) -> Vec<Vec<Polyline>> {
    let tol2 = tol * tol;
    let mut lists: Vec<Vec<Vec<[f32; 2]>>> = vec![Vec::new(); styles + 1];
    let mut a = Side::default();
    let mut b = Side {
        reverse: true,
        ..Side::default()
    };
    let mut cur = [0.0f32, 0.0];
    for e in &shape.edges {
        let p = [e.x, e.y];
        match e.kind {
            EdgeKind::Line if e.fill0 != e.fill1 => {
                a.line(&mut lists, e.fill0, cur, p);
                b.line(&mut lists, e.fill1, cur, p);
            }
            EdgeKind::Curve if e.fill0 != e.fill1 => {
                // Opens (or switches) each side at the current point.
                a.line(&mut lists, e.fill0, cur, cur);
                b.line(&mut lists, e.fill1, cur, cur);
                if e.fill0 != 0 {
                    a.quad(cur, [e.cx, e.cy], p, tol2);
                }
                if e.fill1 != 0 {
                    b.quad(cur, [e.cx, e.cy], p, tol2);
                }
            }
            // A move, or an edge with the same fill on both sides.
            _ => {
                a.flush_if_open(&mut lists);
                b.flush_if_open(&mut lists);
            }
        }
        cur = p;
    }
    a.flush_if_open(&mut lists);
    b.flush_if_open(&mut lists);
    lists.into_iter().skip(1).map(join).collect()
}

/// Grows a capacity as the original does before a write at `len`.
fn grow(cap: &mut u32, len: usize) {
    if *cap as usize <= len {
        *cap = if *cap == 0 { 4 } else { *cap * 2 };
    }
}

/// `0x10048990`: chains a style's polylines. Takes the first, swap-removes
/// it (the last takes its slot), then repeatedly scans the rest for one
/// starting where the chain ends, appends it without its first point and
/// swap-removes it (the slot is scanned again), until a pass adds nothing.
fn join(mut list: Vec<Vec<[f32; 2]>>) -> Vec<Polyline> {
    let mut out = Vec::new();
    while !list.is_empty() {
        let first = list.swap_remove(0);
        let mut pts = Vec::new();
        let mut cap = 0u32;
        for p in first {
            grow(&mut cap, pts.len());
            pts.push(p);
        }
        loop {
            let before = pts.len();
            let mut k = 0;
            while k < list.len() {
                let end = pts[pts.len() - 1];
                #[allow(clippy::float_cmp)]
                if list[k][0][0] == end[0] && list[k][0][1] == end[1] {
                    let next = list.swap_remove(k);
                    for &p in &next[1..] {
                        grow(&mut cap, pts.len());
                        pts.push(p);
                    }
                } else {
                    k += 1;
                }
            }
            if pts.len() == before || list.is_empty() {
                break;
            }
        }
        if !pts.is_empty() {
            out.push(Polyline {
                points: pts,
                flag: 0,
                extra: cap,
            });
        }
    }
    out
}

/// `0x100480b0`: drops each polyline's closing duplicate in place and sums
/// `y[i] * x[i-1] - x[i] * y[i-1]` in x87 double; `true` (the stroker's
/// `flip`) when the sum is positive.
pub fn winding(polys: &mut [Polyline]) -> bool {
    let mut sum = 0.0f64;
    for p in polys.iter_mut() {
        let n = p.points.len();
        #[allow(clippy::float_cmp)]
        if n > 0 && p.points[n - 1][0] == p.points[0][0] && p.points[n - 1][1] == p.points[0][1] {
            p.points.pop();
        }
        let n = p.points.len();
        let mut prev = n.wrapping_sub(1);
        for i in 0..n {
            let (x, y) = (f64::from(p.points[i][0]), f64::from(p.points[i][1]));
            let (px, py) = (f64::from(p.points[prev][0]), f64::from(p.points[prev][1]));
            // AT&T `fsubrp %st, %st(1)` is Intel `fsubp st(1), st`:
            // `y[i] * x[i-1] - x[i] * y[i-1]`.
            sum += y * px - x * py;
            prev = i;
        }
    }
    sum > 0.0
}

/// What the player passes `swf_drawable_buildFills_10027aa0` besides the
/// shape.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    /// Shape-to-screen matrix (argument 4).
    pub matrix: Matrix,
    /// Argument 5 (1.0 in box*).
    pub p5: f32,
    /// Arguments 6 and 7: the matrix scales; the larger is used.
    pub sx: f32,
    pub sy: f32,
    /// Player `+0x192c`, the flattening tolerance in pixels (0.25).
    pub tolerance: f32,
    /// Player `+0x193c`, the AA level (10); 8 or more builds the edge band.
    pub aa_level: i32,
    /// `DAT_100c8068`, the AA band width in pixels (1.35).
    pub aa_width: f32,
}

impl Params {
    /// The player defaults (`IggyPlayer_initDefaults_10001c80`) for a matrix.
    #[must_use]
    pub fn new(matrix: Matrix, sx: f32, sy: f32) -> Self {
        Self {
            matrix,
            p5: 1.0,
            sx,
            sy,
            tolerance: 0.25,
            aa_level: 10,
            aa_width: 1.35,
        }
    }
}

/// One fill style's mesh (a 0x40-byte record): the AA band segments,
/// mapped back to shape space, and the interior.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FillMesh {
    pub fringe: Vec<Segment>,
    pub interior: Vec<[f32; 2]>,
    pub indices: Vec<u16>,
}

/// Whether the one polyline is an axis-aligned rectangle (4 points, or 5
/// with the first repeated): `swf_drawable_buildFills_10027aa0` skips the
/// AA band of such bitmap fills.
#[allow(clippy::float_cmp)]
fn axis_rect(p: &[[f32; 2]]) -> bool {
    let n = p.len();
    if !(4..=5).contains(&n) || (n == 5 && p[0] != p[4]) {
        return false;
    }
    if p[0][0] == p[1][0] {
        p[2][0] == p[3][0] && p[1][1] == p[2][1] && p[3][1] == p[0][1]
    } else {
        p[0][1] == p[1][1] && p[2][1] == p[3][1] && p[1][0] == p[2][0] && p[3][0] == p[0][0]
    }
}

/// `swf_drawable_buildFills_10027aa0` for a shape (argument 10 = 0, one
/// record per fill style): flatten at `tolerance / (max(sx, sy) * p5)`,
/// then per style the AA band (level 8 and up) and the triangulation.
///
/// # Errors
/// [`NotPorted`] from the stroker or the triangulator.
pub fn tessellate(shape: &Shape, params: &Params) -> Result<Vec<FillMesh>, NotPorted> {
    let scale = if params.sx <= params.sy {
        params.sy
    } else {
        params.sx
    };
    let inv_scale = 1.0 / (scale * params.p5);
    let styles = shape.fill_types.len();
    let per_style = polygonalize(shape, styles, params.tolerance * inv_scale);
    let m = &params.matrix;
    let inv = stroke::inverse(m);
    let mut out = Vec::with_capacity(styles);
    for (s, mut polys) in per_style.into_iter().enumerate() {
        let mut mesh = FillMesh::default();
        if polys.is_empty() {
            out.push(mesh);
            continue;
        }
        let flip = winding(&mut polys);
        // The default branch (`DAT_100ccd30`, `DAT_100ccd38` clear): a
        // bitmap fill whose one polyline is an axis-aligned rectangle.
        let bitmap = (0x40..=0x43).contains(&shape.fill_types[s]);
        let skip = bitmap && polys.len() == 1 && axis_rect(&polys[0].points);
        if params.aa_level >= 8 && !skip {
            let mut segs = stroke::aa_mesh(m, params.p5, params.aa_width, &polys, flip)?;
            for seg in &mut segs {
                stroke::map_back(seg, m, &inv);
            }
            mesh.fringe = segs;
        }
        let (v, i) = crate::triangulate::triangulate(&polys, inv_scale)?;
        mesh.interior = v;
        mesh.indices = i;
        out.push(mesh);
    }
    Ok(out)
}

/// The vertex and index bytes `swf_drawable_makeVertexBuffer_10028c20`
/// hands `MakeVertexBufferEnd`: per fill record, the fringe segments then
/// the interior (AA 32, offset 0), each block's indices rebased on the
/// vertices before it.
#[must_use]
pub fn buffer(meshes: &[FillMesh]) -> (Vec<u8>, Vec<u8>) {
    let (mut bv, mut bi) = (Vec::new(), Vec::new());
    let mut append = |verts: &[StrokeVertex], idx: &[u16]| {
        #[allow(clippy::cast_possible_truncation)]
        let base = (bv.len() / 16) as u16;
        bv.extend(verts.iter().flat_map(StrokeVertex::to_bytes));
        bi.extend(idx.iter().flat_map(|i| i.wrapping_add(base).to_le_bytes()));
    };
    for m in meshes {
        for s in &m.fringe {
            append(&s.vertices, &s.indices);
        }
        let verts: Vec<StrokeVertex> = m
            .interior
            .iter()
            .map(|p| StrokeVertex {
                x: p[0],
                y: p[1],
                aa: 32,
                ..StrokeVertex::default()
            })
            .collect();
        append(&verts, &m.indices);
    }
    (bv, bi)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(kind: EdgeKind, x: f32, y: f32, fill0: u16, fill1: u16) -> Edge {
        Edge {
            kind,
            x,
            y,
            cx: 0.0,
            cy: 0.0,
            fill0,
            fill1,
        }
    }

    /// Shape 3's outer rectangle: one closed polyline, capacity 8.
    #[test]
    fn rectangle_one_polyline() {
        use EdgeKind::{Line, Move};
        let shape = Shape {
            edges: vec![
                e(Move, 206.15, 155.0, 0, 0),
                e(Line, 0.0, 155.0, 0, 1),
                e(Line, 0.0, 0.0, 0, 1),
                e(Line, 206.15, 0.0, 0, 1),
                e(Line, 206.15, 155.0, 0, 1),
            ],
            fill_types: vec![0],
        };
        let p = polygonalize(&shape, 1, 0.25);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].len(), 1);
        // Side 1 is reversed on flush.
        assert_eq!(
            p[0][0].points,
            vec![
                [206.15, 155.0],
                [206.15, 0.0],
                [0.0, 0.0],
                [0.0, 155.0],
                [206.15, 155.0]
            ]
        );
        assert_eq!(p[0][0].extra, 8);
    }

    #[test]
    fn winding_drops_closing_point_and_matches_capture() {
        // Shape 3's outline as the stroker got it: flip 0 in the capture.
        let mut p = vec![Polyline {
            points: vec![
                [206.15, 155.0],
                [206.15, 0.0],
                [0.0, 0.0],
                [0.0, 155.0],
                [206.15, 155.0],
            ],
            flag: 0,
            extra: 8,
        }];
        assert!(!winding(&mut p));
        assert_eq!(p[0].points.len(), 4);
        p[0].points.reverse();
        assert!(winding(&mut p));
    }

    #[test]
    fn join_chains_pieces() {
        let got = join(vec![
            vec![[0.0, 0.0], [1.0, 0.0]],
            vec![[2.0, 1.0], [0.0, 0.0]],
            vec![[1.0, 0.0], [2.0, 1.0]],
        ]);
        assert_eq!(got.len(), 1);
        assert_eq!(
            got[0].points,
            vec![[0.0, 0.0], [1.0, 0.0], [2.0, 1.0], [0.0, 0.0]]
        );
    }
}
