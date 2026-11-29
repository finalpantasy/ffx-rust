//! The overlay's painter: egui's triangles drawn on the CPU into
//! premultiplied RGBA rows, which the D3D11 layer composites over the
//! frame ([`crate::gfx::Gfx::composite`]) on every back end alike.
//!
//! - **Textures** ([`Painter::update`]): egui's font atlas (and any image
//!   it makes), kept as premultiplied RGBA, patched as egui patches them.
//! - **Triangles** ([`Painter::paint`]): row by row inside the triangle,
//!   each pixel's centre (nudged by a fraction of a pixel, so a pixel on an
//!   edge two triangles share is drawn once) weighted between the
//!   vertices: colour times the texture's texel (nearest: egui places its
//!   glyphs on whole pixels), blended over what is there (`ONE`,
//!   `INV_SRC_ALPHA`, egui's own blend). egui feathers its shapes' edges
//!   with transparent vertices, so no anti-aliasing is needed here.
//! - **The region** ([`bounds`]): only the pixels the shapes cover are
//!   drawn and uploaded, so a corner counter costs a few thousand pixels.

// a rasteriser's names (x, y, u, v, w, h, e for the edges) and its exact
// comparisons (vertices that are the same)
#![allow(clippy::many_single_char_names, clippy::float_cmp)]

use std::collections::HashMap;

use egui::epaint::textures::TexturesDelta;
use egui::epaint::{ClippedPrimitive, ImageData, ImageDelta, Primitive, TextureId};

/// A texture: its size and premultiplied RGBA texels.
#[derive(Debug, Clone)]
struct Texture {
    w: usize,
    h: usize,
    px: Vec<[u8; 4]>,
}

/// The textures egui made.
#[derive(Debug, Default)]
pub struct Painter {
    textures: HashMap<TextureId, Texture>,
}

/// A pixel rectangle: left, top, width, height.
pub type Region = [i32; 4];

/// The sample point inside a pixel: its centre, nudged so that it never
/// lies on the edges egui's shapes have (whole and half pixels, and the
/// diagonals of their quads).
const SAMPLE: (f32, f32) = (0.5 + 1.0 / 256.0, 0.5 + 1.0 / 512.0);

impl Painter {
    /// Applies egui's texture changes (before painting a frame's shapes).
    pub fn update(&mut self, delta: &TexturesDelta) {
        for (id, deltas) in &delta.set {
            for d in deltas {
                self.set(*id, d);
            }
        }
        for id in &delta.free {
            self.textures.remove(id);
        }
    }

    fn set(&mut self, id: TextureId, d: &ImageDelta) {
        let ImageData::Color(img) = &d.image;
        let [w, h] = img.size;
        let px: Vec<[u8; 4]> = img.pixels.iter().map(egui::Color32::to_array).collect();
        match d.pos {
            None => {
                self.textures.insert(id, Texture { w, h, px });
            }
            Some([x, y]) => {
                let Some(t) = self.textures.get_mut(&id) else {
                    return;
                };
                for row in 0..h {
                    let ty = y + row;
                    if ty >= t.h {
                        break;
                    }
                    for col in 0..w {
                        let tx = x + col;
                        if tx < t.w {
                            t.px[ty * t.w + tx] = px[row * w + col];
                        }
                    }
                }
            }
        }
    }

    /// Paints `prims` (egui's points times `ppp` are pixels) into `out`,
    /// premultiplied RGBA rows of `region` (its pixels, the screen's
    /// coordinates), which start transparent.
    pub fn paint(&self, prims: &[ClippedPrimitive], ppp: f32, region: Region, out: &mut [u8]) {
        let [rx, ry, rw, rh] = region;
        if rw <= 0 || rh <= 0 {
            return;
        }
        #[allow(clippy::cast_sign_loss)] // positive, checked above
        let (w, h) = (rw as usize, rh as usize);
        if out.len() < w * h * 4 {
            return;
        }
        #[allow(clippy::cast_precision_loss)] // screen pixels
        let (ox, oy) = (rx as f32, ry as f32);
        for p in prims {
            let Primitive::Mesh(mesh) = &p.primitive else {
                continue;
            };
            let Some(tex) = self.textures.get(&mesh.texture_id) else {
                continue;
            };
            // the clip rectangle in the region's pixels
            let c = p.clip_rect;
            let clip = Clip {
                x0: (c.min.x * ppp - ox).max(0.0),
                y0: (c.min.y * ppp - oy).max(0.0),
                #[allow(clippy::cast_precision_loss)]
                x1: (c.max.x * ppp - ox).min(w as f32),
                #[allow(clippy::cast_precision_loss)]
                y1: (c.max.y * ppp - oy).min(h as f32),
            };
            if clip.x0 >= clip.x1 || clip.y0 >= clip.y1 {
                continue;
            }
            for tri in mesh.indices.as_chunks::<3>().0 {
                let v = |i: u32| {
                    let v = &mesh.vertices[i as usize];
                    Vert {
                        x: v.pos.x * ppp - ox,
                        y: v.pos.y * ppp - oy,
                        u: v.uv.x,
                        v: v.uv.y,
                        c: v.color.to_array().map(f32::from),
                    }
                };
                if tri.iter().any(|&i| i as usize >= mesh.vertices.len()) {
                    continue;
                }
                triangle([v(tri[0]), v(tri[1]), v(tri[2])], &clip, tex, (w, h), out);
            }
        }
    }
}

/// A vertex in the region's pixels.
#[derive(Debug, Clone, Copy)]
struct Vert {
    x: f32,
    y: f32,
    u: f32,
    v: f32,
    c: [f32; 4],
}

/// A clip rectangle in the region's pixels.
#[derive(Debug, Clone, Copy)]
struct Clip {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

/// `(b - a) x (p - a)`: positive when `p` is left of `a → b` (y down).
fn edge(a: &Vert, b: &Vert, px: f32, py: f32) -> f32 {
    (b.x - a.x) * (py - a.y) - (b.y - a.y) * (px - a.x)
}

/// The texel at `(u, v)`, nearest.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap
)] // clamped to the texture
fn texel(t: &Texture, u: f32, v: f32) -> [f32; 4] {
    let x = ((u * t.w as f32) as isize).clamp(0, t.w as isize - 1) as usize;
    let y = ((v * t.h as f32) as isize).clamp(0, t.h as isize - 1) as usize;
    t.px.get(y * t.w + x)
        .copied()
        .unwrap_or([255; 4])
        .map(f32::from)
}

/// `src` (premultiplied, 0 to 255) over the pixel `dst`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 0 to 255
fn blend(dst: &mut [u8], src: [f32; 4]) {
    let keep = 1.0 - src[3] / 255.0;
    for (d, s) in dst.iter_mut().zip(src) {
        *d = (s + f32::from(*d) * keep).clamp(0.0, 255.0).round() as u8;
    }
}

/// Draws one triangle.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::too_many_lines
)] // pixel coordinates inside the region; one triangle's steps
fn triangle(mut p: [Vert; 3], clip: &Clip, tex: &Texture, (w, _h): (usize, usize), out: &mut [u8]) {
    let mut area = edge(&p[0], &p[1], p[2].x, p[2].y);
    if area.abs() < 1e-6 {
        return;
    }
    if area < 0.0 {
        p.swap(1, 2);
        area = -area;
    }
    let min_y = p
        .iter()
        .map(|v| v.y)
        .fold(f32::INFINITY, f32::min)
        .max(clip.y0);
    let max_y = p
        .iter()
        .map(|v| v.y)
        .fold(f32::NEG_INFINITY, f32::max)
        .min(clip.y1);
    let min_x = p
        .iter()
        .map(|v| v.x)
        .fold(f32::INFINITY, f32::min)
        .max(clip.x0);
    let max_x = p
        .iter()
        .map(|v| v.x)
        .fold(f32::NEG_INFINITY, f32::max)
        .min(clip.x1);
    if min_y >= max_y || min_x >= max_x {
        return;
    }
    // rows and columns whose sample point can be inside
    let y0 = (min_y - SAMPLE.1).ceil().max(0.0) as i32;
    let y1 = (max_y - SAMPLE.1).floor() as i32;
    let x0 = (min_x - SAMPLE.0).ceil().max(0.0) as i32;
    let x1 = (max_x - SAMPLE.0).floor() as i32;
    if y0 > y1 || x0 > x1 {
        return;
    }
    let flat = p[0].c == p[1].c
        && p[1].c == p[2].c
        && p[0].u == p[1].u
        && p[1].u == p[2].u
        && p[0].v == p[1].v
        && p[1].v == p[2].v;
    let flat_src = flat.then(|| {
        let t = texel(tex, p[0].u, p[0].v);
        std::array::from_fn::<f32, 4, _>(|i| p[0].c[i] * t[i] / 255.0)
    });
    if flat_src.is_some_and(|s| s[3] <= 0.0 && s[0] <= 0.0 && s[1] <= 0.0 && s[2] <= 0.0) {
        return;
    }
    // the edge functions step by these per column
    let step = [p[2].y - p[1].y, p[0].y - p[2].y, p[1].y - p[0].y].map(|d| -d);
    for y in y0..=y1 {
        let py = y as f32 + SAMPLE.1;
        let px0 = x0 as f32 + SAMPLE.0;
        let mut e = [
            edge(&p[1], &p[2], px0, py),
            edge(&p[2], &p[0], px0, py),
            edge(&p[0], &p[1], px0, py),
        ];
        // skip to the first column inside: solve each edge for x
        let mut start = x0;
        let mut end = x1;
        let mut empty = false;
        for k in 0..3 {
            if step[k] > 0.0 {
                // grows with x: inside from -e/step on
                if e[k] < 0.0 {
                    let n = (-e[k] / step[k]).ceil() as i32;
                    start = start.max(x0 + n);
                }
            } else if step[k] < 0.0 {
                // shrinks: inside up to e/-step
                if e[k] < 0.0 {
                    empty = true;
                } else {
                    let n = (e[k] / -step[k]).floor() as i32;
                    end = end.min(x0 + n);
                }
            } else if e[k] < 0.0 {
                empty = true;
            }
        }
        if empty || start > end {
            continue;
        }
        let skip = (start - x0) as f32;
        for (ek, sk) in e.iter_mut().zip(step) {
            *ek += sk * skip;
        }
        let row = y as usize * w;
        for x in start..=end {
            if e[0] >= 0.0 && e[1] >= 0.0 && e[2] >= 0.0 {
                let src = if let Some(s) = flat_src {
                    s
                } else {
                    let b = [e[0] / area, e[1] / area, e[2] / area];
                    let u = b[0] * p[0].u + b[1] * p[1].u + b[2] * p[2].u;
                    let v = b[0] * p[0].v + b[1] * p[1].v + b[2] * p[2].v;
                    let t = texel(tex, u, v);
                    std::array::from_fn(|i| {
                        (b[0] * p[0].c[i] + b[1] * p[1].c[i] + b[2] * p[2].c[i]) * t[i] / 255.0
                    })
                };
                let at = (row + x as usize) * 4;
                if let Some(d) = out.get_mut(at..at + 4) {
                    blend(d, src);
                }
            }
            for (ek, sk) in e.iter_mut().zip(step) {
                *ek += sk;
            }
        }
    }
}

/// The pixels `prims` cover (their meshes inside their clip rectangles),
/// inside the `screen`, with a pixel to spare; `None` when nothing shows.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap
)] // screen pixels
pub fn bounds(prims: &[ClippedPrimitive], ppp: f32, screen: (u32, u32)) -> Option<Region> {
    let mut b: Option<(f32, f32, f32, f32)> = None;
    for p in prims {
        let Primitive::Mesh(mesh) = &p.primitive else {
            continue;
        };
        if mesh.vertices.is_empty() {
            continue;
        }
        let r = mesh.calc_bounds().intersect(p.clip_rect);
        if !r.is_positive() {
            continue;
        }
        let r = (r.min.x * ppp, r.min.y * ppp, r.max.x * ppp, r.max.y * ppp);
        b = Some(b.map_or(r, |o| {
            (o.0.min(r.0), o.1.min(r.1), o.2.max(r.2), o.3.max(r.3))
        }));
    }
    let (x0, y0, x1, y1) = b?;
    let x0 = (x0.floor() as i32 - 1).max(0);
    let y0 = (y0.floor() as i32 - 1).max(0);
    let x1 = (x1.ceil() as i32 + 1).min(screen.0 as i32);
    let y1 = (y1.ceil() as i32 + 1).min(screen.1 as i32);
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::{Color32, Mesh, Pos2, Rect, Vertex};

    fn painter() -> Painter {
        let mut p = Painter::default();
        p.textures.insert(
            TextureId::default(),
            Texture {
                w: 1,
                h: 1,
                px: vec![[255; 4]],
            },
        );
        p
    }

    fn quad(rect: Rect, color: Color32) -> ClippedPrimitive {
        let mut mesh = Mesh::default();
        mesh.add_colored_rect(rect, color);
        ClippedPrimitive {
            clip_rect: Rect::EVERYTHING,
            primitive: Primitive::Mesh(mesh),
        }
    }

    #[test]
    fn a_quad_fills_its_pixels_once() {
        let p = painter();
        // half-transparent white: a pixel drawn twice would be brighter
        let half = Color32::from_white_alpha(128);
        let prims = [quad(
            Rect::from_min_max(Pos2::new(1.0, 1.0), Pos2::new(5.0, 4.0)),
            half,
        )];
        let region = bounds(&prims, 1.0, (100, 100)).unwrap();
        assert_eq!(region, [0, 0, 6, 5]);
        let mut out = vec![0u8; 6 * 5 * 4];
        p.paint(&prims, 1.0, region, &mut out);
        let at = |x: usize, y: usize| out[(y * 6 + x) * 4 + 3];
        for y in 0..5 {
            for x in 0..6 {
                let inside = (1..5).contains(&x) && (1..4).contains(&y);
                assert_eq!(at(x, y), if inside { 128 } else { 0 }, "({x}, {y})");
            }
        }
    }

    #[test]
    fn the_clip_rectangle_and_the_scale_hold() {
        let p = painter();
        let mut prims = [quad(
            Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(4.0, 4.0)),
            Color32::WHITE,
        )];
        prims[0].clip_rect = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(2.0, 4.0));
        // 2 pixels a point: the clip leaves 4 x 8 pixels
        let region = [0, 0, 8, 8];
        let mut out = vec![0u8; 8 * 8 * 4];
        p.paint(&prims, 2.0, region, &mut out);
        let lit = out.chunks(4).filter(|px| px[3] == 255).count();
        assert_eq!(lit, 4 * 8);
    }

    #[test]
    fn a_vertex_colour_blends_across_the_triangle() {
        let p = painter();
        let mut mesh = Mesh::default();
        for (x, y, c) in [
            (0.0, 0.0, Color32::BLACK),
            (8.0, 0.0, Color32::WHITE),
            (0.0, 8.0, Color32::BLACK),
        ] {
            mesh.vertices.push(Vertex {
                pos: Pos2::new(x, y),
                uv: Pos2::ZERO,
                color: c,
            });
        }
        mesh.indices = vec![0, 1, 2];
        let prims = [ClippedPrimitive {
            clip_rect: Rect::EVERYTHING,
            primitive: Primitive::Mesh(mesh),
        }];
        let mut out = vec![0u8; 8 * 8 * 4];
        p.paint(&prims, 1.0, [0, 0, 8, 8], &mut out);
        let red = |x: usize| out[x * 4];
        assert!(
            red(0) < red(3) && red(3) < red(6),
            "{} {} {}",
            red(0),
            red(3),
            red(6)
        );
    }
}
