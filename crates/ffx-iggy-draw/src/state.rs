//! The per-draw render state of Iggy's shape draws (`iggy_w32.dll` 1.2.37):
//! everything in the `GDrawRenderState` block except the stencil bytes' own
//! bookkeeping ([`crate::mask`]) and the filter fields.
//!
//! Built by `swf_stateFromLevel` (`0x1007e100`) and `iggy_setup_fill_style`
//! (`0x10093070`, `swf_draw_filltype.c`), which calls the colour setters
//! `0x1007e190` and `0x1007e1c0`, the gradient matrix `0x100926e0` and the
//! bitmap matrix `0x100929d0`. Layout and GDraw's reading of it:
//! `docs/formats/iggy-draw.md`, "Draw stream".
//!
//! Texture handles and bitmap sizes come from the texture cache
//! (`0x1003d190`, `0x10045ad0`, `0x10045c20`), which sits on the GDraw side
//! and is not ported: they are inputs here ([`Lookup`]).

/// Bytes of the state this module fills (the header and texgen block; the
/// focal constants at `+0x70` are the last four words).
pub const LEN: usize = 0x80;

/// `1 / 255` as the DLL's constant `0x003921569` (`0x3b808081`).
const INV255: f32 = f32::from_bits(0x3b80_8081);
/// `2^-15` and `2^-14`, the gradient ramp scale (`0x100926e0`).
const LINEAR_SCALE: f32 = f32::from_bits(0x3800_0000);
const RADIAL_SCALE: f32 = f32::from_bits(0x3780_0000);

/// One level's byte block (player `+0x1a14 + level * 0x1c`), the fields
/// `0x1007e100` reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Level {
    /// `+5`: stencil test mask.
    pub test: u8,
    /// `+6`: stencil write mask.
    pub write: u8,
    /// `+8`: scissor on (only bit 0 reaches the flags).
    pub scissor_on: u8,
    /// `+0xc..+0x1c`: scissor rect.
    pub scissor: [i32; 4],
}

/// A colour transform record (`cx`): `+1` add pointer wanted, `+2` multiply
/// wanted, `+4..+0x14` the four multipliers.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ColorXform {
    pub has_add: bool,
    pub has_mul: bool,
    pub mul: [f32; 4],
}

/// The state block. Pointers are kept as what they select.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    /// `+4`: only bit 3 (scissor) is set here.
    pub flags: u32,
    /// `+8`: texgen on.
    pub texgen: bool,
    /// `+9`: pixel shader kind (0 solid, 1 bitmap or linear, 3 radial, 4 focal).
    pub kind: u8,
    /// `+0xa`: sampler wrap.
    pub wrap: u8,
    /// `+0xb`: sampler filter.
    pub filter: u8,
    /// `+0xc`: blend.
    pub blend: u8,
    /// `+0x10`, `+0x11`: stencil test and write masks.
    pub test: u8,
    pub write: u8,
    /// `+0x18` points at the colour transform's add words (`cx + 0x14`).
    pub add: bool,
    /// `+0x1c`: texture handle.
    pub tex: u32,
    /// `+0x30..+0x40`: colour, as raw `f32` bits.
    pub color: [u32; 4],
    /// `+0x40..+0x50`: scissor rect.
    pub scissor: [i32; 4],
    /// `+0x50..+0x70`: texgen planes, raw bits (only when `texgen`).
    pub tg: [u32; 8],
    /// `+0x70..+0x80`: focal constants (kind 4 only).
    pub focal: [u32; 4],
}

/// `swf_stateFromLevel` (`0x1007e100`): the base state of a level.
#[must_use]
pub fn from_level(l: &Level) -> State {
    State {
        flags: u32::from(l.scissor_on & 1) << 3,
        test: l.test,
        write: l.write,
        color: [1.0f32.to_bits(); 4],
        scissor: l.scissor,
        ..State::default()
    }
}

/// `0x1007e1c0`: colour from four bytes.
#[must_use]
pub fn color_bytes(c: [u8; 4]) -> [u32; 4] {
    c.map(|b| (f32::from(b) * INV255).to_bits())
}

/// `0x1007e190` as `0x10093070` calls it for a morph: byte pairs mixed by
/// `ratio`, `(diff * ratio + start) * (1/255)`.
#[must_use]
pub fn color_morph(c0: [u8; 4], c1: [u8; 4], ratio: f32) -> [u32; 4] {
    let mut o = [0; 4];
    for k in 0..4 {
        let d = (i32::from(c1[k]) - i32::from(c0[k])) as f32;
        o[k] = ((d * ratio + f32::from(c0[k])) * INV255).to_bits();
    }
    o
}

/// Gradient or bitmap matrix: 2x3 floats as the fill record keeps them.
pub type Mat = [f32; 6];

/// The fill record's morph pair (`+8` start, `+0x20` end): `0.0 < ratio`
/// blends them, else the start is used.
fn pick(start: &Mat, end: &Mat, ratio: f32) -> Mat {
    if 0.0 < ratio {
        let mut m = [0.0; 6];
        for k in 0..6 {
            m[k] = (end[k] - start[k]) * ratio + start[k];
        }
        m
    } else {
        *start
    }
}

/// Inverse of the 2x2 part, as both matrix routines compute it: returns
/// `(a, b, c, d, e, f)` with `a = inv * m3`, `b = -(inv * m1)`,
/// `c = -(inv * m2)`, `d = inv * m0` and the translation row `e`, `f`.
fn invert(m: &Mat) -> [f32; 6] {
    let inv = 1.0 / (m[3] * m[0] - m[2] * m[1]);
    let a = inv * m[3];
    let b = -(inv * m[1]);
    let c = -(inv * m[2]);
    let d = inv * m[0];
    let e = -(a * m[4]) - b * m[5];
    let f = -(c * m[4]) - d * m[5];
    [a, b, c, d, e, f]
}

/// `0x100926e0`: the gradient's texgen (`linear` for kind `0x10`).
#[must_use]
pub fn gradient_texgen(start: &Mat, end: &Mat, linear: bool, ratio: f32) -> [u32; 8] {
    let [a, b, c, d, e, f] = invert(&pick(start, end, ratio));
    let mut t = [0.0f32; 8];
    if linear {
        t[1] = b * LINEAR_SCALE;
        t[5] = 0.0;
        t[4] = 0.0;
        t[7] = 0.0;
        t[3] = e * LINEAR_SCALE + 0.5;
        t[0] = a * LINEAR_SCALE;
    } else {
        t[1] = b * RADIAL_SCALE;
        t[4] = c * RADIAL_SCALE;
        t[5] = d * RADIAL_SCALE;
        t[7] = f * RADIAL_SCALE;
        t[3] = e * RADIAL_SCALE;
        t[0] = a * RADIAL_SCALE;
    }
    t[2] = 0.0;
    t[6] = 0.0;
    t.map(f32::to_bits)
}

/// `0x100929d0`: the bitmap's texgen. `p` is the bitmap record's four floats
/// (`+0x1c`: x scale, y scale, x offset, y offset), `w` and `h` the texture
/// size the cache chose.
#[must_use]
pub fn bitmap_texgen(p: [f32; 4], start: &Mat, end: &Mat, w: i32, h: i32, ratio: f32) -> [u32; 8] {
    let [a, b, c, d, e, f] = invert(&pick(start, end, ratio));
    let iw = 1.0 / w as f32;
    let ih = 1.0 / h as f32;
    let mut t = [0.0f32; 8];
    t[0] = iw * p[0] * a;
    t[1] = iw * p[0] * b;
    t[3] = iw * p[0] * e + p[2];
    t[4] = ih * c * p[1];
    t[5] = ih * d * p[1];
    t[7] = ih * f * p[1] + p[3];
    t.map(f32::to_bits)
}

/// A fill record's type (`+0`).
#[derive(Clone, Debug, PartialEq)]
pub enum Paint {
    /// Type 0: two RGBA byte colours (the second matters for morphs).
    Solid { c0: [u8; 4], c1: [u8; 4] },
    /// Types `0x10` (linear), `0x12` (radial), `0x13` (focal): `wrap` is the
    /// gradient info's first byte, `focal` its float at `+4`; `tex` the handle
    /// the cache left in the fill (`+4`).
    Gradient {
        kind: u8,
        wrap: u8,
        focal: f32,
        tex: u32,
        m0: Mat,
        m1: Mat,
    },
    /// Types `0x40..=0x43`: `p` is the bitmap record's `+0x1c` floats.
    Bitmap {
        kind: u8,
        p: [f32; 4],
        m0: Mat,
        m1: Mat,
    },
}

/// What the texture cache answered for a bitmap fill (`0x10045c20`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Lookup {
    /// Returned texture handle; 0 = none (the setup returns early).
    pub tex: u32,
    /// First out value: nonzero turns blending on.
    pub flag: i32,
    /// Texture width and height used for the texgen.
    pub w: i32,
    pub h: i32,
}

/// `iggy_setup_fill_style` (`0x10093070`).
///
/// `ratio` is the morph ratio (`<= 0` for none), `smooth_off` the DLL global
/// `0x100d26bc == 0` (bitmap fills `0x42`/`0x43` take their filter from it).
#[must_use]
pub fn fill_style(
    level: &Level,
    paint: &Paint,
    ratio: f32,
    cx: Option<&ColorXform>,
    lookup: Lookup,
    smooth_off: bool,
) -> State {
    let mut s = from_level(level);
    let morph = 0.0 < ratio;
    if cx.is_some_and(|c| c.has_add) {
        s.add = true;
    }
    match paint {
        Paint::Solid { c0, c1 } => {
            s.color = color_bytes(*c0);
            if c0[3] != 0xff || (morph && c1[3] != 0xff) {
                s.blend = 1;
                if morph {
                    s.color = color_morph(*c0, *c1, ratio);
                }
            } else {
                s.blend = 0;
            }
        }
        Paint::Gradient {
            kind,
            wrap,
            focal,
            tex,
            m0,
            m1,
        } => {
            s.tex = *tex;
            s.wrap = match wrap {
                1 => 2,
                2 => 1,
                _ => 0,
            };
            s.blend = 1;
            s.tg = gradient_texgen(m0, m1, *kind == 0x10, ratio);
            s.texgen = true;
            match kind {
                0x10 => s.kind = 1,
                0x12 => s.kind = 3,
                _ => {
                    s.kind = 4;
                    let f70 = focal * -0.999;
                    let f78 = 1.0 / (1.0 - f70 * f70);
                    let f74 = f70 * f78;
                    s.focal = [f70.to_bits(), f74.to_bits(), f78.to_bits(), 0];
                }
            }
        }
        Paint::Bitmap { kind, p, m0, m1 } => {
            if lookup.tex == 0 {
                return s;
            }
            if lookup.flag != 0 {
                s.blend = 1;
            }
            s.tex = lookup.tex;
            s.kind = 1;
            s.tg = bitmap_texgen(*p, m0, m1, lookup.w, lookup.h, ratio);
            s.texgen = true;
            (s.wrap, s.filter) = match kind {
                0x40 => (1, 0),
                0x41 => (0, 0),
                0x42 => (1, u8::from(smooth_off)),
                _ => (0, u8::from(smooth_off)),
            };
        }
    }
    if let Some(c) = cx.filter(|c| c.has_mul) {
        let mut k = 0;
        while k < 3 {
            let v = c.mul[k] * f32::from_bits(s.color[k]);
            s.color[k] = (if v < 0.0 { 0.0 } else { v }).to_bits();
            k += 1;
        }
        let v = c.mul[3] * f32::from_bits(s.color[3]);
        s.color[3] = (if v > 1.0 {
            1.0
        } else if v >= 0.0 {
            v
        } else {
            0.0
        })
        .to_bits();
    }
    s
}

impl State {
    /// The significant bytes as the DLL lays them out, with the pointer
    /// fields (`+0x18`, `+0x28`, `+0x2c`) left 0; `mask()` says which bytes
    /// are meaningful.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; LEN] {
        let mut b = [0u8; LEN];
        b[4..8].copy_from_slice(&self.flags.to_le_bytes());
        b[8] = u8::from(self.texgen);
        b[9] = self.kind;
        b[0xa] = self.wrap;
        b[0xb] = self.filter;
        b[0xc] = self.blend;
        b[0x10] = self.test;
        b[0x11] = self.write;
        b[0x1c..0x20].copy_from_slice(&self.tex.to_le_bytes());
        for (k, v) in self.color.iter().enumerate() {
            b[0x30 + 4 * k..0x34 + 4 * k].copy_from_slice(&v.to_le_bytes());
        }
        for (k, v) in self.scissor.iter().enumerate() {
            b[0x40 + 4 * k..0x44 + 4 * k].copy_from_slice(&v.to_le_bytes());
        }
        for (k, v) in self.tg.iter().enumerate() {
            b[0x50 + 4 * k..0x54 + 4 * k].copy_from_slice(&v.to_le_bytes());
        }
        for (k, v) in self.focal.iter().enumerate() {
            b[0x70 + 4 * k..0x74 + 4 * k].copy_from_slice(&v.to_le_bytes());
        }
        b
    }

    /// Byte ranges the DLL writes for this state (the rest is stack garbage).
    #[must_use]
    pub fn valid(&self, i: usize) -> bool {
        match i {
            0x18..=0x1b | 0x28..=0x2f => false,
            0..0x50 => true,
            0x50..0x70 => self.texgen,
            _ => self.kind == 4,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_base() {
        let l = Level {
            test: 1,
            write: 2,
            scissor_on: 1,
            scissor: [1, 2, 3, 4],
        };
        let b = from_level(&l).to_bytes();
        assert_eq!(b[4], 8);
        assert_eq!((b[0x10], b[0x11]), (1, 2));
        assert_eq!(&b[0x30..0x34], &1.0f32.to_le_bytes());
        assert_eq!(&b[0x4c..0x50], &4i32.to_le_bytes());
    }

    #[test]
    fn solid_colour() {
        let c = color_bytes([255, 0, 128, 255]);
        assert_eq!(f32::from_bits(c[0]), 1.0);
        assert_eq!(f32::from_bits(c[1]), 0.0);
    }

    #[test]
    fn linear_identity() {
        // identity matrix: texgen u = x / 32768 + 0.5
        let m = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
        let t = gradient_texgen(&m, &m, true, -1.0);
        assert_eq!(f32::from_bits(t[0]), LINEAR_SCALE);
        assert_eq!(f32::from_bits(t[3]), 0.5);
    }
}
