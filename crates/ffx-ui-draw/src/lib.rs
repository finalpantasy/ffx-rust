//! The native UI draw path (docs/formats/pc-ui-abc.md, "Milestone 1b").
#[allow(dead_code, clippy::all, clippy::pedantic)]
pub mod swfshape;

/// A movie's bytes (`speed_2.swf`) from `FFX_Data.vbf` under `FFX_GAME_DIR`.
///
/// # Errors
/// No game directory or no such movie.
pub fn movie_bytes(name: &str) -> anyhow::Result<Vec<u8>> {
    use anyhow::Context;
    let game = std::env::var_os("FFX_GAME_DIR").context("set FFX_GAME_DIR")?;
    let archive = ffx_vbf::Archive::open(&std::path::PathBuf::from(game).join("data/FFX_Data.vbf"))?;
    let want = format!("ffx_data/gamedata/ps3data/flash/{}", name.to_ascii_lowercase());
    let e = archive
        .entries()
        .iter()
        .find(|e| e.path.to_ascii_lowercase() == want)
        .with_context(|| format!("no {want} in the archive"))?;
    Ok(archive.read(e)?)
}

pub mod orig;
pub mod sink;

use anyhow::{Context, Result, bail};
use ffx_iggy_draw::{Matrix as M, shape};
use ffx_ui_rt::{Node, Rt};
use sink::{Draw, GdrawSink, RenderState};
use std::collections::HashMap;
use swf::Tag;

/// A world matrix in SWF terms (`x' = a x + c y + tx`, twips translation).
#[derive(Clone, Copy)]
struct World {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    tx: f32,
    ty: f32,
}

impl World {
    fn then(self, p: World) -> World {
        // self applied first, then p (the parent)
        World {
            a: p.a * self.a + p.c * self.b,
            b: p.b * self.a + p.d * self.b,
            c: p.a * self.c + p.c * self.d,
            d: p.b * self.c + p.d * self.d,
            tx: p.a * self.tx + p.c * self.ty + p.tx,
            ty: p.b * self.tx + p.d * self.ty + p.ty,
        }
    }
}

struct Uploaded {
    vb: u32,
    tex: u32,
    nv: u32,
    ni: u32,
}

/// One movie played natively: `Rt` for the AS3 and timeline, its shapes
/// read from the SWF at runtime, drawn through a [`GdrawSink`].
pub struct Native {
    pub rt: Rt,
    shapes: HashMap<u16, Vec<shape::Shape>>,
    /// Bitmap character id -> (width, height).
    bitmaps: HashMap<u16, (u32, u32)>,
    /// Bitmap character id -> level-0 texels, RGBA bytes (premultiplied).
    texels: HashMap<u16, Vec<u8>>,
    /// Shape id -> its first bitmap fill's character.
    fill_bitmap: HashMap<u16, u16>,
    movie: (f32, f32),
    display: (u32, u32),
    cache: HashMap<(u16, [u32; 6]), Uploaded>,
}

impl Native {
    /// Starts `name` (`speed_2.swf`) at a display size, with the sink's
    /// one-off `SetAntialiasTexture` (Iggy calls it when it makes a player).
    ///
    /// # Errors
    /// No such translated movie, or an unreadable SWF.
    pub fn new(name: &str, display: (u32, u32), sink: &mut impl GdrawSink) -> Result<Self> {
        Self::with_bytes(name, &movie_bytes(name)?, display, sink)
    }

    /// [`Native::new`] over the movie bytes (the game handed them over).
    ///
    /// # Errors
    /// As [`Native::new`].
    pub fn with_bytes(name: &str, data: &[u8], display: (u32, u32), sink: &mut impl GdrawSink) -> Result<Self> {
        let def = ffx_ui_native::movie(name).with_context(|| format!("{name} is not translated"))?;
        let buf = swf::decompress_swf(&data[..])?;
        let m = swf::parse_swf(&buf)?;
        let chars = swfshape::bitmap_types(&m.tags);
        let mut shapes = HashMap::new();
        let mut bitmaps = HashMap::new();
        let mut texels = HashMap::new();
        let mut fill_bitmap = HashMap::new();
        #[allow(clippy::cast_precision_loss)]
        for t in &m.tags {
            match t {
                Tag::DefineShape(s) => {
                    shapes.insert(s.id, swfshape::convert(&s.shape, &s.styles.fill_styles, &chars, |v| v as f32 * 0.05));
                    if let Some(swf::FillStyle::Bitmap { id, .. }) =
                        s.styles.fill_styles.iter().find(|f| matches!(f, swf::FillStyle::Bitmap { .. }))
                    {
                        fill_bitmap.insert(s.id, *id);
                    }
                }
                Tag::DefineBitsLossless(b) => {
                    bitmaps.insert(b.id, (u32::from(b.width), u32::from(b.height)));
                    if let Some(t) = lossless_rgba(b) {
                        texels.insert(b.id, t);
                    }
                }
                _ => {}
            }
        }
        let r = m.header.stage_size();
        #[allow(clippy::cast_precision_loss)]
        let movie = (
            (r.x_max - r.x_min).get() as f32 / 20.0,
            (r.y_max - r.y_min).get() as f32 / 20.0,
        );
        sink.set_antialias_texture(&[0, 0xffff_ffff]);
        let mut rt = Rt::new(def);
        rt.tick();
        Ok(Self { rt, shapes, bitmaps, texels, fill_bitmap, movie, display, cache: HashMap::new() })
    }

    /// One frame's GDraw calls (`IggyPlayerDraw`), for the nodes now.
    ///
    /// # Errors
    /// A node the slice cannot draw yet (non-bitmap fills, text, masks).
    pub fn draw(&mut self, sink: &mut impl GdrawSink) -> Result<()> {
        let nodes = self.rt.snapshot();
        let (dw, dh) = self.display;
        #[allow(clippy::cast_precision_loss)]
        let (ux, uy) = (dw as f32 / self.movie.0, dh as f32 / self.movie.1);
        sink.get_info();
        sink.set_view_size_and_world_scale(dw, dh, 1.0, 1.0);
        sink.rendering_begin();
        sink.rendering_begin();
        #[allow(clippy::cast_possible_wrap)]
        sink.render_tile_begin([0, 0, dw as i32, dh as i32], 0);
        let mut worlds: HashMap<&str, (World, bool)> = HashMap::new();
        let mut id = 1;
        for n in &nodes {
            let (w, vis) = self.world(&worlds, n);
            worlds.insert(&n.path, (w, vis));
            if !vis || !self.shapes.contains_key(&n.id) {
                continue;
            }
            if n.clip_depth != 0 || n.blend != 0 || !n.filters.is_empty() {
                bail!("{}: masks, blends and filters are not drawn natively yet", n.path);
            }
            self.draw_shape(sink, n, w, (ux, uy), id)?;
            id += 1;
        }
        sink.render_tile_end();
        sink.rendering_end();
        sink.rendering_end();
        Ok(())
    }

    fn world(&self, worlds: &HashMap<&str, (World, bool)>, n: &Node) -> (World, bool) {
        #[allow(clippy::cast_precision_loss)]
        let local = World { a: n.matrix.a, b: n.matrix.b, c: n.matrix.c, d: n.matrix.d, tx: n.matrix.tx as f32, ty: n.matrix.ty as f32 };
        let parent = n.path.rsplit_once('/').and_then(|(p, _)| worlds.get(p));
        match parent {
            Some(&(p, pv)) => (local.then(p), pv && n.visible),
            None => (local, n.visible),
        }
    }

    #[allow(clippy::similar_names)]
    fn draw_shape(&mut self, sink: &mut impl GdrawSink, n: &Node, w: World, u: (f32, f32), id: u32) -> Result<()> {
        // SWF `x' = a x + c y + tx` to Iggy's `x' = a px + b py + tx`, in pixels
        let m = M { a: w.a * u.0, b: w.c * u.0, c: w.b * u.1, d: w.d * u.1, tx: w.tx / 20.0 * u.0, ty: w.ty / 20.0 * u.1 };
        let key = (n.id, [m.a, m.b, m.c, m.d, m.tx, m.ty].map(f32::to_bits));
        if !self.cache.contains_key(&key) {
            let groups = &self.shapes[&n.id];
            let [s] = groups.as_slice() else { bail!("shape {}: {} style tables", n.id, groups.len()) };
            let (sx, sy) = (m.a.hypot(m.c), m.b.hypot(m.d));
            let meshes = shape::tessellate(s, &shape::Params::new(m, sx, sy)).map_err(|e| anyhow::anyhow!("{e:?}"))?;
            let [mesh] = meshes.as_slice() else { bail!("shape {}: {} fills", n.id, meshes.len()) };
            let (v, i) = shape::buffer(&meshes);
            let bm = *self.fill_bitmap.get(&n.id).context("only bitmap fills so far")?;
            let (bw, bh) = *self.bitmaps.get(&bm).context("bitmap size")?;
            let vb = sink.make_vertex_buffer(5, &v, &i);
            let tex = match self.texels.get(&bm) {
                Some(t) => sink.make_texture_data(bw, bh, 0, 0, t),
                None => sink.make_texture(bw, bh, 0, 0),
            };
            #[allow(clippy::cast_possible_truncation)]
            self.cache.insert(key, Uploaded { vb, tex, nv: mesh.interior.len() as u32, ni: mesh.indices.len() as u32 });
        }
        let up = &self.cache[&key];
        let det = m.a * m.d - m.b * m.c;
        let bm = self.fill_bitmap[&n.id];
        let (bw, bh) = self.bitmaps[&bm];
        #[allow(clippy::cast_precision_loss)]
        let (iw, ih) = (1.0 / bw as f32, 1.0 / bh as f32);
        let cx = |k: usize| f32::from(n.color.mult[k]) / 256.0;
        sink.draw_indexed_triangles(&Draw {
            n: 1,
            vb: up.vb,
            fmt: 0,
            nv: up.nv,
            ni: up.ni,
            state: RenderState {
                id,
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
                tex: up.tex,
                c28: [m.d / det, -m.b / det, -m.c / det, m.a / det],
                matrix: [m.a, m.b, m.c, m.d, m.tx, m.ty],
                cx_mul: [cx(0), cx(1), cx(2), cx(3)],
                scissor: None,
                texgen: [iw, -0.0, 0.0, 0.0, -0.0, ih, 0.0, 0.0],
                focal: None,
            },
        });
        Ok(())
    }
}

impl Native {
    /// The display size `IggyPlayerSetDisplaySize` set.
    pub fn set_display(&mut self, display: (u32, u32)) {
        self.display = display;
    }
}

/// A 32-bit `DefineBitsLossless2` (premultiplied ARGB, zlib) as RGBA bytes.
fn lossless_rgba(b: &swf::DefineBitsLossless<'_>) -> Option<Vec<u8>> {
    if !matches!(b.format, swf::BitmapFormat::Rgb32) {
        return None;
    }
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&b.data).ok()?;
    let n = usize::from(b.width) * usize::from(b.height) * 4;
    let argb = raw.get(..n)?;
    Some(argb.chunks_exact(4).flat_map(|p| [p[1], p[2], p[3], p[0]]).collect())
}
