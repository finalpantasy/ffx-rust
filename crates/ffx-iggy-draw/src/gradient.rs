//! Fill-style to render-state setup of `iggy_setup_fill_style`
//! (`FUN_10093070`, swf_draw_filltype.c) for solid and gradient fills:
//! the colour words, the wrap/kind bytes, the texgen planes and the focal
//! constants of the 0x80-byte GDraw render state (`docs/formats/iggy-draw.md`,
//! "Draw stream"). Ported from the Ghidra decompile of `0x10093070`,
//! `0x100926e0`, `0x1007e1c0`; NOT yet compared against the DLL (the compare
//! stage needs the i686 build): treat every value as unverified.
//!
//! The ramp texture (`0x10045ad0`, the 64x1 texture) and bitmap fills
//! (`0x100929d0`, `0x10045c20`) are not ported here.

use crate::Matrix;

/// Fill record type bytes (`*record`).
pub const SOLID: u8 = 0;
pub const LINEAR: u8 = 0x10;
pub const RADIAL: u8 = 0x12;
pub const FOCAL: u8 = 0x13;

/// The render-state words this stage writes (offsets in bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FillState {
    /// `+0x08` texgen on.
    pub texgen: u8,
    /// `+0x09` pixel shader kind (0 solid, 1 linear/bitmap, 3 radial, 4 focal).
    pub kind: u8,
    /// `+0x0a` sampler wrap.
    pub wrap: u8,
    /// `+0x0c` blend (1 when the colour is not opaque or a gradient).
    pub blend: u8,
    /// `+0x30..+0x3c` colour.
    pub color: [f32; 4],
    /// `+0x50..+0x6c` two texgen planes of four.
    pub texgen_planes: [f32; 8],
    /// `+0x70..+0x7c` focal constants (kind 4 only).
    pub focal: [f32; 4],
}

/// A solid fill: RGBA bytes (and the morph end colour when `ratio > 0`),
/// as `iggy_setup_fill_style` case 0 (`0x1007e1c0`: `byte * 0.003921569`).
#[must_use]
pub fn solid(rgba: [u8; 4], end: [u8; 4], ratio: f32) -> FillState {
    const K: f32 = 0.003_921_569;
    let morph = ratio > 0.0;
    let mut c = [0.0f32; 4];
    for i in 0..4 {
        c[i] = f32::from(rgba[i]) * K;
    }
    let translucent = rgba[3] != 0xff || (morph && end[3] != 0xff);
    if translucent && morph {
        for i in 0..4 {
            let d = (i32::from(end[i]) - i32::from(rgba[i])) as f32;
            c[i] = (d * ratio + f32::from(rgba[i])) * K;
        }
    }
    FillState {
        blend: u8::from(translucent),
        color: c,
        ..FillState::default()
    }
}

/// Sign flip by `xorps` (LLVM would fold `-(x * y)` into `x * -y`, which changes the NaN sign).
fn neg(x: f32) -> f32 {
    std::hint::black_box(f32::from_bits(std::hint::black_box(x).to_bits() ^ 0x8000_0000))
}

/// The inverse gradient matrix as `0x100926e0` forms it from the start
/// matrix (and the morph end matrix blended by `ratio` in `f32`).
fn inverse(start: &Matrix, end: &Matrix, ratio: f32) -> (f32, f32, f32, f32, f32, f32) {
    let (a, b, c, d, tx, ty) = if ratio > 0.0 {
        let l = |s: f32, e: f32| (e - s) * ratio + s;
        (
            l(start.a, end.a),
            l(start.b, end.b),
            l(start.c, end.c),
            l(start.d, end.d),
            l(start.tx, end.tx),
            l(start.ty, end.ty),
        )
    } else {
        (start.a, start.b, start.c, start.d, start.tx, start.ty)
    };
    // `a b c d` here are the record's floats 0..3 (decompile order: [0],[1],[2],[3]).
    let det = 1.0 / (d * a - c * b);
    let ia = det * d;
    let ib = neg(det * b);
    let ic = neg(det * c);
    let id = det * a;
    let jx = neg(ia * tx) - ib * ty;
    let jy = neg(ic * tx) - id * ty;
    (ia, ib, ic, id, jx, jy)
}

/// A linear (`0x10`), radial (`0x12`) or focal (`0x13`) gradient: kind, wrap
/// and texgen from the gradient matrix. `wrap` is the gradient record's
/// first byte (0 pad, 1 reflect, 2 repeat; the state byte is 0, 2, 1),
/// `focal` its float at `+4` (focal only).
#[must_use]
pub fn gradient(
    ty: u8,
    start: &Matrix,
    end: &Matrix,
    ratio: f32,
    wrap: u8,
    focal: f32,
) -> FillState {
    let (ia, ib, ic, id, jx, jy) = inverse(start, end, ratio);
    let mut s = FillState {
        texgen: 1,
        blend: 1,
        wrap: match wrap {
            1 => 2,
            2 => 1,
            _ => 0,
        },
        color: [1.0; 4],
        ..FillState::default()
    };
    let p = &mut s.texgen_planes;
    if ty == LINEAR {
        p[0] = ia * 3.051_757_8e-5;
        p[1] = ib * 3.051_757_8e-5;
        p[3] = jx * 3.051_757_8e-5 + 0.5;
    } else {
        const K: f32 = 6.103_515_6e-5;
        p[0] = ia * K;
        p[1] = ib * K;
        p[3] = jx * K;
        p[4] = ic * K;
        p[5] = id * K;
        p[7] = jy * K;
    }
    s.kind = match ty {
        LINEAR => 1,
        RADIAL => 3,
        _ => 4,
    };
    if ty == FOCAL {
        let f = focal * -0.999;
        let w = 1.0 / (1.0 - f * f);
        s.focal = [f, f * w, w, 0.0];
    }
    s
}

/// The colour-transform multiply the tail of the function applies to a
/// state's colour (`param_5`: mul at `+4..+0x10`): channels clamp at 0, alpha
/// at `[0, 1]`.
#[must_use]
pub fn apply_cxform_mul(c: [f32; 4], mul: [f32; 4]) -> [f32; 4] {
    let mut o = [0.0; 4];
    for i in 0..3 {
        let v = mul[i] * c[i];
        o[i] = if v < 0.0 { 0.0 } else { v };
    }
    let a = mul[3] * c[3];
    o[3] = if a > 1.0 {
        1.0
    } else if a >= 0.0 {
        a
    } else {
        0.0
    };
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    const I: Matrix = Matrix { a: 1.0, b: 0.0, c: 0.0, d: 1.0, tx: 0.0, ty: 0.0 };

    #[test]
    fn identity_linear() {
        let s = gradient(LINEAR, &I, &I, 0.0, 0, 0.0);
        assert_eq!(s.kind, 1);
        assert_eq!(s.texgen_planes[0], 3.051_757_8e-5);
        assert_eq!(s.texgen_planes[3], 0.5);
        assert_eq!(s.texgen_planes[5], 0.0);
    }

    #[test]
    fn scaled_radial() {
        // Gradient square 32768 wide centred at 0: u = x / 32768 * 2^-14 * ...
        let m = Matrix { a: 2.0, b: 0.0, c: 0.0, d: 2.0, tx: 4.0, ty: 6.0 };
        let s = gradient(RADIAL, &m, &m, 0.0, 2, 0.0);
        assert_eq!((s.kind, s.wrap), (3, 1));
        assert_eq!(s.texgen_planes[0], 0.5 * 6.103_515_6e-5);
        assert_eq!(s.texgen_planes[3], -2.0 * 6.103_515_6e-5);
        assert_eq!(s.texgen_planes[7], -3.0 * 6.103_515_6e-5);
    }

    #[test]
    fn solid_opaque_and_translucent() {
        assert_eq!(solid([255, 0, 0, 255], [0; 4], 0.0).blend, 0);
        let s = solid([255, 128, 0, 128], [0; 4], 0.0);
        assert_eq!(s.blend, 1);
        assert_eq!(s.color[0], 255.0 * 0.003_921_569);
    }
}
