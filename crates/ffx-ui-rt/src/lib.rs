//! The runtime the translated movies run on (`docs/formats/pc-ui-abc.md`,
//! "Runtime library"): AS3 values, objects with a by-name fallback, the
//! movie's class table, the display list with its timelines, `TextField`
//! text and width, `ExternalInterface`. Milestone 1 (`box*.swf`) subset.
//!
//! The host drives it on the game's tick clock (`IggyPlayerTickRS` ->
//! [`Rt::tick`]), never wall time. Generated code (`ffx-ui-abc`) calls the
//! `pub` methods marked "generated code".

// `o`, `f`, `d`, `m`: object, frame, display, matrix throughout; the
// definition structs mirror the SWF tags' flags.
#![allow(clippy::many_single_char_names, clippy::struct_excessive_bools)]

use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;

mod events;
mod flash_array;
mod flash_misc;
mod lang;

/// A translated method: `this`, the arguments (missing ones read as
/// `undefined`, as Iggy pads them).
pub type MethodFn = fn(&mut Rt, Value, &[Value]) -> AsResult<Value>;

/// A runtime error (`TypeError`, `ReferenceError` ...), with Flash's number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AsError(pub String);

impl fmt::Display for AsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AsError {}

pub type AsResult<T> = Result<T, AsError>;

/// UTF-16, as AS3 counts string positions.
pub type AsStr = Rc<[u16]>;

/// An object handle in the movie's arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObjRef(pub u32);

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Value {
    #[default]
    Undefined,
    Null,
    Bool(bool),
    /// A fast path of the one numeric space (`int`); `uint` is a `Number`.
    Int(i32),
    Number(f64),
    Str(AsStr),
    Object(ObjRef),
}

impl Value {
    #[must_use]
    pub fn str(s: &str) -> Self {
        Value::Str(s.encode_utf16().collect())
    }

    /// ECMA `ToBoolean` (objects are true).
    #[must_use]
    pub fn to_bool(&self) -> bool {
        match self {
            Value::Undefined | Value::Null => false,
            Value::Bool(b) => *b,
            Value::Int(i) => *i != 0,
            Value::Number(n) => *n != 0.0 && !n.is_nan(),
            Value::Str(s) => !s.is_empty(),
            Value::Object(_) => true,
        }
    }

    /// The string of a `Str`.
    #[must_use]
    pub fn as_string(&self) -> Option<String> {
        match self {
            Value::Str(s) => Some(String::from_utf16_lossy(s)),
            _ => None,
        }
    }
}

/// The game's side of `ExternalInterface.call`.
pub type Answer = Box<dyn FnMut(&str, &[Value]) -> Value>;

/// A missing argument reads as `undefined` (generated code).
#[must_use]
pub fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or_default()
}

/// A display matrix as SWF and Ruffle keep it: `f32` scale/skew, twip
/// translation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub tx: i32,
    pub ty: i32,
}

impl Matrix {
    pub const IDENTITY: Matrix = Matrix {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: 0,
        ty: 0,
    };

    /// A twip point, rounded to the twip as Flash does: ties to even
    /// (Ruffle's `round_to_i32`; 0.555 x 700 = 388.5 twips is 388), NaN and
    /// infinities 0, out of range `i32::MIN`.
    #[must_use]
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    pub fn point(&self, x: i32, y: i32) -> (i32, i32) {
        let (fx, fy) = (x as f32, y as f32);
        (
            round_to_i32(self.a * fx + self.c * fy).wrapping_add(self.tx),
            round_to_i32(self.b * fx + self.d * fy).wrapping_add(self.ty),
        )
    }

    /// The bounding box of a transformed rectangle.
    #[must_use]
    pub fn rect(&self, r: Rect) -> Rect {
        if !r.is_valid() {
            return Rect::INVALID;
        }
        let p = [
            self.point(r.x_min, r.y_min),
            self.point(r.x_min, r.y_max),
            self.point(r.x_max, r.y_min),
            self.point(r.x_max, r.y_max),
        ];
        Rect {
            x_min: p.iter().map(|q| q.0).min().unwrap_or(0),
            x_max: p.iter().map(|q| q.0).max().unwrap_or(0),
            y_min: p.iter().map(|q| q.1).min().unwrap_or(0),
            y_max: p.iter().map(|q| q.1).max().unwrap_or(0),
        }
    }
}

/// A twip rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x_min: i32,
    pub x_max: i32,
    pub y_min: i32,
    pub y_max: i32,
}

impl Rect {
    pub const INVALID: Rect = Rect {
        x_min: i32::MAX,
        x_max: i32::MIN,
        y_min: i32::MAX,
        y_max: i32::MIN,
    };

    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.x_min <= self.x_max && self.y_min <= self.y_max
    }

    #[must_use]
    pub fn union(self, o: Rect) -> Rect {
        if !self.is_valid() {
            return o;
        }
        if !o.is_valid() {
            return self;
        }
        Rect {
            x_min: self.x_min.min(o.x_min),
            x_max: self.x_max.max(o.x_max),
            y_min: self.y_min.min(o.y_min),
            y_max: self.y_max.max(o.y_max),
        }
    }

    #[must_use]
    pub fn width(&self) -> i32 {
        if self.is_valid() {
            self.x_max - self.x_min
        } else {
            0
        }
    }

    #[must_use]
    pub fn height(&self) -> i32 {
        if self.is_valid() {
            self.y_max - self.y_min
        } else {
            0
        }
    }
}

/// A colour transform as the SWF carries it: multipliers in 8.8 fixed
/// point (`Fixed8` raw, 256 = 1.0) and additive terms, r, g, b, a.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorTransform {
    pub mult: [i16; 4],
    pub add: [i16; 4],
}

impl ColorTransform {
    pub const IDENTITY: Self = Self {
        mult: [256; 4],
        add: [0; 4],
    };
}

impl Default for ColorTransform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// A display filter as the SWF carries it (raw fixed-point values:
/// `Fixed16` for blur, angle and distance, `Fixed8` for strength; colours
/// r, g, b, a; the flags byte as stored).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Filter {
    DropShadow {
        color: [u8; 4],
        blur_x: i32,
        blur_y: i32,
        angle: i32,
        distance: i32,
        strength: i16,
        flags: u8,
    },
    Blur {
        blur_x: i32,
        blur_y: i32,
        flags: u8,
    },
    Glow {
        color: [u8; 4],
        blur_x: i32,
        blur_y: i32,
        strength: i16,
        flags: u8,
    },
    Bevel {
        shadow: [u8; 4],
        highlight: [u8; 4],
        blur_x: i32,
        blur_y: i32,
        angle: i32,
        distance: i32,
        strength: i16,
        flags: u8,
    },
    ColorMatrix([f32; 20]),
}

/// What a `PlaceObject` sets besides the character: each field only when
/// the tag carries it.
#[derive(Debug, Clone, Copy, Default)]
pub struct Fields {
    pub matrix: Option<Matrix>,
    pub color: Option<ColorTransform>,
    pub ratio: Option<u16>,
    /// `BlendMode` as stored (0 and 1 normal, 2 layer .. 14 hardlight).
    pub blend: Option<u8>,
    /// Only from SWF 11 on (older players ignore the flag).
    pub visible: Option<bool>,
    pub filters: Option<&'static [Filter]>,
    /// Set on the first placement only.
    pub clip_depth: Option<i32>,
}

impl Fields {
    /// A tag that sets nothing but the character.
    pub const NONE: Fields = Fields {
        matrix: None,
        color: None,
        ratio: None,
        blend: None,
        visible: None,
        filters: None,
        clip_depth: None,
    };

    /// Merges a later tag's fields over these (Flash's goto merge).
    fn merge(&mut self, n: &Fields) {
        self.matrix = n.matrix.or(self.matrix);
        self.color = n.color.or(self.color);
        self.ratio = n.ratio.or(self.ratio);
        self.blend = n.blend.or(self.blend);
        self.visible = n.visible.or(self.visible);
        self.filters = n.filters.or(self.filters);
    }

    /// A placement met while rewinding: every field but visibility, name
    /// and clip depth gets its default when the tag leaves it out.
    fn rewind_defaults(&mut self) {
        self.matrix.get_or_insert(Matrix::IDENTITY);
        self.color.get_or_insert(ColorTransform::IDENTITY);
        self.ratio.get_or_insert(0);
        self.blend.get_or_insert(0);
        self.filters.get_or_insert(&[]);
    }
}

/// One timeline tag of a frame.
#[derive(Debug, Clone, Copy)]
pub enum FrameTag {
    /// `PlaceObject2/3`: `id` 0 modifies the object at `depth`; `replace`
    /// (with an id) keeps the object and changes a shape's character.
    Place {
        depth: i32,
        id: u16,
        replace: bool,
        name: Option<&'static str>,
        fields: Fields,
    },
    Remove {
        depth: i32,
    },
}

/// A fill or gradient matrix as the SWF carries it: `Fixed16` raw scale and
/// skew (full precision, unlike [`Matrix`]), twip translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FillMatrix {
    pub a: i32,
    pub b: i32,
    pub c: i32,
    pub d: i32,
    pub tx: i32,
    pub ty: i32,
}

/// A fill style (colours r, g, b, a).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillDef {
    Solid([u8; 4]),
    Gradient {
        /// 0 linear, 1 radial, 2 focal.
        kind: u8,
        matrix: FillMatrix,
        /// 0 pad, 1 reflect, 2 repeat.
        spread: u8,
        /// 0 RGB, 1 linear RGB.
        interpolation: u8,
        /// (ratio 0..255, colour).
        records: &'static [(u8, [u8; 4])],
        /// `Fixed8` raw (focal gradients; 0 otherwise).
        focal: i16,
    },
    Bitmap {
        id: u16,
        matrix: FillMatrix,
        smoothed: bool,
        repeating: bool,
    },
}

/// A line style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineDef {
    /// Twips.
    pub width: i32,
    pub fill: FillDef,
    /// 0 round, 1 none, 2 square.
    pub start_cap: u8,
    pub end_cap: u8,
    /// 0 round, 1 bevel, 2 miter.
    pub join: u8,
    /// `Fixed8` raw miter limit (miter joins; 0 otherwise).
    pub miter: i16,
    /// Bit 0 pixel hinting, 1 no vertical scale, 2 no horizontal scale,
    /// 3 no close.
    pub flags: u8,
}

/// One shape record (twips; edges are deltas from the pen).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeRecord {
    Style {
        move_to: Option<(i32, i32)>,
        fill0: Option<u32>,
        fill1: Option<u32>,
        line: Option<u32>,
    },
    Line {
        dx: i32,
        dy: i32,
    },
    Curve {
        cdx: i32,
        cdy: i32,
        adx: i32,
        ady: i32,
    },
}

/// `DefineMorphShape`/`DefineMorphShape2`: the start and end shapes; the
/// fill and line styles in (start, end) pairs.
#[derive(Debug)]
pub struct MorphDef {
    pub start_bounds: Rect,
    pub end_bounds: Rect,
    pub start_edge_bounds: Rect,
    pub end_edge_bounds: Rect,
    pub fills: &'static [(FillDef, FillDef)],
    pub lines: &'static [(LineDef, LineDef)],
    pub start: &'static [ShapeRecord],
    pub end: &'static [ShapeRecord],
}

impl MorphDef {
    /// The shape at `ratio` (0 start .. 65535 end) as records, built the way
    /// Ruffle's `MorphShapeStatic::build_morph_frame` builds it (points
    /// lerped in `f32` and rounded to the twip, a straight edge paired with
    /// a curve taken as a curve with its control at the midpoint).
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    pub fn records_at(&self, ratio: u16) -> Vec<ShapeRecord> {
        let b = f32::from(ratio) / 65535.0;
        let a = 1.0 - b;
        let lerp = |s: i32, e: i32| (s as f32 * a + e as f32 * b).round() as i32;
        let lp = |s: (i32, i32), e: (i32, i32)| (lerp(s.0, e.0), lerp(s.1, e.1));
        let mv = |r: &ShapeRecord, m: Option<(i32, i32)>| match *r {
            ShapeRecord::Style {
                fill0, fill1, line, ..
            } => ShapeRecord::Style {
                move_to: m,
                fill0,
                fill1,
                line,
            },
            other => other,
        };
        let mut out = Vec::with_capacity(self.start.len());
        let (mut sp, mut ep) = ((0, 0), (0, 0));
        let (mut i, mut j) = (0, 0);
        while let (Some(s), Some(e)) = (self.start.get(i), self.end.get(j)) {
            match (s, e) {
                (
                    ShapeRecord::Style { move_to: sm, .. },
                    ShapeRecord::Style { move_to: em, .. },
                ) => {
                    let mut m = *sm;
                    if sm.is_some() || em.is_some() {
                        if let Some(p) = sm {
                            sp = *p;
                        }
                        if let Some(p) = em {
                            ep = *p;
                        }
                        m = Some(lp(sp, ep));
                    }
                    out.push(mv(s, m));
                    i += 1;
                    j += 1;
                }
                (ShapeRecord::Style { move_to: sm, .. }, _) => {
                    let mut m = None;
                    if let Some(p) = sm {
                        sp = *p;
                        m = Some(lp(sp, ep));
                    }
                    out.push(mv(s, m));
                    i += 1;
                }
                (_, ShapeRecord::Style { move_to: em, .. }) => {
                    let mut m = None;
                    if let Some(p) = em {
                        ep = *p;
                        m = Some(lp(sp, ep));
                    }
                    out.push(mv(e, m));
                    // Ruffle advances the end pen by the start's edge here
                    ep = pen_after(ep, s);
                    j += 1;
                }
                _ => {
                    let pen = lp(sp, ep);
                    // (control, anchor) of each side, absolute
                    let ends = |p: (i32, i32), r: &ShapeRecord| match *r {
                        ShapeRecord::Line { dx, dy } => {
                            ((p.0 + dx / 2, p.1 + dy / 2), (p.0 + dx, p.1 + dy))
                        }
                        ShapeRecord::Curve { cdx, cdy, adx, ady } => {
                            let c = (p.0 + cdx, p.1 + cdy);
                            (c, (c.0 + adx, c.1 + ady))
                        }
                        ShapeRecord::Style { .. } => (p, p),
                    };
                    let (sc, sa) = ends(sp, s);
                    let (ec, ea) = ends(ep, e);
                    let anchor = lp(sa, ea);
                    if let (ShapeRecord::Line { .. }, ShapeRecord::Line { .. }) = (s, e) {
                        out.push(ShapeRecord::Line {
                            dx: anchor.0 - pen.0,
                            dy: anchor.1 - pen.1,
                        });
                    } else {
                        let control = lp(sc, ec);
                        out.push(ShapeRecord::Curve {
                            cdx: control.0 - pen.0,
                            cdy: control.1 - pen.1,
                            adx: anchor.0 - control.0,
                            ady: anchor.1 - control.1,
                        });
                    }
                    sp = pen_after(sp, s);
                    ep = pen_after(ep, e);
                    i += 1;
                    j += 1;
                }
            }
        }
        out
    }

    /// The bounds at `ratio` (Ruffle's engine bounds of a morph shape).
    #[must_use]
    pub fn bounds(&self, ratio: u16) -> Rect {
        shape_bounds(&self.records_at(ratio))
    }
}

fn pen_after(p: (i32, i32), r: &ShapeRecord) -> (i32, i32) {
    match *r {
        ShapeRecord::Line { dx, dy } => (p.0 + dx, p.1 + dy),
        ShapeRecord::Curve { cdx, cdy, adx, ady } => (p.0 + cdx + adx, p.1 + cdy + ady),
        ShapeRecord::Style { move_to, .. } => move_to.unwrap_or(p),
    }
}

/// Ruffle's `calculate_shape_bounds`: the pen positions, and per curve
/// the bounds `quadratic_curve_bounds` gives (in pixels, back to twips by
/// truncation; Ruffle passes the curve's anchor as its start, so the
/// extremum is the anchor-control midpoint). No stroke widths.
/// [`Rect::INVALID`] when empty.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn shape_bounds(records: &[ShapeRecord]) -> Rect {
    fn px(t: i32) -> f64 {
        f64::from(t) / 20.0
    }
    fn tw(p: f64) -> i32 {
        (p * 20.0) as i32
    }
    let mut r = Rect::INVALID;
    let mut add = |x: i32, y: i32| {
        r.x_min = r.x_min.min(x);
        r.x_max = r.x_max.max(x);
        r.y_min = r.y_min.min(y);
        r.y_max = r.y_max.max(y);
    };
    let mut cur = (0, 0);
    for rec in records {
        match *rec {
            ShapeRecord::Style { move_to, .. } => {
                if let Some(p) = move_to {
                    cur = p;
                    add(cur.0, cur.1);
                }
            }
            ShapeRecord::Line { dx, dy } => {
                cur = (cur.0 + dx, cur.1 + dy);
                add(cur.0, cur.1);
            }
            ShapeRecord::Curve { cdx, cdy, adx, ady } => {
                let c = (cur.0 + cdx, cur.1 + cdy);
                cur = (c.0 + adx, c.1 + ady);
                let axis = |from: i32, control: i32, anchor: i32| {
                    let (f, c, a) = (px(from), px(control), px(anchor));
                    let (mut lo, mut hi) = (f.min(a), f.max(a));
                    if c < lo || c > hi {
                        let t = ((f - c) / (f - c * 2.0 + a)).clamp(0.0, 1.0);
                        let s = 1.0 - t;
                        let q = s * s * f + (s * 2.0) * t * c + t * t * a;
                        lo = lo.min(q);
                        hi = hi.max(q);
                    }
                    (tw(lo), tw(hi))
                };
                let (x0, x1) = axis(cur.0, c.0, cur.0);
                let (y0, y1) = axis(cur.1, c.1, cur.1);
                add(x0, y0);
                add(x1, y1);
            }
        }
    }
    if r.x_max < r.x_min || r.y_max < r.y_min {
        Rect::INVALID
    } else {
        r
    }
}

#[derive(Debug)]
pub struct TimelineDef {
    pub frames: &'static [&'static [FrameTag]],
    /// (label, 1-based frame).
    pub labels: &'static [(&'static str, u16)],
}

#[derive(Debug)]
pub struct EditTextDef {
    pub bounds: Rect,
    pub font: u16,
    /// Font size, twips.
    pub height: i32,
    pub text: &'static str,
    /// Not `useOutlines`: a device font (the font's advances are rounded to
    /// whole pixels, Flash's device-text rule).
    pub device: bool,
    pub auto_size: bool,
    pub html: bool,
    pub word_wrap: bool,
}

#[derive(Debug)]
pub struct FontDef {
    /// Em square: 1024 (`DefineFont2`) or 20480 (`DefineFont3`).
    pub scale: f32,
    /// (code unit, advance in font units), sorted by code.
    pub advances: &'static [(u16, u16)],
    /// (left, right, adjustment in font units).
    pub kerning: &'static [(u16, u16, i32)],
}

#[derive(Debug)]
pub struct ClassDef {
    pub name: &'static str,
    pub local: &'static str,
    pub super_name: &'static str,
    /// Implemented (for an interface: extended) interfaces, local names.
    pub interfaces: &'static [&'static str],
    pub dynamic: bool,
    /// (name, type local name, default), trait order.
    pub slots: &'static [Slot],
    pub methods: &'static [(&'static str, MethodFn)],
    pub init: MethodFn,
    pub cinit: MethodFn,
    /// Instance getters and setters, by name.
    pub getters: &'static [(&'static str, MethodFn)],
    pub setters: &'static [(&'static str, MethodFn)],
    /// Static methods (on the class object).
    pub statics: &'static [(&'static str, MethodFn)],
    /// Static (class) fields with their defaults, trait order.
    pub static_slots: &'static [Slot],
}

/// One translated movie (generated, `ffx-ui-native`).
#[derive(Debug)]
pub struct MovieDef {
    pub name: &'static str,
    pub frame_rate: f64,
    pub root: TimelineDef,
    pub sprites: &'static [(u16, TimelineDef)],
    /// Shapes, static text and bitmaps: their bounds.
    pub statics: &'static [(u16, Rect)],
    /// Morph shapes: bounds at the object's ratio.
    pub morphs: &'static [(u16, MorphDef)],
    pub texts: &'static [(u16, EditTextDef)],
    pub fonts: &'static [(u16, FontDef)],
    /// `SymbolClass`: character id -> class name (0: the document class).
    pub symbols: &'static [(u16, &'static str)],
    /// In ABC class order (`newclass` indices).
    pub classes: &'static [ClassDef],
    /// Script initializers, in order.
    /// Script initializers and the names each defines: the last runs at
    /// load, the others when one of their names is first looked up (AVM2).
    pub scripts: &'static [(MethodFn, &'static [&'static str])],
    /// Each script's `var`s with their defaults (parallel to `scripts`).
    pub script_slots: &'static [&'static [Slot]],
}

/// An `ExternalInterface.call` the movie made.
#[derive(Debug, Clone, PartialEq)]
pub struct CallOut {
    pub name: String,
    pub args: Vec<Value>,
}

/// One display object of the tree (the comparison with Ruffle).
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    /// Names from the root, `/`-joined (depth numbers for unnamed ones).
    pub path: String,
    pub id: u16,
    pub depth: i32,
    pub name: String,
    pub matrix: Matrix,
    pub text: Option<String>,
    pub text_width: Option<f64>,
    pub width: f64,
    /// A clip's current frame (1-based).
    pub frame: Option<u16>,
    pub color: ColorTransform,
    /// 0: not a mask.
    pub clip_depth: i32,
    pub visible: bool,
    pub blend: u8,
    pub ratio: u16,
    pub filters: Vec<Filter>,
}

struct Clip {
    timeline: Option<&'static TimelineDef>,
    frame: u16,
    playing: bool,
    /// A goto from code (frame script, callback, listener) holds the
    /// playhead for the next tick: Ruffle's `run_inner_goto_frame` sets
    /// `skip_next_enter_frame` on every explicit AS3 goto in a SWF of
    /// version 9 or lower (all 18 compared runs agree with it).
    skip: bool,
    children: BTreeMap<i32, u32>,
    scripts: BTreeMap<u16, Value>,
}

enum DKind {
    Clip(Clip),
    Text {
        def: &'static EditTextDef,
        text: Vec<u16>,
        bounds: Rect,
        /// Font size (twips) and kerning of the text format.
        size: i32,
        kerning: bool,
    },
    Static(Rect),
}

struct Disp {
    id: u16,
    depth: i32,
    name: String,
    matrix: Matrix,
    color: ColorTransform,
    clip_depth: i32,
    visible: bool,
    blend: u8,
    ratio: u16,
    filters: &'static [Filter],
    /// Set by a script transform: the timeline no longer moves it (AS3).
    script: bool,
    removed: bool,
    parent: Option<u32>,
    place_frame: u16,
    kind: DKind,
}

impl Disp {
    /// `new MovieClip()`: no character, no timeline.
    fn empty(name: String) -> Self {
        Disp {
            id: 0,
            depth: 0,
            name,
            matrix: Matrix::IDENTITY,
            color: ColorTransform::default(),
            clip_depth: 0,
            visible: true,
            blend: 0,
            ratio: 0,
            filters: &[],
            script: false,
            removed: false,
            parent: None,
            place_frame: 0,
            kind: DKind::Clip(Clip {
                timeline: None,
                frame: 1,
                playing: false,
                skip: false,
                children: BTreeMap::new(),
                scripts: BTreeMap::new(),
            }),
        }
    }
}

enum Kind {
    Global,
    Display(Box<Disp>),
    MovieClass(#[allow(dead_code)] usize),
    BuiltinClass(&'static str),
    /// An instance of a builtin class the event model keeps in side
    /// tables (`Event`, `Timer`, `EventDispatcher`, the stage).
    Instance(&'static str),
    Method {
        f: MethodFn,
        this: Value,
    },
    Builtin {
        name: &'static str,
        this: Value,
    },
    /// `new Object` or `{..}`, or an instance of a movie class not on the display list.
    Plain,
    Array(Vec<Value>),
    /// A closure (`newfunction`) with its captured scope chain.
    Function {
        f: MethodFn,
        scope: Vec<Value>,
    },
    /// A method's activation object: its slot names and types.
    Activation(&'static [Slot]),
}

struct Object {
    class: Option<usize>,
    kind: Kind,
    slots: Vec<Value>,
    dynamic: Vec<(String, Value)>,
}

const BUILTIN_CLASSES: &[&str] = &[
    "Object",
    "EventDispatcher",
    "DisplayObject",
    "InteractiveObject",
    "DisplayObjectContainer",
    "Sprite",
    "MovieClip",
    "Shape",
    "TextField",
    "ExternalInterface",
    "Array",
    "Class",
    "Event",
    "MouseEvent",
    "KeyboardEvent",
    "TimerEvent",
    "IOErrorEvent",
    "EventPhase",
    "Keyboard",
    "Mouse",
    "Timer",
    "Rectangle",
    "Point",
    "Math",
    "ColorMatrixFilter",
    "DropShadowFilter",
    "GlowFilter",
    "BlurFilter",
];
const CLIP_METHODS: &[&str] = &[
    "addFrameScript",
    "gotoAndPlay",
    "gotoAndStop",
    "play",
    "stop",
];

fn type_error(n: u32, what: &str) -> AsError {
    AsError(format!("TypeError: Error #{n}: {what}"))
}

fn reference_error(n: u32, what: &str) -> AsError {
    AsError(format!("ReferenceError: Error #{n}: {what}"))
}

/// A movie being played.
pub struct Rt {
    movie: &'static MovieDef,
    objs: Vec<Object>,
    global: u32,
    root: Option<u32>,
    builtin_objs: BTreeMap<&'static str, u32>,
    class_objs: Vec<Option<u32>>,
    callbacks: BTreeMap<String, Value>,
    calls: Vec<CallOut>,
    /// Answers `ExternalInterface.call` (the game's callback); `undefined`
    /// when unset.
    pub answer: Option<Answer>,
    pending: Vec<(u32, u16)>,
    instances: u32,
    /// Errors that ended a frame script or callback (logged, play goes on:
    /// the first guess at Iggy's behaviour, docs "Methods").
    pub errors: Vec<String>,
    /// `getTimer`: the sum of the tick times (the Ruffle fork's deterministic clock).
    clock_ms: f64,
    /// Scripts whose initializer has started.
    scripts_run: Vec<bool>,
    /// The scope chain of the closure being entered (`take_closure_scope`).
    closure_scope: Vec<Value>,
    /// Listeners, events, timers (`events.rs`).
    ev: events::Events,
}

impl Rt {
    #[must_use]
    pub fn new(movie: &'static MovieDef) -> Self {
        let mut rt = Rt {
            movie,
            objs: Vec::new(),
            global: 0,
            root: None,
            builtin_objs: BTreeMap::new(),
            class_objs: vec![None; movie.classes.len()],
            callbacks: BTreeMap::new(),
            calls: Vec::new(),
            answer: None,
            pending: Vec::new(),
            instances: 0,
            errors: Vec::new(),
            clock_ms: 0.0,
            scripts_run: vec![false; movie.scripts.len()],
            closure_scope: Vec::new(),
            ev: events::Events::default(),
        };
        rt.global = rt.alloc(None, Kind::Global);
        rt
    }

    fn alloc(&mut self, class: Option<usize>, kind: Kind) -> u32 {
        let slots = class.map_or_else(Vec::new, |c| {
            self.chain(c)
                .iter()
                .rev()
                .flat_map(|&k| self.movie.classes[k].slots.iter())
                .map(|(_, t, lit)| slot_init(t, *lit))
                .collect()
        });
        self.objs.push(Object {
            class,
            kind,
            slots,
            dynamic: Vec::new(),
        });
        u32::try_from(self.objs.len() - 1).expect("arena")
    }

    fn obj(&mut self, class: Option<usize>, kind: Kind) -> Value {
        Value::Object(ObjRef(self.alloc(class, kind)))
    }

    /// The class and its movie superclasses, most derived first.
    fn chain(&self, c: usize) -> Vec<usize> {
        let mut out = vec![c];
        let mut cur = c;
        while let Some(s) = self
            .movie
            .classes
            .iter()
            .position(|k| k.local == self.movie.classes[cur].super_name)
        {
            if out.contains(&s) {
                break;
            }
            out.push(s);
            cur = s;
        }
        out
    }

    fn slot_index(&self, c: usize, name: &str) -> Option<usize> {
        let mut off = 0;
        for k in self.chain(c).into_iter().rev() {
            let slots = self.movie.classes[k].slots;
            if let Some(i) = slots.iter().rposition(|(n, _, _)| *n == name) {
                return Some(off + i);
            }
            off += slots.len();
        }
        None
    }

    fn slot_type(&self, c: usize, name: &str) -> &'static str {
        self.chain(c)
            .iter()
            .find_map(|&k| {
                self.movie.classes[k]
                    .slots
                    .iter()
                    .find(|(n, _, _)| *n == name)
                    .map(|(_, t, _)| *t)
            })
            .unwrap_or("*")
    }

    fn method_of(&self, c: usize, name: &str) -> Option<MethodFn> {
        self.chain(c).iter().find_map(|&k| {
            self.movie.classes[k]
                .methods
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, f)| *f)
        })
    }

    fn disp(&self, o: u32) -> Option<&Disp> {
        match &self.objs[o as usize].kind {
            Kind::Display(d) => Some(d),
            _ => None,
        }
    }

    fn disp_mut(&mut self, o: u32) -> Option<&mut Disp> {
        match &mut self.objs[o as usize].kind {
            Kind::Display(d) => Some(d),
            _ => None,
        }
    }

    fn clip_mut(&mut self, o: u32) -> Option<&mut Clip> {
        match self.disp_mut(o).map(|d| &mut d.kind) {
            Some(DKind::Clip(c)) => Some(c),
            _ => None,
        }
    }

    fn clip(&self, o: u32) -> Option<&Clip> {
        match self.disp(o).map(|d| &d.kind) {
            Some(DKind::Clip(c)) => Some(c),
            _ => None,
        }
    }

    // ---- host interface ----

    /// One frame (`IggyPlayerTickRS`); the first builds the root and runs
    /// its first frame's scripts (`IggyPlayerInitializeAndTickRS`).
    pub fn tick(&mut self) {
        self.clock_ms += 1000.0 / self.movie.frame_rate;
        if self.root.is_none() {
            if let Some(last) = self.movie.scripts.len().checked_sub(1) {
                self.run_script(last);
            }
            match self.instantiate(0, None, 0, 1, Some("root1"), &Fields::default()) {
                Ok(r) => self.root = Some(r),
                Err(e) => self.errors.push(format!("root: {e}")),
            }
        } else {
            for o in self.clips() {
                if self.attached(o) {
                    self.advance(o);
                }
            }
            self.broadcast("enterFrame");
        }
        self.broadcast("frameConstructed");
        self.run_pending();
        self.broadcast("exitFrame");
        self.run_timers(1000.0 / self.movie.frame_rate);
    }

    /// `IggyPlayerCallFunctionRS`: `None` when the movie has not registered
    /// `name`.
    pub fn call(&mut self, name: &str, args: &[Value]) -> Option<AsResult<Value>> {
        let f = self.callbacks.get(name)?.clone();
        let r = self.call_value(&f, &Value::Null, args);
        self.run_pending();
        Some(r)
    }

    /// `IggyPlayerGotoFrameRS(frame, stop)` on the root (0-based frame).
    pub fn goto_frame(&mut self, frame: u32, stop: bool) {
        if let Some(r) = self.root {
            self.goto(r, u16::try_from(frame + 1).unwrap_or(u16::MAX));
            if let Some(c) = self.clip_mut(r) {
                c.playing = !stop;
            }
            self.run_pending();
        }
    }

    /// The `ExternalInterface.call`s made since the last take.
    pub fn take_calls(&mut self) -> Vec<CallOut> {
        std::mem::take(&mut self.calls)
    }

    /// The display tree, depth first, children by depth.
    #[must_use]
    pub fn snapshot(&self) -> Vec<Node> {
        let mut out = Vec::new();
        if let Some(r) = self.root {
            self.walk(r, "root", &mut out);
        }
        out
    }

    fn walk(&self, o: u32, path: &str, out: &mut Vec<Node>) {
        let Some(d) = self.disp(o) else { return };
        let (text, text_width) = match &d.kind {
            DKind::Text { text, .. } => (
                Some(String::from_utf16_lossy(text)),
                Some(f64::from(self.text_width(o)) / 20.0),
            ),
            _ => (None, None),
        };
        out.push(Node {
            path: path.to_owned(),
            id: d.id,
            depth: d.depth,
            name: d.name.clone(),
            matrix: d.matrix,
            text,
            text_width,
            width: self.width(o),
            frame: match &d.kind {
                DKind::Clip(c) => Some(c.frame),
                _ => None,
            },
            color: d.color,
            clip_depth: d.clip_depth,
            visible: d.visible,
            blend: d.blend,
            ratio: d.ratio,
            filters: d.filters.to_vec(),
        });
        if let DKind::Clip(c) = &d.kind {
            for (&depth, &k) in &c.children {
                let n = self.disp(k).map_or(String::new(), |x| x.name.clone());
                let seg = if n.starts_with("instance") || n.is_empty() {
                    format!("@{}", self.disp(k).map_or(depth, |d| d.depth))
                } else {
                    n
                };
                self.walk(k, &format!("{path}/{seg}"), out);
            }
        }
    }

    // ---- timeline ----

    fn timeline_of(&self, id: u16) -> Option<&'static TimelineDef> {
        if id == 0 {
            return Some(&self.movie.root);
        }
        self.movie
            .sprites
            .iter()
            .find(|(k, _)| *k == id)
            .map(|(_, t)| t)
    }

    fn class_for(&self, id: u16) -> Option<usize> {
        let name = self.movie.symbols.iter().find(|(k, _)| *k == id)?.1;
        self.movie.classes.iter().position(|c| c.name == name)
    }

    fn instantiate(
        &mut self,
        id: u16,
        parent: Option<u32>,
        depth: i32,
        place_frame: u16,
        name: Option<&str>,
        fields: &Fields,
    ) -> AsResult<u32> {
        let timeline = self.timeline_of(id);
        let kind = if let Some(t) = timeline {
            DKind::Clip(Clip {
                timeline: Some(t),
                frame: 1,
                playing: true,
                skip: false,
                children: BTreeMap::new(),
                scripts: BTreeMap::new(),
            })
        } else if let Some((_, def)) = self.movie.texts.iter().find(|(k, _)| *k == id) {
            {
                let (text, size, kerning) = if def.html {
                    html_text(def.text, def.height)
                } else {
                    (def.text.to_owned(), def.height, false)
                };
                DKind::Text {
                    def,
                    text: text.encode_utf16().collect(),
                    bounds: def.bounds,
                    size,
                    kerning,
                }
            }
        } else {
            DKind::Static(
                self.movie
                    .statics
                    .iter()
                    .find(|(k, _)| *k == id)
                    .map_or(Rect::INVALID, |(_, r)| *r),
            )
        };
        let name = name.map_or_else(
            || {
                self.instances += 1;
                format!("instance{}", self.instances)
            },
            str::to_owned,
        );
        let class = if timeline.is_some() {
            self.class_for(id)
        } else {
            None
        };
        if let Some(c) = class {
            self.ensure_class(c);
        }
        let o = self.alloc(
            class,
            Kind::Display(Box::new(Disp {
                id,
                depth,
                name: name.clone(),
                matrix: fields.matrix.unwrap_or(Matrix::IDENTITY),
                color: fields.color.unwrap_or_default(),
                clip_depth: fields.clip_depth.unwrap_or(0),
                visible: fields.visible.unwrap_or(true),
                blend: fields.blend.unwrap_or(0),
                ratio: fields.ratio.unwrap_or(0),
                filters: fields.filters.unwrap_or(&[]),
                script: false,
                removed: false,
                parent,
                place_frame,
                kind,
            })),
        );
        if parent.is_none() && id == 0 && self.root.is_none() {
            // the root is on the stage while its children are built
            self.root = Some(o);
        }
        if let Some(p) = parent {
            if let Some(c) = self.clip_mut(p) {
                c.children.insert(depth, o);
            }
            self.bind(p, &name, Value::Object(ObjRef(o)));
        }
        if let Some(t) = timeline
            && let Some(f) = t.frames.first()
        {
            for tag in *f {
                self.apply(o, tag, 1)?;
            }
        }
        if let Some(c) = class {
            (self.movie.classes[c].init)(self, Value::Object(ObjRef(o)), &[])?;
        }
        if parent.is_some() || self.root == Some(o) {
            self.fire_added_only(o);
        }
        if timeline.is_some() {
            self.pending.push((o, 1));
        }
        Ok(o)
    }

    /// A named timeline child as a property of its parent: the declared
    /// slot, else a dynamic property.
    fn bind(&mut self, parent: u32, name: &str, v: Value) {
        if let Some(c) = self.objs[parent as usize].class
            && let Some(i) = self.slot_index(c, name)
        {
            self.objs[parent as usize].slots[i] = v;
            return;
        }
        set_dynamic(&mut self.objs[parent as usize].dynamic, name, v);
    }

    fn apply(&mut self, o: u32, tag: &FrameTag, frame: u16) -> AsResult<()> {
        match *tag {
            FrameTag::Place {
                depth,
                id,
                replace,
                name,
                fields,
            } => {
                let existing = self.clip(o).and_then(|c| c.children.get(&depth).copied());
                if id == 0 || replace {
                    // Modify, or Replace: the object stays (Flash's
                    // `apply_place_object`); a replace gives a shape its
                    // new character. Neither creates a missing object.
                    if let Some(k) = existing {
                        if replace {
                            self.replace_character(k, id, frame);
                        }
                        self.set_fields(k, &fields);
                    }
                } else {
                    if let Some(k) = existing {
                        self.remove(o, depth, k);
                    }
                    self.instantiate(id, Some(o), depth, frame, name, &fields)?;
                }
            }
            FrameTag::Remove { depth } => {
                if let Some(k) = self.clip(o).and_then(|c| c.children.get(&depth).copied()) {
                    self.remove(o, depth, k);
                }
            }
        }
        Ok(())
    }

    /// A tag's fields on a placed object, unless a script has transformed
    /// it (then the timeline leaves it alone, AS3). Name and clip depth are
    /// set by the first placement only.
    fn set_fields(&mut self, k: u32, f: &Fields) {
        let Some(d) = self.disp_mut(k) else { return };
        if d.script {
            return;
        }
        if let Some(m) = f.matrix {
            d.matrix = m;
        }
        if let Some(c) = f.color {
            d.color = c;
        }
        if let Some(r) = f.ratio {
            d.ratio = r;
        }
        if let Some(b) = f.blend {
            d.blend = b;
        }
        if let Some(v) = f.visible {
            d.visible = v;
        }
        if let Some(x) = f.filters {
            d.filters = x;
        }
    }

    /// `PlaceObject` replace: a shape, morph shape, static text or bitmap
    /// takes the new character; a clip or text field keeps its own. The placing frame
    /// becomes this one either way.
    fn replace_character(&mut self, k: u32, id: u16, frame: u16) {
        // a sprite or text field never replaces a shape's graphic
        let shared =
            self.timeline_of(id).is_some() || self.movie.texts.iter().any(|(c, _)| *c == id);
        let bounds = self
            .movie
            .statics
            .iter()
            .find(|(c, _)| *c == id)
            .map(|(_, r)| *r);
        if let Some(d) = self.disp_mut(k) {
            d.place_frame = frame;
            if let DKind::Static(r) = &mut d.kind
                && !shared
            {
                *r = bounds.unwrap_or(Rect::INVALID);
                d.id = id;
            }
        }
    }

    fn remove(&mut self, parent: u32, depth: i32, k: u32) {
        self.fire_removed(k);
        if let Some(c) = self.clip_mut(parent) {
            c.children.remove(&depth);
        }
        if let Some(d) = self.disp_mut(k) {
            d.removed = true;
        }
    }

    fn attached(&self, mut o: u32) -> bool {
        loop {
            let Some(d) = self.disp(o) else { return false };
            if d.removed {
                return false;
            }
            match d.parent {
                Some(p) => o = p,
                None => return true,
            }
        }
    }

    /// The clips of the tree, parents before children.
    fn clips(&self) -> Vec<u32> {
        let mut out = Vec::new();
        let mut stack: Vec<u32> = self.root.into_iter().collect();
        while let Some(o) = stack.pop() {
            if let Some(c) = self.clip(o) {
                out.push(o);
                stack.extend(c.children.values().rev());
            }
        }
        out
    }

    fn advance(&mut self, o: u32) {
        if let Some(c) = self.clip_mut(o)
            && std::mem::take(&mut c.skip)
        {
            return;
        }
        let Some(c) = self.clip(o) else { return };
        let n = c.timeline.map_or(1, |t| t.frames.len());
        if !c.playing || n <= 1 {
            return;
        }
        let next = if usize::from(c.frame) >= n {
            1
        } else {
            c.frame + 1
        };
        self.goto(o, next);
    }

    /// Moves a clip's playhead (1-based): forward runs the frames' tags,
    /// backward rebuilds the target frame and keeps the objects that are
    /// the same placement (same character, same placing frame).
    fn goto(&mut self, o: u32, target: u16) {
        let Some(c) = self.clip(o) else { return };
        let Some(t) = c.timeline else { return };
        let n = u16::try_from(t.frames.len()).unwrap_or(u16::MAX).max(1);
        let target = target.clamp(1, n);
        let cur = c.frame;
        if target == cur {
            return;
        }
        let mut errs = Vec::new();
        if target > cur {
            for f in cur + 1..=target {
                if let Some(c) = self.clip_mut(o) {
                    c.frame = f;
                }
                for tag in t.frames.get(usize::from(f) - 1).copied().unwrap_or(&[]) {
                    if let Err(e) = self.apply(o, tag, f) {
                        errs.push(e.0);
                    }
                }
            }
        } else {
            // the timeline's state at `target`: Flash's goto merge, every
            // placement's missing fields at their defaults but visibility
            let mut state: BTreeMap<i32, (u16, u16, Option<&'static str>, Fields)> =
                BTreeMap::new();
            for f in 1..=target {
                for tag in t.frames.get(usize::from(f) - 1).copied().unwrap_or(&[]) {
                    match *tag {
                        FrameTag::Place {
                            depth,
                            id,
                            replace,
                            name,
                            fields,
                        } => {
                            let mut n = fields;
                            if id != 0 && !replace {
                                n.rewind_defaults();
                            }
                            match state.get_mut(&depth) {
                                Some(s) => {
                                    if id != 0 {
                                        s.0 = id;
                                        s.1 = f;
                                    }
                                    s.3.merge(&n);
                                }
                                None if id != 0 && !replace => {
                                    state.insert(depth, (id, f, name, n));
                                }
                                None => {}
                            }
                        }
                        FrameTag::Remove { depth } => {
                            state.remove(&depth);
                        }
                    }
                }
            }
            let children: Vec<(i32, u32)> = self
                .clip(o)
                .map(|c| c.children.iter().map(|(a, b)| (*a, *b)).collect())
                .unwrap_or_default();
            for (depth, k) in children {
                let same = self.disp(k).is_some_and(|d| {
                    state
                        .get(&depth)
                        .is_some_and(|s| s.0 == d.id && s.1 == d.place_frame)
                });
                if same {
                    let fields = state[&depth].3;
                    self.set_fields(k, &fields);
                } else {
                    self.remove(o, depth, k);
                }
            }
            if let Some(c) = self.clip_mut(o) {
                c.frame = target;
            }
            for (depth, (id, f, name, fields)) in state {
                if self
                    .clip(o)
                    .is_some_and(|c| !c.children.contains_key(&depth))
                    && let Err(e) = self.instantiate(id, Some(o), depth, f, name, &fields)
                {
                    errs.push(e.0);
                }
            }
        }
        self.errors.extend(errs);
        self.pending.push((o, target));
    }

    /// Runs the queued frame scripts. Each batch runs in display-tree order,
    /// a parent before its children and siblings by depth (Ruffle's
    /// `run_frame_scripts`: own script, then the render list), not in the
    /// order the clips were placed: a child placed on its parent's new
    /// frame queues its frame 1 before the parent's frame is queued.
    /// Clips outside the tree keep their queue order, after it.
    fn run_pending(&mut self) {
        while !self.pending.is_empty() {
            let order = self.clips();
            let mut batch = std::mem::take(&mut self.pending);
            batch.sort_by_key(|(o, _)| order.iter().position(|k| k == o).unwrap_or(usize::MAX));
            for (o, f) in batch {
                self.run_frame_script(o, f);
            }
        }
    }

    fn run_frame_script(&mut self, o: u32, f: u16) {
        let script = self
            .clip(o)
            .filter(|c| c.frame == f)
            .and_then(|c| c.scripts.get(&f).cloned());
        if let Some(s) = script
            && let Err(e) = self.call_value(&s, &Value::Object(ObjRef(o)), &[])
        {
            self.errors.push(format!("frame {f}: {e}"));
        }
    }

    // ---- display properties ----

    fn local_bounds(&self, o: u32) -> Rect {
        match self.disp(o).map(|d| &d.kind) {
            Some(DKind::Static(r)) => {
                let d = self.disp(o).expect("display");
                self.movie
                    .morphs
                    .iter()
                    .find(|(k, _)| *k == d.id)
                    .map_or(*r, |(_, m)| m.start_bounds)
            }
            Some(DKind::Text { bounds, .. }) => *bounds,
            Some(DKind::Clip(c)) => c.children.values().fold(Rect::INVALID, |acc, &k| {
                let m = self.disp(k).map_or(Matrix::IDENTITY, |d| d.matrix);
                acc.union(m.rect(self.local_bounds(k)))
            }),
            None => Rect::INVALID,
        }
    }

    fn width(&self, o: u32) -> f64 {
        let m = self.disp(o).map_or(Matrix::IDENTITY, |d| d.matrix);
        f64::from(m.rect(self.local_bounds(o)).width()) / 20.0
    }

    /// `DisplayObject.width = value` as Flash (and Ruffle) do it: a new
    /// `scaleX` (`scaleY` kept), rotation and skew kept.
    #[allow(clippy::cast_possible_truncation, clippy::similar_names)]
    fn set_width(&mut self, o: u32, value: f64) {
        let lb = self.local_bounds(o);
        let ow = f64::from(lb.width()) / 20.0;
        let oh = f64::from(lb.height()) / 20.0;
        let Some(d) = self.disp_mut(o) else { return };
        let aspect = oh / ow;
        let (tsx, tsy) = if ow == 0.0 {
            (0.0, 0.0)
        } else {
            (value / ow, value / oh)
        };
        let m = d.matrix;
        let (a, b, c, dd) = (
            f64::from(m.a),
            f64::from(m.b),
            f64::from(m.c),
            f64::from(m.d),
        );
        let rot_x = b.atan2(a);
        let rot_y = (-c).atan2(dd);
        let prev_sx = (a * a + b * b).sqrt() * 100.0 / 100.0;
        let prev_sy = (c * c + dd * dd).sqrt() * 100.0 / 100.0;
        let rotation = rot_x.to_degrees();
        let skew = (rot_y - rot_x).to_degrees();
        let cos = rotation.to_radians().cos().abs();
        let sin = rotation.to_radians().sin().abs();
        let mut sx =
            aspect * (cos * tsx + sin * tsy) / ((cos + aspect * sin) * (aspect * cos + sin));
        let mut sy = (sin * prev_sx + aspect * cos * prev_sy) / (aspect * cos + sin);
        if !sx.is_finite() {
            sx = 0.0;
        }
        if !sy.is_finite() {
            sy = 0.0;
        }
        let ux = sx * 100.0 / 100.0;
        let uy = sy * 100.0 / 100.0;
        let r = rotation.to_radians();
        let r2 = (rotation + skew).to_radians();
        d.matrix.a = (r.cos() * ux) as f32;
        d.matrix.b = (r.sin() * ux) as f32;
        d.matrix.c = (-r2.sin() * uy) as f32;
        d.matrix.d = (r2.cos() * uy) as f32;
        d.script = true;
    }

    /// `TextField.textWidth` in twips: the widest line's sum of glyph
    /// advances from the field's font (`DefineFont3` layout advances),
    /// scaled by size / em and truncated to the twip per glyph; device
    /// text rounds each advance to a whole pixel and applies kerning. This
    /// is Flash Player's rule as Ruffle implements it (`font_like.rs`
    /// `evaluate`); Iggy's own layout code is not recovered yet (the
    /// drawing track, `docs/formats/iggy-draw.md`).
    #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
    fn text_width(&self, o: u32) -> i32 {
        let Some(DKind::Text {
            def,
            text,
            size,
            kerning,
            ..
        }) = self.disp(o).map(|d| &d.kind)
        else {
            return 0;
        };
        let Some((_, font)) = self.movie.fonts.iter().find(|(k, _)| *k == def.font) else {
            return 0;
        };
        let scale = *size as f32 / font.scale;
        let mut widest = 0;
        for line in text.split(|&c| c == u16::from(b'\r') || c == u16::from(b'\n')) {
            let (mut x, mut w) = (0i32, 0i32);
            for (i, &c) in line.iter().enumerate() {
                let Ok(g) = font.advances.binary_search_by_key(&c, |e| e.0) else {
                    continue;
                };
                let mut adv = i32::from(font.advances[g].1);
                if (def.device || *kerning)
                    && let Some(&n) = line.get(i + 1)
                    && let Some(k) = font.kerning.iter().find(|k| k.0 == c && k.1 == n)
                {
                    adv += k.2;
                }
                let tw = (adv as f32 * scale) as i32;
                let tw = if def.device {
                    ((f64::from(tw) / 20.0).round() * 20.0) as i32
                } else {
                    tw
                };
                w = w.max(x + tw);
                x += tw;
            }
            widest = widest.max(w);
        }
        widest
    }

    fn set_text(&mut self, o: u32, s: &[u16]) {
        let auto = matches!(self.disp(o).map(|d| &d.kind), Some(DKind::Text { def, .. }) if def.auto_size && !def.word_wrap);
        if let Some(DKind::Text { text, .. }) = self.disp_mut(o).map(|d| &mut d.kind) {
            *text = s.to_vec();
        }
        if auto {
            // autoSize LEFT: the field fits the text plus the 2-pixel gutters
            let w = self.text_width(o);
            if let Some(DKind::Text { bounds, .. }) = self.disp_mut(o).map(|d| &mut d.kind) {
                bounds.x_max = bounds.x_min + w + 80;
            }
        }
    }

    // ---- generated code ----

    /// `getlex`.
    ///
    /// # Errors
    /// `ReferenceError` #1065 for an unknown name.
    pub fn get_lex(&mut self, scope: &[Value], name: &str) -> AsResult<Value> {
        let o = self.find_prop_strict(scope, name)?;
        self.get_prop(&o, name)
    }

    /// `findproperty`: the innermost scope object with `name`, else the global.
    /// A name that resolves on the global and belongs to a script whose
    /// initializer has not run runs it first (AVM2 initializes a script on
    /// the first lookup of one of its traits from outside it), so a class
    /// named in another script's initializer or in a method exists, with its
    /// statics, before it is read. The global is always in a script
    /// initializer's scope and reports every script trait as present, so it
    /// cannot stop the search early.
    pub fn find_prop(&mut self, scope: &[Value], name: &str) -> Value {
        let g = Value::Object(ObjRef(self.global));
        for s in scope.iter().rev() {
            if let Value::Object(r) = s
                && *s != g
                && self.has_prop(r.0, name)
            {
                return s.clone();
            }
        }
        if let Some(i) = (0..self.movie.scripts.len())
            .find(|&i| !self.scripts_run[i] && self.movie.scripts[i].1.contains(&name))
        {
            self.run_script(i);
        }
        Value::Object(ObjRef(self.global))
    }

    /// `findpropstrict`.
    ///
    /// # Errors
    /// `ReferenceError` #1065 when no scope has `name`.
    pub fn find_prop_strict(&mut self, scope: &[Value], name: &str) -> AsResult<Value> {
        let o = self.find_prop(scope, name);
        if o == Value::Object(ObjRef(self.global)) && !self.has_prop(self.global, name) {
            return Err(reference_error(
                1065,
                &format!("Variable {name} is not defined."),
            ));
        }
        Ok(o)
    }

    /// A property by name: class traits, the builtin's own, then dynamic
    /// properties (`None`: absent).
    fn lookup(&mut self, o: u32, name: &str) -> Option<Value> {
        if let Some(r) = self.lang_get(o, name) {
            return Some(r.unwrap_or_else(|e| {
                self.errors.push(e.0);
                Value::Undefined
            }));
        }
        if let Some(c) = self.objs[o as usize].class {
            if let Some(i) = self.slot_index(c, name) {
                return Some(self.objs[o as usize].slots[i].clone());
            }
            if let Some(f) = self.method_of(c, name) {
                let this = Value::Object(ObjRef(o));
                return Some(self.obj(None, Kind::Method { f, this }));
            }
        }
        if let Some(v) = self.native_get(o, name) {
            return Some(v);
        }
        self.objs[o as usize]
            .dynamic
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }

    #[allow(clippy::cast_precision_loss)]
    pub(crate) fn native_get(&mut self, o: u32, name: &str) -> Option<Value> {
        if let Some(v) = self.misc_get(o, name) {
            return Some(v);
        }
        let this = Value::Object(ObjRef(o));
        if let Some(v) = self.event_get(o, name) {
            return Some(v);
        }
        match &self.objs[o as usize].kind {
            Kind::Global => {
                let n = *BUILTIN_CLASSES.iter().find(|n| **n == name)?;
                let k = if let Some(&k) = self.builtin_objs.get(n) {
                    k
                } else {
                    let k = self.alloc(None, Kind::BuiltinClass(n));
                    self.builtin_objs.insert(n, k);
                    k
                };
                Some(Value::Object(ObjRef(k)))
            }
            Kind::BuiltinClass("ExternalInterface") => match name {
                "addCallback" => Some(self.obj(
                    None,
                    Kind::Builtin {
                        name: "addCallback",
                        this,
                    },
                )),
                "call" => Some(self.obj(None, Kind::Builtin { name: "call", this })),
                "available" => Some(Value::Bool(true)),
                _ => None,
            },
            Kind::Display(d) => {
                let m = d.matrix;
                let v = match name {
                    "name" => Value::str(&d.name),
                    "x" => Value::Number(f64::from(m.tx) / 20.0),
                    "y" => Value::Number(f64::from(m.ty) / 20.0),
                    "visible" => Value::Bool(d.visible),
                    "alpha" => Value::Number(f64::from(d.color.mult[3]) / 256.0),
                    "parent" => d.parent.map_or(Value::Null, |p| Value::Object(ObjRef(p))),
                    _ => match (&d.kind, name) {
                        (DKind::Text { text, .. }, "text" | "htmlText") => {
                            Value::Str(text.as_slice().into())
                        }
                        (DKind::Clip(c), "currentFrame") => Value::Int(i32::from(c.frame)),
                        (DKind::Clip(c), "totalFrames") => Value::Int(
                            c.timeline
                                .map_or(1, |t| i32::try_from(t.frames.len()).unwrap_or(0)),
                        ),
                        (DKind::Clip(_), n) if CLIP_METHODS.contains(&n) => {
                            let n = *CLIP_METHODS.iter().find(|k| **k == n)?;
                            return Some(self.obj(None, Kind::Builtin { name: n, this }));
                        }
                        (_, "width") => return Some(Value::Number(self.width(o))),
                        (DKind::Text { .. }, "textWidth") => {
                            return Some(Value::Number(f64::from(self.text_width(o)) / 20.0));
                        }
                        _ => return None,
                    },
                };
                Some(v)
            }
            _ => None,
        }
    }

    /// `getproperty`.
    ///
    /// # Errors
    /// `TypeError` #1009 on `null`/`undefined`, `ReferenceError` #1069 for
    /// a missing property of a sealed object.
    pub fn get_prop(&mut self, v: &Value, name: &str) -> AsResult<Value> {
        let Value::Object(r) = v else {
            return match v {
                Value::Undefined | Value::Null => Err(type_error(
                    1009,
                    "Cannot access a property or method of a null object reference.",
                )),
                Value::Str(s) if name == "length" => {
                    Ok(Value::Int(i32::try_from(s.len()).unwrap_or(i32::MAX)))
                }
                _ => Ok(Value::Undefined),
            };
        };
        if let Some(x) = self.lookup(r.0, name) {
            return Ok(x);
        }
        if self.is_dynamic(r.0) {
            Ok(Value::Undefined)
        } else {
            Err(reference_error(
                1069,
                &format!("Property {name} not found."),
            ))
        }
    }

    fn is_dynamic(&self, o: u32) -> bool {
        let ob = &self.objs[o as usize];
        match ob.class {
            Some(c) => self.movie.classes[c].dynamic,
            None => {
                matches!(
                    &ob.kind,
                    Kind::Global
                        | Kind::Display(_)
                        | Kind::Plain
                        | Kind::Array(_)
                        | Kind::MovieClass(_)
                ) && !matches!(&ob.kind, Kind::Display(d) if !matches!(d.kind, DKind::Clip(_)))
            }
        }
    }

    /// `setproperty`.
    ///
    /// # Errors
    /// As [`Rt::get_prop`].
    #[allow(clippy::cast_possible_truncation)]
    pub fn set_prop(&mut self, v: &Value, name: &str, val: Value) -> AsResult<()> {
        let Value::Object(r) = v else {
            return Err(type_error(
                1009,
                "Cannot access a property or method of a null object reference.",
            ));
        };
        let o = r.0;
        if let Some(res) = self.misc_set(o, name, &val) {
            return res;
        }
        if let Some(res) = self.lang_set(o, name, val.clone()) {
            return res;
        }
        if let Some(res) = self.event_set(o, name, &val) {
            return res;
        }
        if let Some(c) = self.objs[o as usize].class
            && let Some(i) = self.slot_index(c, name)
        {
            let t = self.slot_type(c, name);
            let val = self.coerce(val, t)?;
            self.objs[o as usize].slots[i] = val;
            return Ok(());
        }
        let is_text = matches!(self.disp(o).map(|d| &d.kind), Some(DKind::Text { .. }));
        if self.disp(o).is_some() {
            match name {
                "width" => {
                    let w = self.to_number(&val)?;
                    self.set_width(o, w);
                    return Ok(());
                }
                "x" | "y" => {
                    let px = self.to_number(&val)?;
                    if let Some(d) = self.disp_mut(o) {
                        // Truncated toward zero, NaN to 0 (Ruffle's
                        // `Twips::from_pixels`): 657.25 px is 13145 twips,
                        // 657.2499... is 13144.
                        let t = (px * 20.0) as i32;
                        if name == "x" {
                            d.matrix.tx = t;
                        } else {
                            d.matrix.ty = t;
                        }
                        d.script = true;
                    }
                    return Ok(());
                }
                "visible" => {
                    let v = val.to_bool();
                    if let Some(d) = self.disp_mut(o) {
                        d.visible = v;
                    }
                    return Ok(());
                }
                "alpha" => {
                    let a = self.to_number(&val)?;
                    if let Some(d) = self.disp_mut(o) {
                        // `Fixed8::from_f64`: truncated, saturated
                        d.color.mult[3] = (a * 256.0) as i16;
                        d.script = true;
                    }
                    return Ok(());
                }
                "name" => {
                    let s = self.to_string(&val);
                    if let Some(d) = self.disp_mut(o) {
                        d.name = String::from_utf16_lossy(&s);
                    }
                    return Ok(());
                }
                "text" | "htmlText" if is_text => {
                    let s = self.to_string(&val);
                    self.set_text(o, &s);
                    return Ok(());
                }
                _ => {}
            }
        }
        if self.is_dynamic(o) {
            set_dynamic(&mut self.objs[o as usize].dynamic, name, val);
            Ok(())
        } else {
            Err(reference_error(
                1056,
                &format!("Cannot create property {name}."),
            ))
        }
    }

    /// `initproperty`.
    ///
    /// # Errors
    /// As [`Rt::set_prop`].
    pub fn init_prop(&mut self, v: &Value, name: &str, val: Value) -> AsResult<()> {
        self.set_prop(v, name, val)
    }

    /// `callproperty` / `callpropvoid`.
    ///
    /// # Errors
    /// The callee's, or `TypeError` #1006 for a value that is not a function.
    pub fn call_prop(&mut self, v: &Value, name: &str, args: &[Value]) -> AsResult<Value> {
        if let Value::Str(s) = v
            && let Some(r) = self.string_method(s, name, args)
        {
            return r;
        }
        if let Value::Object(r) = v
            && let Some(c) = self.objs[r.0 as usize].class
            && let Some(f) = self.method_of(c, name)
        {
            return f(self, v.clone(), args);
        }
        let f = self.get_prop(v, name)?;
        self.call_value(&f, v, args).map_err(|e| {
            if e.0.contains("#1006") {
                type_error(1006, &format!("{name} is not a function."))
            } else {
                e
            }
        })
    }

    pub fn call_value(&mut self, f: &Value, this: &Value, args: &[Value]) -> AsResult<Value> {
        let Value::Object(r) = f else {
            return Err(type_error(1006, "value is not a function."));
        };
        match &self.objs[r.0 as usize].kind {
            // `T(x)`: the conversion call of a class (a cast for a movie class)
            Kind::MovieClass(_) => {
                let x = arg(args, 0);
                if matches!(x, Value::Null | Value::Undefined) {
                    return Ok(Value::Null);
                }
                if self.is_type(&x, f)? {
                    Ok(x)
                } else {
                    Err(type_error(
                        1034,
                        "Type Coercion failed: cannot convert the value to the class.",
                    ))
                }
            }
            Kind::Method { f, this } => {
                let (f, this) = (*f, this.clone());
                f(self, this, args)
            }
            Kind::Builtin { name, this } => {
                let (name, this) = (*name, this.clone());
                self.builtin(name, &this, args)
            }
            Kind::Function { f, scope } => {
                let (f, scope) = (*f, scope.clone());
                self.closure_scope = scope;
                f(self, this.clone(), args)
            }
            _ => {
                let _ = this;
                Err(type_error(1006, "value is not a function."))
            }
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn builtin(&mut self, name: &str, this: &Value, args: &[Value]) -> AsResult<Value> {
        let Value::Object(ObjRef(o)) = *this else {
            return Ok(Value::Undefined);
        };
        if let Some(r) = self.misc_builtin(name, args) {
            return r;
        }
        if let Some(r) = self.event_builtin(name, o, args) {
            return r;
        }
        if let Some(r) = self.lang_builtin(name, o, args) {
            return r;
        }
        if matches!(self.objs[o as usize].kind, Kind::Array(_)) {
            if let Some(r) = self.array_extra(name, o, args) {
                return r;
            }
            return self.array_builtin(name, o, args);
        }
        match name {
            "addFrameScript" => {
                for pair in args.chunks(2) {
                    let f = self.to_int32(&pair[0])?;
                    let s = pair.get(1).cloned().unwrap_or_default();
                    if let (Some(c), Ok(f)) = (self.clip_mut(o), u16::try_from(f + 1)) {
                        if matches!(s, Value::Object(_)) {
                            c.scripts.insert(f, s);
                        } else {
                            c.scripts.remove(&f);
                        }
                    }
                }
            }
            "gotoAndPlay" | "gotoAndStop" => {
                let a = arg(args, 0);
                let frame = match &a {
                    Value::Str(s) => {
                        let l = String::from_utf16_lossy(s);
                        let f = self
                            .clip(o)
                            .and_then(|c| c.timeline)
                            .and_then(|t| t.labels.iter().find(|(n, _)| *n == l))
                            .map(|(_, f)| *f);
                        f.ok_or_else(|| {
                            AsError(format!(
                                "ArgumentError: Error #2109: Frame label {l} not found"
                            ))
                        })?
                    }
                    _ => u16::try_from(self.to_int32(&a)?.max(1)).unwrap_or(u16::MAX),
                };
                self.goto(o, frame);
                if let Some(c) = self.clip_mut(o) {
                    c.playing = name == "gotoAndPlay";
                    c.skip = true;
                }
            }
            "play" | "stop" => {
                if let Some(c) = self.clip_mut(o) {
                    c.playing = name == "play";
                }
            }
            "addCallback" => {
                let n = String::from_utf16_lossy(&self.to_string(&arg(args, 0)));
                self.callbacks.insert(n, arg(args, 1));
            }
            "call" => {
                let n = String::from_utf16_lossy(&self.to_string(&arg(args, 0)));
                let rest = args.get(1..).unwrap_or(&[]).to_vec();
                let r = self
                    .answer
                    .as_mut()
                    .map_or(Value::Undefined, |a| a(&n, &rest));
                self.calls.push(CallOut {
                    name: n,
                    args: rest,
                });
                return Ok(r);
            }
            _ => {}
        }
        Ok(Value::Undefined)
    }

    /// `constructsuper` in class `class`'s constructor.
    ///
    /// # Errors
    /// The superclass constructor's.
    pub fn construct_super(&mut self, this: &Value, class: usize, args: &[Value]) -> AsResult<()> {
        let sup = self.movie.classes.get(class).map(|c| c.super_name);
        if let Some(s) = sup
            && let Some(k) = self.movie.classes.iter().position(|c| c.local == s)
        {
            (self.movie.classes[k].init)(self, this.clone(), args)?;
        } else if let Some(s) = sup
            && events::is_event_class(s)
            && let Value::Object(ObjRef(o)) = this
        {
            self.init_event(*o, s, args)?;
        }
        Ok(())
    }

    /// `newclass`: the class object; runs its static initializer.
    ///
    /// # Errors
    /// The static initializer's.
    pub fn new_class(&mut self, index: usize, _base: Value) -> AsResult<Value> {
        let k = self.alloc(None, Kind::MovieClass(index));
        for (n, t, lit) in self.movie.classes[index].static_slots {
            set_dynamic(&mut self.objs[k as usize].dynamic, n, slot_init(t, *lit));
        }
        if let Some(s) = self.class_objs.get_mut(index) {
            *s = Some(k);
        }
        let v = Value::Object(ObjRef(k));
        (self.movie.classes[index].cinit)(self, v.clone(), &[])?;
        Ok(v)
    }

    /// `add`: concatenation when either side is a string or an object.
    ///
    /// # Errors
    /// Never in milestone 1 (no `valueOf` calls).
    #[allow(clippy::needless_pass_by_value)]
    pub fn add(&mut self, a: Value, b: Value) -> AsResult<Value> {
        if matches!(a, Value::Str(_) | Value::Object(_))
            || matches!(b, Value::Str(_) | Value::Object(_))
        {
            let mut s = self.to_string(&a);
            s.extend(self.to_string(&b));
            return Ok(Value::Str(s.into()));
        }
        if let (Value::Int(x), Value::Int(y)) = (&a, &b)
            && let Some(z) = x.checked_add(*y)
        {
            return Ok(Value::Int(z));
        }
        Ok(Value::Number(self.to_number(&a)? + self.to_number(&b)?))
    }

    /// `a > b` (false with `NaN`).
    ///
    /// # Errors
    /// As [`Rt::to_number`].
    pub fn gt(&mut self, a: &Value, b: &Value) -> AsResult<bool> {
        if let (Value::Str(x), Value::Str(y)) = (a, b) {
            return Ok(x > y);
        }
        Ok(self.to_number(a)? > self.to_number(b)?)
    }

    /// ECMA `ToNumber` (objects: `NaN`, no `valueOf` in milestone 1).
    ///
    /// # Errors
    /// None yet.
    #[allow(clippy::cast_precision_loss)]
    pub fn to_number(&mut self, v: &Value) -> AsResult<f64> {
        Ok(match v {
            Value::Undefined | Value::Object(_) => f64::NAN,
            Value::Null => 0.0,
            Value::Bool(b) => f64::from(u8::from(*b)),
            Value::Int(i) => f64::from(*i),
            Value::Number(n) => *n,
            Value::Str(s) => {
                let t = String::from_utf16_lossy(s);
                let t = t.trim();
                if t.is_empty() {
                    0.0
                } else if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                    i64::from_str_radix(h, 16).map_or(f64::NAN, |x| x as f64)
                } else {
                    t.parse().unwrap_or(f64::NAN)
                }
            }
        })
    }

    /// ECMA `ToInt32`.
    ///
    /// # Errors
    /// As [`Rt::to_number`].
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn to_int32(&mut self, v: &Value) -> AsResult<i32> {
        if let Value::Int(i) = v {
            return Ok(*i);
        }
        let n = self.to_number(v)?;
        if !n.is_finite() {
            return Ok(0);
        }
        Ok((n.trunc().rem_euclid(4_294_967_296.0) as u32).cast_signed())
    }

    /// ECMA `ToString`, UTF-16.
    pub fn to_string(&mut self, v: &Value) -> Vec<u16> {
        let s = match v {
            Value::Str(s) => return s.to_vec(),
            Value::Undefined => "undefined".to_owned(),
            Value::Null => "null".to_owned(),
            Value::Bool(b) => b.to_string(),
            Value::Int(i) => i.to_string(),
            Value::Number(n) => number_to_string(*n),
            Value::Object(r) if let Some(s) = self.array_string(r.0) => return s,
            Value::Object(r) => match &self.objs[r.0 as usize].kind {
                Kind::Display(d) if matches!(d.kind, DKind::Text { .. }) => {
                    "[object TextField]".to_owned()
                }
                Kind::Display(_) => "[object MovieClip]".to_owned(),
                _ => "[object Object]".to_owned(),
            },
        };
        s.encode_utf16().collect()
    }

    /// A typed parameter or slot's coercion.
    ///
    /// # Errors
    /// As [`Rt::to_number`].
    #[allow(clippy::cast_sign_loss)]
    pub fn coerce(&mut self, v: Value, ty: &str) -> AsResult<Value> {
        Ok(match ty {
            "int" => Value::Int(self.to_int32(&v)?),
            "uint" => Value::Number(f64::from(self.to_int32(&v)? as u32)),
            "Number" => Value::Number(self.to_number(&v)?),
            "Boolean" => Value::Bool(v.to_bool()),
            "String" => match v {
                Value::Undefined | Value::Null => Value::Null,
                other => Value::Str(self.to_string(&other).into()),
            },
            _ => v,
        })
    }
}

const CR: char = 0x0d as char;

/// The plain text of a field's initial HTML and the first `<font>`'s
/// `size` (pixels, as twips) and `kerning`: the format `text = ` keeps.
/// Tags are dropped, a closing `</p>` before more text is a CR, the
/// five XML entities are decoded.
fn html_text(html: &str, height: i32) -> (String, i32, bool) {
    let (mut out, mut size, mut kerning, mut font_seen) = (String::new(), height, false, false);
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let Some(gt) = rest[lt..].find('>') else {
            break;
        };
        let tag = &rest[lt + 1..lt + gt];
        if tag.eq_ignore_ascii_case("/p") {
            out.push(CR);
        }
        if !font_seen && tag.starts_with("font ") {
            font_seen = true;
            let attr = |n: &str| {
                let k = tag.find(&format!("{n}=\""))? + n.len() + 2;
                tag[k..].split('"').next()
            };
            if let Some(px) = attr("size").and_then(|s| s.parse::<i32>().ok()) {
                size = px * 20;
            }
            kerning = attr("kerning") == Some("1");
        }
        rest = &rest[lt + gt + 1..];
    }
    out.push_str(rest);
    if out.ends_with(CR) {
        out.pop();
    }
    let out = out
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    (out, size, kerning)
}

fn set_dynamic(map: &mut Vec<(String, Value)>, name: &str, v: Value) {
    if let Some(e) = map.iter_mut().find(|(k, _)| k == name) {
        e.1 = v;
    } else {
        map.push((name.to_owned(), v));
    }
}

/// Ruffle's `render::matrix::round_to_i32`.
#[allow(clippy::cast_possible_truncation)]
fn round_to_i32(f: f32) -> i32 {
    if !f.is_finite() {
        0
    } else if f < 2_147_483_648.0_f32 {
        f.round_ties_even() as i32
    } else {
        i32::MIN
    }
}

/// A slot trait's declared default value (the ABC's `vindex`/`vkind`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Lit {
    /// None given: the type's default (`slot_default`).
    Type,
    Undefined,
    Null,
    Bool(bool),
    Int(i32),
    Num(f64),
    Str(&'static str),
}

/// One slot: (name, type local name, default value).
pub type Slot = (&'static str, &'static str, Lit);

/// A slot's initial value: its declared default coerced to the slot type
/// (AVM2 stores `var x:Number = 1` as an `int` constant), or the type's.
fn slot_init(ty: &str, lit: Lit) -> Value {
    let v = match lit {
        Lit::Type => return slot_default(ty),
        Lit::Undefined => Value::Undefined,
        Lit::Null => Value::Null,
        Lit::Bool(b) => Value::Bool(b),
        Lit::Int(i) => Value::Int(i),
        Lit::Num(n) => Value::Number(n),
        Lit::Str(s) => Value::str(s),
    };
    match (ty, &v) {
        ("Number" | "uint", Value::Int(i)) => Value::Number(f64::from(*i)),
        // A whole `Number` constant in an `int` slot.
        #[allow(clippy::cast_possible_truncation)]
        ("int", Value::Number(n)) => Value::Int(*n as i32),
        _ => v,
    }
}

fn slot_default(ty: &str) -> Value {
    match ty {
        "int" => Value::Int(0),
        "uint" => Value::Number(0.0),
        "Number" => Value::Number(f64::NAN),
        "Boolean" => Value::Bool(false),
        "*" | "" => Value::Undefined,
        _ => Value::Null,
    }
}

/// Number to string: integers exactly; others Rust's shortest round-trip
/// digits (ECMA's exponent form for very large/small values is not in
/// milestone 1).
#[must_use]
pub fn number_to_string(n: f64) -> String {
    if n.is_nan() {
        "NaN".to_owned()
    } else if n.is_infinite() {
        if n > 0.0 { "Infinity" } else { "-Infinity" }.to_owned()
    } else if n == 0.0 {
        "0".to_owned()
    } else if n.fract() == 0.0 && n.abs() < 1e21 {
        format!("{n:.0}")
    } else {
        format!("{n}")
    }
}

#[cfg(test)]
#[allow(clippy::unnecessary_wraps, clippy::needless_pass_by_value)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        let mut rt = Rt::new(&EMPTY);
        assert_eq!(rt.to_int32(&Value::Number(4_294_967_295.0)), Ok(-1));
        assert_eq!(rt.to_int32(&Value::Number(-1.5)), Ok(-1));
        assert_eq!(number_to_string(-0.0), "0");
        assert_eq!(number_to_string(3.0), "3");
        assert_eq!(number_to_string(0.5), "0.5");
        let s = rt.add(Value::str("a"), Value::Int(1)).unwrap();
        assert_eq!(s.as_string().as_deref(), Some("a1"));
        assert_eq!(
            rt.add(Value::Int(i32::MAX), Value::Int(1)),
            Ok(Value::Number(2_147_483_648.0))
        );
        assert!(!rt.gt(&Value::Number(f64::NAN), &Value::Int(0)).unwrap());
    }

    fn hello(rt: &mut Rt, this: Value, args: &[Value]) -> AsResult<Value> {
        // ExternalInterface.call("Hide", text)
        let ei = rt.get_lex(&[this], "ExternalInterface")?;
        rt.call_prop(&ei, "call", &[Value::str("Hide"), arg(args, 0)])
    }

    fn noop(_: &mut Rt, _: Value, _: &[Value]) -> AsResult<Value> {
        Ok(Value::Undefined)
    }

    fn register(rt: &mut Rt, this: Value, _: &[Value]) -> AsResult<Value> {
        let ei = rt.get_lex(std::slice::from_ref(&this), "ExternalInterface")?;
        let f = rt.get_prop(&this, "hello")?;
        rt.call_prop(&ei, "addCallback", &[Value::str("Hello"), f])?;
        Ok(Value::Undefined)
    }

    fn ctor(rt: &mut Rt, this: Value, _: &[Value]) -> AsResult<Value> {
        rt.construct_super(&this, 0, &[])?;
        let f = rt.get_prop(&this, "register")?;
        rt.call_prop(&this, "addFrameScript", &[Value::Int(0), f])?;
        Ok(Value::Undefined)
    }

    static EMPTY: MovieDef = MovieDef {
        name: "empty",
        frame_rate: 30.0,
        root: TimelineDef {
            frames: &[],
            labels: &[],
        },
        sprites: &[],
        statics: &[],
        morphs: &[],
        texts: &[],
        fonts: &[],
        symbols: &[],
        classes: &[],
        scripts: &[],
        script_slots: &[],
    };

    static HAND: MovieDef = MovieDef {
        name: "hand",
        frame_rate: 30.0,
        root: TimelineDef {
            frames: &[
                &[FrameTag::Place {
                    depth: 1,
                    id: 2,
                    replace: false,
                    name: Some("box"),
                    fields: Fields::NONE,
                }],
                &[FrameTag::Place {
                    depth: 1,
                    id: 0,
                    replace: false,
                    name: None,
                    fields: Fields {
                        matrix: Some(Matrix {
                            tx: 200,
                            ..Matrix::IDENTITY
                        }),
                        ..Fields::NONE
                    },
                }],
            ],
            labels: &[("start", 1)],
        },
        sprites: &[],
        statics: &[(
            2,
            Rect {
                x_min: 0,
                x_max: 400,
                y_min: 0,
                y_max: 200,
            },
        )],
        morphs: &[],
        texts: &[],
        fonts: &[],
        symbols: &[(0, "Main")],
        classes: &[ClassDef {
            name: "Main",
            local: "Main",
            super_name: "MovieClip",
            interfaces: &[],
            dynamic: true,
            slots: &[("box", "Shape", Lit::Type)],
            methods: &[("hello", hello), ("register", register)],
            getters: &[],
            setters: &[],
            statics: &[],
            init: ctor,
            cinit: noop,
            static_slots: &[],
        }],
        scripts: &[],
        script_slots: &[],
    };

    static LINE_START: &[ShapeRecord] = &[
        ShapeRecord::Style {
            move_to: Some((0, 0)),
            fill0: None,
            fill1: None,
            line: Some(1),
        },
        ShapeRecord::Line { dx: 200, dy: 0 },
    ];
    static LINE_END: &[ShapeRecord] = &[
        ShapeRecord::Style {
            move_to: Some((0, 0)),
            fill0: None,
            fill1: None,
            line: None,
        },
        ShapeRecord::Curve {
            cdx: 100,
            cdy: 100,
            adx: 100,
            ady: -100,
        },
    ];

    #[test]
    fn morph_bounds() {
        let m = MorphDef {
            start_bounds: Rect::INVALID,
            end_bounds: Rect::INVALID,
            start_edge_bounds: Rect::INVALID,
            end_edge_bounds: Rect::INVALID,
            fills: &[],
            lines: &[],
            start: LINE_START,
            end: LINE_END,
        };
        let r = |x0, x1, y0, y1| Rect {
            x_min: x0,
            x_max: x1,
            y_min: y0,
            y_max: y1,
        };
        assert_eq!(m.bounds(0), r(0, 200, 0, 0));
        // the end curve, measured from its anchor as Ruffle does: the
        // anchor-control midpoint (150, 50), not the curve's apex (100, 50)
        assert_eq!(m.bounds(65535), r(0, 200, 0, 50));
        // halfway: control lerped from the line's midpoint (100, 0) to
        // (100, 100), so (100, 50); anchor (200, 0); midpoint y 25
        assert_eq!(m.bounds(32768), r(0, 200, 0, 25));
    }
    #[test]
    fn hand_written_movie() {
        let mut rt = Rt::new(&HAND);
        rt.tick();
        assert!(rt.errors.is_empty(), "{:?}", rt.errors);
        let n = rt.snapshot();
        assert_eq!(n.len(), 2);
        assert_eq!(n[1].name, "box");
        assert!((n[1].width - 20.0).abs() < 1e-9);
        rt.tick();
        assert_eq!(rt.snapshot()[1].matrix.tx, 200);
        let r = rt.call("Hello", &[Value::str("x")]).unwrap();
        assert_eq!(r, Ok(Value::Undefined));
        let calls = rt.take_calls();
        assert_eq!(calls[0].name, "Hide");
        // looping back rewinds the move
        rt.tick();
        assert_eq!(rt.snapshot()[1].matrix.tx, 0);
        assert!(rt.call("Nope", &[]).is_none());
    }
}
