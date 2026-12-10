//! `flash.filters` data holders (`ColorMatrixFilter`, `DropShadowFilter`,
//! `GlowFilter`, `BlurFilter`), the `filters` setter that turns them into
//! the display tree's `Filter`s, and `Math`.

use super::{AsResult, Filter, Kind, ObjRef, Rt, Value, arg, set_dynamic};

pub(super) const MISC_CLASSES: &[&str] = &[
    "Math",
    "ColorMatrixFilter",
    "DropShadowFilter",
    "GlowFilter",
    "BlurFilter",
];

const MATH_FNS: &[(&str, &str)] = &[
    ("abs", "Math.abs"),
    ("max", "Math.max"),
    ("min", "Math.min"),
    ("floor", "Math.floor"),
    ("ceil", "Math.ceil"),
    ("round", "Math.round"),
    ("sqrt", "Math.sqrt"),
    ("pow", "Math.pow"),
    ("sin", "Math.sin"),
    ("cos", "Math.cos"),
    ("atan", "Math.atan"),
    ("atan2", "Math.atan2"),
];

/// Constructor parameter names and defaults (Flash's signatures).
fn filter_params(class: &str) -> &'static [(&'static str, f64)] {
    match class {
        "DropShadowFilter" => &[
            ("distance", 4.0),
            ("angle", 45.0),
            ("color", 0.0),
            ("alpha", 1.0),
            ("blurX", 4.0),
            ("blurY", 4.0),
            ("strength", 1.0),
            ("quality", 1.0),
            ("inner", 0.0),
            ("knockout", 0.0),
        ],
        "GlowFilter" => &[
            ("color", 16_711_680.0),
            ("alpha", 1.0),
            ("blurX", 6.0),
            ("blurY", 6.0),
            ("strength", 2.0),
            ("quality", 1.0),
            ("inner", 0.0),
            ("knockout", 0.0),
        ],
        _ => &[("blurX", 4.0), ("blurY", 4.0), ("quality", 1.0)],
    }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn fixed16(x: f64) -> i32 {
    (x * 65536.0).round() as i32
}

impl Rt {
    pub(super) fn misc_get(&mut self, o: u32, name: &str) -> Option<Value> {
        if let Kind::BuiltinClass("Math") = self.objs[o as usize].kind {
            if name == "PI" {
                return Some(Value::Number(std::f64::consts::PI));
            }
            let (_, n) = *MATH_FNS.iter().find(|(k, _)| *k == name)?;
            return Some(self.obj(
                None,
                Kind::Builtin {
                    name: n,
                    this: Value::Undefined,
                },
            ));
        }
        if matches!(self.objs[o as usize].kind, Kind::Instance("Stage")) && matches!(name, "mouseX" | "mouseY") {
            return Some(Value::Int(0));
        }
        None
    }

    pub(super) fn misc_construct(&mut self, class: &'static str, args: &[Value]) -> Option<AsResult<Value>> {
        if !MISC_CLASSES.contains(&class) || class == "Math" {
            return None;
        }
        let o = self.alloc(None, Kind::Instance(class));
        if class == "ColorMatrixFilter" {
            let m = match args.first() {
                Some(v @ Value::Object(_)) => v.clone(),
                _ => self.new_array(vec![]),
            };
            set_dynamic(&mut self.objs[o as usize].dynamic, "matrix", m);
        } else {
            for (i, (n, d)) in filter_params(class).iter().enumerate() {
                let v = match args.get(i) {
                    Some(v) => match self.to_number(v) {
                        Ok(x) => Value::Number(x),
                        Err(e) => return Some(Err(e)),
                    },
                    None => Value::Number(*d),
                };
                set_dynamic(&mut self.objs[o as usize].dynamic, n, v);
            }
        }
        Some(Ok(Value::Object(ObjRef(o))))
    }

    pub(super) fn misc_builtin(&mut self, name: &str, args: &[Value]) -> Option<AsResult<Value>> {
        let f = name.strip_prefix("Math.")?;
        let mut n = Vec::with_capacity(args.len());
        for a in args {
            match self.to_number(a) {
                Ok(x) => n.push(x),
                Err(e) => return Some(Err(e)),
            }
        }
        let x = n.first().copied().unwrap_or(f64::NAN);
        let y = n.get(1).copied().unwrap_or(f64::NAN);
        Some(Ok(Value::Number(match f {
            "abs" => x.abs(),
            "max" => n.iter().fold(f64::NEG_INFINITY, |m, v| if v.is_nan() || m.is_nan() { f64::NAN } else { m.max(*v) }),
            "min" => n.iter().fold(f64::INFINITY, |m, v| if v.is_nan() || m.is_nan() { f64::NAN } else { m.min(*v) }),
            "floor" => x.floor(),
            "ceil" => x.ceil(),
            "round" => (x + 0.5).floor(),
            "sqrt" => x.sqrt(),
            "pow" => x.powf(y),
            "sin" => x.sin(),
            "cos" => x.cos(),
            "atan" => x.atan(),
            _ => x.atan2(y),
        })))
    }

    fn filter_num(&mut self, o: u32, name: &str) -> f64 {
        let v = self.objs[o as usize]
            .dynamic
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        self.to_number(&v).unwrap_or(0.0)
    }

    /// `displayObject.filters = [..]`: the filters as the SWF carries them.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(super) fn misc_set(&mut self, o: u32, name: &str, v: &Value) -> Option<AsResult<()>> {
        if name != "filters" || self.disp(o).is_none() {
            return None;
        }
        let items = match v {
            Value::Object(r) => match &self.objs[r.0 as usize].kind {
                Kind::Array(items) => items.clone(),
                _ => vec![],
            },
            _ => vec![],
        };
        let mut out = Vec::new();
        for it in items {
            let Value::Object(r) = it else { continue };
            let Kind::Instance(c) = self.objs[r.0 as usize].kind else {
                continue;
            };
            let k = r.0;
            let rgba = |s: &mut Rt, col: &str, alpha: &str| {
                let c = s.filter_num(k, col) as u32;
                let a = (s.filter_num(k, alpha) * 255.0).round() as u8;
                [(c >> 16) as u8, (c >> 8) as u8, c as u8, a]
            };
            let flags = |s: &mut Rt| {
                let q = s.filter_num(k, "quality") as u8 & 31;
                (u8::from(s.filter_num(k, "inner") != 0.0) << 7)
                    | (u8::from(s.filter_num(k, "knockout") != 0.0) << 6)
                    | 32
                    | q
            };
            match c {
                "ColorMatrixFilter" => {
                    let m = self.objs[k as usize]
                        .dynamic
                        .iter()
                        .find(|(n, _)| n == "matrix")
                        .map(|(_, v)| v.clone())
                        .unwrap_or_default();
                    let vals = match &m {
                        Value::Object(r) => match &self.objs[r.0 as usize].kind {
                            Kind::Array(v) => v.clone(),
                            _ => vec![],
                        },
                        _ => vec![],
                    };
                    let mut mat = [0f32; 20];
                    for (i, x) in vals.iter().take(20).enumerate() {
                        mat[i] = self.to_number(x).unwrap_or(0.0) as f32;
                    }
                    out.push(Filter::ColorMatrix(mat));
                }
                "GlowFilter" => out.push(Filter::Glow {
                    color: rgba(self, "color", "alpha"),
                    blur_x: fixed16(self.filter_num(k, "blurX")),
                    blur_y: fixed16(self.filter_num(k, "blurY")),
                    strength: (self.filter_num(k, "strength") * 256.0).round() as i16,
                    flags: flags(self),
                }),
                "DropShadowFilter" => out.push(Filter::DropShadow {
                    color: rgba(self, "color", "alpha"),
                    blur_x: fixed16(self.filter_num(k, "blurX")),
                    blur_y: fixed16(self.filter_num(k, "blurY")),
                    angle: fixed16(self.filter_num(k, "angle").to_radians()),
                    distance: fixed16(self.filter_num(k, "distance")),
                    strength: (self.filter_num(k, "strength") * 256.0).round() as i16,
                    flags: flags(self),
                }),
                "BlurFilter" => out.push(Filter::Blur {
                    blur_x: fixed16(self.filter_num(k, "blurX")),
                    blur_y: fixed16(self.filter_num(k, "blurY")),
                    flags: (self.filter_num(k, "quality") as u8 & 31) << 3,
                }),
                _ => {}
            }
        }
        // leaked: a display object's filters are `'static` slices
        let s: &'static [Filter] = Box::leak(out.into_boxed_slice());
        if let Some(d) = self.disp_mut(o) {
            d.filters = s;
        }
        let _ = arg;
        Some(Ok(()))
    }
}

impl Rt {
    /// `mouseX`/`mouseY` of a display object with the mouse at the stage's
    /// origin (no input is sent): the inverse of its global matrix applied
    /// to (0, 0), in pixels.
    pub(super) fn mouse_local(&self, o: u32, name: &str) -> Value {
        // global = ancestors' matrices times this one's: [a c tx; b d ty]
        let mut m = [1.0f64, 0.0, 0.0, 1.0, 0.0, 0.0]; // a b c d tx ty
        let mut at = Some(o);
        while let Some(k) = at {
            let Some(d) = self.disp(k) else { break };
            let p = d.matrix;
            let (a, b, c, dd, tx, ty) = (
                f64::from(p.a),
                f64::from(p.b),
                f64::from(p.c),
                f64::from(p.d),
                f64::from(p.tx),
                f64::from(p.ty),
            );
            // m = p * m
            m = [
                a * m[0] + c * m[1],
                b * m[0] + dd * m[1],
                a * m[2] + c * m[3],
                b * m[2] + dd * m[3],
                a * m[4] + c * m[5] + tx,
                b * m[4] + dd * m[5] + ty,
            ];
            at = d.parent;
        }
        let det = m[0] * m[3] - m[1] * m[2];
        if det == 0.0 {
            return Value::Number(0.0);
        }
        let v = if name == "mouseX" {
            (-m[4] * m[3] + m[5] * m[2]) / det
        } else {
            (-m[5] * m[0] + m[4] * m[1]) / det
        };
        Value::Number(v / 20.0)
    }
}

impl Rt {
    /// Whether class `k` (or a base) implements the interface `c`, through
    /// `implements` and interface `extends`.
    pub(super) fn implements(&self, k: usize, c: usize) -> bool {
        let want = self.movie.classes[c].local;
        let mut todo: Vec<&'static str> = self
            .chain(k)
            .iter()
            .flat_map(|&b| self.movie.classes[b].interfaces.iter().copied())
            .collect();
        let mut seen: Vec<&'static str> = Vec::new();
        while let Some(i) = todo.pop() {
            if i == want {
                return true;
            }
            if seen.contains(&i) {
                continue;
            }
            seen.push(i);
            if let Some(d) = self.movie.classes.iter().find(|d| d.local == i) {
                todo.extend(d.interfaces.iter().copied());
            }
        }
        false
    }
}
