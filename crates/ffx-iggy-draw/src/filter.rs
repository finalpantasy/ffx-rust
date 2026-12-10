//! The state Iggy builds for a filter pass and the rect it hands to `GDraw`'s
//! `FilterQuad` (slot 7), from the disassembly of:
//!
//! - `swf_gdraw_filterQuad_1003cd90`: the rect rule ([`quad_rect`]);
//! - `0x1007eb20` (filter kind 3, one color: drop shadow / glow):
//!   [`ShadowParams`] -> [`FilterState`];
//! - `0x1007ee30` (filter kind 2, two colors: bevel / gradient): [`TwoColorParams`];
//! - `0x10019726` (kind 1: 20 floats copied from the node; NOT a color matrix: no movie here has one, the saveload block reads 1,0,0,0,0,0.85,0,0,0,0,0.1; unnamed): [`ColorMatrixParams`].
//!
//! The state words are at the offsets of the `GDraw` render state that
//! `ffx-iggydump` logs (`docs/formats/iggy-draw.md`, "`FilterQuad`").
//! All arithmetic is `f32` in the original's order.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss
)]

/// `0x100b18cc`: 1/255 as an `f32` (checked against captured states by
/// `ffx-iggydump`'s filter stage).
pub const INV_255: f32 = 1.0 / 255.0;

/// `0x1003cd90`: the four floats `[x0, y0, x1, y1]` to the integers handed to
/// `FilterQuad`: floor (`0x10096ff0`) for the first two, ceil
/// (`0x10096ed0`) for the last two, each converted by `0x10095ec0`
/// (truncation of the already integral double).
#[must_use]
pub fn quad_rect(r: [f32; 4]) -> [i32; 4] {
    [
        f64::from(r[0]).floor() as i32,
        f64::from(r[1]).floor() as i32,
        f64::from(r[2]).ceil() as i32,
        f64::from(r[3]).ceil() as i32,
    ]
}

/// The state fields a filter pass sets (byte offsets into the render state).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FilterState {
    /// `+0x0c`: always 4 for a filter pass.
    pub mode: u8,
    /// `+0x0e`: 1 color matrix, 2 two colors, 3 one color.
    pub kind: u8,
    /// `+0x0f`: packed flags.
    pub flags: u8,
    /// `+0x88..+0x94`: premultiplied color (r, g, b, a) of the first color.
    pub color: [f32; 4],
    /// `+0x98`, `+0x9c`: offset in pixels.
    pub offset: [f32; 2],
    /// `+0xa0`: strength.
    pub strength: f32,
    /// `+0xa8..+0xb4` (kind 2): premultiplied second color.
    pub color2: [f32; 4],
}

/// Premultiplied color from RGBA bytes: `c * (1/255) * (a * (1/255))`, the
/// alpha last (`0x1007ec2a`.. and `0x1007ef01`..).
#[must_use]
pub fn premultiply(rgba: [u8; 4]) -> [f32; 4] {
    let a = f32::from(rgba[3]) * INV_255;
    [
        f32::from(rgba[0]) * INV_255 * a,
        f32::from(rgba[1]) * INV_255 * a,
        f32::from(rgba[2]) * INV_255 * a,
        a,
    ]
}

/// Offset of a shadow: `dist * cos(angle) * sx`, `dist * sin(angle) * sy`
/// (`sx`, `sy` = player `+0x19e4`, `+0x19e8`), x87 `fcos`/`fsin` on `f32`
/// operands, rounded to `f32` at the store.
#[must_use]
pub fn shadow_offset(dist: f32, angle: f32, sx: f32, sy: f32) -> [f32; 2] {
    let a = f64::from(angle);
    [
        (f64::from(dist) * a.cos() * f64::from(sx)) as f32,
        (f64::from(dist) * a.sin() * f64::from(sy)) as f32,
    ]
}

/// Arguments of `0x1007eb20` that reach the state (stack slots `[ebp+0x..]`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShadowParams {
    /// `+0x24`: RGBA bytes.
    pub rgba: [u8; 4],
    /// `+0x28`: distance.
    pub dist: f32,
    /// `+0x2c`: angle in radians.
    pub angle: f32,
    /// `+0x30`: strength.
    pub strength: f32,
    /// `+0x34`, `+0x38`, `+0x3c` (nonzero), `+0x40`: flag inputs.
    pub f34: u8,
    pub f38: u8,
    pub f3c: bool,
    pub f40: u8,
    /// Player scale `+0x19e4`, `+0x19e8`.
    pub scale: [f32; 2],
}

impl ShadowParams {
    /// `0x1007ec2a..0x1007ed55`. The top flag is `f40` only when the `+0x3c`
    /// argument is set (`0x1007ecf5`..`0x1007ed01`).
    #[must_use]
    pub fn state(&self) -> FilterState {
        let top = if self.f3c { self.f40 } else { 0 };
        let flags = top
            .wrapping_mul(2)
            .wrapping_add(self.f34)
            .wrapping_mul(2)
            .wrapping_add(u8::from(self.f3c))
            .wrapping_mul(2)
            .wrapping_add(self.f38);
        FilterState {
            mode: 4,
            kind: 3,
            flags,
            color: premultiply(self.rgba),
            offset: shadow_offset(self.dist, self.angle, self.scale[0], self.scale[1]),
            strength: self.strength,
            color2: [0.0; 4],
        }
    }
}

/// Arguments of `0x1007ee30`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TwoColorParams {
    /// `+0x24` and `+0x28`: the two RGBA colors.
    pub rgba: [u8; 4],
    pub rgba2: [u8; 4],
    pub dist: f32,
    pub angle: f32,
    pub strength: f32,
    /// `+0x44`, `+0x38`, `+0x3c`: flag inputs; `has_rt` = the `+0x40` slot is
    /// nonnull (`setne`).
    pub f44: u8,
    pub f38: u8,
    pub has_rt: bool,
    pub f3c: u8,
    pub scale: [f32; 2],
}

impl TwoColorParams {
    /// `0x1007eeef..0x1007efe6`: flags = `(((f44*2 + f38)*2 + has_rt)*2 + f3c)`.
    #[must_use]
    pub fn state(&self) -> FilterState {
        let flags = self
            .f44
            .wrapping_mul(2)
            .wrapping_add(self.f38)
            .wrapping_mul(2)
            .wrapping_add(u8::from(self.has_rt))
            .wrapping_mul(2)
            .wrapping_add(self.f3c);
        FilterState {
            mode: 4,
            kind: 2,
            flags,
            color: premultiply(self.rgba),
            offset: shadow_offset(self.dist, self.angle, self.scale[0], self.scale[1]),
            strength: self.strength,
            color2: premultiply(self.rgba2),
        }
    }
}

/// `0x10019726`: a color-matrix pass copies the node's 20 floats to the
/// state at `+0x88` (unverified) and sets mode 4, kind 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorMatrixParams {
    pub matrix: [f32; 20],
}

impl ColorMatrixParams {
    #[must_use]
    pub fn state(&self) -> FilterState {
        FilterState {
            mode: 4,
            kind: 1,
            ..FilterState::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_floor_ceil() {
        assert_eq!(quad_rect([-34.5, -19.2, 50.1, 851.9]), [-35, -20, 51, 852]);
    }

    #[test]
    fn shadow_flags() {
        let p = ShadowParams { f34: 1, f38: 1, f3c: true, f40: 1, ..ShadowParams::default() };
        assert_eq!(p.state().flags, 0b1111);
        let q = ShadowParams { f40: 1, ..ShadowParams::default() };
        assert_eq!(q.state().flags, 0);
    }

    #[test]
    fn premult() {
        let c = premultiply([255, 0, 0, 255]);
        assert_eq!(c, [1.0, 0.0, 0.0, 1.0]);
    }
}

/// `0x1007e8c0`: the rect a blurred pass covers. `bx`, `by` are the blur
/// sizes (SWF pixels), `scale` the player's `+0x19e4`, `+0x19e8`, `passes`
/// the pass count. Each side grows by `ceil(extent) * passes` where
/// `extent = (((b - 1) * scale + 1) - 1) * 0.5` (f32 order of the SSE code;
/// the ceil is `0x10096ed0` on the f32 widened to f64; the product and the
/// add are x87 and are rounded to f32 at the store).
#[must_use]
pub fn grow_rect(inp: [f32; 4], scale: [f32; 2], bx: f32, by: f32, passes: i32) -> [f32; 4] {
    let ex = ((bx - 1.0) * scale[0] + 1.0) - 1.0;
    let ex = ex * 0.5;
    let ty = (by - 1.0) * scale[1] + 1.0;
    let ey = (ty - 1.0) * 0.5;
    let p = f64::from(passes as f32);
    let cx = f64::from(ex).ceil() * p;
    let cy = f64::from(ey).ceil() * p;
    [
        (f64::from(inp[0]) - cx) as f32,
        (f64::from(inp[1]) - cy) as f32,
        (f64::from(inp[2]) + cx) as f32,
        (f64::from(inp[3]) + cy) as f32,
    ]
}

#[cfg(test)]
mod grow_tests {
    use super::*;

    #[test]
    fn grow_unit_scale() {
        // blur 5 at scale 1: extent 2, ceil 2, one pass.
        assert_eq!(grow_rect([0.0, 0.0, 10.0, 10.0], [1.0, 1.0], 5.0, 5.0, 1), [-2.0, -2.0, 12.0, 12.0]);
    }
}
