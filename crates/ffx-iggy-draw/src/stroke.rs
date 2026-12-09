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

use crate::{Matrix, Polyline, Segment};

/// Why the port cannot (yet) produce a stage's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotPorted(pub &'static str);

impl std::fmt::Display for NotPorted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for NotPorted {}

/// The AA mesh in screen space, as `gr_strokepath_build_10058bb0` returns
/// it (before [`map_back`]).
///
/// # Errors
/// The join/cap state machine (`0x100516d0`, `0x10054d20`, `0x10056130`)
/// is not ported yet: always [`NotPorted`].
pub fn aa_mesh(
    _m: &Matrix,
    _p5: f32,
    _tol: f32,
    _polys: &[Polyline],
    _flip: bool,
) -> Result<Vec<Segment>, NotPorted> {
    Err(NotPorted(
        "gr_strokepath join state machine (0x100516d0 via 0x10054ac0, 0x10056130)",
    ))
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
