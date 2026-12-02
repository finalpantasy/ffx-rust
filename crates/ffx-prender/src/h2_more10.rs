//! h2-render-b continuation round, batch 4: the mesh instance's bounds
//! from its skeleton, and the box transform it uses (two exact copies:
//! `0x004f63d0` and `0x004ffe40`).

use ffx_bridge::x87;
use ffx_graphic::host::{Conv, Host};

use crate::descriptor::PHYRE_FREE;

/// `updateBoundsFromSkeleton`'s callees and constants.
const MALLOC_ALIGNED: u32 = 0x0042_fb80;
const JOINTS_FROM_IDENTITY: u32 = 0x004f_6f70;
const SET_MIN_AND_MAX: u32 = 0x0050_0bd0;
/// The bounds' starting minimum (`FLT_MAX`) and maximum (`-FLT_MAX`).
const START_MIN: u32 = 0x00b1_7504;
const START_MAX: u32 = 0x00b1_f2d0;

/// A float word through the FPU (`fld`/`fstp`: a signalling NaN comes
/// out quiet).
fn fpu(w: u32) -> u32 {
    x87::store(x87::load(w))
}

/// `fld a; fadd b; fstp`: the sum of two floats rounded to `f32`.
fn add(a: u32, b: u32) -> u32 {
    x87::store(x87::add(x87::load(a), x87::load(b)))
}

/// Three sums, lane by lane.
fn sum(a: [u32; 3], b: [u32; 3]) -> [u32; 3] {
    [add(a[0], b[0]), add(a[1], b[1]), add(a[2], b[2])]
}

/// `fld`/`fstp` of a float's three lanes.
fn fpu3(v: [u32; 3]) -> [u32; 3] {
    v.map(fpu)
}

/// `fstp dword` of `a * b` (`f32` bits).
fn prod(a: u32, b: u32) -> u32 {
    x87::store(x87::mul(x87::load(a), x87::load(b)))
}

/// The point `v` through the 4x4 matrix `m` as `0x004c9eb0` computes it:
/// each coordinate `(v0 * m[c] + v1 * m[4 + c]) + v2 * m[8 + c]` with
/// every product and partial sum stored as `f32` (the rotation, summed
/// from the last product backwards), then the translation `m[12 + c]`
/// added. Lanes quiet, as the box transform reads them back.
fn transform_point(m: &[u32; 16], v: [u32; 3]) -> [u32; 3] {
    let v = fpu3(v);
    std::array::from_fn(|c| {
        let rot = add(
            prod(v[2], m[8 + c]),
            add(prod(v[1], m[4 + c]), prod(v[0], m[c])),
        );
        fpu(add(m[12 + c], rot))
    })
}

/// `0x004f84f0`/`0x004f8580`'s lanes: `a` unless `b` wins (`b` for an
/// unordered pair); the maximum (`max`) or the minimum.
fn select3(a: [u32; 3], b: [u32; 3], max: bool) -> [u32; 3] {
    std::array::from_fn(|k| {
        let (x, y) = (x87::load(a[k]), x87::load(b[k]));
        let a_wins = if max { y < x } else { y > x };
        x87::store(if a_wins { x } else { y })
    })
}

/// The box `lo`..`hi` through the matrix `m` (`0x004f63d0`): the axes
/// `m.row(k) * hi[k]`, the corner `m * lo`, the seven other corners as
/// `f32`-rounded sums, and the minimum and maximum of the eight in the
/// original's pairing (the pairing decides which of two unordered
/// lanes survives). Returns `(minimum, maximum)`.
#[must_use]
pub fn box_extent(m: &[u32; 16], lo: [u32; 3], hi: [u32; 3]) -> ([u32; 3], [u32; 3]) {
    let hi = fpu3(hi);
    let axes: [[u32; 3]; 3] = std::array::from_fn(|k| {
        let s = x87::load(hi[k]);
        std::array::from_fn(|j| x87::store(x87::mul(x87::load(m[4 * k + j]), s)))
    });
    let p = transform_point(m, lo);
    let [c0, c1, c2] = axes;
    let q0 = sum(p, c0);
    let q1 = sum(p, c1);
    let q01 = sum(q0, c1);
    let q2 = sum(p, c2);
    let q02 = sum(q0, c2);
    let q12 = sum(q1, c2);
    let q012 = sum(q01, c2);
    let pick = |max: bool| {
        let r3 = select3(select3(q2, q02, max), select3(q12, q012, max), max);
        let r6 = select3(select3(p, q0, max), select3(q1, q01, max), max);
        fpu3(select3(r6, r3, max))
    };
    (pick(false), pick(true))
}

pub mod bridge {
    //! The originals over game memory.

    use super::box_extent;
    use super::{
        Conv, Host, JOINTS_FROM_IDENTITY, MALLOC_ALIGNED, PHYRE_FREE, SET_MIN_AND_MAX, START_MAX,
        START_MIN, fpu, x87,
    };
    use super::{DEPTH_ZERO_ONE, FROM_3X4, MATRIX_COPY, MULTIPLY, TO_WORLD_3X4};
    use crate::h2_more2::bridge::vec3_select;

    /// The bytes of `updateBoundsFromSkeleton`'s frame below its
    /// exception registration (`ebp - 0xac` up to `ebp - 0xc`).
    pub const BOUNDS_FRAME: u32 = 0xa0;

    /// `PMeshInstance::updateBoundsFromSkeleton(this)` (`0x004f96a0`,
    /// thiscall): with bounds (`+0x1c`) and a mesh (`[this]`) that has
    /// bones (`+8`) and bone boxes (`+0x14`), the joint matrices of the
    /// mesh's joints (`+0x18`) plus one into a `PhyreMalloc` block (from
    /// the identity, `0x004f6f70`, after the first 64 bytes), each bone's
    /// box (32 bytes: minimum, its joint index, maximum) transformed by
    /// its joint (`0x004f63d0`) and folded into the running minimum
    /// (from `FLT_MAX`) and maximum (from `-FLT_MAX`) by the vector
    /// min/max helpers, then `setMinAndMax`; the block freed. Returns 0,
    /// or 0xd when the allocation fails. Every float goes through the FPU.
    /// `frame` is the original's `ebp - 0xac`.
    #[allow(clippy::too_many_lines)]
    pub fn update_bounds_from_skeleton(h: &mut impl Host, this: u32, frame: u32) -> u32 {
        let local = |off: u32| frame + 0xac - off;
        h.write(local(0x10), this);
        let mesh: u32 = h.read(this);
        let bounds: u32 = h.read(this + 0x1c);
        let bones = h.read::<u32>(mesh + 8) & 0x7fff_ffff;
        let boxes: u32 = h.read(mesh + 0x14);
        h.write(local(0x34), bounds);
        h.write(local(0x18), boxes);
        if bounds == 0 || bones == 0 || boxes == 0 {
            return 0;
        }
        let joints = (h.read::<u32>(mesh + 0x18) & 0x7fff_ffff).wrapping_add(1);
        h.write(local(0x14), joints);
        h.write(local(0x1c), 0u32);
        let block = if joints == 0 {
            0
        } else {
            let p = h.call_sym(MALLOC_ALIGNED, Conv::Cdecl, &[joints << 6, 4]);
            h.write(local(0x1c), p);
            p
        };
        let owned = if block != 0 { joints } else { 0 };
        h.write(local(0x58), block);
        h.write(local(0x30), owned);
        h.write(local(0x5c), owned);
        let result = if block == 0 {
            0xd
        } else {
            let lo = fpu(h.read(h.rebase(START_MIN)));
            for off in [0x44, 0x40, 0x3c] {
                h.write(local(off), lo);
            }
            let matrices = block + 0x40;
            h.write(local(0x10), matrices);
            let hi = fpu(h.read(h.rebase(START_MAX)));
            for off in [0x2c, 0x28, 0x24] {
                h.write(local(off), hi);
            }
            h.call_sym(JOINTS_FROM_IDENTITY, Conv::Thiscall(this), &[matrices]);
            let mut b = boxes + 0x10;
            for _ in 0..bones {
                // the box's maximum, then its minimum, through the frame
                let max = [h.read(b), h.read(b + 4), h.read(b + 8)].map(fpu);
                h.write(local(0x18), max[0]);
                let joint: u32 = h.read(b - 4);
                let m = (joint << 6).wrapping_add(matrices);
                h.write(local(0x10), max[1]);
                h.write(local(0x14), max[2]);
                for (k, off) in [0x54, 0x50, 0x4c].into_iter().enumerate() {
                    h.write(local(off), fpu(max[k]));
                }
                let min = [h.read(b - 0x10), h.read(b - 0xc), h.read(b - 8)].map(fpu);
                h.write(local(0x18), min[0]);
                h.write(local(0x10), min[1]);
                h.write(local(0x14), min[2]);
                for (k, off) in [0x6c, 0x68, 0x64].into_iter().enumerate() {
                    h.write(local(off), fpu(min[k]));
                }
                transform_box(h, local(0x6c), local(0x54), local(0x7c), local(0x8c), m);
                let lo = vec3_select(h, local(0x9c), local(0x44), local(0x7c), false);
                for (k, off) in [0x44, 0x40, 0x3c].into_iter().enumerate() {
                    let w: u32 = h.read(lo + 4 * k as u32);
                    h.write(local(off), fpu(w));
                }
                let hi = vec3_select(h, local(0xac), local(0x2c), local(0x8c), true);
                for (k, off) in [0x2c, 0x28, 0x24].into_iter().enumerate() {
                    let w: u32 = h.read(hi + 4 * k as u32);
                    h.write(local(off), fpu(w));
                }
                b = b.wrapping_add(0x20);
            }
            h.call_sym(
                SET_MIN_AND_MAX,
                Conv::Thiscall(bounds),
                &[local(0x44), local(0x2c)],
            );
            0
        };
        if owned >> 31 == 0 && block != 0 {
            h.call_sym(PHYRE_FREE, Conv::Cdecl, &[block]);
        }
        result
    }

    /// `transformBox(lo, hi, out_lo, out_hi, m)` (`0x004f63d0`, and its
    /// copy `0x004ffe40`; cdecl): the box `lo`..`hi` through matrix `m`,
    /// `out_lo` = the minimum and `out_hi` = the maximum of the eight
    /// corners ([`box_extent`]). The original called `transformPoint3` and
    /// the vector minimum and maximum (fifteen calls) with its operands
    /// parked in its frame; here they are computed in registers: the
    /// frame is the original's own and nothing reads it after the
    /// return (the callees in between were the game's pure helpers, which
    /// a port's caller can not tell from these). The inputs are all read
    /// before either output is written, as in the original.
    pub fn transform_box(h: &mut impl Host, lo: u32, hi: u32, out_lo: u32, out_hi: u32, m: u32) {
        let mm: [u32; 16] = h.read(m);
        let (min, max) = box_extent(&mm, h.read(lo), h.read(hi));
        h.write(out_lo, min);
        h.write(out_hi, max);
    }

    /// The bytes of the scene key initialize's frame (`ebp - 0x94` up to
    /// `ebp`).
    pub const KEY_FRAME: u32 = 0x94;

    /// `PSceneWideParametersKey::initialize(this; camera, vector,
    /// viewport)` (`0x004fe940`, thiscall, ret 12): the projection
    /// (`camera + 0x30`, depth range moved to 0..1 by `0x00454260` with
    /// the camera's near and far `+0xb4`, `+0xb8`), the camera's 3x4
    /// matrix (`+0`, at `+0x80`), the view-projection (`+0x40`, the
    /// projection times the camera matrix made 4x4), the world matrix
    /// (`camera + 0xb0`'s 3x4, or the identity's) at `+0xb0`, near and
    /// far, the viewport's width and height as floats (unsigned words
    /// `+0x10`, `+0x14`), the vector's three words and its `+0xd0` with
    /// zeros between. Every float through the FPU. Returns `vector` (the
    /// original's last `eax`). `frame` is the original's `ebp - 0x94`.
    #[allow(clippy::too_many_lines)]
    pub fn scene_key_initialize(
        h: &mut impl Host,
        this: u32,
        camera: u32,
        vector: u32,
        viewport: u32,
        frame: u32,
    ) -> u32 {
        let local = |off: u32| frame + 0x94 - off;
        let width: u32 = h.read(viewport + 0x10);
        let height: u32 = h.read(viewport + 0x14);
        let world: u32 = h.read(camera + 0xb0);
        h.write(local(4), height);
        h.call_sym(MATRIX_COPY, Conv::Thiscall(this), &[camera + 0x30]);
        let near = fpu(h.read(camera + 0xb4));
        let far = fpu(h.read(camera + 0xb8));
        h.call_sym(DEPTH_ZERO_ONE, Conv::Cdecl, &[this, near, far]);
        let view = this + 0x80;
        for k in 0..12 {
            let w: u32 = h.read(camera + 4 * k);
            h.write(view + 4 * k, fpu(w));
        }
        let m4 = local(0x54);
        h.call_sym(FROM_3X4, Conv::Thiscall(m4), &[view]);
        let product = h.call_sym(MULTIPLY, Conv::Cdecl, &[local(0x94), this, m4]);
        h.call_sym(MATRIX_COPY, Conv::Thiscall(this + 0x40), &[product]);
        let w34 = local(0x84);
        if world != 0 {
            for k in 0..12 {
                let w: u32 = h.read(world + 4 * k);
                h.write(w34 + 4 * k, w);
            }
        } else {
            // the identity, as a 4x4 at ebp-0x54, made 3x4
            for k in 0..16u32 {
                let one = k % 5 == 0;
                h.write(m4 + 4 * k, if one { 1.0f32 } else { 0.0 });
            }
            h.call_sym(TO_WORLD_3X4, Conv::Thiscall(w34), &[m4]);
        }
        for k in 0..12 {
            let w: u32 = h.read(w34 + 4 * k);
            h.write(this + 0xb0 + 4 * k, fpu(w));
        }
        let near: u32 = h.read(camera + 0xb4);
        h.write(this + 0xe0, fpu(near));
        let far: u32 = h.read(camera + 0xb8);
        h.write(this + 0xe4, fpu(far));
        h.write(this + 0xe8, x87::store(f64::from(width)));
        h.write(this + 0xec, x87::store(f64::from(height)));
        let v: [u32; 3] = [h.read(vector), h.read(vector + 4), h.read(vector + 8)].map(fpu);
        for (k, w) in (0u32..).zip(v) {
            h.write(local(0x14 - 4 * k), w);
            h.write(this + 0xf0 + 4 * k, w);
        }
        h.write(this + 0xfc, 0.0f32);
        let w: u32 = h.read(vector + 0xd0);
        h.write(this + 0x100, fpu(w));
        for off in [0x104, 0x108, 0x10c] {
            h.write(this + off, 0.0f32);
        }
        vector
    }
}

/// The scene key's matrix callees.
const MATRIX_COPY: u32 = 0x0045_3340;
const DEPTH_ZERO_ONE: u32 = 0x0045_4260;
const FROM_3X4: u32 = 0x0045_1080;
const MULTIPLY: u32 = 0x004c_a360;
const TO_WORLD_3X4: u32 = 0x0045_1190;
