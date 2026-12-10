//! The language part milestone 3 adds (`docs/formats/pc-ui-abc.md`,
//! "Milestone 3"): closures and activation objects, accessors, static
//! methods, `Array`/`Object` literals, `new`, runtime names, ECMA-262
//! equality and relational comparison, `as`/`is`.

#![allow(clippy::match_same_arms, clippy::unnecessary_wraps)]

use super::{
    AsError, AsResult, BUILTIN_CLASSES, Filter, Kind, MethodFn, ObjRef, Rt, Slot, Value, number_to_string,
    reference_error, set_dynamic, type_error,
};

impl Rt {
    /// The scope chain a closure was created with; empty for other methods.
    /// Every generated method calls this first.
    pub fn take_closure_scope(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.closure_scope)
    }

    /// `newfunction`: a `Function` holding the method and the scope chain.
    pub fn new_function(&mut self, f: MethodFn, scope: Vec<Value>) -> Value {
        self.obj(None, Kind::Function { f, scope })
    }

    /// `newactivation`: an object with the method's captured locals as slots.
    pub fn new_activation(&mut self, slots: &'static [Slot]) -> Value {
        let k = self.alloc(None, Kind::Activation(slots));
        self.objs[k as usize].slots = slots
            .iter()
            .map(|(_, t, lit)| super::slot_init(t, *lit))
            .collect();
        Value::Object(ObjRef(k))
    }

    /// `getslot` (slot ids count from 1).
    ///
    /// # Errors
    /// A null receiver.
    pub fn get_slot(&mut self, o: &Value, id: u32) -> AsResult<Value> {
        let Value::Object(r) = o else {
            return Err(null_ref());
        };
        Ok(self.objs[r.0 as usize]
            .slots
            .get((id as usize).wrapping_sub(1))
            .cloned()
            .unwrap_or_default())
    }

    /// `setslot`.
    ///
    /// # Errors
    /// A null receiver or a failed coercion to the slot's type.
    pub fn set_slot(&mut self, o: &Value, id: u32, v: Value) -> AsResult<()> {
        let Value::Object(r) = o else {
            return Err(null_ref());
        };
        let i = (id as usize).wrapping_sub(1);
        let ty = match &self.objs[r.0 as usize].kind {
            Kind::Activation(s) => s.get(i).map_or("*", |(_, t, _)| *t),
            _ => "*",
        };
        let v = self.coerce(v, ty)?;
        if let Some(s) = self.objs[r.0 as usize].slots.get_mut(i) {
            *s = v;
        }
        Ok(())
    }

    pub fn new_array(&mut self, items: Vec<Value>) -> Value {
        self.obj(None, Kind::Array(items))
    }

    /// `newobject`: name/value pairs.
    ///
    /// # Errors
    /// None in practice (names are converted with `ToString`).
    pub fn new_object(&mut self, pairs: Vec<Value>) -> AsResult<Value> {
        let o = self.alloc(None, Kind::Plain);
        let mut it = pairs.into_iter();
        while let (Some(k), Some(v)) = (it.next(), it.next()) {
            let k = self.key(&k)?;
            set_dynamic(&mut self.objs[o as usize].dynamic, &k, v);
        }
        Ok(Value::Object(ObjRef(o)))
    }

    /// A runtime name (`o[e]`) as the property name.
    ///
    /// # Errors
    /// None (kept fallible for `toString` on objects later).
    pub fn key(&mut self, v: &Value) -> AsResult<String> {
        Ok(String::from_utf16_lossy(&self.to_string(v)))
    }

    /// `construct`: `new f(args)` on a class value.
    ///
    /// # Errors
    /// Not a constructor, a builtin class the runtime does not model yet, or
    /// the constructor's error.
    pub fn construct(&mut self, f: &Value, args: &[Value]) -> AsResult<Value> {
        let Value::Object(r) = f else {
            return Err(type_error(
                1007,
                "Instantiation attempted on a non-constructor.",
            ));
        };
        match self.objs[r.0 as usize].kind {
            Kind::MovieClass(c) => {
                if self.display_class(c) {
                    if let Some(o) = self.new_display(c)? {
                        return Ok(o);
                    }
                    return Err(AsError(format!(
                        "unsupported: new {} (a display class) from code",
                        self.movie.classes[c].name
                    )));
                }
                let o = Value::Object(ObjRef(self.alloc(Some(c), Kind::Plain)));
                (self.movie.classes[c].init)(self, o.clone(), args)?;
                Ok(o)
            }
            Kind::BuiltinClass("Object") => Ok(self.obj(None, Kind::Plain)),
            Kind::BuiltinClass("Array") => {
                if let [Value::Int(n)] = args {
                    let n = usize::try_from(*n).unwrap_or(0);
                    return Ok(self.new_array(vec![Value::Undefined; n]));
                }
                Ok(self.new_array(args.to_vec()))
            }
            Kind::BuiltinClass("MovieClip" | "Sprite") => Ok(self.new_empty_clip()),
            Kind::BuiltinClass(n) => self
                .event_construct(n, args)
                .unwrap_or_else(|| Err(AsError(format!("unsupported: new {n}")))),
            _ => Err(type_error(
                1007,
                "Instantiation attempted on a non-constructor.",
            )),
        }
    }

    /// `constructprop`.
    ///
    /// # Errors
    /// As [`Rt::get_prop`] and [`Rt::construct`].
    pub fn construct_prop(&mut self, o: &Value, name: &str, args: &[Value]) -> AsResult<Value> {
        let f = self.get_prop(o, name)?;
        self.construct(&f, args)
    }

    /// Whether a movie class extends a builtin display class.
    fn display_class(&self, c: usize) -> bool {
        self.chain(c).iter().any(|&k| {
            matches!(
                self.movie.classes[k].super_name,
                "MovieClip" | "Sprite" | "DisplayObject" | "Shape" | "TextField"
            )
        })
    }

    /// ECMA-262 3rd ed. 11.9.6 strict equality.
    #[must_use]
    #[allow(clippy::float_cmp)]
    pub fn strict_equals(&self, a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Int(x), Value::Number(y)) | (Value::Number(y), Value::Int(x)) => {
                f64::from(*x) == *y
            }
            _ => a == b,
        }
    }

    /// ECMA-262 3rd ed. 11.9.3 abstract equality.
    ///
    /// # Errors
    /// None in practice (`ToNumber` of a primitive).
    #[allow(clippy::float_cmp)]
    pub fn equals(&mut self, a: &Value, b: &Value) -> AsResult<bool> {
        use Value::{Bool, Int, Null, Number, Object, Str, Undefined};
        Ok(match (a, b) {
            (Undefined | Null, Undefined | Null) => true,
            (Undefined | Null, _) | (_, Undefined | Null) => false,
            (Int(_) | Number(_), Int(_) | Number(_)) => self.to_number(a)? == self.to_number(b)?,
            (Str(x), Str(y)) => x == y,
            (Object(x), Object(y)) => x == y,
            (Bool(x), Bool(y)) => x == y,
            (Object(_), _) | (_, Object(_)) => {
                let (sa, sb) = (self.to_string(a), self.to_string(b));
                if matches!(a, Str(_)) || matches!(b, Str(_)) {
                    sa == sb
                } else {
                    self.to_number(&Value::Str(sa.into()))?
                        == self.to_number(&Value::Str(sb.into()))?
                }
            }
            _ => self.to_number(a)? == self.to_number(b)?,
        })
    }

    /// `a < b` (11.8.5; `undefined`, from a NaN, is false).
    ///
    /// # Errors
    /// As [`Rt::to_number`].
    pub fn lt(&mut self, a: &Value, b: &Value) -> AsResult<bool> {
        if let (Value::Str(x), Value::Str(y)) = (a, b) {
            return Ok(x < y);
        }
        Ok(self.to_number(a)? < self.to_number(b)?)
    }

    /// `a <= b`: `!(b < a)` unless the comparison is undefined (a NaN).
    ///
    /// # Errors
    /// As [`Rt::to_number`].
    pub fn le(&mut self, a: &Value, b: &Value) -> AsResult<bool> {
        if let (Value::Str(x), Value::Str(y)) = (a, b) {
            return Ok(x <= y);
        }
        Ok(self.to_number(a)? <= self.to_number(b)?)
    }

    /// `a >= b`.
    ///
    /// # Errors
    /// As [`Rt::to_number`].
    pub fn ge(&mut self, a: &Value, b: &Value) -> AsResult<bool> {
        self.le(b, a)
    }

    /// `typeof`.
    #[must_use]
    pub fn type_of(&self, v: &Value) -> &'static str {
        match v {
            Value::Undefined => "undefined",
            Value::Null => "object",
            Value::Bool(_) => "boolean",
            Value::Int(_) | Value::Number(_) => "number",
            Value::Str(_) => "string",
            Value::Object(r) => match self.objs[r.0 as usize].kind {
                Kind::Function { .. } | Kind::Method { .. } | Kind::Builtin { .. } => "function",
                _ => "object",
            },
        }
    }

    /// `istypelate`: `v is t`.
    ///
    /// # Errors
    /// `t` not a class.
    pub fn is_type(&mut self, v: &Value, t: &Value) -> AsResult<bool> {
        let Value::Object(tr) = t else {
            return Err(type_error(
                1041,
                "The right-hand side of operator must be a class.",
            ));
        };
        let class = match self.objs[tr.0 as usize].kind {
            Kind::MovieClass(c) => Ok(c),
            Kind::BuiltinClass(n) => Err(n),
            _ => {
                return Err(type_error(
                    1041,
                    "The right-hand side of operator must be a class.",
                ));
            }
        };
        Ok(match (v, class) {
            (Value::Object(r), Ok(c)) => self.objs[r.0 as usize]
                .class
                .is_some_and(|k| self.chain(k).contains(&c)),
            (Value::Object(_), Err("Object")) => true,
            (Value::Object(r), Err("Class")) => {
                matches!(
                    self.objs[r.0 as usize].kind,
                    Kind::MovieClass(_) | Kind::BuiltinClass(_)
                )
            }
            (Value::Object(r), Err(n)) => {
                let ob = &self.objs[r.0 as usize];
                match &ob.kind {
                    Kind::Array(_) => n == "Array",
                    Kind::Function { .. } | Kind::Method { .. } => n == "Function",
                    Kind::Instance(k) => super::events::builtin_is(k, n),
                    Kind::Display(d) => match d.kind {
                        super::DKind::Clip(_) => BUILTIN_CLASSES[1..8].contains(&n),
                        super::DKind::Text { .. } => {
                            matches!(n, "TextField" | "InteractiveObject")
                                || BUILTIN_CLASSES[1..3].contains(&n)
                        }
                        super::DKind::Static(_) => {
                            matches!(n, "Shape") || BUILTIN_CLASSES[1..3].contains(&n)
                        }
                    },
                    _ => ob
                        .class
                        .and_then(|c| self.chain(c).last().copied())
                        .is_some_and(|k| {
                            super::events::builtin_is(self.movie.classes[k].super_name, n)
                        }),
                }
            }
            (Value::Int(_) | Value::Number(_), Err("Number"))
            | (Value::Bool(_), Err("Boolean"))
            | (Value::Str(_), Err("String" | "Object")) => true,
            (Value::Int(_), Err("int" | "Object")) => true,
            (Value::Int(i), Err("uint")) => *i >= 0,
            (Value::Number(n), Err("int")) => n.fract() == 0.0 && n.abs() < 2_147_483_648.0,
            _ => false,
        })
    }

    /// `astypelate`: `v as t` (null when `v` is not a `t`).
    ///
    /// # Errors
    /// `t` not a class.
    pub fn as_type(&mut self, v: &Value, t: &Value) -> AsResult<Value> {
        Ok(if self.is_type(v, t)? {
            v.clone()
        } else {
            Value::Null
        })
    }

    /// Getter, static method, activation slot or `Array` member, before the
    /// generic lookup.
    pub(super) fn lang_get(&mut self, o: u32, name: &str) -> Option<AsResult<Value>> {
        let this = Value::Object(ObjRef(o));
        if let Some(c) = self.objs[o as usize].class
            && let Some(f) = self.accessor(c, name, false)
        {
            return Some(f(self, this, &[]));
        }
        if let Some(v) = self.display_get(o, name) {
            return Some(Ok(v));
        }
        match &self.objs[o as usize].kind {
            Kind::MovieClass(c) => {
                let f = self.movie.classes[*c]
                    .statics
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, f)| *f)?;
                Some(Ok(self.obj(None, Kind::Method { f, this })))
            }
            Kind::Activation(s) => {
                let i = s.iter().position(|(n, _, _)| *n == name)?;
                Some(Ok(self.objs[o as usize].slots[i].clone()))
            }
            Kind::Array(items) => {
                if name == "length" {
                    return Some(Ok(Value::Int(
                        i32::try_from(items.len()).unwrap_or(i32::MAX),
                    )));
                }
                if let Ok(i) = name.parse::<usize>() {
                    return Some(Ok(items.get(i).cloned().unwrap_or_default()));
                }
                let n = *[
                    "push", "pop", "join", "indexOf", "concat", "slice", "splice", "shift", "unshift",
                    "reverse",
                ]
                    .iter()
                    .find(|k| **k == name)?;
                Some(Ok(self.obj(None, Kind::Builtin { name: n, this })))
            }
            _ => None,
        }
    }

    /// Setter, activation slot or `Array` element, before the generic store.
    pub(super) fn lang_set(&mut self, o: u32, name: &str, v: Value) -> Option<AsResult<()>> {
        if let Some(c) = self.objs[o as usize].class
            && let Some(f) = self.accessor(c, name, true)
        {
            return Some(f(self, Value::Object(ObjRef(o)), &[v]).map(|_| ()));
        }
        if let Some(r) = self.display_set(o, name, &v) {
            return Some(r);
        }
        if let Some(ty) = self.static_type(o, name) {
            return Some(self.coerce(v, ty).map(|v| {
                set_dynamic(&mut self.objs[o as usize].dynamic, name, v);
            }));
        }
        match &self.objs[o as usize].kind {
            Kind::Activation(s) => {
                let (i, ty) = s
                    .iter()
                    .enumerate()
                    .find(|(_, (n, _, _))| *n == name)
                    .map(|(i, (_, t, _))| (i, *t))?;
                Some(
                    self.coerce(v, ty)
                        .map(|v| self.objs[o as usize].slots[i] = v),
                )
            }
            Kind::Array(_) => {
                let i = name.parse::<usize>().ok()?;
                if let Kind::Array(items) = &mut self.objs[o as usize].kind {
                    if items.len() <= i {
                        items.resize(i + 1, Value::Undefined);
                    }
                    items[i] = v;
                }
                Some(Ok(()))
            }
            _ => None,
        }
    }

    /// Whether `o` has `name` (scope lookups): a getter counts without
    /// running it, so `getlex` runs a getter once, as Flash does.
    pub(super) fn has_prop(&mut self, o: u32, name: &str) -> bool {
        // script traits are on the global object from load, before their
        // initializer has run
        if o == self.global && self.movie.scripts.iter().any(|(_, n)| n.contains(&name)) {
            return true;
        }
        if let Some(c) = self.objs[o as usize].class
            && self.accessor(c, name, false).is_some()
        {
            return true;
        }
        self.lookup(o, name).is_some()
    }

    fn accessor(&self, c: usize, name: &str, set: bool) -> Option<MethodFn> {
        self.chain(c).iter().find_map(|&k| {
            let def = &self.movie.classes[k];
            let list = if set { def.setters } else { def.getters };
            list.iter().find(|(n, _)| *n == name).map(|(_, f)| *f)
        })
    }

    /// The `Array` builtins (`push`, `pop`, `join`, `indexOf`).
    pub(super) fn array_builtin(&mut self, name: &str, o: u32, args: &[Value]) -> AsResult<Value> {
        if matches!(
            name,
            "concat" | "slice" | "splice" | "shift" | "unshift" | "reverse"
        ) {
            return self.array_more(name, o, args);
        }
        let Kind::Array(items) = &mut self.objs[o as usize].kind else {
            return Ok(Value::Undefined);
        };
        match name {
            "push" => {
                items.extend(args.iter().cloned());
                Ok(Value::Int(i32::try_from(items.len()).unwrap_or(i32::MAX)))
            }
            "pop" => Ok(items.pop().unwrap_or_default()),
            "indexOf" => {
                let items = items.clone();
                let want = super::arg(args, 0);
                Ok(Value::Int(
                    items
                        .iter()
                        .position(|x| self.strict_equals(x, &want))
                        .map_or(-1, |i| i32::try_from(i).unwrap_or(-1)),
                ))
            }
            _ => {
                let items = items.clone();
                let sep = match args.first() {
                    None | Some(Value::Undefined) => vec![u16::from(b',')],
                    Some(s) => self.to_string(s),
                };
                let mut out = Vec::new();
                for (i, x) in items.iter().enumerate() {
                    if i > 0 {
                        out.extend_from_slice(&sep);
                    }
                    if !matches!(x, Value::Undefined | Value::Null) {
                        out.extend(self.to_string(x));
                    }
                }
                Ok(Value::Str(out.into()))
            }
        }
    }

    /// `ToString` of an `Array` (its `join`).
    pub(super) fn array_string(&mut self, o: u32) -> Option<Vec<u16>> {
        if !matches!(self.objs[o as usize].kind, Kind::Array(_)) {
            return None;
        }
        match self.array_builtin("join", o, &[]) {
            Ok(Value::Str(s)) => Some(s.to_vec()),
            _ => Some(number_to_string(f64::NAN).encode_utf16().collect()),
        }
    }
}

fn null_ref() -> AsError {
    type_error(
        1009,
        "Cannot access a property or method of a null object reference.",
    )
}

impl Rt {
    /// Runs script `i`'s initializer once, on the global object.
    pub(super) fn run_script(&mut self, i: usize) {
        if std::mem::replace(&mut self.scripts_run[i], true) {
            return;
        }
        let slots = self.movie.script_slots.get(i).copied().unwrap_or(&[]);
        for (n, t, lit) in slots {
            if !self.objs[self.global as usize]
                .dynamic
                .iter()
                .any(|(k, _)| k == n)
            {
                set_dynamic(
                    &mut self.objs[self.global as usize].dynamic,
                    n,
                    super::slot_init(t, *lit),
                );
            }
        }
        let g = Value::Object(ObjRef(self.global));
        if let Err(e) = (self.movie.scripts[i].0)(self, g, &[]) {
            self.errors.push(format!("script init: {e}"));
        }
    }
}

/// A `String` position argument: `ToInteger`, clamped to `0..=len`; a
/// negative one counts from the end when `from_end`.
fn pos(rt: &mut Rt, v: &Value, len: usize, default: usize, from_end: bool) -> AsResult<usize> {
    if matches!(v, Value::Undefined) {
        return Ok(default);
    }
    let n = rt.to_number(v)?;
    let n = if n.is_nan() { 0.0 } else { n.trunc() };
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss
    )]
    let r = if n < 0.0 {
        if from_end {
            (len as f64 + n).max(0.0) as usize
        } else {
            0
        }
    } else {
        (n as usize).min(len)
    };
    Ok(r)
}

impl Rt {
    /// The `String` methods the movies call (`docs/formats/pc-ui-abc.md`,
    /// "Builtins used"); `None` for any other name.
    pub(super) fn string_method(
        &mut self,
        s: &super::AsStr,
        name: &str,
        args: &[Value],
    ) -> Option<AsResult<Value>> {
        let a0 = super::arg(args, 0);
        let a1 = super::arg(args, 1);
        let len = s.len();
        let int = |i: usize| Value::Int(i32::try_from(i).unwrap_or(i32::MAX));
        let r = (|| -> AsResult<Value> {
            Ok(match name {
                "charCodeAt" | "charAt" => {
                    let n = self.to_number(&a0)?;
                    let n = if n.is_nan() { 0.0 } else { n.trunc() };
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let c = (n >= 0.0).then(|| s.get(n as usize)).flatten();
                    match (name, c) {
                        ("charCodeAt", Some(c)) => Value::Int(i32::from(*c)),
                        ("charCodeAt", None) => Value::Number(f64::NAN),
                        (_, Some(c)) => Value::Str(vec![*c].into()),
                        _ => Value::Str(Vec::new().into()),
                    }
                }
                "indexOf" | "lastIndexOf" => {
                    let needle = self.to_string(&a0);
                    let hay: Vec<u16> = s.to_vec();
                    let found = if name == "indexOf" {
                        let from = pos(self, &a1, len, 0, false)?;
                        (from..=len.saturating_sub(needle.len()))
                            .find(|&i| hay[i..].starts_with(&needle))
                    } else {
                        let from = pos(self, &a1, len, len, false)?;
                        (0..=from.min(len.saturating_sub(needle.len())))
                            .rev()
                            .find(|&i| hay[i..].starts_with(&needle))
                    };
                    found.map_or(Value::Int(-1), int)
                }
                "substr" => {
                    let start = pos(self, &a0, len, 0, true)?;
                    let n = pos(self, &a1, len - start, len - start, false)?;
                    Value::Str(s[start..start + n].into())
                }
                "substring" => {
                    let a = pos(self, &a0, len, 0, false)?;
                    let b = pos(self, &a1, len, len, false)?;
                    Value::Str(s[a.min(b)..a.max(b)].into())
                }
                "slice" => {
                    let a = pos(self, &a0, len, 0, true)?;
                    let b = pos(self, &a1, len, len, true)?;
                    Value::Str(s[a..b.max(a)].into())
                }
                "toUpperCase" | "toLowerCase" => {
                    let t = String::from_utf16_lossy(s);
                    let t = if name == "toUpperCase" {
                        t.to_uppercase()
                    } else {
                        t.to_lowercase()
                    };
                    Value::str(&t)
                }
                "split" => {
                    let sep = self.to_string(&a0);
                    let parts: Vec<Value> = if matches!(a0, Value::Undefined) {
                        vec![Value::Str(s.clone())]
                    } else if sep.is_empty() {
                        s.iter().map(|c| Value::Str(vec![*c].into())).collect()
                    } else {
                        let mut out = Vec::new();
                        let mut start = 0;
                        let mut i = 0;
                        while i + sep.len() <= len {
                            if s[i..].starts_with(&sep) {
                                out.push(Value::Str(s[start..i].into()));
                                i += sep.len();
                                start = i;
                            } else {
                                i += 1;
                            }
                        }
                        out.push(Value::Str(s[start..].into()));
                        out
                    };
                    self.new_array(parts)
                }
                "toString" | "valueOf" => Value::Str(s.clone()),
                _ => return Err(AsError(String::new())),
            })
        })();
        match r {
            Err(e) if e.0.is_empty() => None,
            r => Some(r),
        }
    }
}

const GLOBAL_FNS: &[&str] = &[
    "parseInt",
    "parseFloat",
    "isNaN",
    "getDefinitionByName",
    "getTimer",
    "int",
    "uint",
    "String",
    "Number",
    "Boolean",
];
/// The first render-list key of children added from code.
const CODE_DEPTH: i32 = 0x4000_0000;
const CONTAINER_FNS: &[&str] = &["addChild", "getChildAt", "removeChildAt"];

impl Rt {
    /// `new C()` of a display class bound to a symbol: the symbol placed
    /// nowhere (no parent) with its constructor run, as `instantiate` does
    /// for timeline objects. `None` when no symbol carries the class.
    fn new_display(&mut self, c: usize) -> AsResult<Option<Value>> {
        let name = self.movie.classes[c].name;
        let Some(&(id, _)) = self.movie.symbols.iter().find(|(_, n)| *n == name) else {
            return Ok(None);
        };
        let o = self.instantiate(id, None, 0, 0, None, &super::Fields::default())?;
        Ok(Some(Value::Object(ObjRef(o))))
    }

    /// Global functions, the container methods and the display getters
    /// milestone 3 adds (`height`, `scaleX`/`scaleY`, `numChildren`).
    fn display_get(&mut self, o: u32, name: &str) -> Option<Value> {
        let this = Value::Object(ObjRef(o));
        match &self.objs[o as usize].kind {
            Kind::Global => {
                if let Some(n) = super::events::global_fn(name) {
                    return Some(self.obj(None, Kind::Builtin { name: n, this }));
                }
                let n = *GLOBAL_FNS.iter().find(|k| **k == name)?;
                Some(self.obj(None, Kind::Builtin { name: n, this }))
            }
            Kind::Display(d) => {
                let m = d.matrix;
                let is_clip = matches!(d.kind, super::DKind::Clip(_));
                match name {
                    "height" => {
                        let r = m.rect(self.local_bounds(o));
                        Some(Value::Number(f64::from(r.height()) / 20.0))
                    }
                    "scaleX" => Some(Value::Number(f64::from(m.a).hypot(f64::from(m.b)))),
                    "scaleY" => Some(Value::Number(f64::from(m.c).hypot(f64::from(m.d)))),
                    "numChildren" if is_clip => Some(Value::Int(
                        i32::try_from(self.clip(o).map_or(0, |c| c.children.len())).unwrap_or(0),
                    )),
                    n if is_clip && CONTAINER_FNS.contains(&n) => {
                        let n = *CONTAINER_FNS.iter().find(|k| **k == n)?;
                        Some(self.obj(None, Kind::Builtin { name: n, this }))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// `scaleX`/`scaleY` (rotation kept) and `height` (Flash's `set_height`,
    /// the mirror of `set_width`, through scaleY only when unrotated).
    #[allow(clippy::cast_possible_truncation)]
    fn display_set(&mut self, o: u32, name: &str, v: &Value) -> Option<AsResult<()>> {
        if name == "filters" && self.disp(o).is_some() {
            return Some(self.set_filters(o, v));
        }
        if !matches!(name, "scaleX" | "scaleY" | "height") || self.disp(o).is_none() {
            return None;
        }
        let x = match self.to_number(v) {
            Ok(x) => x,
            Err(e) => return Some(Err(e)),
        };
        let lb = self.local_bounds(o);
        let d = self.disp_mut(o)?;
        let m = &mut d.matrix;
        // As Ruffle's `cache_scale_rotation` + `set_scale_y`: rotation and
        // skew apart, then `cos/sin(rotation + skew)`. Bit for bit this is
        // not `atan2(-c, d)`: an unrotated `c` of 0 gives skew -0.0, and
        // `0 + -0.0` is +0.0, so the new `c` is `-0.0 * scale`, -0.0.
        let ax = f64::from(m.b).atan2(f64::from(m.a));
        let skew = (-f64::from(m.c)).atan2(f64::from(m.d)) - ax;
        let ay = ax + skew;
        // A NaN scale builds the matrix as 0 (Ruffle, after Flash).
        let x = if x.is_nan() { 0.0 } else { x };
        let sy = if name == "height" {
            let h = f64::from(lb.height()) / 20.0;
            if h == 0.0 { 0.0 } else { x / h }
        } else {
            x
        };
        if name == "scaleX" {
            m.a = (ax.cos() * x) as f32;
            m.b = (ax.sin() * x) as f32;
        } else {
            m.c = (-ay.sin() * sy) as f32;
            m.d = (ay.cos() * sy) as f32;
        }
        d.script = true;
        Some(Ok(()))
    }

    /// The global functions and container methods (`None`: not one of them).
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub(super) fn lang_builtin(
        &mut self,
        name: &str,
        o: u32,
        args: &[Value],
    ) -> Option<AsResult<Value>> {
        let a0 = super::arg(args, 0);
        Some(match name {
            "getTimer" => Ok(Value::Int(self.clock_ms as i32)),
            "isNaN" => self.to_number(&a0).map(|n| Value::Bool(n.is_nan())),
            "parseFloat" => {
                let s = String::from_utf16_lossy(&self.to_string(&a0));
                let t = s.trim_start();
                let end = (1..=t.len())
                    .rev()
                    .find(|&i| t.is_char_boundary(i) && t[..i].parse::<f64>().is_ok() && !t[..i].ends_with(['e', 'E']))
                    .unwrap_or(0);
                Ok(Value::Number(t[..end].parse().unwrap_or(f64::NAN)))
            }
            "parseInt" => {
                let s = String::from_utf16_lossy(&self.to_string(&a0));
                let mut t = s.trim();
                let neg = t.starts_with('-');
                t = t.trim_start_matches(['-', '+']);
                let mut radix = match self.to_int32(&super::arg(args, 1)) {
                    Ok(r) => r,
                    Err(e) => return Some(Err(e)),
                };
                if (radix == 0 || radix == 16) && (t.starts_with("0x") || t.starts_with("0X")) {
                    t = &t[2..];
                    radix = 16;
                }
                let radix = if radix == 0 { 10 } else { radix };
                if !(2..=36).contains(&radix) {
                    return Some(Ok(Value::Number(f64::NAN)));
                }
                let mut v = 0f64;
                let mut any = false;
                for c in t.chars() {
                    let Some(d) = c.to_digit(36).filter(|d| i32::try_from(*d).is_ok_and(|d| d < radix)) else { break };
                    v = v * f64::from(radix) + f64::from(d);
                    any = true;
                }
                Ok(Value::Number(if !any { f64::NAN } else if neg { -v } else { v }))
            }
            "int" => self.to_int32(&a0).map(Value::Int),
            "uint" => self.coerce(a0, "uint"),
            "Number" => self.to_number(&a0).map(Value::Number),
            "Boolean" => Ok(Value::Bool(a0.to_bool())),
            "String" => Ok(Value::Str(self.to_string(&a0).into())),
            "getDefinitionByName" => {
                let n = String::from_utf16_lossy(&self.to_string(&a0));
                let local = n.rsplit(['.', ':']).next().unwrap_or(&n).to_owned();
                if let Some(i) = (0..self.movie.scripts.len())
                    .find(|&i| self.movie.scripts[i].1.contains(&local.as_str()))
                {
                    self.run_script(i);
                }
                let c = self
                    .movie
                    .classes
                    .iter()
                    .position(|c| c.name == n || c.local == n);
                match c.and_then(|c| self.class_objs[c]) {
                    Some(k) => Ok(Value::Object(ObjRef(k))),
                    // ReferenceError #1065, as Flash and Ruffle (`get_defined_value_handling_vector`);
                    // Iggy unknown (pc-ui-abc.md, "Milestone 3")
                    None => Err(super::reference_error(
                        1065,
                        &format!("Variable {n} is not defined."),
                    )),
                }
            }
            "addChild" => {
                let Value::Object(ObjRef(k)) = a0 else {
                    return Some(Err(null_ref()));
                };
                // Ruffle: a child moved from another parent gets `removed`;
                // the stage events only when it joins or leaves the stage
                let was_on_stage = self.on_stage(k);
                if self.disp(k).and_then(|d| d.parent).is_some() {
                    self.fire_reparent(k);
                }
                if let Some(p) = self.disp(k).and_then(|d| d.parent)
                    && let Some(c) = self.clip_mut(p)
                {
                    c.children.retain(|_, v| *v != k);
                }
                // code-added children follow the timeline's in the render
                // list (keys from CODE_DEPTH on) and report depth 0, as Ruffle's
                // `addChild` (no depth: render list only)
                let key = self
                    .clip(o)
                    .and_then(|c| c.children.keys().next_back().copied())
                    .map_or(CODE_DEPTH, |d| d.max(CODE_DEPTH - 1) + 1);
                if let Some(c) = self.clip_mut(o) {
                    c.children.insert(key, k);
                }
                if let Some(d) = self.disp_mut(k) {
                    d.parent = Some(o);
                    d.depth = 0;
                }
                self.fire_added(k, was_on_stage);
                Ok(a0)
            }
            "getChildAt" | "removeChildAt" => {
                let i = match self.to_int32(&a0) {
                    Ok(i) => i,
                    Err(e) => return Some(Err(e)),
                };
                let found = usize::try_from(i).ok().and_then(|i| {
                    self.clip(o)
                        .and_then(|c| c.children.iter().nth(i).map(|(d, k)| (*d, *k)))
                });
                let Some((depth, k)) = found else {
                    return Some(Err(AsError(
                        "RangeError: Error #2006: The supplied index is out of bounds.".to_owned(),
                    )));
                };
                if name == "removeChildAt" {
                    self.fire_removed(k);
                    if let Some(c) = self.clip_mut(o) {
                        c.children.remove(&depth);
                    }
                    if let Some(d) = self.disp_mut(k) {
                        d.parent = None;
                    }
                }
                Ok(Value::Object(ObjRef(k)))
            }
            _ => return None,
        })
    }
}

/// `callsuper`, `deleteproperty`, `getglobalscope` and for-in
/// (`hasnext2`, `nextname`, `nextvalue`).
impl Rt {
    /// `super.name(args)` from a method of class `class`: the first
    /// definition above it, else the builtin base's native member
    /// (`MovieClip.gotoAndStop` under an override).
    ///
    /// # Errors
    /// A null receiver or a name nothing defines.
    pub fn call_super(
        &mut self,
        this: &Value,
        class: usize,
        name: &str,
        args: &[Value],
    ) -> AsResult<Value> {
        if class < self.movie.classes.len()
            && let Some(f) = self
                .chain(class)
                .get(1..)
                .unwrap_or(&[])
                .iter()
                .find_map(|&k| self.method_of(k, name))
        {
            return f(self, this.clone(), args);
        }
        let Value::Object(r) = this else {
            return Err(null_ref());
        };
        let Some(f) = self.native_get(r.0, name) else {
            return Err(reference_error(
                1070,
                &format!("Method {name} not found on super"),
            ));
        };
        self.call_value(&f, this, args)
    }

    /// `delete o[name]`: a dynamic property or an array element.
    ///
    /// # Errors
    /// A null receiver.
    pub fn delete_prop(&mut self, v: &Value, name: &str) -> AsResult<bool> {
        let Value::Object(r) = v else {
            return Err(null_ref());
        };
        let o = &mut self.objs[r.0 as usize];
        if let Kind::Array(items) = &mut o.kind
            && let Ok(i) = name.parse::<usize>()
        {
            if let Some(x) = items.get_mut(i) {
                *x = Value::Undefined;
            }
            return Ok(true);
        }
        o.dynamic.retain(|(k, _)| k != name);
        Ok(true)
    }

    /// The class objects a method of `class` sees, base first (the outer
    /// scope `newclass` captures; the global is searched last anyway).
    #[must_use]
    pub fn class_scope(&self, class: usize) -> Vec<Value> {
        self.chain(class)
            .iter()
            .rev()
            .filter_map(|&k| self.class_objs.get(k).copied().flatten())
            .map(|k| Value::Object(ObjRef(k)))
            .collect()
    }

    /// Runs the script that defines movie class `c` if it has not run (a
    /// symbol's class instantiated before any lookup of its name: the
    /// class object and its statics exist before its constructor runs).
    pub(super) fn ensure_class(&mut self, c: usize) {
        if self.class_objs.get(c).copied().flatten().is_some() {
            return;
        }
        let local = self.movie.classes[c].local;
        if let Some(i) = (0..self.movie.scripts.len())
            .find(|&i| !self.scripts_run[i] && self.movie.scripts[i].1.contains(&local))
        {
            self.run_script(i);
        }
    }

    /// The global object (`getglobalscope`).
    #[must_use]
    pub fn global_object(&self) -> Value {
        Value::Object(ObjRef(self.global))
    }

    /// The enumerable names of an object, in for-in order: array indices,
    /// then dynamic properties in insertion order.
    fn enumerants(&self, o: u32) -> Vec<Value> {
        let ob = &self.objs[o as usize];
        let mut out: Vec<Value> = match &ob.kind {
            Kind::Array(items) => (0..items.len())
                .map(|i| Value::Int(i32::try_from(i).unwrap_or(i32::MAX)))
                .collect(),
            _ => Vec::new(),
        };
        out.extend(ob.dynamic.iter().map(|(k, _)| Value::str(k)));
        out
    }

    /// `hasnext2`: advances `index` (1-based) to the next enumerable
    /// property of `obj`; at the end `obj` becomes null and `index` 0
    /// (no prototype has enumerable properties here).
    ///
    /// # Errors
    /// A non-numeric index (never from compiled code).
    pub fn has_next2(&mut self, obj: &mut Value, index: &mut Value) -> AsResult<bool> {
        let i = usize::try_from(self.to_int32(index)?).unwrap_or(0);
        if let Value::Object(r) = obj
            && i < self.enumerants(r.0).len()
        {
            *index = Value::Int(i32::try_from(i + 1).unwrap_or(i32::MAX));
            return Ok(true);
        }
        *obj = Value::Null;
        *index = Value::Int(0);
        Ok(false)
    }

    /// `nextname`: the name at a `hasnext2` index.
    ///
    /// # Errors
    /// A non-object (never from compiled code).
    pub fn next_name(&mut self, obj: &Value, index: &Value) -> AsResult<Value> {
        let i = usize::try_from(self.to_int32(index)?).unwrap_or(0);
        let Value::Object(r) = obj else {
            return Err(null_ref());
        };
        Ok(i.checked_sub(1)
            .and_then(|k| self.enumerants(r.0).get(k).cloned())
            .unwrap_or_default())
    }

    /// `nextvalue`: the value at a `hasnext2` index.
    ///
    /// # Errors
    /// A non-object, or the getter's error.
    pub fn next_value(&mut self, obj: &Value, index: &Value) -> AsResult<Value> {
        let name = self.next_name(obj, index)?;
        let k = self.key(&name)?;
        self.get_prop(obj, &k)
    }
}

impl Rt {
    /// The declared type of a class's static field or a script `var`
    /// (`o` the class object or the global object): stores coerce to it.
    fn static_type(&self, o: u32, name: &str) -> Option<&'static str> {
        let slots: Vec<&'static [Slot]> = match &self.objs[o as usize].kind {
            Kind::MovieClass(c) => vec![self.movie.classes[*c].static_slots],
            Kind::Global => self.movie.script_slots.to_vec(),
            _ => return None,
        };
        slots
            .iter()
            .find_map(|s| s.iter().find(|(n, _, _)| *n == name).map(|(_, t, _)| *t))
    }
}

/// The `Error` classes of the AVM2 core: all extend `Error`.
const ERROR_CLASSES: &[&str] = &[
    "Error",
    "ArgumentError",
    "EvalError",
    "RangeError",
    "ReferenceError",
    "SecurityError",
    "SyntaxError",
    "TypeError",
    "URIError",
    "VerifyError",
];

impl Rt {
    /// The value a `catch` sees for a runtime error: a plain object with
    /// `name`, `message` and `errorID` read from the error's text
    /// (`TypeError: Error #1009: message`).
    pub fn error_value(&mut self, e: &AsError) -> Value {
        let (name, rest) = e.0.split_once(": ").unwrap_or(("Error", &e.0));
        let (id, message) = rest
            .strip_prefix("Error #")
            .and_then(|r| r.split_once(": "))
            .map_or((0, rest), |(n, m)| (n.parse().unwrap_or(0), m));
        let o = self.alloc(None, Kind::Plain);
        let d = &mut self.objs[o as usize].dynamic;
        set_dynamic(d, "name", Value::str(name));
        set_dynamic(d, "message", Value::str(message));
        set_dynamic(d, "errorID", Value::Int(id));
        Value::Object(ObjRef(o))
    }

    /// Whether a handler for `ty` takes the caught value: `*`, `Error` or
    /// the error's own class.
    pub fn catch_matches(&mut self, v: &Value, ty: &str) -> bool {
        if matches!(ty, "*" | "") {
            return true;
        }
        let Value::Object(r) = v else {
            return false;
        };
        let name = match self.objs[r.0 as usize].dynamic.iter().find(|(k, _)| k == "name") {
            Some((_, n)) => n.as_string().unwrap_or_default(),
            None => return false,
        };
        ty == name || (ty == "Error" && ERROR_CLASSES.contains(&name.as_str()))
    }
}

impl Rt {
    /// Method entry (`FFX_UI_TRACE` builds only).
    pub fn trace_in(&mut self, label: &'static str) {
        self.trace.push(label);
    }

    /// Method exit; the stack of the innermost failing method is kept.
    pub fn trace_out(&mut self, failed: bool) {
        if failed && (!self.trace_failing || self.trace.len() >= self.trace_last) {
            let s: Vec<&str> = self.trace.iter().rev().take(8).copied().collect();
            self.err_stacks.push(s.join(" < "));
        }
        self.trace_failing = failed;
        if failed {
            self.trace_last = self.trace.len();
        }
        self.trace.pop();
    }
}

impl Rt {
    fn array_items(&self, v: &Value) -> Option<Vec<Value>> {
        if let Value::Object(r) = v
            && let Kind::Array(items) = &self.objs[r.0 as usize].kind
        {
            return Some(items.clone());
        }
        None
    }

    /// An index argument as `Array` methods read it: `undefined` is
    /// `default`, a negative one counts from the end, clamped to `0..=len`.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn array_pos(&mut self, v: &Value, len: usize, default: usize) -> AsResult<usize> {
        if matches!(v, Value::Undefined) {
            return Ok(default);
        }
        let n = self.to_number(v)?;
        let n = if n.is_nan() { 0.0 } else { n.trunc() };
        let len_f = len as f64;
        let p = if n < 0.0 { (len_f + n).max(0.0) } else { n.min(len_f) };
        Ok(p as usize)
    }

    /// `Array.concat`, `slice`, `splice`, `shift`, `unshift`, `reverse`.
    pub(super) fn array_more(&mut self, name: &str, o: u32, args: &[Value]) -> AsResult<Value> {
        let Kind::Array(items) = &self.objs[o as usize].kind else {
            return Ok(Value::Undefined);
        };
        let items = items.clone();
        let len = items.len();
        let set = |rt: &mut Rt, v: Vec<Value>| rt.objs[o as usize].kind = Kind::Array(v);
        match name {
            "concat" => {
                let mut out = items;
                for a in args {
                    match self.array_items(a) {
                        Some(v) => out.extend(v),
                        None => out.push(a.clone()),
                    }
                }
                Ok(self.new_array(out))
            }
            "slice" => {
                let a = self.array_pos(&super::arg(args, 0), len, 0)?;
                let b = self.array_pos(&super::arg(args, 1), len, len)?;
                Ok(self.new_array(items[a..b.max(a)].to_vec()))
            }
            "splice" => {
                if args.is_empty() {
                    return Ok(self.new_array(Vec::new()));
                }
                let a = self.array_pos(&args[0], len, 0)?;
                let n = match args.get(1) {
                    None => len - a,
                    Some(v) => {
                        let d = self.to_number(v)?;
                        let d = if d.is_nan() { 0.0 } else { d.trunc().max(0.0) };
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let d = d.min((len - a) as f64) as usize;
                        d
                    }
                };
                let mut v = items;
                let removed: Vec<Value> = v
                    .splice(a..a + n, args.iter().skip(2).cloned())
                    .collect();
                set(self, v);
                Ok(self.new_array(removed))
            }
            "shift" => {
                let mut v = items;
                let first = if v.is_empty() { Value::Undefined } else { v.remove(0) };
                set(self, v);
                Ok(first)
            }
            "unshift" => {
                let mut v: Vec<Value> = args.to_vec();
                v.extend(items);
                let n = v.len();
                set(self, v);
                Ok(Value::Int(i32::try_from(n).unwrap_or(i32::MAX)))
            }
            _ => {
                let mut v = items;
                v.reverse();
                set(self, v);
                Ok(Value::Object(ObjRef(o)))
            }
        }
    }
}

impl Rt {
    /// `ColorMatrixFilter(matrix)`: a plain object holding its 20 numbers.
    pub(super) fn new_color_matrix(&mut self, matrix: &Value) -> Value {
        let o = self.alloc(None, Kind::Plain);
        set_dynamic(
            &mut self.objs[o as usize].dynamic,
            "__filter",
            Value::str("ColorMatrix"),
        );
        set_dynamic(&mut self.objs[o as usize].dynamic, "matrix", matrix.clone());
        Value::Object(ObjRef(o))
    }

    /// `displayObject.filters = [..]`: the `ColorMatrixFilter`s of the array
    /// become the node's filter list (the only filter the movies build in code).
    fn set_filters(&mut self, o: u32, v: &Value) -> AsResult<()> {
        let items = self.array_items(v).unwrap_or_default();
        let mut list = Vec::new();
        for f in items {
            let Value::Object(r) = f else { continue };
            let get = |rt: &Rt, n: &str| {
                rt.objs[r.0 as usize]
                    .dynamic
                    .iter()
                    .find(|(k, _)| k == n)
                    .map(|(_, v)| v.clone())
            };
            if get(self, "__filter").and_then(|v| v.as_string()).as_deref() != Some("ColorMatrix") {
                continue;
            }
            let nums = get(self, "matrix")
                .and_then(|m| self.array_items(&m))
                .unwrap_or_default();
            let mut m = [0f32; 20];
            for (i, x) in nums.iter().take(20).enumerate() {
                #[allow(clippy::cast_possible_truncation)]
                {
                    m[i] = self.to_number(x)? as f32;
                }
            }
            list.push(Filter::ColorMatrix(m));
        }
        let leaked: &'static [Filter] = Box::leak(list.into_boxed_slice());
        if let Some(d) = self.disp_mut(o) {
            d.filters = leaked;
        }
        Ok(())
    }
}
