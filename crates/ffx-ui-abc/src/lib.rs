//! The ABC translator (`docs/formats/pc-ui-abc.md`, "Design"): a movie's
//! `DoABC` method bodies become Rust functions over `ffx_ui_rt` (the stack
//! becomes locals, the branches a block state machine), and its timeline,
//! symbol classes, shape bounds, text fields and font advances become
//! static tables. Run from `ffx-ui-native`'s build script on the player's
//! own files; nothing it writes goes into git.
//!
//! Milestone 1 covers the opcodes of `box*.swf` (23) and a few trivial
//! neighbours; any other opcode is an [`Unsupported`] error naming the
//! method and the op, so a movie either translates whole or not at all.

// Code generators: long matches over the opcodes, one arm per op.
#![allow(
    clippy::too_many_lines,
    clippy::match_same_arms,
    clippy::many_single_char_names
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use anyhow::{Context, Result, anyhow, bail};
use swf::avm2::read::Reader;
use swf::avm2::types::{AbcFile, DefaultValue, Index, Method, Multiname, Namespace, Op, TraitKind};
use swf::extensions::ReadSwfExt;

/// An opcode (or ABC feature) the translator does not handle yet.
#[derive(Debug)]
pub struct Unsupported {
    pub method: String,
    pub what: String,
}

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "unsupported in {}: {}", self.method, self.what)
    }
}

impl std::error::Error for Unsupported {}

/// One translated movie.
pub struct Generated {
    /// The module body (`use ffx_ui_rt::*;`, `pub static MOVIE`, the methods).
    pub source: String,
    /// ABC instructions translated.
    pub ops: usize,
    /// Lines of generated method code (tables excluded).
    pub code_lines: usize,
    /// Method bodies translated.
    pub methods: usize,
}

/// The `.swf` files under `ffx_data/gamedata/ps3data/flash/` of the
/// player's `FFX_Data.vbf` (as `ffx_swf::flash_movies`, without Ruffle).
///
/// # Errors
/// The archive.
pub fn flash_movies(vbf: &std::path::Path) -> Result<Vec<(String, Vec<u8>)>> {
    let archive = ffx_vbf::Archive::open(vbf)?;
    let mut out = Vec::new();
    for e in archive.entries() {
        let path = e.path.to_ascii_lowercase();
        if let Some(name) = path.strip_prefix("ffx_data/gamedata/ps3data/flash/")
            && name.ends_with(".swf")
        {
            out.push((name.to_owned(), archive.read(e)?));
        }
    }
    Ok(out)
}

/// Translates one movie (`name` as in the archive, `data` its bytes).
///
/// # Errors
/// Not a SWF, ABC that does not read, or an [`Unsupported`] feature.
pub fn generate(name: &str, data: &[u8]) -> Result<Generated> {
    let buf = swf::decompress_swf(data).map_err(|e| anyhow!("{name}: {e}"))?;
    let parsed = swf::parse_swf(&buf).map_err(|e| anyhow!("{name}: {e}"))?;
    let mut tables = Tables {
        version: parsed.header.version(),
        ..Tables::default()
    };
    let mut abcs = Vec::new();
    let root = timeline(&parsed.tags, &mut tables);
    if let Some(what) = tables.unsupported.first() {
        bail!(Unsupported {
            method: format!("{name} timeline"),
            what: what.clone()
        });
    }
    for tag in &parsed.tags {
        match tag {
            swf::Tag::DoAbc(b) => abcs.push(*b),
            swf::Tag::DoAbc2(d) => abcs.push(d.data),
            _ => {}
        }
    }
    if abcs.len() > 1 {
        bail!(Unsupported {
            method: name.to_owned(),
            what: format!("{} DoABC blocks", abcs.len())
        });
    }
    let mut code = String::new();
    let mut classes = String::new();
    let mut scripts = String::new();
    let mut script_slots = String::new();
    let mut ops = 0;
    let mut methods = 0;
    if let Some(bytes) = abcs.first() {
        let file = Reader::new(bytes)
            .read()
            .map_err(|e| anyhow!("{name}: ABC {e:?}"))?;
        let t = Translator::new(&file);
        let mut done = BTreeSet::new();
        for (ci, (inst, class)) in file.instances.iter().zip(&file.classes).enumerate() {
            let qname = t.name(inst.name);
            let mut slots = String::new();
            let mut meths = String::new();
            let mut getters = String::new();
            let mut setters = String::new();
            let mut statics = String::new();
            let mut static_slots = String::new();
            for tr in &inst.traits {
                let tname = t.bare(tr.name);
                match &tr.kind {
                    TraitKind::Slot {
                        type_name, value, ..
                    }
                    | TraitKind::Const {
                        type_name, value, ..
                    } => {
                        let _ = write!(
                            slots,
                            "({tname:?}, {:?}, {}), ",
                            t.bare(*type_name),
                            t.default_lit(value.as_ref())
                        );
                    }
                    TraitKind::Method { method, .. }
                    | TraitKind::Getter { method, .. }
                    | TraitKind::Setter { method, .. } => {
                        let list = match &tr.kind {
                            TraitKind::Method { .. } => &mut meths,
                            TraitKind::Getter { .. } => &mut getters,
                            _ => &mut setters,
                        };
                        let _ = write!(list, "({tname:?}, m{} as MethodFn), ", method.0);
                        t.method(&mut code, &mut ops, &mut done, *method, &qname, ci)?;
                        methods += 1;
                    }
                    _ => bail!(Unsupported {
                        method: format!("{qname}/{tname}"),
                        what: "class or function trait".into()
                    }),
                }
            }
            for tr in &class.traits {
                let tname = t.bare(tr.name);
                match &tr.kind {
                    TraitKind::Slot {
                        type_name, value, ..
                    }
                    | TraitKind::Const {
                        type_name, value, ..
                    } => {
                        let _ = write!(
                            static_slots,
                            "({tname:?}, {:?}, {}), ",
                            t.bare(*type_name),
                            t.default_lit(value.as_ref())
                        );
                    }
                    TraitKind::Method { method, .. } => {
                        let _ = write!(statics, "({tname:?}, m{} as MethodFn), ", method.0);
                        t.method(&mut code, &mut ops, &mut done, *method, &qname, ci)?;
                        methods += 1;
                    }
                    _ => bail!(Unsupported {
                        method: format!("{qname}/{tname}"),
                        what: "static getter, setter or class trait".into()
                    }),
                }
            }
            t.method(&mut code, &mut ops, &mut done, inst.init_method, &qname, ci)?;
            t.method(
                &mut code,
                &mut ops,
                &mut done,
                class.init_method,
                &qname,
                ci,
            )?;
            methods += 2;
            let local = qname.rsplit('.').next().unwrap_or(&qname).to_owned();
            let _ = writeln!(
                classes,
                "    ClassDef {{ name: {qname:?}, local: {local:?}, super_name: {:?}, dynamic: {}, \
                 slots: &[{slots}], methods: &[{meths}], getters: &[{getters}], setters: &[{setters}], statics: &[{statics}], static_slots: &[{static_slots}], init: m{}, cinit: m{} }},",
                t.bare(inst.super_name),
                !inst.is_sealed,
                inst.init_method.0,
                class.init_method.0
            );
        }
        for s in &file.scripts {
            t.method(
                &mut code,
                &mut ops,
                &mut done,
                s.init_method,
                "script",
                usize::MAX,
            )?;
            methods += 1;
            let names: String = s.traits.iter().fold(String::new(), |mut a, tr| {
                let _ = write!(a, "{:?}, ", t.bare(tr.name));
                a
            });
            let _ = write!(scripts, "(m{}, &[{names}]), ", s.init_method.0);
            let vars: String = s.traits.iter().fold(String::new(), |mut a, tr| {
                if let TraitKind::Slot {
                    type_name, value, ..
                }
                | TraitKind::Const {
                    type_name, value, ..
                } = &tr.kind
                {
                    let _ = write!(
                        a,
                        "({:?}, {:?}, {}), ",
                        t.bare(tr.name),
                        t.bare(*type_name),
                        t.default_lit(value.as_ref())
                    );
                }
                a
            });
            let _ = write!(script_slots, "&[{vars}], ");
        }
        // `newfunction` bodies (closures), and the ones they name in turn
        loop {
            let next = t.closures.borrow_mut().pop();
            let Some(mi) = next else { break };
            if !done.contains(&mi) {
                t.method(
                    &mut code,
                    &mut ops,
                    &mut done,
                    Index::new(mi),
                    "closure",
                    usize::MAX,
                )?;
                methods += 1;
            }
        }
    }
    let code_lines = code.lines().count();
    let mut src = String::new();
    let _ = writeln!(src, "use ffx_ui_rt::*;");
    let _ = writeln!(src, "pub static MOVIE: MovieDef = MovieDef {{");
    let _ = writeln!(src, "  name: {name:?},");
    let _ = writeln!(
        src,
        "  frame_rate: {:?},",
        f64::from(parsed.header.frame_rate().to_f32())
    );
    let _ = writeln!(src, "  root: {root},");
    src.push_str(&tables.emit());
    let _ = writeln!(src, "  classes: &[\n{classes}  ],");
    let _ = writeln!(src, "  scripts: &[{scripts}],");
    let _ = writeln!(src, "  script_slots: &[{script_slots}],");
    let _ = writeln!(src, "}};");
    src.push_str(&code);
    Ok(Generated {
        source: src,
        ops,
        code_lines,
        methods,
    })
}

#[derive(Default)]
struct Tables {
    sprites: BTreeMap<u16, String>,
    statics: BTreeMap<u16, [i32; 4]>,
    morphs: BTreeMap<u16, String>,
    texts: BTreeMap<u16, String>,
    fonts: BTreeMap<u16, String>,
    symbols: BTreeMap<u16, String>,
    font_users: BTreeSet<u16>,
    /// The SWF version (the visibility flag counts from 11 on).
    version: u8,
    /// Timeline features the runtime does not model.
    unsupported: Vec<String>,
}

fn rect(r: &swf::Rectangle<swf::Twips>) -> [i32; 4] {
    [r.x_min.get(), r.x_max.get(), r.y_min.get(), r.y_max.get()]
}

impl Tables {
    fn emit(&self) -> String {
        let mut s = String::from("  sprites: &[\n");
        for (id, t) in &self.sprites {
            let _ = writeln!(s, "    ({id}, {t}),");
        }
        s.push_str("  ],\n  statics: &[");
        for (id, r) in &self.statics {
            let _ = write!(
                s,
                "({id}, Rect {{ x_min: {}, x_max: {}, y_min: {}, y_max: {} }}), ",
                r[0], r[1], r[2], r[3]
            );
        }
        s.push_str("],\n  morphs: &[\n");
        for (id, m) in &self.morphs {
            let _ = writeln!(s, "    ({id}, {m}),");
        }
        s.push_str("  ],\n  texts: &[\n");
        for (id, t) in &self.texts {
            let _ = writeln!(s, "    ({id}, {t}),");
        }
        s.push_str("  ],\n  fonts: &[\n");
        for (id, f) in &self.fonts {
            if self.font_users.contains(id) {
                let _ = writeln!(s, "    ({id}, {f}),");
            }
        }
        s.push_str("  ],\n  symbols: &[");
        for (id, c) in &self.symbols {
            let _ = write!(s, "({id}, {c:?}), ");
        }
        s.push_str("],\n");
        s
    }
}

fn f32_lit(v: f32) -> String {
    format!("f32::from_bits({:#x})", v.to_bits())
}

fn rect_lit(r: &swf::Rectangle<swf::Twips>) -> String {
    let [x0, x1, y0, y1] = rect(r);
    format!("Rect {{ x_min: {x0}, x_max: {x1}, y_min: {y0}, y_max: {y1} }}")
}

fn fill_matrix_lit(m: &swf::Matrix) -> String {
    format!(
        "FillMatrix {{ a: {}, b: {}, c: {}, d: {}, tx: {}, ty: {} }}",
        m.a.get(),
        m.b.get(),
        m.c.get(),
        m.d.get(),
        m.tx.get(),
        m.ty.get()
    )
}

fn fill_lit(f: &swf::FillStyle) -> String {
    let gradient = |kind: u8, g: &swf::Gradient, focal: i16| {
        let records: Vec<String> = g
            .records
            .iter()
            .map(|r| format!("({}, {})", r.ratio, color_lit(r.color)))
            .collect();
        format!(
            "FillDef::Gradient {{ kind: {kind}, matrix: {}, spread: {}, interpolation: {}, records: &[{}], focal: {focal} }}",
            fill_matrix_lit(&g.matrix),
            g.spread as u8,
            g.interpolation as u8,
            records.join(", ")
        )
    };
    match f {
        swf::FillStyle::Color(c) => format!("FillDef::Solid({})", color_lit(*c)),
        swf::FillStyle::LinearGradient(g) => gradient(0, g, 0),
        swf::FillStyle::RadialGradient(g) => gradient(1, g, 0),
        swf::FillStyle::FocalGradient {
            gradient: g,
            focal_point,
        } => gradient(2, g, focal_point.get()),
        swf::FillStyle::Bitmap {
            id,
            matrix,
            is_smoothed,
            is_repeating,
        } => format!(
            "FillDef::Bitmap {{ id: {id}, matrix: {}, smoothed: {is_smoothed}, repeating: {is_repeating} }}",
            fill_matrix_lit(matrix)
        ),
    }
}

fn line_lit(l: &swf::LineStyle) -> String {
    let (join, miter) = match l.join_style() {
        swf::LineJoinStyle::Round => (0, 0),
        swf::LineJoinStyle::Bevel => (1, 0),
        swf::LineJoinStyle::Miter(m) => (2, m.get()),
    };
    let flags = u8::from(l.is_pixel_hinted())
        | u8::from(!l.allow_scale_y()) << 1
        | u8::from(!l.allow_scale_x()) << 2
        | u8::from(!l.allow_close()) << 3;
    format!(
        "LineDef {{ width: {}, fill: {}, start_cap: {}, end_cap: {}, join: {join}, miter: {miter}, flags: {flags} }}",
        l.width().get(),
        fill_lit(l.fill_style()),
        l.start_cap() as u8,
        l.end_cap() as u8
    )
}

fn records_lit(rs: &[swf::ShapeRecord]) -> std::result::Result<String, String> {
    let opt = |v: Option<u32>| v.map_or_else(|| "None".to_owned(), |v| format!("Some({v})"));
    let mut s = String::new();
    for r in rs {
        match r {
            swf::ShapeRecord::StyleChange(c) => {
                if c.new_styles.is_some() {
                    return Err("new styles in a morph shape".into());
                }
                let m = c.move_to.map_or_else(
                    || "None".to_owned(),
                    |p| format!("Some(({}, {}))", p.x.get(), p.y.get()),
                );
                let _ = write!(
                    s,
                    "ShapeRecord::Style {{ move_to: {m}, fill0: {}, fill1: {}, line: {} }}, ",
                    opt(c.fill_style_0),
                    opt(c.fill_style_1),
                    opt(c.line_style)
                );
            }
            swf::ShapeRecord::StraightEdge { delta } => {
                let _ = write!(
                    s,
                    "ShapeRecord::Line {{ dx: {}, dy: {} }}, ",
                    delta.dx.get(),
                    delta.dy.get()
                );
            }
            swf::ShapeRecord::CurvedEdge {
                control_delta: c,
                anchor_delta: a,
            } => {
                let _ = write!(
                    s,
                    "ShapeRecord::Curve {{ cdx: {}, cdy: {}, adx: {}, ady: {} }}, ",
                    c.dx.get(),
                    c.dy.get(),
                    a.dx.get(),
                    a.dy.get()
                );
            }
        }
    }
    Ok(s)
}

/// A `DefineMorphShape` as an `ffx_ui_rt::MorphDef` literal.
fn morph_lit(m: &swf::DefineMorphShape) -> std::result::Result<String, String> {
    let pairs = |a: Vec<String>, b: Vec<String>| {
        a.into_iter().zip(b).fold(String::new(), |mut s, (a, b)| {
            let _ = write!(s, "({a}, {b}), ");
            s
        })
    };
    let fills = pairs(
        m.start.fill_styles.iter().map(fill_lit).collect(),
        m.end.fill_styles.iter().map(fill_lit).collect(),
    );
    let lines = pairs(
        m.start.line_styles.iter().map(line_lit).collect(),
        m.end.line_styles.iter().map(line_lit).collect(),
    );
    Ok(format!(
        "MorphDef {{ start_bounds: {}, end_bounds: {}, start_edge_bounds: {}, end_edge_bounds: {}, fills: &[{fills}], lines: &[{lines}], start: &[{}], end: &[{}] }}",
        rect_lit(&m.start.shape_bounds),
        rect_lit(&m.end.shape_bounds),
        rect_lit(&m.start.edge_bounds),
        rect_lit(&m.end.edge_bounds),
        records_lit(&m.start.shape)?,
        records_lit(&m.end.shape)?
    ))
}

fn color_lit(c: swf::Color) -> String {
    format!("[{}, {}, {}, {}]", c.r, c.g, c.b, c.a)
}

/// One `PlaceObject3` filter as an `ffx_ui_rt::Filter` literal (raw
/// fixed-point values).
fn filter(f: &swf::Filter) -> std::result::Result<String, String> {
    Ok(match f {
        swf::Filter::DropShadowFilter(d) => format!(
            "Filter::DropShadow {{ color: {}, blur_x: {}, blur_y: {}, angle: {}, distance: {}, strength: {}, flags: {} }}, ",
            color_lit(d.color),
            d.blur_x.get(),
            d.blur_y.get(),
            d.angle.get(),
            d.distance.get(),
            d.strength.get(),
            d.flags.bits()
        ),
        swf::Filter::BlurFilter(b) => format!(
            "Filter::Blur {{ blur_x: {}, blur_y: {}, flags: {} }}, ",
            b.blur_x.get(),
            b.blur_y.get(),
            b.flags.bits()
        ),
        swf::Filter::GlowFilter(g) => format!(
            "Filter::Glow {{ color: {}, blur_x: {}, blur_y: {}, strength: {}, flags: {} }}, ",
            color_lit(g.color),
            g.blur_x.get(),
            g.blur_y.get(),
            g.strength.get(),
            g.flags.bits()
        ),
        swf::Filter::BevelFilter(b) => format!(
            "Filter::Bevel {{ shadow: {}, highlight: {}, blur_x: {}, blur_y: {}, angle: {}, distance: {}, strength: {}, flags: {} }}, ",
            color_lit(b.shadow_color),
            color_lit(b.highlight_color),
            b.blur_x.get(),
            b.blur_y.get(),
            b.angle.get(),
            b.distance.get(),
            b.strength.get(),
            b.flags.bits()
        ),
        swf::Filter::ColorMatrixFilter(m) => format!(
            "Filter::ColorMatrix([{}]), ",
            m.matrix
                .iter()
                .map(|v| f32_lit(*v))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => return Err(format!("filter {other:?}")),
    })
}

/// A tag list as a `TimelineDef` literal, filling `tables` from the
/// definitions it meets (sprites recurse).
fn timeline(tags: &[swf::Tag<'_>], tables: &mut Tables) -> String {
    let mut frames: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut labels = String::new();
    for tag in tags {
        match tag {
            swf::Tag::ShowFrame => frames.push(std::mem::take(&mut cur)),
            swf::Tag::FrameLabel(l) => {
                let _ = write!(
                    labels,
                    "({:?}, {}), ",
                    l.label.to_str_lossy(swf::UTF_8),
                    frames.len() + 1
                );
            }
            swf::Tag::PlaceObject(p) => {
                let (id, replace) = match p.action {
                    swf::PlaceObjectAction::Place(id) => (id, false),
                    swf::PlaceObjectAction::Modify => (0, false),
                    swf::PlaceObjectAction::Replace(id) => (id, true),
                };
                let mut fields = String::new();
                if let Some(m) = p.matrix {
                    let _ = write!(
                        fields,
                        "matrix: Some(Matrix {{ a: {}, b: {}, c: {}, d: {}, tx: {}, ty: {} }}), ",
                        f32_lit(m.a.to_f32()),
                        f32_lit(m.b.to_f32()),
                        f32_lit(m.c.to_f32()),
                        f32_lit(m.d.to_f32()),
                        m.tx.get(),
                        m.ty.get()
                    );
                }
                if let Some(c) = &p.color_transform {
                    let _ = write!(
                        fields,
                        "color: Some(ColorTransform {{ mult: [{}, {}, {}, {}], add: [{}, {}, {}, {}] }}), ",
                        c.r_multiply.get(),
                        c.g_multiply.get(),
                        c.b_multiply.get(),
                        c.a_multiply.get(),
                        c.r_add,
                        c.g_add,
                        c.b_add,
                        c.a_add
                    );
                }
                if let Some(r) = p.ratio {
                    let _ = write!(fields, "ratio: Some({r}), ");
                }
                if let Some(b) = p.blend_mode {
                    let _ = write!(fields, "blend: Some({}), ", b as u8);
                }
                // the flag is read from SWF 11 on only (Flash, Ruffle)
                if let Some(v) = p.is_visible
                    && tables.version >= 11
                {
                    let _ = write!(fields, "visible: Some({v}), ");
                }
                if let Some(d) = p.clip_depth {
                    let _ = write!(fields, "clip_depth: Some({d}), ");
                }
                if let Some(fs) = &p.filters {
                    let mut list = String::new();
                    for f in fs {
                        match filter(f) {
                            Ok(s) => list.push_str(&s),
                            Err(e) => tables.unsupported.push(e),
                        }
                    }
                    let _ = write!(fields, "filters: Some(&[{list}]), ");
                }
                let name = p.name.map_or_else(
                    || "None".to_owned(),
                    |n| format!("Some({:?})", n.to_str_lossy(swf::UTF_8)),
                );
                let _ = write!(
                    cur,
                    "FrameTag::Place {{ depth: {}, id: {id}, replace: {replace}, name: {name}, fields: Fields {{ {fields}..Fields::NONE }} }}, ",
                    p.depth
                );
            }
            swf::Tag::RemoveObject(r) => {
                let _ = write!(cur, "FrameTag::Remove {{ depth: {} }}, ", r.depth);
            }
            swf::Tag::DefineSprite(s) => {
                let t = timeline(&s.tags, tables);
                tables.sprites.insert(s.id, t);
            }
            swf::Tag::DefineShape(s) => {
                tables.statics.insert(s.id, rect(&s.shape_bounds));
            }
            swf::Tag::DefineMorphShape(m) => match morph_lit(m) {
                Ok(s) => {
                    tables.morphs.insert(m.id, s);
                }
                Err(e) => tables.unsupported.push(e),
            },
            swf::Tag::DefineText(t) | swf::Tag::DefineText2(t) => {
                tables.statics.insert(t.id, rect(&t.bounds));
            }
            swf::Tag::DefineBitsLossless(b) => {
                tables.statics.insert(
                    b.id,
                    [0, i32::from(b.width) * 20, 0, i32::from(b.height) * 20],
                );
            }
            swf::Tag::DefineEditText(e) => {
                let font = e.font_id().unwrap_or(0);
                tables.font_users.insert(font);
                let b = rect(e.bounds());
                let text = e
                    .initial_text()
                    .map(|t| t.to_str_lossy(swf::UTF_8).into_owned())
                    .unwrap_or_default();
                tables.texts.insert(
                    e.id(),
                    format!(
                        "EditTextDef {{ bounds: Rect {{ x_min: {}, x_max: {}, y_min: {}, y_max: {} }}, font: {font}, height: {}, text: {text:?}, device: {}, auto_size: {}, html: {}, word_wrap: {} }}",
                        b[0],
                        b[1],
                        b[2],
                        b[3],
                        e.height().map_or(240, swf::Twips::get),
                        !e.flags().contains(swf::EditTextFlag::USE_OUTLINES),
                        e.is_auto_size(),
                        e.is_html(),
                        e.is_word_wrap()
                    ),
                );
            }
            swf::Tag::DefineFont2(f) => {
                let scale = if f.version >= 3 { 20480.0f32 } else { 1024.0 };
                let mut g: Vec<(u16, u16)> = f.glyphs.iter().map(|g| (g.code, g.advance)).collect();
                g.sort_unstable();
                let mut adv = String::new();
                for (c, a) in &g {
                    let _ = write!(adv, "({c},{a}),");
                }
                let mut kern = String::new();
                if let Some(l) = &f.layout {
                    for k in &l.kerning {
                        let _ = write!(
                            kern,
                            "({},{},{}),",
                            k.left_code,
                            k.right_code,
                            k.adjustment.get()
                        );
                    }
                }
                tables.fonts.insert(
                    f.id,
                    format!(
                        "FontDef {{ scale: {}, advances: &[{adv}], kerning: &[{kern}] }}",
                        f32_lit(scale)
                    ),
                );
            }
            swf::Tag::SymbolClass(links) => {
                for l in links {
                    tables
                        .symbols
                        .insert(l.id, l.class_name.to_str_lossy(swf::UTF_8).into_owned());
                }
            }
            _ => {}
        }
    }
    if !cur.is_empty() {
        frames.push(cur);
    }
    let mut s = String::from("TimelineDef { frames: &[");
    for f in &frames {
        let _ = write!(s, "&[{f}], ");
    }
    let _ = write!(s, "], labels: &[{labels}] }}");
    s
}

struct Translator<'a> {
    abc: &'a AbcFile,
    /// Methods a `newfunction` named, translated after the classes.
    closures: std::cell::RefCell<Vec<u32>>,
    /// The current method's activation slots, `("name", "type"), ` each.
    activation: std::cell::RefCell<String>,
    /// The current method has handlers: its blocks run inside a closure.
    in_try: std::cell::Cell<bool>,
    /// Per exception table entry, the slot list `newcatch` makes.
    catch_slots: std::cell::RefCell<Vec<String>>,
}

impl<'a> Translator<'a> {
    fn new(abc: &'a AbcFile) -> Self {
        Translator {
            abc,
            closures: std::cell::RefCell::default(),
            activation: std::cell::RefCell::default(),
            in_try: std::cell::Cell::default(),
            catch_slots: std::cell::RefCell::default(),
        }
    }

    /// 1 when the multiname takes its name from the stack (`o[e]`).
    fn rt_name(&self, i: Index<Multiname>) -> usize {
        usize::from(matches!(
            self.multiname(i),
            Some(Multiname::MultinameL { .. } | Multiname::MultinameLA { .. })
        ))
    }

    /// A property op's name: `(statement before, name expression)`; a
    /// runtime name is on the stack at `at` (the receiver just below).
    fn prop(&self, i: Index<Multiname>, at: usize, label: &str) -> Result<(String, String)> {
        if self.rt_name(i) == 1 {
            Ok((
                format!("let k = rt.key(&std::mem::take(&mut s{at}))?; "),
                "&k".to_owned(),
            ))
        } else {
            Ok((String::new(), self.operand(i, label)?))
        }
    }
}

/// What an instruction does to control flow.
enum Flow {
    Next,
    Branch(usize),
    Jump(usize),
    Return,
    /// `lookupswitch`: the default target, then case 0, 1 ...
    Switch(Vec<usize>),
}

impl Translator<'_> {
    /// A slot trait's default value (`vindex`/`vkind`) as an `ffx_ui_rt::Lit`
    /// expression. AS3 compilers put a constant initializer
    /// (`var _scale:Number = 0.555;`) here, not in the constructor.
    fn default_lit(&self, v: Option<&DefaultValue>) -> String {
        let pool = &self.abc.constant_pool;
        match v {
            None => "Lit::Type".into(),
            Some(DefaultValue::Int(i)) => format!(
                "Lit::Int({})",
                pool.ints
                    .get((i.0 as usize).wrapping_sub(1))
                    .copied()
                    .unwrap_or(0)
            ),
            Some(DefaultValue::Uint(i)) => format!(
                "Lit::Num({}_f64)",
                pool.uints
                    .get((i.0 as usize).wrapping_sub(1))
                    .copied()
                    .unwrap_or(0)
            ),
            Some(DefaultValue::Double(i)) => format!(
                "Lit::Num(f64::from_bits({:#x}))",
                pool.doubles
                    .get((i.0 as usize).wrapping_sub(1))
                    .copied()
                    .unwrap_or(f64::NAN)
                    .to_bits()
            ),
            Some(DefaultValue::String(i)) => format!("Lit::Str({:?})", self.string(*i)),
            Some(DefaultValue::True) => "Lit::Bool(true)".into(),
            Some(DefaultValue::False) => "Lit::Bool(false)".into(),
            Some(DefaultValue::Null) => "Lit::Null".into(),
            Some(DefaultValue::Undefined) => "Lit::Undefined".into(),
            // A `Namespace` constant: not used by the UI movies.
            Some(_) => "Lit::Type".into(),
        }
    }

    fn string(&self, i: Index<String>) -> String {
        i.0.checked_sub(1)
            .and_then(|k| self.abc.constant_pool.strings.get(k as usize))
            .map_or_else(
                || "*".to_owned(),
                |s| String::from_utf8_lossy(s).into_owned(),
            )
    }

    fn namespace(&self, i: Index<Namespace>) -> String {
        match i
            .0
            .checked_sub(1)
            .and_then(|k| self.abc.constant_pool.namespaces.get(k as usize))
        {
            Some(
                Namespace::Namespace(s)
                | Namespace::Package(s)
                | Namespace::PackageInternal(s)
                | Namespace::Protected(s)
                | Namespace::Explicit(s)
                | Namespace::StaticProtected(s)
                | Namespace::Private(s),
            ) => self.string(*s),
            None => String::new(),
        }
    }

    fn multiname(&self, i: Index<Multiname>) -> Option<&Multiname> {
        i.0.checked_sub(1)
            .and_then(|k| self.abc.constant_pool.multinames.get(k as usize))
    }

    /// `package.name` of a `QName` (the class names).
    fn name(&self, i: Index<Multiname>) -> String {
        match self.multiname(i) {
            Some(Multiname::QName { namespace, name }) => {
                let ns = self.namespace(*namespace);
                let n = self.string(*name);
                if ns.is_empty() {
                    n
                } else {
                    format!("{ns}.{n}")
                }
            }
            _ => self.bare(i),
        }
    }

    /// The local name of a compile-time multiname (`*` for index 0).
    fn bare(&self, i: Index<Multiname>) -> String {
        match self.multiname(i) {
            Some(
                Multiname::QName { name, .. }
                | Multiname::QNameA { name, .. }
                | Multiname::Multiname { name, .. }
                | Multiname::MultinameA { name, .. },
            ) => self.string(*name),
            _ => "*".to_owned(),
        }
    }

    /// The local name of an operand multiname; runtime names are not in
    /// milestone 1.
    fn operand(&self, i: Index<Multiname>, method: &str) -> Result<String> {
        match self.multiname(i) {
            Some(
                Multiname::QName { name, .. }
                | Multiname::QNameA { name, .. }
                | Multiname::Multiname { name, .. }
                | Multiname::MultinameA { name, .. },
            ) => Ok(format!("{:?}", self.string(*name))),
            _ => Err(Unsupported {
                method: method.to_owned(),
                what: "runtime multiname".into(),
            }
            .into()),
        }
    }

    fn body(&self, m: &Method) -> Option<&swf::avm2::types::MethodBody> {
        m.body
            .and_then(|b| self.abc.method_bodies.get(b.0 as usize))
    }

    /// Emits `fn m<index>` once.
    fn method(
        &self,
        out: &mut String,
        ops_total: &mut usize,
        done: &mut BTreeSet<u32>,
        index: Index<Method>,
        owner: &str,
        class: usize,
    ) -> Result<()> {
        if !done.insert(index.0) {
            return Ok(());
        }
        let m = self
            .abc
            .methods
            .get(index.0 as usize)
            .context("method index")?;
        let label = format!("{owner}/m{}", index.0);
        let Some(body) = self.body(m) else {
            // an interface method: never called (a call goes to the
            // implementing class's own trait)
            let _ = writeln!(
                out,
                "// {label} (no body)
fn m{}(_: &mut Rt, _: Value, _: &[Value]) -> AsResult<Value> {{ Err(AsError(\"TypeError: interface method {label} called\".into())) }}",
                index.0
            );
            return Ok(());
        };
        let trace = std::env::var_os("FFX_UI_TRACE").is_some();
        let has_try = !body.exceptions.is_empty();
        self.in_try.set(has_try);
        *self.catch_slots.borrow_mut() = body
            .exceptions
            .iter()
            .map(|e| {
                format!(
                    "({:?}, {:?}, Lit::Type), ",
                    self.bare(e.variable_name),
                    self.bare(e.type_name)
                )
            })
            .collect();
        let cont = if has_try {
            "return Ok(None);"
        } else {
            "continue;"
        };
        // decode with byte positions
        let code = &body.code[..];
        let mut r = Reader::new(code);
        let mut ops: Vec<(usize, Op, usize)> = Vec::new();
        while !r.as_slice().is_empty() {
            let at = r.pos(code);
            let op = r
                .read_op()
                .map_err(|e| anyhow!("{label}: bad op at {at}: {e:?}"))?;
            ops.push((at, op, r.pos(code)));
        }
        *ops_total += ops.len();
        let at_pos: BTreeMap<usize, usize> = ops
            .iter()
            .enumerate()
            .map(|(i, (p, _, _))| (*p, i))
            .collect();
        let target = |end: usize, off: i32| -> Result<usize> {
            let p = isize::try_from(end)? + isize::try_from(off)?;
            usize::try_from(p)
                .ok()
                .and_then(|p| at_pos.get(&p).copied())
                .with_context(|| format!("{label}: branch into an instruction"))
        };
        let mut flows = Vec::with_capacity(ops.len());
        for (start, op, end) in &ops {
            flows.push(match op {
                // offsets from the `lookupswitch` itself (AVM2), not its end
                Op::LookupSwitch(ls) => {
                    let mut v = vec![target(*start, ls.default_offset)?];
                    for o in &ls.case_offsets {
                        v.push(target(*start, *o)?);
                    }
                    Flow::Switch(v)
                }
                Op::IfNgt { offset }
                | Op::IfTrue { offset }
                | Op::IfFalse { offset }
                | Op::IfEq { offset }
                | Op::IfNe { offset }
                | Op::IfLt { offset }
                | Op::IfLe { offset }
                | Op::IfGt { offset }
                | Op::IfGe { offset }
                | Op::IfNlt { offset }
                | Op::IfNle { offset }
                | Op::IfNge { offset }
                | Op::IfStrictEq { offset }
                | Op::IfStrictNe { offset } => Flow::Branch(target(*end, *offset)?),
                Op::Jump { offset } => Flow::Jump(target(*end, *offset)?),
                Op::ReturnVoid | Op::ReturnValue => Flow::Return,
                _ => Flow::Next,
            });
        }
        // blocks
        let mut leaders = BTreeSet::from([0usize]);
        for (i, f) in flows.iter().enumerate() {
            match f {
                Flow::Branch(t) | Flow::Jump(t) => {
                    leaders.insert(*t);
                    leaders.insert(i + 1);
                }
                Flow::Return => {
                    leaders.insert(i + 1);
                }
                Flow::Switch(v) => {
                    leaders.extend(v.iter().copied());
                    leaders.insert(i + 1);
                }
                Flow::Next => {}
            }
        }
        // handlers: (first op, past-the-last op, target op, catch type)
        let mut handlers: Vec<(usize, usize, usize, String)> = Vec::new();
        for e in &body.exceptions {
            let from = target(0, i32::try_from(e.from_offset)?)?;
            let to = at_pos
                .range(e.to_offset as usize..)
                .next()
                .map_or(ops.len(), |(_, i)| *i);
            let tg = target(0, i32::try_from(e.target_offset)?)?;
            leaders.insert(tg);
            handlers.push((from, to, tg, self.bare(e.type_name)));
        }
        leaders.retain(|&l| l < ops.len());
        let starts: Vec<usize> = leaders.iter().copied().collect();
        let block_of: BTreeMap<usize, usize> =
            starts.iter().enumerate().map(|(b, &s)| (s, b)).collect();
        // stack depths (the verifier guarantees one depth per offset)
        let mut depth_in: Vec<Option<usize>> = vec![None; starts.len()];
        depth_in[0] = Some(0);
        let mut work = vec![0usize];
        for h in &handlers {
            if let Some(&b) = block_of.get(&h.2) {
                depth_in[b] = Some(1);
                work.push(b);
            }
        }
        let mut depth_at = vec![0usize; ops.len()];
        let mut max_depth = 0;
        while let Some(b) = work.pop() {
            let mut d = depth_in[b].unwrap_or(0);
            let end = starts.get(b + 1).copied().unwrap_or(ops.len());
            for i in starts[b]..end {
                depth_at[i] = d;
                let (pops, pushes) = self.effect(&ops[i].1, &label)?;
                d = d
                    .checked_sub(pops)
                    .with_context(|| format!("{label}: stack underflow at op {i}"))?
                    + pushes;
                max_depth = max_depth.max(d).max(depth_at[i]);
                let mut succ = Vec::new();
                match &flows[i] {
                    Flow::Switch(v) => succ.extend(v.iter().copied()),
                    Flow::Branch(t) => {
                        succ.push(*t);
                        succ.push(i + 1);
                    }
                    Flow::Jump(t) => succ.push(*t),
                    Flow::Return => {}
                    Flow::Next if i + 1 == end && end < ops.len() => succ.push(end),
                    Flow::Next => {}
                }
                for s in succ {
                    if let Some(&sb) = block_of.get(&s) {
                        match depth_in[sb] {
                            None => {
                                depth_in[sb] = Some(d);
                                work.push(sb);
                            }
                            Some(x) if x != d => bail!("{label}: stack depth {x} vs {d} at {s}"),
                            Some(_) => {}
                        }
                    }
                }
                if matches!(flows[i], Flow::Return | Flow::Jump(_) | Flow::Switch(_)) {
                    break;
                }
            }
        }
        // emit
        let _ = writeln!(out, "// {label}");
        let _ = writeln!(
            out,
            "#[allow(unused_mut, unused_variables, unused_assignments, unreachable_code, clippy::all, clippy::pedantic)]"
        );
        let _ = writeln!(
            out,
            "fn m{}{}(rt: &mut Rt, this: Value, args: &[Value]) -> AsResult<Value> {{",
            index.0,
            if trace { "_body" } else { "" }
        );
        if class == usize::MAX {
            let _ = writeln!(out, "let mut scope: Vec<Value> = rt.take_closure_scope();");
        } else {
            // a class's methods see its class objects (and its bases'): the
            // scope `newclass` captured (AVM2), so statics resolve by name
            let _ = writeln!(
                out,
                "rt.take_closure_scope(); let mut scope: Vec<Value> = rt.class_scope({class});"
            );
        }
        let _ = writeln!(out, "let mut l0 = this;");
        let nparams = m.params.len();
        for (k, p) in m.params.iter().enumerate() {
            let ty = self.bare(p.kind);
            let src = match &p.default_value {
                Some(dv) => format!(
                    "arg_or(args, {k}, {ty:?}, {})",
                    self.default_lit(Some(dv))
                ),
                None => format!("arg(args, {k})"),
            };
            let _ = writeln!(out, "let mut l{} = rt.coerce({src}, {ty:?})?;", k + 1);
        }
        let mut first_free = nparams + 1;
        if m.flags.bits() & 0x05 != 0 {
            // `arguments` (0x01: every argument) or `...rest` (0x04: the
            // ones past the declared parameters), an `Array` in the next local
            let from = if m.flags.bits() & 0x04 != 0 {
                nparams
            } else {
                0
            };
            let _ = writeln!(
                out,
                "let mut l{first_free} = rt.new_array(args.get({from}..).unwrap_or(&[]).to_vec());"
            );
            first_free += 1;
        }
        for k in first_free..body.num_locals as usize {
            let _ = writeln!(out, "let mut l{k} = Value::Undefined;");
        }
        let mut act = String::new();
        let mut slots: Vec<_> = body
            .traits
            .iter()
            .filter_map(|tr| match &tr.kind {
                TraitKind::Slot {
                    slot_id,
                    type_name,
                    value,
                }
                | TraitKind::Const {
                    slot_id,
                    type_name,
                    value,
                } => Some((
                    *slot_id,
                    self.bare(tr.name),
                    self.bare(*type_name),
                    self.default_lit(value.as_ref()),
                )),
                _ => None,
            })
            .collect();
        slots.sort_by_key(|s| s.0);
        for (_, n, ty, lit) in slots {
            let _ = write!(act, "({n:?}, {ty:?}, {lit}), ");
        }
        *self.activation.borrow_mut() = act;
        for k in 0..max_depth {
            let _ = writeln!(out, "let mut s{k} = Value::Undefined;");
        }
        let multi = starts.len() > 1 || has_try;
        if has_try {
            let _ = writeln!(
                out,
                "let scope_base = scope.len(); let mut pc: usize = 0; let mut bb: u32 = 0;\nloop {{ let r: AsResult<Option<Value>> = (|| {{ match bb {{"
            );
        } else if multi {
            let _ = writeln!(out, "let mut bb: u32 = 0;\nloop {{ match bb {{");
        }
        for (b, &s) in starts.iter().enumerate() {
            if depth_in[b].is_none() {
                continue; // unreachable block
            }
            let end = starts.get(b + 1).copied().unwrap_or(ops.len());
            if multi {
                let _ = writeln!(out, "{b} => {{");
            }
            let mut closed = false;
            for i in s..end {
                let d = depth_at[i];
                if has_try {
                    let _ = writeln!(out, "pc = {i};");
                }
                let stmt = match &flows[i] {
                    Flow::Switch(v) => {
                        let mut m = format!("match rt.to_int32(&s{})? {{ ", d - 1);
                        for (k, tg) in v.iter().enumerate().skip(1) {
                            let _ = write!(m, "{} => bb = {}, ", k - 1, block_of[tg]);
                        }
                        let _ = write!(m, "_ => bb = {} }} {cont}", block_of[&v[0]]);
                        m
                    }
                    Flow::Branch(tg) => {
                        let cond = match &ops[i].1 {
                            Op::IfNgt { .. } => format!("!rt.gt(&s{}, &s{})?", d - 2, d - 1),
                            Op::IfEq { .. } => format!("rt.equals(&s{}, &s{})?", d - 2, d - 1),
                            Op::IfNe { .. } => format!("!rt.equals(&s{}, &s{})?", d - 2, d - 1),
                            Op::IfStrictEq { .. } => {
                                format!("rt.strict_equals(&s{}, &s{})", d - 2, d - 1)
                            }
                            Op::IfStrictNe { .. } => {
                                format!("!rt.strict_equals(&s{}, &s{})", d - 2, d - 1)
                            }
                            Op::IfLt { .. } => format!("rt.lt(&s{}, &s{})?", d - 2, d - 1),
                            Op::IfNlt { .. } => format!("!rt.lt(&s{}, &s{})?", d - 2, d - 1),
                            Op::IfGt { .. } => format!("rt.gt(&s{}, &s{})?", d - 2, d - 1),
                            Op::IfLe { .. } => format!("rt.le(&s{}, &s{})?", d - 2, d - 1),
                            Op::IfNle { .. } => format!("!rt.le(&s{}, &s{})?", d - 2, d - 1),
                            Op::IfGe { .. } => format!("rt.ge(&s{}, &s{})?", d - 2, d - 1),
                            Op::IfNge { .. } => format!("!rt.ge(&s{}, &s{})?", d - 2, d - 1),
                            Op::IfTrue { .. } => format!("s{}.to_bool()", d - 1),
                            _ => format!("!s{}.to_bool()", d - 1),
                        };
                        format!("if {cond} {{ bb = {}; {cont} }}", block_of[tg])
                    }
                    Flow::Jump(tg) => format!("bb = {}; {cont}", block_of[tg]),
                    _ => self.op(&ops[i].1, d, &label, class)?,
                };
                out.push_str(&stmt);
                out.push('\n');
                closed = matches!(flows[i], Flow::Return | Flow::Jump(_) | Flow::Switch(_));
            }
            if multi {
                if !closed {
                    let _ = writeln!(out, "bb = {}; {cont}", b + 1);
                }
                out.push_str("}\n");
            }
        }
        if has_try {
            out.push_str("_ => unreachable!(),\n} Ok(None) })();\n");
            out.push_str(
                "match r { Ok(Some(v)) => return Ok(v), Ok(None) => {}, Err(e) => {\nlet ev = rt.error_value(&e);\n",
            );
            for (from, to, tg, ty) in &handlers {
                let _ = writeln!(
                    out,
                    "if ({from}..{to}).contains(&pc) && rt.catch_matches(&ev, {ty:?}) {{ scope.truncate(scope_base); s0 = ev; bb = {}; continue; }}",
                    block_of[tg]
                );
            }
            out.push_str("return Err(e);\n} } }\n");
        } else if multi {
            out.push_str("_ => unreachable!(),\n} }\n");
        } else {
            out.push_str("Ok(Value::Undefined)\n");
        }
        out.push_str("}\n");
        if trace {
            let _ = writeln!(
                out,
                "fn m{0}(rt: &mut Rt, this: Value, args: &[Value]) -> AsResult<Value> {{ rt.trace_in({label:?}); let r = m{0}_body(rt, this, args); rt.trace_out(r.is_err()); r }}",
                index.0
            );
        }
        Ok(())
    }

    /// One instruction as Rust, the stack `d` deep before it.
    #[allow(clippy::too_many_lines)]
    fn op(&self, op: &Op, d: usize, label: &str, class: usize) -> Result<String> {
        let t = |k: usize| format!("std::mem::take(&mut s{k})");
        let args = |n: usize| -> String {
            (d - n..d).fold(String::new(), |mut s, k| {
                let _ = write!(s, "{},", t(k));
                s
            })
        };
        Ok(match op {
            Op::GetLocal { index } => format!("s{d} = l{index}.clone();"),
            Op::SetLocal { index } => format!("l{index} = {};", t(d - 1)),
            Op::Kill { index } => format!("l{index} = Value::Undefined;"),
            Op::PushScope => format!("scope.push({});", t(d - 1)),
            Op::PopScope => "scope.pop();".to_owned(),
            Op::GetScopeObject { index } => {
                format!("s{d} = scope.get({index}).cloned().unwrap_or_default();")
            }
            Op::GetLex { index } => {
                format!(
                    "s{d} = rt.get_lex(&scope, {})?;",
                    self.operand(*index, label)?
                )
            }
            Op::FindPropStrict { index } => format!(
                "s{d} = rt.find_prop_strict(&scope, {})?;",
                self.operand(*index, label)?
            ),
            Op::FindProperty { index } => {
                format!(
                    "s{d} = rt.find_prop(&scope, {});",
                    self.operand(*index, label)?
                )
            }
            Op::GetProperty { index } => {
                let r = self.rt_name(*index);
                let (pre, name) = self.prop(*index, d - 1, label)?;
                format!("{pre}s{0} = rt.get_prop(&s{0}, {name})?;", d - 1 - r)
            }
            Op::SetProperty { index } | Op::InitProperty { index } => {
                let r = self.rt_name(*index);
                let (pre, name) = self.prop(*index, d - 2, label)?;
                let f = if matches!(op, Op::SetProperty { .. }) {
                    "set_prop"
                } else {
                    "init_prop"
                };
                format!("{pre}rt.{f}(&s{}, {name}, {})?;", d - 2 - r, t(d - 1))
            }
            Op::CallPropVoid { index, num_args } | Op::CallProperty { index, num_args } => {
                let n = *num_args as usize;
                let r = self.rt_name(*index);
                let (pre, name) = self.prop(*index, d - n - 1, label)?;
                let lhs = if matches!(op, Op::CallProperty { .. }) {
                    format!("s{} = ", d - n - 1 - r)
                } else {
                    String::new()
                };
                format!(
                    "{pre}{lhs}rt.call_prop(&s{}, {name}, &[{}])?;",
                    d - n - 1 - r,
                    args(n)
                )
            }
            Op::ConstructProp { index, num_args } => {
                let n = *num_args as usize;
                let r = self.rt_name(*index);
                let (pre, name) = self.prop(*index, d - n - 1, label)?;
                format!(
                    "{pre}s{0} = rt.construct_prop(&s{0}, {name}, &[{1}])?;",
                    d - n - 1 - r,
                    args(n)
                )
            }
            Op::Construct { num_args } => {
                let n = *num_args as usize;
                format!("s{0} = rt.construct(&s{0}, &[{1}])?;", d - n - 1, args(n))
            }
            Op::NewArray { num_args } => {
                let n = *num_args as usize;
                format!("s{} = rt.new_array(vec![{}]);", d - n, args(n))
            }
            Op::NewObject { num_args } => {
                let n = 2 * *num_args as usize;
                format!("s{} = rt.new_object(vec![{}])?;", d - n, args(n))
            }
            Op::NewActivation => {
                format!("s{d} = rt.new_activation(&[{}]);", self.activation.borrow())
            }
            Op::NewFunction { index } => {
                self.closures.borrow_mut().push(index.0);
                format!("s{d} = rt.new_function(m{}, scope.clone());", index.0)
            }
            Op::GetSlot { index } => format!("s{0} = rt.get_slot(&s{0}, {index})?;", d - 1),
            Op::SetSlot { index } => format!("rt.set_slot(&s{}, {index}, {})?;", d - 2, t(d - 1)),
            Op::PushDouble { value } => {
                let v = self
                    .abc
                    .constant_pool
                    .doubles
                    .get((value.0 as usize).wrapping_sub(1))
                    .copied()
                    .unwrap_or(f64::NAN);
                format!("s{d} = Value::Number(f64::from_bits({:#x}));", v.to_bits())
            }
            Op::PushNaN => format!("s{d} = Value::Number(f64::NAN);"),
            Op::IncLocalI { index } => {
                format!("l{index} = Value::Int(rt.to_int32(&l{index})?.wrapping_add(1));")
            }
            Op::DecLocalI { index } => {
                format!("l{index} = Value::Int(rt.to_int32(&l{index})?.wrapping_sub(1));")
            }
            Op::Coerce { index } => format!(
                "s{0} = rt.coerce({1}, {2:?})?;",
                d - 1,
                t(d - 1),
                self.bare(*index)
            ),
            Op::CoerceS => format!("s{0} = rt.coerce({1}, \"String\")?;", d - 1, t(d - 1)),
            Op::ConvertS => format!("s{0} = Value::Str(rt.to_string(&s{0}).into());", d - 1),
            Op::ConvertB => format!("s{0} = Value::Bool(s{0}.to_bool());", d - 1),
            Op::Not => format!("s{0} = Value::Bool(!s{0}.to_bool());", d - 1),
            Op::Negate => format!("s{0} = Value::Number(-rt.to_number(&s{0})?);", d - 1),
            Op::Increment => format!("s{0} = Value::Number(rt.to_number(&s{0})? + 1.0);", d - 1),
            Op::Decrement => format!("s{0} = Value::Number(rt.to_number(&s{0})? - 1.0);", d - 1),
            Op::TypeOf => format!("s{0} = Value::str(rt.type_of(&s{0}));", d - 1),
            Op::AsTypeLate
            | Op::IsTypeLate
            | Op::Equals
            | Op::StrictEquals
            | Op::GreaterThan
            | Op::GreaterEquals
            | Op::LessThan
            | Op::LessEquals
            | Op::Modulo => {
                let (a, b) = (d - 2, d - 1);
                let e = match op {
                    Op::AsTypeLate => format!("rt.as_type(&s{a}, &s{b})?"),
                    Op::IsTypeLate => format!("Value::Bool(rt.is_type(&s{a}, &s{b})?)"),
                    Op::Equals => format!("Value::Bool(rt.equals(&s{a}, &s{b})?)"),
                    Op::StrictEquals => format!("Value::Bool(rt.strict_equals(&s{a}, &s{b}))"),
                    Op::GreaterThan => format!("Value::Bool(rt.gt(&s{a}, &s{b})?)"),
                    Op::GreaterEquals => format!("Value::Bool(rt.ge(&s{a}, &s{b})?)"),
                    Op::LessThan => format!("Value::Bool(rt.lt(&s{a}, &s{b})?)"),
                    Op::LessEquals => format!("Value::Bool(rt.le(&s{a}, &s{b})?)"),
                    _ => format!("Value::Number(rt.to_number(&s{a})? % rt.to_number(&s{b})?)"),
                };
                format!("s{a} = {e}; s{b} = Value::Undefined;")
            }
            Op::ConstructSuper { num_args } => {
                let n = *num_args as usize;
                format!(
                    "rt.construct_super(&s{}, {class}, &[{}])?;",
                    d - n - 1,
                    args(n)
                )
            }
            Op::NewClass { index } => {
                format!("s{0} = rt.new_class({1}, {2})?;", d - 1, index.0, t(d - 1))
            }
            Op::PushByte { value } => {
                format!("s{d} = Value::Int({});", i32::from(value.cast_signed()))
            }
            Op::PushShort { value } => format!("s{d} = Value::Int({value});"),
            Op::PushString { value } => format!("s{d} = Value::str({:?});", self.string(*value)),
            Op::PushNull => format!("s{d} = Value::Null;"),
            Op::PushUndefined => format!("s{d} = Value::Undefined;"),
            Op::PushTrue => format!("s{d} = Value::Bool(true);"),
            Op::PushFalse => format!("s{d} = Value::Bool(false);"),
            Op::Pop => format!("s{} = Value::Undefined;", d - 1),
            Op::Dup => format!("s{d} = s{}.clone();", d - 1),
            Op::Swap => format!("std::mem::swap(&mut s{}, &mut s{});", d - 2, d - 1),
            Op::Add => format!("s{0} = rt.add({1}, {2})?;", d - 2, t(d - 2), t(d - 1)),
            Op::Subtract | Op::Multiply | Op::Divide => {
                let sym = match op {
                    Op::Subtract => "-",
                    Op::Multiply => "*",
                    _ => "/",
                };
                format!(
                    "s{0} = Value::Number(rt.to_number(&s{0})? {sym} rt.to_number(&s{1})?);",
                    d - 2,
                    d - 1
                )
            }
            Op::DecrementI => {
                format!(
                    "s{0} = Value::Int(rt.to_int32(&s{0})?.wrapping_sub(1));",
                    d - 1
                )
            }
            Op::IncrementI => {
                format!(
                    "s{0} = Value::Int(rt.to_int32(&s{0})?.wrapping_add(1));",
                    d - 1
                )
            }
            Op::ConvertI => format!("s{0} = Value::Int(rt.to_int32(&s{0})?);", d - 1),
            Op::ConvertD => format!("s{0} = Value::Number(rt.to_number(&s{0})?);", d - 1),
            Op::CoerceA | Op::Label | Op::Nop => String::new(),
            Op::Call { num_args } => {
                let n = *num_args as usize;
                format!(
                    "s{0} = rt.call_value(&s{0}, &s{1}, &[{2}])?; s{1} = Value::Undefined;",
                    d - n - 2,
                    d - n - 1,
                    args(n)
                )
            }
            Op::CallSuper { index, num_args } | Op::CallSuperVoid { index, num_args } => {
                let n = *num_args as usize;
                let r = self.rt_name(*index);
                let (pre, name) = self.prop(*index, d - n - 1, label)?;
                let lhs = if matches!(op, Op::CallSuper { .. }) {
                    format!("s{} = ", d - n - 1 - r)
                } else {
                    String::new()
                };
                format!(
                    "{pre}{lhs}rt.call_super(&s{}, {class}, {name}, &[{}])?;",
                    d - n - 1 - r,
                    args(n)
                )
            }
            Op::DeleteProperty { index } => {
                let r = self.rt_name(*index);
                let (pre, name) = self.prop(*index, d - 1, label)?;
                format!(
                    "{pre}s{0} = Value::Bool(rt.delete_prop(&s{0}, {name})?);",
                    d - 1 - r
                )
            }
            Op::GetGlobalScope => format!("s{d} = rt.global_object();"),
            Op::HasNext2 {
                object_register,
                index_register,
            } => format!(
                "s{d} = Value::Bool(rt.has_next2(&mut l{object_register}, &mut l{index_register})?);"
            ),
            Op::NextName | Op::NextValue => {
                let f = if matches!(op, Op::NextName) {
                    "next_name"
                } else {
                    "next_value"
                };
                format!(
                    "s{0} = rt.{f}(&s{0}, &s{1})?; s{1} = Value::Undefined;",
                    d - 2,
                    d - 1
                )
            }
            Op::ReturnVoid if self.in_try.get() => {
                "return Ok(Some(Value::Undefined));".to_owned()
            }
            Op::ReturnValue if self.in_try.get() => {
                format!("return Ok(Some({}));", t(d - 1))
            }
            Op::NewCatch { index } => format!(
                "s{d} = rt.new_activation(&[{}]);",
                self.catch_slots
                    .borrow()
                    .get(index.0 as usize)
                    .cloned()
                    .unwrap_or_default()
            ),
            Op::PushInt { value } => {
                let v = self
                    .abc
                    .constant_pool
                    .ints
                    .get((value.0 as usize).wrapping_sub(1))
                    .copied()
                    .unwrap_or(0);
                format!("s{d} = Value::Int({v});")
            }
            Op::PushUint { value } => {
                let v = self
                    .abc
                    .constant_pool
                    .uints
                    .get((value.0 as usize).wrapping_sub(1))
                    .copied()
                    .unwrap_or(0);
                format!("s{d} = Value::Number({v}_f64);")
            }
            Op::BitNot => format!("s{0} = Value::Int(!rt.to_int32(&s{0})?);", d - 1),
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::LShift | Op::RShift | Op::URShift => {
                let (a, b) = (d - 2, d - 1);
                let l = format!("rt.to_int32(&s{a})?");
                let r = format!("rt.to_int32(&s{b})?");
                let e = match op {
                    Op::BitAnd => format!("Value::Int({l} & {r})"),
                    Op::BitOr => format!("Value::Int({l} | {r})"),
                    Op::BitXor => format!("Value::Int({l} ^ {r})"),
                    Op::LShift => format!("Value::Int({l}.wrapping_shl({r}.cast_unsigned() & 31))"),
                    Op::RShift => format!("Value::Int({l} >> ({r}.cast_unsigned() & 31))"),
                    _ => format!(
                        "Value::Number(f64::from({l}.cast_unsigned() >> ({r}.cast_unsigned() & 31)))"
                    ),
                };
                format!("s{a} = {e}; s{b} = Value::Undefined;")
            }
            Op::ReturnVoid => "return Ok(Value::Undefined);".to_owned(),
            Op::ReturnValue => format!("return Ok({});", t(d - 1)),
            other => {
                let n = format!("{other:?}");
                let n = n.split([' ', '{', '(']).next().unwrap_or(&n).to_owned();
                bail!(Unsupported {
                    method: label.to_owned(),
                    what: format!("opcode {n}")
                })
            }
        })
    }
}

/// (values popped, values pushed) of an instruction.
impl Translator<'_> {
    #[allow(clippy::unused_self)]
    fn effect(&self, op: &Op, label: &str) -> Result<(usize, usize)> {
        Ok(match op {
            Op::GetLocal { .. }
            | Op::GetScopeObject { .. }
            | Op::GetLex { .. }
            | Op::FindPropStrict { .. }
            | Op::FindProperty { .. }
            | Op::PushByte { .. }
            | Op::PushShort { .. }
            | Op::PushString { .. }
            | Op::PushNull
            | Op::PushUndefined
            | Op::PushTrue
            | Op::PushFalse
            | Op::Dup => (0, 1),
            Op::SetLocal { .. }
            | Op::PushScope
            | Op::Pop
            | Op::IfTrue { .. }
            | Op::IfFalse { .. } => (1, 0),
            Op::ReturnValue => (1, 0),
            Op::Kill { .. }
            | Op::PopScope
            | Op::ReturnVoid
            | Op::Jump { .. }
            | Op::CoerceA
            | Op::Label
            | Op::Nop => (0, 0),
            Op::NewClass { .. } | Op::DecrementI | Op::IncrementI | Op::ConvertI | Op::ConvertD => {
                (1, 1)
            }
            Op::SetProperty { index } | Op::InitProperty { index } => (2 + self.rt_name(*index), 0),
            Op::IfNgt { .. }
            | Op::IfEq { .. }
            | Op::IfNe { .. }
            | Op::IfLt { .. }
            | Op::IfLe { .. }
            | Op::IfGt { .. }
            | Op::IfGe { .. }
            | Op::IfNlt { .. }
            | Op::IfNle { .. }
            | Op::IfNge { .. }
            | Op::IfStrictEq { .. }
            | Op::IfStrictNe { .. }
            | Op::SetSlot { .. } => (2, 0),
            Op::Add | Op::Subtract | Op::Multiply | Op::Divide => (2, 1),
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::LShift | Op::RShift | Op::URShift => (2, 1),
            Op::BitNot => (1, 1),
            Op::PushInt { .. } | Op::PushUint { .. } | Op::NewCatch { .. } => (0, 1),
            Op::Swap => (2, 2),
            Op::CallPropVoid { num_args, index } => {
                (*num_args as usize + 1 + self.rt_name(*index), 0)
            }
            Op::CallProperty { num_args, index } => {
                (*num_args as usize + 1 + self.rt_name(*index), 1)
            }
            Op::ConstructSuper { num_args } => (*num_args as usize + 1, 0),
            Op::GetProperty { index } => (1 + self.rt_name(*index), 1),
            Op::PushDouble { .. } | Op::PushNaN | Op::NewActivation | Op::NewFunction { .. } => {
                (0, 1)
            }
            Op::IncLocalI { .. } | Op::DecLocalI { .. } => (0, 0),
            Op::Coerce { .. }
            | Op::CoerceS
            | Op::ConvertB
            | Op::ConvertS
            | Op::Decrement
            | Op::Increment
            | Op::Negate
            | Op::Not
            | Op::TypeOf
            | Op::GetSlot { .. } => (1, 1),
            Op::AsTypeLate
            | Op::IsTypeLate
            | Op::Equals
            | Op::StrictEquals
            | Op::GreaterThan
            | Op::GreaterEquals
            | Op::LessThan
            | Op::LessEquals
            | Op::Modulo => (2, 1),
            Op::NewArray { num_args } => (*num_args as usize, 1),
            Op::NewObject { num_args } => (2 * *num_args as usize, 1),
            Op::Construct { num_args } => (*num_args as usize + 1, 1),
            Op::Call { num_args } => (*num_args as usize + 2, 1),
            Op::CallSuper { index, num_args } => (*num_args as usize + 1 + self.rt_name(*index), 1),
            Op::CallSuperVoid { index, num_args } => {
                (*num_args as usize + 1 + self.rt_name(*index), 0)
            }
            Op::DeleteProperty { index } => (1 + self.rt_name(*index), 1),
            Op::GetGlobalScope | Op::HasNext2 { .. } => (0, 1),
            Op::NextName | Op::NextValue => (2, 1),
            Op::LookupSwitch(_) => (1, 0),
            Op::ConstructProp { index, num_args } => {
                (*num_args as usize + 1 + self.rt_name(*index), 1)
            }
            other => {
                let n = format!("{other:?}");
                let n = n.split([' ', '{', '(']).next().unwrap_or(&n).to_owned();
                bail!(Unsupported {
                    method: label.to_owned(),
                    what: format!("opcode {n}")
                })
            }
        })
    }
}

/// Every feature [`generate`] would refuse in a movie, not only the first:
/// `(feature, sites, first method)`, sorted by feature. The work list for
/// the next movie (`examples/abc-survey.rs`).
///
/// # Errors
/// Not a SWF or ABC that does not read.
pub fn survey(name: &str, data: &[u8]) -> Result<Vec<(String, usize, String)>> {
    let buf = swf::decompress_swf(data).map_err(|e| anyhow!("{name}: {e}"))?;
    let parsed = swf::parse_swf(&buf).map_err(|e| anyhow!("{name}: {e}"))?;
    let mut tables = Tables {
        version: parsed.header.version(),
        ..Tables::default()
    };
    let _ = timeline(&parsed.tags, &mut tables);
    let mut found: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut note = |what: String, at: &str| {
        let e = found.entry(what).or_insert_with(|| (0, at.to_owned()));
        e.0 += 1;
    };
    for what in &tables.unsupported {
        note(format!("timeline: {what}"), "timeline");
    }
    let abcs: Vec<&[u8]> = parsed
        .tags
        .iter()
        .filter_map(|tag| match tag {
            swf::Tag::DoAbc(b) => Some(*b),
            swf::Tag::DoAbc2(d) => Some(d.data),
            _ => None,
        })
        .collect();
    if abcs.len() > 1 {
        note(format!("{} DoABC blocks", abcs.len()), name);
    }
    for bytes in abcs {
        let file = Reader::new(bytes)
            .read()
            .map_err(|e| anyhow!("{name}: ABC {e:?}"))?;
        let t = Translator::new(&file);
        let kind = |k: &TraitKind| match k {
            TraitKind::Slot { .. } | TraitKind::Const { .. } => None,
            TraitKind::Method { .. } => Some("method"),
            TraitKind::Getter { .. } => Some("getter"),
            TraitKind::Setter { .. } => Some("setter"),
            TraitKind::Class { .. } => Some("class trait"),
            TraitKind::Function { .. } => Some("function trait"),
        };
        for (inst, class) in file.instances.iter().zip(&file.classes) {
            let qname = t.name(inst.name);
            for tr in &inst.traits {
                if let Some(k) =
                    kind(&tr.kind).filter(|k| !matches!(*k, "method" | "getter" | "setter"))
                {
                    note(
                        format!("instance {k}"),
                        &format!("{qname}/{}", t.bare(tr.name)),
                    );
                }
            }
            for tr in &class.traits {
                if let Some(k) = kind(&tr.kind).filter(|k| *k != "method") {
                    note(
                        format!("static {k}"),
                        &format!("{qname}/{}", t.bare(tr.name)),
                    );
                }
            }
        }
        for (mi, m) in file.methods.iter().enumerate() {
            let Some(body) = t.body(m) else { continue };
            let label = format!("m{mi}");
            let code = &body.code[..];
            let mut r = Reader::new(code);
            while !r.as_slice().is_empty() {
                let Ok(op) = r.read_op() else {
                    note("undecodable op".into(), &label);
                    break;
                };
                if matches!(
                    op,
                    Op::LookupSwitch(_)
                        | Op::Jump { .. }
                        | Op::IfTrue { .. }
                        | Op::IfFalse { .. }
                        | Op::IfEq { .. }
                        | Op::IfNe { .. }
                        | Op::IfLt { .. }
                        | Op::IfLe { .. }
                        | Op::IfGt { .. }
                        | Op::IfGe { .. }
                        | Op::IfNlt { .. }
                        | Op::IfNle { .. }
                        | Op::IfNgt { .. }
                        | Op::IfNge { .. }
                        | Op::IfStrictEq { .. }
                        | Op::IfStrictNe { .. }
                ) {
                    continue;
                }
                let err = t
                    .effect(&op, &label)
                    .err()
                    .or_else(|| t.op(&op, 64, &label, 0).err());
                if let Some(e) = err {
                    let what = e
                        .downcast_ref::<Unsupported>()
                        .map_or_else(|| format!("{e}"), |u| u.what.clone());
                    note(what, &label);
                }
            }
        }
    }
    Ok(found.into_iter().map(|(k, (n, at))| (k, n, at)).collect())
}
