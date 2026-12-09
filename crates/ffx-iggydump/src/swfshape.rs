//! SWF `DefineShape` and font glyph records (the `swf` crate) to the edge
//! list `ffx_iggy_draw::shape` reads: absolute end and control points,
//! fill styles numbered across `new_styles` tables, a move record per
//! `move_to`.

use ffx_iggy_draw::shape::{Edge, EdgeKind, Shape};
use swf::{FillStyle, ShapeRecord, Tag};

/// The SWF fill style type byte.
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
pub fn convert(recs: &[ShapeRecord], fills: &[FillStyle], unit: impl Fn(i32) -> f32) -> Vec<Shape> {
    let mut groups = Vec::new();
    let mut fill_types: Vec<u8> = fills.iter().map(fill_type).collect();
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
    groups.push(Shape { edges, fill_types });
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
                    for (k, g) in convert(&s.shape, &s.styles.fill_styles, f)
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
                        for mut g2 in convert(&glyph.shape_records, &solid, f) {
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
