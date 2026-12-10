//! The GDraw function table as the native path drives it (`ffx-iggydump`'s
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
    /// The vertex buffer the draw reads (0: vertices inline); the handle `make_vertex_buffer` gave.
    pub vb: u32,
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
    /// [`GdrawSink::make_texture`] with its level-0 texels (RGBA bytes, `w * h * 4`);
    /// a sink that does not draw ignores them.
    fn make_texture_data(&mut self, w: u32, h: u32, fmt: u32, flags: u32, _texels: &[u8]) -> u32 {
        self.make_texture(w, h, fmt, flags)
    }
    fn draw_indexed_triangles(&mut self, draw: &Draw);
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
}
