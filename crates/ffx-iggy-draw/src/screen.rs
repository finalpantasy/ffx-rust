//! Screen-space strokes of morph line styles: `gr_strokepath_10057eb0`
//! (called from `0x1007d019`), the `screen-path` draws.
//!
//! Input as the caller passes it: Iggy's start shape (edge records with the
//! line style word `+0x16`), the end shape's arrays and the ratio, the 2x2
//! at `[ebp - 0x140]` and translation at `[ebp - 0x130]` of the caller, the
//! scale table (state `+0x78`) and the line styles (0x4c bytes each).

use crate::Segment;
use crate::shape::{self, Edge, Shape};
use crate::stroke::NotPorted;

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
    /// Flattening tolerance (player `+0x192c`).
    pub tol: f32,
}

/// The nodes `0x10057eb0` hands its callback, in order.
///
/// # Errors
/// [`NotPorted`] for paths the port does not cover yet.
pub fn stroke(p: &ScreenPath) -> Result<Vec<Segment>, NotPorted> {
    let _ = shape::morph(&p.start, &p.end, p.ratio);
    Err(NotPorted("screen path"))
}
