//! `PMatrix4` (16 floats, four rows of four) helpers: copies, builders,
//! row products. All x87 at 53 bits: a copy through `fld`/`fstp` keeps
//! every value but quiets a signalling NaN; products round once per x87
//! operation and once more where the original stores.
//!
//! The order of reads and writes is the original's, so an output that
//! overlaps an input gives what the original gives.

/// `_CIsin`'s import thunk (argument and result in `ST0`).
pub const CI_SIN: u32 = 0x0094_98c8;
/// `_CIcos`'s import thunk.
pub const CI_COS: u32 = 0x0094_98c2;

pub mod bridge {
    //! The originals over game memory.

    use ffx_bridge::x87::{self, Reg};
    use ffx_graphic::host::Host;

    /// Whether `len` bytes at `a` and at `b` are the same bytes or none
    /// shared: then reading all of the input before writing equals the
    /// originals' word-by-word order. Otherwise the originals' order is
    /// kept (an output over a part of an input).
    #[inline]
    fn apart(a: u32, b: u32, len: u32) -> bool {
        a == b || disjoint(a, len, b, len)
    }

    /// Whether `alen` bytes at `a` and `blen` bytes at `b` share none.
    #[inline]
    fn disjoint(a: u32, alen: u32, b: u32, blen: u32) -> bool {
        a.wrapping_sub(b) >= blen && b.wrapping_sub(a) >= alen
    }

    /// `fld dword [src]` as an x87 value.
    #[inline]
    fn ld(h: &impl Host, src: u32) -> f64 {
        x87::load(h.read(src))
    }

    /// `fstp dword [dst]`.
    #[inline]
    fn st(h: &mut impl Host, dst: u32, x: f64) {
        h.write(dst, x87::store(x));
    }

    /// `fld dword [src]; fstp dword [dst]`.
    #[inline]
    fn cp(h: &mut impl Host, dst: u32, src: u32) {
        let x = ld(h, src);
        st(h, dst, x);
    }

    /// Reads three floats.
    fn ld3(h: &impl Host, src: u32) -> [f64; 3] {
        [ld(h, src), ld(h, src + 4), ld(h, src + 8)]
    }

    /// The `f32` bits of 1.0.
    const ONE: u32 = 0x3f80_0000;

    /// The identity's words.
    const IDENTITY: [u32; 16] = [ONE, 0, 0, 0, 0, ONE, 0, 0, 0, 0, ONE, 0, 0, 0, 0, ONE];

    /// Stores three floats.
    fn st3(h: &mut impl Host, dst: u32, v: [f64; 3]) {
        for (i, x) in v.into_iter().enumerate() {
            st(h, dst + 4 * i as u32, x);
        }
    }

    /// `0x00453340` / `0x004c9430(this, m)`: `this = m`; `this`. The first
    /// copies word by word, the second row by row (all four read first).
    pub fn copy(h: &mut impl Host, this: u32, m: u32, by_rows: bool) -> u32 {
        if apart(this, m, 64) {
            // one read, one write: the same bytes as either order
            let w: [u32; 16] = words(h, m);
            h.write(this, w.map(x87::quiet));
        } else if by_rows {
            for r in 0..4 {
                let row: [u32; 4] = std::array::from_fn(|i| h.read(m + 16 * r + 4 * i as u32));
                for (i, w) in row.into_iter().enumerate() {
                    st(h, this + 16 * r + 4 * i as u32, x87::load(w));
                }
            }
        } else {
            for i in 0..16 {
                cp(h, this + 4 * i, m + 4 * i);
            }
        }
        this
    }

    /// `0x00450d40(this, r0, r1, r2, r3)`: the rows from four vectors;
    /// `this`.
    pub fn from_rows(h: &mut impl Host, this: u32, rows: [u32; 4]) -> u32 {
        if rows.iter().all(|&src| disjoint(this, 64, src, 16)) {
            let mut out = [0u32; 16];
            if rows[1] == rows[0].wrapping_add(16)
                && rows[2] == rows[0].wrapping_add(32)
                && rows[3] == rows[0].wrapping_add(48)
            {
                out = words(h, rows[0]);
            } else {
                for (r, src) in rows.into_iter().enumerate() {
                    out[4 * r..4 * r + 4].copy_from_slice(&words::<4>(h, src));
                }
            }
            h.write(this, out.map(x87::quiet));
            return this;
        }
        for (r, src) in rows.into_iter().enumerate() {
            for i in 0..4 {
                cp(h, this + 16 * r as u32 + 4 * i, src + 4 * i);
            }
        }
        this
    }

    /// `0x00450de0(this, a, b, c, d)`: rows `(a, 0)`, `(b, 0)`, `(c, 0)`,
    /// `(d, 1)` from four 3-vectors (all read first); `this`.
    pub fn from_axes(h: &mut impl Host, this: u32, axes: [u32; 4]) -> u32 {
        let d: [u32; 3] = words(h, axes[3]);
        let c: [u32; 3] = words(h, axes[2]);
        let b: [u32; 3] = words(h, axes[1]);
        let a: [u32; 3] = words(h, axes[0]);
        let mut out = [0u32; 16];
        for (r, v) in [a, b, c, d].into_iter().enumerate() {
            out[4 * r..4 * r + 3].copy_from_slice(&v.map(x87::quiet));
        }
        out[15] = ONE;
        h.write(this, out);
        this
    }

    /// `PMatrix4_FromMatrix3x4` `0x00451080(this, m)`: from the 3x4 `m`
    /// (12 floats): rows `(m3, m7, m11, 0)`, `(m0, m1, m2, 0)`,
    /// `(m4, m5, m6, 0)`, `(m8, m9, m10, 1)`; `this`.
    pub fn from_3x4(h: &mut impl Host, this: u32, m: u32) -> u32 {
        if disjoint(this, 64, m, 48) {
            let a: [u32; 12] = words(h, m);
            let q = a.map(x87::quiet);
            h.write(
                this,
                [
                    q[3], q[7], q[11], 0, //
                    q[0], q[1], q[2], 0, //
                    q[4], q[5], q[6], 0, //
                    q[8], q[9], q[10], ONE,
                ],
            );
            return this;
        }
        let t = [ld(h, m + 0xc), ld(h, m + 0x1c), ld(h, m + 0x2c)];
        st3(h, this, t);
        st(h, this + 0xc, 0.0);
        for (r, src) in [(1u32, m), (2, m + 0x10), (3, m + 0x20)] {
            let v = ld3(h, src);
            st3(h, this + 16 * r, v);
            st(h, this + 16 * r + 0xc, if r == 3 { 1.0 } else { 0.0 });
        }
        this
    }

    /// `PMatrix4_toWorldMatrix3x4` `0x00451190(dst, m)`: the 3x4 of rows
    /// 1-3 of `m`, with row 0's first three in the last column; `dst`.
    pub fn to_world_3x4(h: &mut impl Host, dst: u32, m: u32) -> u32 {
        if disjoint(dst, 48, m, 64) {
            let w: [u32; 16] = words(h, m);
            let q = w.map(x87::quiet);
            h.write(
                dst,
                [
                    q[4], q[5], q[6], q[0], //
                    q[8], q[9], q[10], q[1], //
                    q[12], q[13], q[14], q[2],
                ],
            );
            return dst;
        }
        let row0: [u32; 4] = std::array::from_fn(|i| h.read(m + 4 * i as u32));
        for r in 0..3 {
            let row: [u32; 4] = std::array::from_fn(|i| h.read(m + 16 * (r + 1) + 4 * i as u32));
            for (i, w) in row.into_iter().enumerate() {
                st(h, dst + 16 * r + 4 * i as u32, x87::load(w));
            }
        }
        for (r, w) in row0.into_iter().take(3).enumerate() {
            st(h, dst + 16 * r as u32 + 0xc, x87::load(w));
        }
        dst
    }

    /// `PMatrix4_Identity` `0x00451bb0(out)`: the identity; `out`.
    pub fn identity(h: &mut impl Host, out: u32) -> u32 {
        h.write(out, IDENTITY);
        out
    }

    /// `0x00451fe0(dst)`: `dst` as the 3x4 of the identity
    /// ([`to_world_3x4`]) when set. `al = 1`.
    pub fn world_identity(h: &mut impl Host, scratch: u32, dst: u32) -> u8 {
        if dst != 0 {
            world_identity_into(h, scratch, dst);
        }
        1
    }

    /// `0x004530a0(this)`: a camera-like object's defaults (`this` as the
    /// identity's 3x4, then the words `+0x30 .. +0x148`, five constants
    /// from `0x00b10f38 .. 0x00b10f54`); `this`. `scratch`: 16 words for
    /// the identity.
    pub fn init_4530a0(h: &mut impl Host, scratch: u32, this: u32) -> u32 {
        world_identity_into(h, scratch, this);
        let c38 = constant(h, 0x00b1_0f38);
        let c3c = constant(h, 0x00b1_0f3c);
        let c40 = constant(h, 0x00b1_0f40);
        let c44 = constant(h, 0x00b1_0f44);
        let c48 = constant(h, 0x00b1_0f48);
        let c4c = constant(h, 0x00b1_0f4c);
        let c50 = constant(h, 0x00b1_0f50);
        let c54 = constant(h, 0x00b1_0f54);
        // three 4x4 identities at +0x30, +0x70, +0xb0 ... as the original
        // stores them: ones at the listed offsets, zeros at the rest
        let ones = [0x30, 0x44, 0x58, 0x6c, 0x70, 0x84, 0x98, 0xac];
        for off in (0x30..=0xac).step_by(4) {
            st(h, this + off, if ones.contains(&off) { 1.0 } else { 0.0 });
        }
        st(h, this + 0xb4, c38);
        h.write(this + 0xb0, 0u32);
        st(h, this + 0xb8, c4c);
        st(h, this + 0xbc, 0.0);
        h.write(this + 0xcc, 0u32);
        st(h, this + 0xc0, 0.0);
        st(h, this + 0xc4, 0.0);
        st(h, this + 0xd0, c48);
        st(h, this + 0xd4, c44);
        st(h, this + 0xd8, c40);
        st(h, this + 0xe0, c50);
        st(h, this + 0xe4, c54);
        st(h, this + 0xe8, 1.0);
        st(h, this + 0xec, 0.0);
        for off in [0xf0, 0xf4, 0xf8] {
            st(h, this + off, c3c);
        }
        st(h, this + 0x100, 1.0);
        st(h, this + 0x104, 1.0);
        st(h, this + 0x108, 0.0);
        st(h, this + 0x10c, 0.0);
        for off in [0x110, 0x114, 0x118] {
            st(h, this + off, c4c);
        }
        for off in [0x11c, 0x120, 0x124, 0x128] {
            st(h, this + off, 1.0);
        }
        for off in (0x12c..=0x148).step_by(4) {
            st(h, this + off, 0.0);
        }
        this
    }

    /// `fld dword [sym]` of an image constant.
    fn constant(h: &mut impl Host, sym: u32) -> f64 {
        let a = h.rebase(sym);
        ld(h, a)
    }

    /// The identity in `scratch`, then [`to_world_3x4`] into `dst`.
    fn world_identity_into(h: &mut impl Host, scratch: u32, dst: u32) {
        // the original's frame stores (only their bytes matter)
        h.write(scratch, IDENTITY);
        to_world_3x4(h, dst, scratch);
    }

    /// `0x004c9360(this, m)`: `m`'s affine part (rows' fourth words
    /// `0, 0, 0, 1`); `this`.
    pub fn affine(h: &mut impl Host, this: u32, m: u32) -> u32 {
        if apart(this, m, 64) {
            let w: [u32; 16] = words(h, m);
            let mut out = [0u32; 16];
            for r in 0..4 {
                let v = [w[4 * r], w[4 * r + 1], w[4 * r + 2]];
                out[4 * r..4 * r + 3].copy_from_slice(&v.map(x87::quiet));
            }
            out[15] = ONE;
            h.write(this, out);
            return this;
        }
        for r in 0..4 {
            let v = ld3(h, m + 16 * r);
            st3(h, this + 16 * r, v);
            st(h, this + 16 * r + 0xc, if r == 3 { 1.0 } else { 0.0 });
        }
        this
    }

    /// The row vector `v` times `m`, component `c` (`0x004c9c20`'s sums;
    /// `point`: `v.w = 1` and the last term added, `0x004c9cb0`).
    fn row_times(m: &[f32; 16], v: &[f32; 4], c: usize, point: bool) -> f64 {
        let e = |i: usize| m[4 * i + c];
        let (first, second) = if c == 0 {
            // fld m4; fmul v1; fld v0; fmul m0
            (Reg::load(e(1)).mul_m32(v[1]), Reg::load(v[0]).mul_m32(e(0)))
        } else {
            // fld m[c]; fmul v0; fld m[4 + c]; fmul v1
            (Reg::load(e(0)).mul_m32(v[0]), Reg::load(e(1)).mul_m32(v[1]))
        };
        let mut s = first + second;
        s = s + Reg::load(e(2)).mul_m32(v[2]);
        s = if point {
            s.add_m32(e(3))
        } else {
            s + Reg::load(e(3)).mul_m32(v[3])
        };
        s.value()
    }

    /// Reads 16 floats.
    #[inline]
    fn read16(h: &impl Host, m: u32) -> [f32; 16] {
        h.read(m)
    }

    /// `PMatrix4_RowTimes` `0x004c9c20(m, out, v)`: `out = v m` (4-vector);
    /// `out`.
    pub fn row_times_vector(h: &mut impl Host, m: u32, out: u32, v: u32) -> u32 {
        if disjoint(out, 16, m, 64) && disjoint(out, 16, v, 16) {
            let mm = read16(h, m);
            let vv: [f32; 4] = h.read(v);
            let r: [u32; 4] = std::array::from_fn(|c| x87::store(row_times(&mm, &vv, c, false)));
            h.write(out, r);
            return out;
        }
        for c in 0..4 {
            let mm = read16(h, m);
            let vv: [f32; 4] = h.read(v);
            let x = row_times(&mm, &vv, c, false);
            st(h, out + 4 * c as u32, x);
        }
        out
    }

    /// `PMatrix4_TransformPoint` `0x004c9cb0(m, out, p)`: `out = (p, 1) m`;
    /// `out`.
    pub fn transform_point(h: &mut impl Host, m: u32, out: u32, p: u32) -> u32 {
        if disjoint(out, 16, m, 64) && disjoint(out, 16, p, 12) {
            let mm = read16(h, m);
            let [x, y, z]: [f32; 3] = h.read(p);
            let pp = [x, y, z, 0.0];
            let r: [u32; 4] = std::array::from_fn(|c| x87::store(row_times(&mm, &pp, c, true)));
            h.write(out, r);
            return out;
        }
        for c in 0..4 {
            let mm = read16(h, m);
            let [x, y, z]: [f32; 3] = h.read(p);
            let pp: [f32; 4] = [x, y, z, 0.0];
            let x = row_times(&mm, &pp, c, true);
            st(h, out + 4 * c as u32, x);
        }
        out
    }

    /// `0x004c9bc0(m, out, b)`: `out = b m` row by row (each row of `b`
    /// times `m` into the frame, `scratch` 16 words, then copied); `out`.
    pub fn times_rows(h: &mut impl Host, scratch: u32, m: u32, out: u32, b: u32) -> u32 {
        for r in (0..4).rev() {
            row_times_vector(h, m, scratch + 16 * r, b + 16 * r);
        }
        from_rows(h, out, [scratch, scratch + 16, scratch + 32, scratch + 48])
    }
    /// `fstp dword` of `a * b` (`f32` bits).
    fn prod(a: u32, b: u32) -> u32 {
        x87::store(x87::mul(x87::load(a), x87::load(b)))
    }

    /// `fstp dword` of `a + b` (`f32` bits).
    fn sum(a: u32, b: u32) -> u32 {
        x87::store(x87::add(x87::load(a), x87::load(b)))
    }

    /// `n` words.
    #[inline]
    fn words<const N: usize>(h: &impl Host, at: u32) -> [u32; N] {
        h.read(at)
    }

    /// `0x004ca140`'s sums: `v` (3 floats) times the 3x4 `m`'s rotation,
    /// each product and partial sum stored as `f32`.
    fn rotate(m: &[u32], v: [u32; 3]) -> [u32; 3] {
        std::array::from_fn(|c| {
            let p0 = prod(v[0], m[c]);
            let p1 = prod(v[1], m[4 + c]);
            let p2 = prod(v[2], m[8 + c]);
            sum(p2, sum(p1, p0))
        })
    }

    /// The point `v` times the 4x4 `m` (`0x004c9eb0`'s sums: the rotation
    /// as [`rotate`], then the translation added and stored).
    fn transform(m: &[u32; 16], v: [u32; 3]) -> [u32; 3] {
        let r = rotate(m, v);
        std::array::from_fn(|c| sum(m[12 + c], r[c]))
    }

    /// Stores a 3-vector as the originals do: `y` (`fstp`), `x` (a word
    /// copy), `z` (`fstp`).
    fn put3(h: &mut impl Host, out: u32, v: [u32; 3]) {
        h.write(out, [v[0], x87::quiet(v[1]), x87::quiet(v[2])]);
    }

    /// The `fld`/`fstp` copy of three floats.
    fn quiet3(h: &impl Host, at: u32) -> [u32; 3] {
        words::<3>(h, at).map(x87::quiet)
    }

    /// `0x004c9eb0(m, out, p)`: `out = (p, 1) m`, three components;
    /// `out`.
    pub fn transform3(h: &mut impl Host, m: u32, out: u32, p: u32) -> u32 {
        let mm: [u32; 16] = words(h, m);
        let v = quiet3(h, p);
        let r = transform(&mm, v);
        put3(h, out, r);
        out
    }

    /// `0x004ca140(m, out, v)`: `out = v` times `m`'s rotation; `out`.
    pub fn rotate3(h: &mut impl Host, m: u32, out: u32, v: u32) -> u32 {
        let mm: [u32; 12] = words(h, m);
        let v = quiet3(h, v);
        let r = rotate(&mm, v);
        put3(h, out, r);
        out
    }

    /// `PMatrix4_MulThis` `0x004c9da0(a, out, b)`: `out = b a` for affine
    /// matrices (rows 0-2 of `b` through [`rotate3`], row 3 through
    /// [`transform3`], then `PMatrix4_FromAxes`); `out`.
    pub fn mul_affine(h: &mut impl Host, a: u32, out: u32, b: u32) -> u32 {
        // rows 0 to 2 and the first three words of row 3, one read
        let bw: [u32; 15] = words(h, b);
        let row = |r: usize| [bw[4 * r], bw[4 * r + 1], bw[4 * r + 2]].map(x87::quiet);
        let (r3, r2, r1, r0) = (row(3), row(2), row(1), row(0));
        let am: [u32; 16] = words(h, a);
        let d = transform(&am, r3);
        let c = rotate(&am, r2);
        let bb = rotate(&am, r1);
        let aa = rotate(&am, r0);
        let mut o = [0u32; 16];
        for (r, v) in [aa, bb, c, d].into_iter().enumerate() {
            o[4 * r..4 * r + 3].copy_from_slice(&v.map(x87::quiet));
        }
        o[15] = ONE;
        h.write(out, o);
        out
    }

    /// `PMatrix4_Multiply` `0x004ca360(out, a, b)`: `out = b a`: rows 0-2
    /// `b[r][0] a0 + b[r][1] a1 + b[r][2] a2` (four columns, one rounding
    /// each), row 3 `(b3.xyz, 1) a` (`PMatrix4_TransformPoint`); `out`.
    pub fn multiply(h: &mut impl Host, out: u32, a: u32, b: u32) -> u32 {
        let am = read16(h, a);
        let bm = read16(h, b);
        let e = |i: usize| Reg::load(am[i]);
        let mut rows = [0u32; 16];
        for r in 0..3 {
            for c in 0..4 {
                let s = (Reg::load(bm[4 * r]) * e(c) + Reg::load(bm[4 * r + 1]) * e(4 + c))
                    + Reg::load(bm[4 * r + 2]) * e(8 + c);
                rows[4 * r + c] = x87::store(s.value());
            }
        }
        let p = [bm[12], bm[13], bm[14], 0.0];
        for c in 0..4 {
            rows[12 + c] = x87::store(row_times(&am, &p, c, true));
        }
        h.write(out, rows.map(x87::quiet));
        out
    }

    /// `0x004cd1f0(out, angle)`: the rotation about z, rows `(c, s, 0, 0)`,
    /// `(-s, c, 0, 0)`, then the identity's (`_CIsin`, `_CIcos`, each
    /// stored as `f32`); `out`.
    pub fn rotation_z(h: &mut impl Host, out: u32, angle: u32) -> u32 {
        let x = x87::load(angle);
        let s = h.call_intrinsic(h.rebase(super::CI_SIN), x);
        let c = h.call_intrinsic(h.rebase(super::CI_COS), x);
        let (s, c) = (x87::load(s.to_bits()), x87::load(c.to_bits()));
        let rows = [
            [c, s, 0.0, 0.0],
            [-s, c, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let mut o = [0u32; 16];
        for (r, row) in rows.into_iter().enumerate() {
            for (i, x) in row.into_iter().enumerate() {
                o[4 * r + i] = x87::store(x);
            }
        }
        h.write(out, o);
        out
    }

    /// `0x004cd270(out, v)`: the scale `diag(v.x, v.y, v.z, 1)`; `out`.
    pub fn scale(h: &mut impl Host, out: u32, v: u32) -> u32 {
        let [x, y, z]: [u32; 3] = words(h, v);
        let mut o = [0u32; 16];
        o[0] = x87::quiet(x);
        o[5] = x87::quiet(y);
        o[10] = x87::quiet(z);
        o[15] = ONE;
        h.write(out, o);
        out
    }
}

/// The helpers as they were before they read and wrote whole matrices at a
/// time, for [`tests`] to compare against.
#[cfg(test)]
#[allow(dead_code, clippy::pedantic)]
#[path = "matrix_ref.rs"]
mod reference;

#[cfg(test)]
mod tests {
    use super::{bridge, reference};
    use ffx_bridge::{Mem, VecMem};
    use ffx_graphic::host::{Conv, Host};

    const BASE: u32 = 0x1_0000;
    const LEN: usize = 0x400;

    /// Test memory with no original code behind it.
    struct Th(VecMem);

    impl Mem for Th {
        fn read_bytes(&self, addr: u32, out: &mut [u8]) {
            self.0.read_bytes(addr, out);
        }
        fn write_bytes(&mut self, addr: u32, data: &[u8]) {
            self.0.write_bytes(addr, data);
        }
        fn image_base(&self) -> u32 {
            self.0.image_base()
        }
    }

    impl Host for Th {
        fn call(&mut self, _: u32, _: Conv, _: &[u32]) -> u32 {
            0
        }
        fn scratch(&mut self) -> u32 {
            0
        }
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        #[allow(clippy::cast_possible_truncation)]
        fn word(&mut self) -> u32 {
            let r = self.next();
            let b = (r >> 8) as u32;
            match r % 9 {
                0 => b,
                // signalling and quiet NaNs, both signs
                1 => 0x7f80_0000 | (b & 0x807f_ffff) | 1,
                2 => 0x7fc0_0000 | (b & 0x803f_ffff),
                // denormals, zeros
                3 => b & 0x807f_ffff,
                // infinities, the largest numbers
                4 => [0x7f80_0000, 0xff80_0000, 0x7f7f_ffff, 0x8000_0000][(b & 3) as usize],
                // ordinary values, mixed magnitudes
                5 => (1.0f32 + (b % 1000) as f32 / 7.0).to_bits(),
                6 => (-(f64::from(b % 20_000) / 3.0) as f32).to_bits(),
                7 => 0x3f80_0000 | (b & 0x007f_ffff),
                _ => 0x3380_0000 | (b & 0x00ff_ffff),
            }
        }
        #[allow(clippy::cast_possible_truncation)]
        fn below(&mut self, n: u64) -> u32 {
            (self.next() % n) as u32
        }
    }

    /// Runs `new` and `old` on the same random memory with the same
    /// argument addresses (apart, equal, or overlapping); the results and
    /// every byte of memory must agree.
    fn run<R: PartialEq + std::fmt::Debug>(
        name: &str,
        seed: u64,
        new: impl Fn(&mut Th, [u32; 4]) -> R,
        old: impl Fn(&mut Th, [u32; 4]) -> R,
    ) {
        let mut rng = Rng(seed);
        for i in 0..30_000 {
            let mut mem = VecMem::new(BASE, LEN);
            for w in mem.bytes.chunks_exact_mut(4) {
                w.copy_from_slice(&rng.word().to_le_bytes());
            }
            let mut a = [0u32; 4];
            let kind = rng.below(4);
            for (k, slot) in a.iter_mut().enumerate() {
                *slot = BASE
                    + match kind {
                        // apart
                        0 | 1 => 0x40 * k as u32 * 2,
                        // over each other, on the word grid
                        2 => 4 * rng.below(40),
                        // sometimes the very same address
                        _ => [0, 4, 8, 16, 0x30, 0x40][rng.below(6) as usize],
                    };
            }
            let (mut x, mut y) = (Th(mem.clone()), Th(mem));
            let (rx, ry) = (new(&mut x, a), old(&mut y, a));
            assert_eq!(rx, ry, "{name} {i} result at {a:x?}");
            assert!(x.0.bytes == y.0.bytes, "{name} {i} memory at {a:x?}");
        }
    }

    macro_rules! pair {
        ($name:ident, $seed:expr, |$a:ident| ($($arg:expr),*)) => {
            run(
                stringify!($name),
                $seed,
                |m, $a| bridge::$name(m, $($arg),*),
                |m, $a| reference::bridge::$name(m, $($arg),*),
            )
        };
    }

    #[test]
    fn whole_matrix_reads_and_writes_equal_the_word_by_word_ones() {
        pair!(copy, 1, |a| (a[0], a[1], false));
        run(
            "copy rows",
            2,
            |m, a| bridge::copy(m, a[0], a[1], true),
            |m, a| reference::bridge::copy(m, a[0], a[1], true),
        );
        pair!(from_rows, 3, |a| (a[0], [a[1], a[2], a[3], a[1] + 16]));
        run(
            "from_rows contiguous",
            4,
            |m, a| bridge::from_rows(m, a[0], [a[1], a[1] + 16, a[1] + 32, a[1] + 48]),
            |m, a| reference::bridge::from_rows(m, a[0], [a[1], a[1] + 16, a[1] + 32, a[1] + 48]),
        );
        pair!(from_axes, 5, |a| (a[0], [a[1], a[2], a[3], a[1] + 12]));
        pair!(from_3x4, 6, |a| (a[0], a[1]));
        pair!(to_world_3x4, 7, |a| (a[0], a[1]));
        pair!(identity, 8, |a| (a[0]));
        pair!(world_identity, 9, |a| (a[0], a[1]));
        pair!(affine, 10, |a| (a[0], a[1]));
        pair!(row_times_vector, 11, |a| (a[0], a[1], a[2]));
        pair!(transform_point, 12, |a| (a[0], a[1], a[2]));
        pair!(times_rows, 13, |a| (a[0], a[1], a[2], a[3]));
        pair!(transform3, 14, |a| (a[0], a[1], a[2]));
        pair!(rotate3, 15, |a| (a[0], a[1], a[2]));
        pair!(mul_affine, 16, |a| (a[0], a[1], a[2]));
        pair!(multiply, 17, |a| (a[0], a[1], a[2]));
        pair!(scale, 18, |a| (a[0], a[1]));
    }
}
