//! SWF `DefineShape` and font glyph records (the `swf` crate) to the edge
//! list `ffx_iggy_draw::shape` reads: absolute end and control points,
//! fill styles numbered across `new_styles` tables, a move record per
//! `move_to`.

use ffx_iggy_draw::shape::{Edge, EdgeKind, Shape};
use std::collections::HashMap;
use swf::{BitmapFormat, FillStyle, ShapeRecord, Tag};

/// The type byte (`+0x14`) Iggy's character loader gives each bitmap
/// character, by id. `DefineBitsLossless` (`0x1000a8b0`; version 1 for tag
/// 20, 2 for tag 36): 3 (`0x1000a99e`), then 4 when the version is 2 and
/// the format is 3 (colour-mapped) or 5 (ARGB) (`0x1000a9e0`; the decode
/// paths `0x1000ac10`, `0x1000ac63` agree). JPEG (`0x1000a600`; version 1
/// `DefineBits`, 2 `DefineBitsJPEG2`, 3 `DefineBitsJPEG3`):
/// `(version != 2) + 3` (`0x1000a673`).
pub fn bitmap_types(tags: &[Tag]) -> HashMap<u16, u8> {
    let mut m = HashMap::new();
    for tag in tags {
        let (id, t) = match tag {
            Tag::DefineBitsLossless(b) => {
                let four = b.version == 2
                    && matches!(
                        b.format,
                        BitmapFormat::ColorMap8 { .. } | BitmapFormat::Rgb32
                    );
                (b.id, if four { 4 } else { 3 })
            }
            Tag::DefineBits { id, .. } => (*id, 4),
            Tag::DefineBitsJpeg3(b) => (b.id, 4),
            Tag::DefineBitsJpeg2 { id, .. } => (*id, 3),
            _ => continue,
        };
        m.insert(id, t);
    }
    m
}

/// The bitmap character type byte Iggy keeps for a fill (0 for others),
/// from `chars` ([`bitmap_types`]); an unknown id counts as 4.
fn bitmap_char(f: &FillStyle, chars: &HashMap<u16, u8>) -> u8 {
    match f {
        FillStyle::Bitmap { id, .. } => chars.get(id).copied().unwrap_or(4),
        _ => 0,
    }
}

fn fill_type(f: &FillStyle) -> u8 {
    match f {
        FillStyle::Color(_) => 0x00,
        FillStyle::LinearGradient(_) => 0x10,
        FillStyle::RadialGradient(_) => 0x12,
        FillStyle::FocalGradient { .. } => 0x13,
        FillStyle::Bitmap {
            is_smoothed,
            is_repeating,
            ..
        } => 0x40 | u8::from(!*is_repeating) | (u8::from(!*is_smoothed) << 1),
    }
}

/// The edge records of `recs` with coordinates mapped by `unit` (twips to
/// shape units), fills starting at `fills` (the first table).
///
/// Iggy splits a shape at every `new_styles` record: each style table
/// starts a shape of its own; the record's `move_to` still ends the one
/// before (with that one's fills).
#[allow(clippy::too_many_lines)]
pub fn convert(
    recs: &[ShapeRecord],
    fills: &[FillStyle],
    chars: &HashMap<u16, u8>,
    unit: impl Fn(i32) -> f32,
) -> Vec<Shape> {
    let mut groups = Vec::new();
    let mut fill_types: Vec<u8> = fills.iter().map(fill_type).collect();
    let mut bitmap_chars: Vec<u8> = fills.iter().map(|f| bitmap_char(f, chars)).collect();
    let (mut f0, mut f1) = (0u16, 0u16);
    let (mut x, mut y) = (0i32, 0i32);
    let mut edges = Vec::new();
    let idx = |v: u32| u16::try_from(v).unwrap_or(0);
    for r in recs {
        match r {
            ShapeRecord::StyleChange(c) => {
                if let Some(s) = &c.new_styles {
                    if let Some(p) = c.move_to {
                        x = p.x.get();
                        y = p.y.get();
                        edges.push(Edge {
                            kind: EdgeKind::Move,
                            x: unit(x),
                            y: unit(y),
                            cx: 0.0,
                            cy: 0.0,
                            fill0: f0,
                            fill1: f1,
                        });
                    }
                    groups.push(Shape {
                        edges: std::mem::take(&mut edges),
                        fill_types: std::mem::replace(
                            &mut fill_types,
                            s.fill_styles.iter().map(fill_type).collect(),
                        ),
                        bitmap_chars: std::mem::replace(
                            &mut bitmap_chars,
                            s.fill_styles
                                .iter()
                                .map(|f| bitmap_char(f, chars))
                                .collect(),
                        ),
                    });
                    f0 = c.fill_style_0.map_or(0, idx);
                    f1 = c.fill_style_1.map_or(0, idx);
                    continue;
                }
                if let Some(v) = c.fill_style_0 {
                    f0 = idx(v);
                }
                if let Some(v) = c.fill_style_1 {
                    f1 = idx(v);
                }
                if let Some(p) = c.move_to {
                    x = p.x.get();
                    y = p.y.get();
                    edges.push(Edge {
                        kind: EdgeKind::Move,
                        x: unit(x),
                        y: unit(y),
                        cx: 0.0,
                        cy: 0.0,
                        fill0: f0,
                        fill1: f1,
                    });
                }
            }
            ShapeRecord::StraightEdge { delta } => {
                x += delta.dx.get();
                y += delta.dy.get();
                edges.push(Edge {
                    kind: EdgeKind::Line,
                    x: unit(x),
                    y: unit(y),
                    cx: 0.0,
                    cy: 0.0,
                    fill0: f0,
                    fill1: f1,
                });
            }
            ShapeRecord::CurvedEdge {
                control_delta,
                anchor_delta,
            } => {
                let cx = x + control_delta.dx.get();
                let cy = y + control_delta.dy.get();
                x = cx + anchor_delta.dx.get();
                y = cy + anchor_delta.dy.get();
                edges.push(Edge {
                    kind: EdgeKind::Curve,
                    x: unit(x),
                    y: unit(y),
                    cx: unit(cx),
                    cy: unit(cy),
                    fill0: f0,
                    fill1: f1,
                });
            }
        }
    }
    groups.push(Shape {
        edges,
        fill_types,
        bitmap_chars,
    });
    groups
}

/// A twips-to-units conversion and its label.
type Unit = (&'static str, fn(i32) -> f32);

/// Every shape and font glyph of a movie, each under the unit candidates
/// (`label`, shape): shapes in pixels (twips / 20), glyphs in em
/// (DefineFont3: twips / 20 / 1024).
pub fn candidates(data: &[u8]) -> Vec<(String, Shape)> {
    let Ok(buf) = swf::decompress_swf(data) else {
        return Vec::new();
    };
    let Ok(movie) = swf::parse_swf(&buf) else {
        return Vec::new();
    };
    let chars = bitmap_types(&movie.tags);
    #[allow(clippy::cast_precision_loss)]
    let units: [Unit; 2] = [("*0.05", |v| v as f32 * 0.05), ("/20", |v| v as f32 / 20.0)];
    #[allow(clippy::cast_precision_loss)]
    let em: [Unit; 3] = [
        ("/20480", |v| v as f32 / 20480.0),
        ("/20/1024", |v| v as f32 / 20.0 / 1024.0),
        ("*0.05/1024", |v| v as f32 * 0.05 / 1024.0),
    ];
    let mut out = Vec::new();
    for tag in &movie.tags {
        match tag {
            Tag::DefineShape(s) => {
                for (u, f) in units {
                    for (k, g) in convert(&s.shape, &s.styles.fill_styles, &chars, f)
                        .into_iter()
                        .enumerate()
                    {
                        out.push((format!("shape {} part {k}{u}", s.id), g));
                    }
                }
            }
            Tag::DefineFont2(font) => {
                let solid = [FillStyle::Color(swf::Color::BLACK)];
                for (g, glyph) in font.glyphs.iter().enumerate() {
                    for (u, f) in em {
                        // Iggy keeps a glyph's fill on side 1 (SWF fill 0).
                        for mut g2 in convert(&glyph.shape_records, &solid, &chars, f) {
                            for e in &mut g2.edges {
                                std::mem::swap(&mut e.fill0, &mut e.fill1);
                            }
                            out.push((format!("font {} glyph {g}{u}", font.id), g2));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Whether two edge lists are the same records bit for bit (control points
/// on curves only).
pub fn same_edges(a: &[Edge], b: &[Edge]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(p, q)| first_diff(p, q).is_none())
}

/// The first field two records differ in.
pub fn first_diff(p: &Edge, q: &Edge) -> Option<&'static str> {
    if p.kind != q.kind {
        return Some("kind");
    }
    if p.x.to_bits() != q.x.to_bits() || p.y.to_bits() != q.y.to_bits() {
        return Some("point");
    }
    if p.kind == EdgeKind::Curve
        && (p.cx.to_bits() != q.cx.to_bits() || p.cy.to_bits() != q.cy.to_bits())
    {
        return Some("control");
    }
    if p.kind != EdgeKind::Move && (p.fill0 != q.fill0 || p.fill1 != q.fill1) {
        return Some("fills");
    }
    None
}

/// A morph shape's start (as `convert` gives it) and its end split into
/// Iggy's end arrays (one per subpath, each starting with its move).
pub struct Morph {
    pub label: String,
    pub start: Shape,
    pub end: Vec<Vec<Edge>>,
}

/// Every `DefineMorphShape` of a movie, in pixels (`twips as f32 * 0.05`).
pub fn morphs(data: &[u8]) -> Vec<Morph> {
    let Ok(buf) = swf::decompress_swf(data) else {
        return Vec::new();
    };
    let Ok(movie) = swf::parse_swf(&buf) else {
        return Vec::new();
    };
    let chars = bitmap_types(&movie.tags);
    #[allow(clippy::cast_precision_loss)]
    let unit = |v: i32| v as f32 * 0.05;
    let mut out = Vec::new();
    for tag in &movie.tags {
        if let Tag::DefineMorphShape(m) = tag {
            let start = convert(&m.start.shape, &m.start.fill_styles, &chars, unit);
            let end = convert(&m.end.shape, &[], &chars, unit);
            let mut arrays: Vec<Vec<Edge>> = Vec::new();
            for e in end.into_iter().flat_map(|s| s.edges) {
                if e.kind == EdgeKind::Move || arrays.is_empty() {
                    arrays.push(Vec::new());
                }
                arrays.last_mut().unwrap().push(e);
            }
            let mut start = start;
            promote(&mut start, &mut arrays);
            // Iggy keeps a morph's fills swapped (SWF fill 0 on side 1), as
            // for glyphs.
            for e in start.iter_mut().flat_map(|s| s.edges.iter_mut()) {
                std::mem::swap(&mut e.fill0, &mut e.fill1);
            }
            for (k, s) in start.into_iter().enumerate() {
                out.push(Morph {
                    label: format!("morph {} part {k}", m.id),
                    start: s,
                    end: arrays.clone(),
                });
            }
        }
    }
    out
}

/// Where a start edge and its end edge differ in kind, the straight one
/// becomes a curve with its control at the midpoint, `(p0 + p1) * 0.5` in
/// `f32` (chocobo.swf: `Q 33.375 69.725006 41.5 70.3` from a line).
fn promote(start: &mut [Shape], end: &mut [Vec<Edge>]) {
    let mut s: Vec<(&mut Edge, [f32; 2])> = Vec::new();
    for g in start.iter_mut() {
        let mut p = [0.0, 0.0];
        for e in &mut g.edges {
            let here = [e.x, e.y];
            if e.kind != EdgeKind::Move {
                s.push((e, p));
            }
            p = here;
        }
    }
    let mut t: Vec<(&mut Edge, [f32; 2])> = Vec::new();
    for a in end.iter_mut() {
        let mut p = [0.0, 0.0];
        for e in a.iter_mut() {
            let here = [e.x, e.y];
            if e.kind != EdgeKind::Move {
                t.push((e, p));
            }
            p = here;
        }
    }
    for ((a, pa), (b, pb)) in s.iter_mut().zip(t.iter_mut()) {
        let (ka, kb) = (a.kind, b.kind);
        for (e, p, other) in [(&mut **a, *pa, kb), (&mut **b, *pb, ka)] {
            if e.kind == EdgeKind::Line && other == EdgeKind::Curve {
                e.kind = EdgeKind::Curve;
                e.cx = (p[0] + e.x) * 0.5;
                e.cy = (p[1] + e.y) * 0.5;
            }
        }
    }
}

/// The width and height of a JPEG stream (its first SOF marker).
fn jpeg_size(d: &[u8]) -> Option<(u16, u16)> {
    let mut i = 0;
    while i + 9 < d.len() {
        if d[i] != 0xff {
            i += 1;
            continue;
        }
        let m = d[i + 1];
        if matches!(m, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let h = u16::from_be_bytes([d[i + 5], d[i + 6]]);
            let w = u16::from_be_bytes([d[i + 7], d[i + 8]]);
            return Some((w, h));
        }
        if m == 0xd8 || m == 0xff || (0xd0..=0xd7).contains(&m) || m == 0x01 || m == 0x00 {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        i += 2 + len;
    }
    None
}

/// The shape Iggy makes for a bitmap placed directly: the rectangle
/// `(0, 0)..(w, h)` in pixels, `M 0 0, L w 0, L w h, L 0 h, L 0 0`, fill 1
/// on side 1 (the move too), one clipped smoothed bitmap fill (type 0x41).
pub fn bitmaps(data: &[u8]) -> Vec<(String, Shape)> {
    let Ok(buf) = swf::decompress_swf(data) else {
        return Vec::new();
    };
    let Ok(movie) = swf::parse_swf(&buf) else {
        return Vec::new();
    };
    let chars = bitmap_types(&movie.tags);
    let mut out = Vec::new();
    for tag in &movie.tags {
        let (id, size) = match tag {
            Tag::DefineBitsLossless(b) => (b.id, Some((b.width, b.height))),
            Tag::DefineBitsJpeg3(b) => (b.id, jpeg_size(b.data)),
            Tag::DefineBitsJpeg2 { id, jpeg_data } => (*id, jpeg_size(jpeg_data)),
            _ => continue,
        };
        let Some((w, h)) = size else { continue };
        let (w, h) = (f32::from(w), f32::from(h));
        let e = |kind, x, y| Edge {
            kind,
            x,
            y,
            cx: 0.0,
            cy: 0.0,
            fill0: 0,
            fill1: 1,
        };
        out.push((
            format!("bitmap {id} {w}x{h}"),
            Shape {
                edges: vec![
                    e(EdgeKind::Move, 0.0, 0.0),
                    e(EdgeKind::Line, w, 0.0),
                    e(EdgeKind::Line, w, h),
                    e(EdgeKind::Line, 0.0, h),
                    e(EdgeKind::Line, 0.0, 0.0),
                ],
                fill_types: vec![0x41],
                bitmap_chars: vec![chars.get(&id).copied().unwrap_or(4)],
            },
        ));
    }
    out
}
