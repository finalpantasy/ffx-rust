//! Iggy 1.2.37's player-side shape tessellation (`iggy_w32.dll`), ported to
//! pure Rust. Stages and addresses: `docs/formats/iggy-draw.md`; names:
//! `symbols/iggy_w32.sym`.
//!
//! - [`flatten`]: `swf_polygonalize_quad_10048c50` and the point appender
//!   `0x100488d0` (edges and quadratic curves to polylines).
//! - [`shape`]: the front stage, `swf_polygonalize_10048e60` and the per-fill
//!   driver `swf_drawable_buildFills_10027aa0`: edge records to vertex buffer.
//! - [`stroke`]: the AA edge band (`gr_strokepath_build_10058bb0`,
//!   `iggy_compute_aa_mesh`) and the map back to shape space done by
//!   `swf_drawable_buildFills_10027aa0`.
//!
//! All arithmetic is `f32` in the original's order (the DLL is SSE code).

// `(a + b) * 0.5` is the original's f32 order; `midpoint` may round differently.
#![allow(clippy::manual_midpoint)]

pub mod filter;
pub mod flatten;
pub mod mask;

pub mod gradient;
pub mod screen;
pub mod shape;
pub mod stroke;
pub mod text;
pub mod triangulate;

/// A 2x3 matrix as `swf_drawable_buildFills_10027aa0` passes it: the 2x2
/// part `a b c d` (screen `x = a*px + b*py + tx`, `y = c*px + d*py + ty`)
/// and the translation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matrix {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub tx: f32,
    pub ty: f32,
}

/// One polyline record as the DLL keeps it (16 bytes: count, points, flag,
/// extra word).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Polyline {
    pub points: Vec<[f32; 2]>,
    pub flag: u32,
    pub extra: u32,
}

/// `GDraw` vertex format 1: `float2` position and `int16x4` (AA level,
/// offset x, offset y, pad).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StrokeVertex {
    pub x: f32,
    pub y: f32,
    pub aa: i16,
    pub ox: i16,
    pub oy: i16,
    pub pad: i16,
}

impl StrokeVertex {
    /// Reads one 16-byte vertex.
    ///
    /// # Panics
    /// When `b` is shorter than 16 bytes.
    #[must_use]
    pub fn from_bytes(b: &[u8]) -> Self {
        let f = |o: usize| f32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let s = |o: usize| i16::from_le_bytes([b[o], b[o + 1]]);
        Self {
            x: f(0),
            y: f(4),
            aa: s(8),
            ox: s(10),
            oy: s(12),
            pad: s(14),
        }
    }

    /// The 16 bytes as the vertex buffer holds them.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0..4].copy_from_slice(&self.x.to_le_bytes());
        b[4..8].copy_from_slice(&self.y.to_le_bytes());
        b[8..10].copy_from_slice(&self.aa.to_le_bytes());
        b[10..12].copy_from_slice(&self.ox.to_le_bytes());
        b[12..14].copy_from_slice(&self.oy.to_le_bytes());
        b[14..16].copy_from_slice(&self.pad.to_le_bytes());
        b
    }

    /// `[x,y,aa,ox,oy,pad]` with exact float text.
    #[must_use]
    pub fn json(&self) -> String {
        format!(
            "[{:?},{:?},{},{},{},{}]",
            self.x, self.y, self.aa, self.ox, self.oy, self.pad
        )
    }
}

/// One output segment of the AA mesh (a node of the stroker's list).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Segment {
    pub vertices: Vec<StrokeVertex>,
    pub indices: Vec<u16>,
}

impl Segment {
    #[must_use]
    pub fn vertex_bytes(&self) -> Vec<u8> {
        self.vertices
            .iter()
            .flat_map(StrokeVertex::to_bytes)
            .collect()
    }

    #[must_use]
    pub fn index_bytes(&self) -> Vec<u8> {
        self.indices.iter().flat_map(|i| i.to_le_bytes()).collect()
    }
}
