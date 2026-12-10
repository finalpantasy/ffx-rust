//! The `GDraw` function table as the native path drives it (`ffx-iggydump`'s
//! 35 slots; this first slice needs the ones a bitmap or solid-fill movie
//! calls) and the recording sink.

use std::fmt::Write as _;

/// The 0x80-byte render state `DrawIndexedTriangles` receives, as
/// `docs/formats/iggy-draw.md` ("Draw stream") lays it out; the pointer
/// fields (`+0x1c` texture, `+0x28` inverse 2x2, `+0x2c` matrix) hold the
/// values they point to.
#[derive(Clone, Debug, PartialEq)]
pub struct RenderState {
    pub id: u32,
    pub flags: u32,
    pub texgen_on: u8,
    pub kind: u8,
    pub wrap: u8,
    pub filter: u8,
    pub blend: u8,
    pub blend5_ps: u8,
    pub stencil_test: u8,
    pub stencil_write: u8,
    pub cx_add: Option<[i16; 4]>,
    pub tex: u32,
    pub c28: [f32; 4],
    pub matrix: [f32; 6],
    pub cx_mul: [f32; 4],
    pub scissor: Option<[i32; 4]>,
    pub texgen: [f32; 8],
    pub focal: Option<[f32; 4]>,
}

impl RenderState {
    /// The state as `rs` words (what `ffx-iggydump` writes), pointers as
    /// 0 or 1 (null or not).
    #[must_use]
    pub fn words(&self) -> [u32; 32] {
        let mut w = [0u32; 32];
        w[0] = self.id;
        w[1] = self.flags;
        w[2] = u32::from(self.texgen_on)
            | u32::from(self.kind) << 8
            | u32::from(self.wrap) << 16
            | u32::from(self.filter) << 24;
        w[3] = u32::from(self.blend) | u32::from(self.blend5_ps) << 8;
        w[4] = u32::from(self.stencil_test) | u32::from(self.stencil_write) << 8;
        w[6] = u32::from(self.cx_add.is_some());
        w[7] = u32::from(self.tex != 0);
        w[10] = 1;
        w[11] = 1;
        for i in 0..4 {
            w[12 + i] = self.cx_mul[i].to_bits();
        }
        if let Some(s) = self.scissor {
            for i in 0..4 {
                w[16 + i] = s[i].cast_unsigned();
            }
        }
        for i in 0..8 {
            w[20 + i] = self.texgen[i].to_bits();
        }
        if let Some(f) = self.focal {
            for i in 0..4 {
                w[28 + i] = f[i].to_bits();
            }
        }
        w
    }
}

/// One `DrawIndexedTriangles`.
#[derive(Clone, Debug)]
pub struct Draw {
    pub n: u32,
    pub fmt: u32,
    pub nv: u32,
    pub ni: u32,
    pub state: RenderState,
}

/// The slots of the table the native path calls, in the order a frame makes
/// them. A guest sink calls the ported `GDraw` through the table; the
/// recording sink writes [`canonical`] lines.
pub trait GdrawSink {
    fn set_antialias_texture(&mut self, texels: &[u32]);
    fn get_info(&mut self);
    fn set_view_size_and_world_scale(&mut self, w: u32, h: u32, sx: f32, sy: f32);
    fn rendering_begin(&mut self);
    fn rendering_end(&mut self);
    fn render_tile_begin(&mut self, rect: [i32; 4], pad: i32);
    fn render_tile_end(&mut self);
    /// `MakeVertexBufferBegin/End`: the handle.
    fn make_vertex_buffer(&mut self, fmt: u32, vertices: &[u8], indices: &[u8]) -> u32;
    /// `MakeTextureBegin/End`: the handle.
    fn make_texture(&mut self, w: u32, h: u32, fmt: u32, flags: u32) -> u32;
    fn draw_indexed_triangles(&mut self, draw: &Draw);
    /// `FilterQuad`: a filter pass over `rect` with the render state it is given.
    fn filter_quad(&mut self, rect: [i32; 4], state: &RenderState);
    /// `TextureDrawBufferBegin`: draws now go to an offscreen texture.
    fn texture_draw_buffer_begin(&mut self, rect: [u32; 4], fmt: u32, flags: u32);
    /// `TextureDrawBufferEnd`: the offscreen texture's handle.
    fn texture_draw_buffer_end(&mut self, tex: u32);
    fn free_texture(&mut self, tex: u32);
}

/// FNV-1a 64 over bytes (the compare's buffer fingerprint).
#[must_use]
pub fn fnv(b: &[u8]) -> u64 {
    b.iter()
        .fold(0xcbf2_9ce4_8422_2325, |h, &c| (h ^ u64::from(c)).wrapping_mul(0x0100_0000_01b3))
}

/// The canonical text of a draw, shared with the reader of the original's
/// jsonl so both sides print the same.
#[must_use]
pub fn draw_line(d: &Draw) -> String {
    let s = &d.state;
    let mut o = format!("DrawIndexedTriangles n={} fmt={} nv={} ni={} tex=t{} words=[", d.n, d.fmt, d.nv, d.ni, s.tex);
    for (i, w) in s.words().iter().enumerate() {
        let _ = write!(o, "{}{w:x}", if i == 0 { "" } else { "," });
    }
    let bits = |v: &[f32]| v.iter().map(|f| format!("{:x}", f.to_bits())).collect::<Vec<_>>().join(",");
    let _ = write!(o, "] c28=[{}] matrix=[{}]", bits(&s.c28), bits(&s.matrix));
    o
}

/// The canonical text of a `FilterQuad` (rect, and the state fields the
/// original's record decodes: texture, matrix, colour multiply, kind, blend).
#[must_use]
pub fn filter_line(r: [i32; 4], s: &RenderState) -> String {
    let bits = |v: &[f32]| v.iter().map(|f| format!("{:x}", f.to_bits())).collect::<Vec<_>>().join(",");
    format!(
        "FilterQuad rect=[{},{},{},{}] tex=t{} kind={} blend={} matrix=[{}] cx_mul=[{}]",
        r[0], r[1], r[2], r[3], s.tex, s.kind, s.blend, bits(&s.matrix), bits(&s.cx_mul)
    )
}

/// The canonical text of a `TextureDrawBufferBegin`.
#[must_use]
pub fn tdb_begin_line(r: [u32; 4], fmt: u32, flags: u32) -> String {
    format!("TextureDrawBufferBegin rect=[{:x},{:x},{:x},{:x}] fmt={fmt} flags={flags:x}", r[0], r[1], r[2], r[3])
}

/// Records every call as a canonical line.
#[derive(Default)]
pub struct RecordSink {
    pub lines: Vec<String>,
    next: u32,
}

impl RecordSink {
    #[must_use]
    pub fn new() -> Self {
        Self { lines: Vec::new(), next: 1 }
    }
}

impl GdrawSink for RecordSink {
    fn set_antialias_texture(&mut self, texels: &[u32]) {
        let t: Vec<String> = texels.iter().map(|t| format!("{t:x}")).collect();
        self.lines.push(format!("SetAntialiasTexture w={} texels=[{}]", texels.len(), t.join(",")));
    }
    fn get_info(&mut self) {
        self.lines.push("GetInfo".into());
    }
    fn set_view_size_and_world_scale(&mut self, w: u32, h: u32, sx: f32, sy: f32) {
        self.lines.push(format!("SetViewSizeAndWorldScale {w} {h} {sx} {sy}"));
    }
    fn rendering_begin(&mut self) {
        self.lines.push("RenderingBegin".into());
    }
    fn rendering_end(&mut self) {
        self.lines.push("RenderingEnd".into());
    }
    fn render_tile_begin(&mut self, r: [i32; 4], pad: i32) {
        self.lines.push(format!("RenderTileBegin {} {} {} {} pad={pad}", r[0], r[1], r[2], r[3]));
    }
    fn render_tile_end(&mut self) {
        self.lines.push("RenderTileEnd".into());
    }
    fn make_vertex_buffer(&mut self, fmt: u32, v: &[u8], i: &[u8]) -> u32 {
        let id = self.next;
        self.next += 1;
        self.lines.push(format!("MakeVertexBufferBegin fmt={fmt} vsize={} isize={}", v.len(), i.len()));
        self.lines.push(format!("MakeVertexBufferEnd vb={id} fmt={fmt} v={:x}/{} i={:x}/{}", fnv(v), v.len(), fnv(i), i.len()));
        id
    }
    fn make_texture(&mut self, w: u32, h: u32, fmt: u32, flags: u32) -> u32 {
        let id = self.next;
        self.next += 1;
        self.lines.push(format!("MakeTextureBegin w={w} h={h} fmt={fmt} flags={flags:x}"));
        self.lines.push(format!("MakeTextureEnd tex={id} w={w} h={h} fmt={fmt} flags={flags:x}"));
        id
    }
    fn draw_indexed_triangles(&mut self, d: &Draw) {
        self.lines.push(draw_line(d));
    }
    fn filter_quad(&mut self, r: [i32; 4], s: &RenderState) {
        self.lines.push(filter_line(r, s));
    }
    fn texture_draw_buffer_begin(&mut self, r: [u32; 4], fmt: u32, flags: u32) {
        self.lines.push(tdb_begin_line(r, fmt, flags));
    }
    fn texture_draw_buffer_end(&mut self, tex: u32) {
        self.lines.push(format!("TextureDrawBufferEnd tex={tex}"));
    }
    fn free_texture(&mut self, tex: u32) {
        self.lines.push(format!("FreeTexture tex={tex}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> RenderState {
        RenderState {
            id: 7,
            flags: 3,
            texgen_on: 1,
            kind: 1,
            wrap: 0,
            filter: 0,
            blend: 1,
            blend5_ps: 0,
            stencil_test: 0,
            stencil_write: 0,
            cx_add: None,
            tex: 5,
            c28: [1.0, 0.0, 0.0, 1.0],
            matrix: [1.0, 0.0, 0.0, 1.0, 2.0, 3.0],
            cx_mul: [1.0; 4],
            scissor: None,
            texgen: [0.5, 0.0, 0.0, 0.0, 0.0, 0.25, 0.0, 0.0],
            focal: None,
        }
    }

    #[test]
    fn state_words_pack_fields_and_pointer_flags() {
        let w = state().words();
        assert_eq!(w[0], 7);
        assert_eq!(w[2], 1 | 1 << 8);
        assert_eq!(w[3], 1);
        assert_eq!(w[6], 0, "no colour add is a null pointer");
        assert_eq!(w[7], 1, "a texture handle is a non-null pointer");
        assert_eq!(w[12], 1.0f32.to_bits());
        assert_eq!(w[20], 0.5f32.to_bits());
    }

    #[test]
    fn fnv_known_values() {
        assert_eq!(fnv(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn record_sink_numbers_handles_and_a_one_field_change_shows() {
        let mut s = RecordSink::new();
        let vb = s.make_vertex_buffer(5, &[1, 2, 3], &[4, 5]);
        let tex = s.make_texture(64, 64, 0, 0);
        assert_eq!((vb, tex), (1, 2));
        assert!(s.lines[1].starts_with("MakeVertexBufferEnd vb=1 fmt=5 v="));
        let a = Draw { n: 1, fmt: 0, nv: 4, ni: 6, state: state() };
        let mut b = a.clone();
        b.state.matrix[4] = 2.5;
        assert_ne!(draw_line(&a), draw_line(&b));
    }
}
