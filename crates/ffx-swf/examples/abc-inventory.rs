//! What the game's 19 movies' `ActionScript` 3 uses: the ABC translator's
//! coverage list (`docs/formats/pc-ui-abc.md`).
//!
//! ```text
//! abc-inventory [--vbf <FFX_Data.vbf>] [--movie <name.swf>] [--locations]
//! ```
//!
//! Reads every `.swf` of the player's `FFX_Data.vbf`
//! (`FFX_GAME_DIR/data/FFX_Data.vbf` by default) and prints, per movie, the
//! script/class/method counts, every AVM2 opcode with its count, the Flash
//! and global builtins referenced (by class, with members), the exception
//! handlers, the dynamic features (runtime multinames, `with`, activations,
//! closures, for-in, namespace-set lookups ...), the timeline frame scripts
//! (`addFrameScript`) and the `SymbolClass` bindings; then the same over all
//! movies. `--movie` prints one movie in full; `--locations` adds the
//! `Class/method` of every dynamic feature (otherwise the first 3).
//!
//! The receiver of a property access is typed by a small linear stack
//! simulation per method (locals from the parameter types, `this`, slot,
//! getter and method return types of the movie's own classes, `coerce` and
//! `getlex` of a class). Accesses whose receiver it cannot type are listed
//! under `?` (they are a builtin member when no movie class defines the
//! name). Branch merges are not modelled: the stack is cleared after
//! `jump`, `returnvalue`, `returnvoid` and `throw`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use ffx_swf::abc::{Abc, blocks};
use ruffle_core::swf;
use ruffle_core::swf::avm2::types::{Index, Method, Multiname, Namespace, Op, TraitKind};

type Ty = Option<String>;

/// The top-level (package-less) builtin classes of AS3.
const GLOBAL_CLASSES: &[&str] = &[
    "Object",
    "Function",
    "Class",
    "Array",
    "String",
    "Number",
    "int",
    "uint",
    "Boolean",
    "Math",
    "Date",
    "RegExp",
    "Error",
    "ArgumentError",
    "TypeError",
    "RangeError",
    "ReferenceError",
    "SecurityError",
    "XML",
    "XMLList",
    "Namespace",
    "QName",
    "JSON",
    "Vector",
];

/// A class defined by the movie.
struct OwnClass {
    sup: String,
    /// Member name -> its static type (`None`: `*`).
    members: BTreeMap<String, Ty>,
}

#[derive(Default)]
struct Inv {
    scripts: usize,
    classes: usize,
    methods: usize,
    bodies: usize,
    ops: BTreeMap<String, u64>,
    /// Builtin class (or `<global>`, `?`) -> member -> count.
    builtins: BTreeMap<String, BTreeMap<String, u64>>,
    /// Feature -> locations.
    dynamic: BTreeMap<String, Vec<String>>,
    exceptions: Vec<String>,
    frame_scripts: Vec<String>,
    /// `(symbol id, class, what the id is)`.
    symbols: Vec<(u16, String, String)>,
    /// Movie class -> superclass.
    supers: BTreeMap<String, String>,
    calls_in: BTreeSet<String>,
    offers: BTreeSet<String>,
    timeline: String,
    /// Property names looked up in a namespace set of more than one
    /// namespace (ordinary compiler output for unqualified names).
    ns_set: u64,
}

impl Inv {
    fn feature(&mut self, f: &str, at: &str) {
        self.dynamic
            .entry(f.to_owned())
            .or_default()
            .push(at.to_owned());
    }
    fn builtin(&mut self, class: &str, member: &str) {
        *self
            .builtins
            .entry(class.to_owned())
            .or_default()
            .entry(member.to_owned())
            .or_default() += 1;
    }
    fn merge(&mut self, o: &Self, movie: &str) {
        self.scripts += o.scripts;
        self.classes += o.classes;
        self.methods += o.methods;
        self.bodies += o.bodies;
        self.ns_set += o.ns_set;
        for (k, v) in &o.ops {
            *self.ops.entry(k.clone()).or_default() += v;
        }
        for (c, ms) in &o.builtins {
            let e = self.builtins.entry(c.clone()).or_default();
            for (m, n) in ms {
                *e.entry(m.clone()).or_default() += n;
            }
        }
        for (f, at) in &o.dynamic {
            let e = self.dynamic.entry(f.clone()).or_default();
            e.extend(at.iter().map(|a| format!("{movie}:{a}")));
        }
        self.exceptions
            .extend(o.exceptions.iter().map(|a| format!("{movie}:{a}")));
        self.frame_scripts
            .extend(o.frame_scripts.iter().map(|a| format!("{movie}:{a}")));
        self.calls_in.extend(o.calls_in.iter().cloned());
        self.offers.extend(o.offers.iter().cloned());
    }
}

fn op_name(op: &Op) -> String {
    let d = format!("{op:?}");
    d.split([' ', '{', '(']).next().unwrap_or(&d).to_owned()
}

/// The multiname's kind: 0 static `QName`, 1 namespace-set, 2 runtime
/// namespace, 3 runtime name (`obj[expr]`), 4 both runtime.
fn mn_kind(abc: &Abc, i: Index<Multiname>) -> (u8, usize) {
    let m =
        i.0.checked_sub(1)
            .and_then(|k| abc.file.constant_pool.multinames.get(k as usize));
    let set_len = |s: &Index<Vec<Index<Namespace>>>| {
        s.0.checked_sub(1)
            .and_then(|k| abc.file.constant_pool.namespace_sets.get(k as usize))
            .map_or(0, Vec::len)
    };
    match m {
        Some(
            Multiname::Multiname { namespace_set, .. }
            | Multiname::MultinameA { namespace_set, .. },
        ) => (1, set_len(namespace_set)),
        Some(Multiname::RTQName { .. } | Multiname::RTQNameA { .. }) => (2, 0),
        Some(Multiname::MultinameL { .. } | Multiname::MultinameLA { .. }) => (3, 0),
        Some(Multiname::RTQNameL | Multiname::RTQNameLA) => (4, 0),
        _ => (0, 0),
    }
}

/// Extra operands a runtime multiname pops.
fn rt_pops(abc: &Abc, i: Index<Multiname>) -> usize {
    match mn_kind(abc, i).0 {
        2 | 3 => 1,
        4 => 2,
        _ => 0,
    }
}

struct Ctx<'a> {
    abc: &'a Abc,
    own: BTreeMap<String, OwnClass>,
    /// Bare name -> qualified, for the movie's classes and every `flash.*`
    /// `QName` in the pool.
    qualify: BTreeMap<String, String>,
}

impl Ctx<'_> {
    fn ty(&self, i: Index<Multiname>) -> Ty {
        if i.0 == 0 {
            return None;
        }
        let n = self.abc.name(i);
        if n == "*" || n == "[runtime]" {
            return None;
        }
        let bare = n.rsplit('.').next().unwrap_or(&n).to_owned();
        Some(self.qualify.get(&bare).cloned().unwrap_or(n))
    }

    /// Finds `member` on `class`: `Ok(type)` when a movie class defines it,
    /// `Err(builtin class)` when the chain reaches a builtin.
    fn lookup(&self, class: &str, member: &str) -> std::result::Result<Ty, String> {
        let mut c = class.to_owned();
        for _ in 0..32 {
            let Some(oc) = self.own.get(&c) else {
                return Err(c);
            };
            if let Some(t) = oc.members.get(member) {
                return Ok(t.clone());
            }
            c.clone_from(&oc.sup);
        }
        Err(c)
    }

    fn defines(&self, member: &str) -> bool {
        self.own.values().any(|c| c.members.contains_key(member))
    }

    fn is_class_name(&self, bare: &str) -> bool {
        self.own.contains_key(bare)
            || self.qualify.contains_key(bare)
            || GLOBAL_CLASSES.contains(&bare)
    }
}

fn method_ret(abc: &Abc, m: Index<Method>) -> Index<Multiname> {
    abc.file
        .methods
        .get(m.0 as usize)
        .map_or(Index::new(0), |m| m.return_type)
}

fn build_ctx(abc: &Abc) -> Ctx<'_> {
    let mut own = BTreeMap::new();
    let mut qualify = BTreeMap::new();
    for m in &abc.file.constant_pool.multinames {
        if let Multiname::QName { namespace, name } = m
            && let Some(Namespace::Package(p)) = namespace
                .0
                .checked_sub(1)
                .and_then(|k| abc.file.constant_pool.namespaces.get(k as usize))
        {
            let p = abc.string(*p);
            if p.starts_with("flash.") || p.starts_with("fl.") {
                qualify.insert(abc.string(*name), format!("{p}.{}", abc.string(*name)));
            }
        }
    }
    for inst in &abc.file.instances {
        let q = abc.name(inst.name);
        let bare = q.rsplit('.').next().unwrap_or(&q).to_owned();
        qualify.insert(bare, q);
    }
    let mut ctx = Ctx {
        abc,
        own: BTreeMap::new(),
        qualify,
    };
    for (inst, class) in abc.file.instances.iter().zip(&abc.file.classes) {
        let mut members = BTreeMap::new();
        for t in inst.traits.iter().chain(&class.traits) {
            let ty = match &t.kind {
                TraitKind::Slot { type_name, .. } | TraitKind::Const { type_name, .. } => {
                    ctx.ty(*type_name)
                }
                TraitKind::Method { method, .. } | TraitKind::Getter { method, .. } => {
                    ctx.ty(method_ret(abc, *method))
                }
                TraitKind::Setter { method, .. } => abc
                    .file
                    .methods
                    .get(method.0 as usize)
                    .and_then(|m| m.params.first())
                    .and_then(|p| ctx.ty(p.kind)),
                TraitKind::Class { .. } => Some("Class".to_owned()),
                TraitKind::Function { .. } => Some("Function".to_owned()),
            };
            members.insert(abc.bare(t.name), ty);
        }
        let sup = ctx
            .ty(inst.super_name)
            .unwrap_or_else(|| "Object".to_owned());
        own.insert(
            ctx.ty(inst.name).unwrap_or_default(),
            OwnClass { sup, members },
        );
    }
    ctx.own = own;
    ctx
}

/// One method body: opcodes, builtin accesses, dynamic features.
#[allow(
    clippy::too_many_lines,
    clippy::many_single_char_names,
    clippy::match_same_arms
)]
fn scan(ctx: &Ctx, inv: &mut Inv, mi: Index<Method>, owner: &str, at: &str, this: bool) {
    let abc = ctx.abc;
    let Some(m) = abc.file.methods.get(mi.0 as usize) else {
        return;
    };
    let mut locals: Vec<Ty> = vec![if this { Some(owner.to_owned()) } else { None }];
    locals.extend(m.params.iter().map(|p| ctx.ty(p.kind)));
    let mut st: Vec<Ty> = Vec::new();
    let scope = Some("<scope>".to_owned());
    let pop = |st: &mut Vec<Ty>, n: usize| {
        let mut last = None;
        for _ in 0..n {
            last = st.pop().flatten();
        }
        last
    };
    // Records a member access on `recv`; answers the member's type.
    let access = |inv: &mut Inv, recv: Ty, i: Index<Multiname>, op: &str| -> Ty {
        let (kind, set) = mn_kind(abc, i);
        if kind >= 2 {
            inv.feature(&format!("runtime multiname ({op})"), at);
        } else if kind == 1 && set > 1 {
            inv.ns_set += 1;
        }
        let name = abc.bare(i);
        if kind >= 3 {
            let r = recv.unwrap_or_else(|| "?".to_owned());
            inv.builtin(&r, "[expr]");
            return None;
        }
        match recv.as_deref() {
            Some("<scope>") => match ctx.lookup(owner, &name) {
                Ok(t) => t,
                Err(_) if ctx.is_class_name(&name) => {
                    let q = ctx.ty(i).unwrap_or(name);
                    if !ctx.own.contains_key(&q) {
                        inv.builtin(&q, "<class>");
                    }
                    Some(q)
                }
                Err(b)
                    if !b.is_empty()
                        && b != "Object"
                        && !name.chars().next().is_some_and(char::is_uppercase) =>
                {
                    // Inherited from the builtin superclass (`addChild` on `this`).
                    inv.builtin(&b, &name);
                    None
                }
                Err(_) if name.chars().next().is_some_and(char::is_uppercase) => {
                    // A static of an enclosing class or an unresolved scope name.
                    inv.builtin("<scope, unresolved>", &name);
                    None
                }
                Err(_) => {
                    inv.builtin("<global>", &name);
                    None
                }
            },
            Some(r) => match ctx.lookup(r, &name) {
                Ok(t) => t,
                Err(b) => {
                    let b = if b.is_empty() {
                        "<scope, unresolved>".to_owned()
                    } else {
                        b
                    };
                    inv.builtin(&b, &name);
                    None
                }
            },
            None => {
                if !ctx.defines(&name) {
                    inv.builtin("?", &name);
                }
                None
            }
        }
    };
    for op in abc.ops(mi) {
        *inv.ops.entry(op_name(&op)).or_default() += 1;
        let n = |k: u32| k as usize;
        match op {
            Op::GetLocal { index } => st.push(locals.get(n(index)).cloned().flatten()),
            Op::SetLocal { index } => {
                let t = pop(&mut st, 1);
                if locals.len() <= n(index) {
                    locals.resize(n(index) + 1, None);
                }
                locals[n(index)] = t;
            }
            Op::Kill { .. }
            | Op::IncLocal { .. }
            | Op::IncLocalI { .. }
            | Op::DecLocal { .. }
            | Op::DecLocalI { .. }
            | Op::Label
            | Op::Nop
            | Op::Debug { .. }
            | Op::DebugFile { .. }
            | Op::DebugLine { .. }
            | Op::Bkpt
            | Op::BkptLine { .. }
            | Op::Timestamp
            | Op::PopScope
            | Op::Dxns { .. }
            | Op::CheckFilter => {
                if matches!(op, Op::Dxns { .. } | Op::CheckFilter) {
                    inv.feature("E4X (dxns/checkfilter)", at);
                }
            }
            Op::GetLex { index } => {
                let t = access(inv, scope.clone(), index, "getlex");
                st.push(t);
            }
            Op::FindPropStrict { index } | Op::FindProperty { index } | Op::FindDef { index } => {
                pop(&mut st, rt_pops(abc, index));
                st.push(scope.clone());
            }
            Op::GetProperty { index } => {
                pop(&mut st, rt_pops(abc, index));
                let r = pop(&mut st, 1);
                st.push(access(inv, r, index, "getproperty"));
            }
            Op::SetProperty { index } | Op::InitProperty { index } => {
                pop(&mut st, 1 + rt_pops(abc, index));
                let r = pop(&mut st, 1);
                access(inv, r, index, "setproperty");
            }
            Op::DeleteProperty { index } => {
                inv.feature("delete", at);
                pop(&mut st, rt_pops(abc, index));
                let r = pop(&mut st, 1);
                access(inv, r, index, "deleteproperty");
                st.push(Some("Boolean".into()));
            }
            Op::CallProperty { index, num_args }
            | Op::CallPropLex { index, num_args }
            | Op::CallPropVoid { index, num_args } => {
                pop(&mut st, n(num_args) + rt_pops(abc, index));
                let r = pop(&mut st, 1);
                let name = abc.bare(index);
                if name == "addFrameScript" {
                    inv.frame_scripts.push(format!("{at} ({num_args} args)"));
                }
                let t = access(inv, r, index, "callproperty");
                if !matches!(op, Op::CallPropVoid { .. }) {
                    st.push(t);
                }
            }
            Op::ConstructProp { index, num_args } => {
                pop(&mut st, n(num_args) + rt_pops(abc, index));
                let r = pop(&mut st, 1);
                let t = access(inv, r, index, "constructprop");
                let q = ctx.ty(index);
                if let Some(q) = &q
                    && !ctx.own.contains_key(q)
                {
                    inv.builtin(q, "<new>");
                }
                st.push(q.or(t));
            }
            Op::CallSuper { index, num_args } | Op::CallSuperVoid { index, num_args } => {
                pop(&mut st, n(num_args) + rt_pops(abc, index) + 1);
                let sup = ctx.own.get(owner).map(|c| c.sup.clone());
                let t = access(inv, sup, index, "callsuper");
                if matches!(op, Op::CallSuper { .. }) {
                    st.push(t);
                }
            }
            Op::GetSuper { index } => {
                pop(&mut st, rt_pops(abc, index) + 1);
                let sup = ctx.own.get(owner).map(|c| c.sup.clone());
                st.push(access(inv, sup, index, "getsuper"));
            }
            Op::SetSuper { index } => {
                pop(&mut st, rt_pops(abc, index) + 2);
                let sup = ctx.own.get(owner).map(|c| c.sup.clone());
                access(inv, sup, index, "setsuper");
            }
            Op::GetDescendants { index } => {
                inv.feature("E4X (getdescendants)", at);
                pop(&mut st, rt_pops(abc, index) + 1);
                st.push(None);
            }
            Op::Coerce { index } | Op::AsType { type_name: index } => {
                pop(&mut st, 1);
                let t = ctx.ty(index);
                if let Some(q) = &t
                    && !ctx.own.contains_key(q)
                {
                    inv.builtin(q, "<type>");
                }
                st.push(t);
            }
            Op::IsType { index } => {
                pop(&mut st, 1);
                if let Some(q) = ctx.ty(index)
                    && !ctx.own.contains_key(&q)
                {
                    inv.builtin(&q, "<type>");
                }
                st.push(Some("Boolean".into()));
            }
            Op::CoerceS | Op::ConvertS | Op::TypeOf | Op::EscXAttr | Op::EscXElem => {
                if matches!(op, Op::EscXAttr | Op::EscXElem) {
                    inv.feature("E4X (esc_x*)", at);
                }
                if matches!(op, Op::TypeOf) {
                    inv.feature("typeof", at);
                }
                pop(&mut st, 1);
                st.push(Some("String".into()));
            }
            Op::CoerceI
            | Op::ConvertI
            | Op::CoerceU
            | Op::ConvertU
            | Op::CoerceD
            | Op::ConvertD
            | Op::CoerceB
            | Op::ConvertB
            | Op::Not
            | Op::Negate
            | Op::NegateI
            | Op::Increment
            | Op::IncrementI
            | Op::Decrement
            | Op::DecrementI
            | Op::BitNot
            | Op::Sxi1
            | Op::Sxi8
            | Op::Sxi16
            | Op::Li8
            | Op::Li16
            | Op::Li32
            | Op::Lf32
            | Op::Lf64 => {
                pop(&mut st, 1);
                st.push(None);
            }
            Op::CoerceA | Op::CoerceO | Op::ConvertO => {}
            Op::Add
            | Op::AddI
            | Op::Subtract
            | Op::SubtractI
            | Op::Multiply
            | Op::MultiplyI
            | Op::Divide
            | Op::Modulo
            | Op::BitAnd
            | Op::BitOr
            | Op::BitXor
            | Op::LShift
            | Op::RShift
            | Op::URShift
            | Op::Equals
            | Op::StrictEquals
            | Op::LessThan
            | Op::LessEquals
            | Op::GreaterThan
            | Op::GreaterEquals
            | Op::In
            | Op::InstanceOf
            | Op::IsTypeLate
            | Op::AsTypeLate
            | Op::NextName
            | Op::NextValue
            | Op::HasNext => {
                match op {
                    Op::In => inv.feature("in", at),
                    Op::InstanceOf | Op::IsTypeLate | Op::AsTypeLate => {
                        inv.feature("late type test (instanceof/istypelate/astypelate)", at);
                    }
                    Op::NextName | Op::NextValue | Op::HasNext => {
                        inv.feature("for-in / for-each (hasnext/nextname/nextvalue)", at);
                    }
                    _ => {}
                }
                pop(&mut st, 2);
                st.push(None);
            }
            Op::HasNext2 { .. } => {
                inv.feature("for-in / for-each (hasnext/nextname/nextvalue)", at);
                st.push(None);
            }
            Op::PushString { .. } => st.push(Some("String".into())),
            Op::PushByte { .. } | Op::PushShort { .. } | Op::PushInt { .. } => {
                st.push(Some("int".into()));
            }
            Op::PushUint { .. } => st.push(Some("uint".into())),
            Op::PushDouble { .. } | Op::PushNaN => st.push(Some("Number".into())),
            Op::PushTrue | Op::PushFalse => st.push(Some("Boolean".into())),
            Op::PushNull
            | Op::PushUndefined
            | Op::PushNamespace { .. }
            | Op::GetGlobalScope
            | Op::GetOuterScope { .. }
            | Op::GetScopeObject { .. }
            | Op::GetGlobalSlot { .. } => {
                if matches!(op, Op::PushNamespace { .. }) {
                    inv.feature("pushnamespace", at);
                }
                st.push(None);
            }
            Op::NewActivation => {
                inv.feature("newactivation", at);
                st.push(None);
            }
            Op::NewCatch { .. } => st.push(None),
            Op::NewFunction { .. } => {
                inv.feature("closure (newfunction)", at);
                st.push(Some("Function".into()));
            }
            Op::NewClass { .. } => {
                pop(&mut st, 1);
                st.push(Some("Class".into()));
            }
            Op::NewArray { num_args } => {
                pop(&mut st, n(num_args));
                inv.builtin("Array", "<literal>");
                st.push(Some("Array".into()));
            }
            Op::NewObject { num_args } => {
                pop(&mut st, 2 * n(num_args));
                inv.builtin("Object", "<literal>");
                st.push(Some("Object".into()));
            }
            Op::ApplyType { num_types } => {
                inv.feature("applytype (Vector.<T>)", at);
                pop(&mut st, n(num_types) + 1);
                st.push(None);
            }
            Op::Call { num_args } => {
                inv.feature("call on a function value", at);
                pop(&mut st, n(num_args) + 2);
                st.push(None);
            }
            Op::CallMethod { num_args, .. } | Op::CallStatic { num_args, .. } => {
                pop(&mut st, n(num_args) + 1);
                st.push(None);
            }
            Op::Construct { num_args } => {
                inv.feature("construct on a value", at);
                pop(&mut st, n(num_args) + 1);
                st.push(None);
            }
            Op::ConstructSuper { num_args } => {
                pop(&mut st, n(num_args) + 1);
            }
            Op::Dup => {
                let t = st.last().cloned().flatten();
                st.push(t);
            }
            Op::Swap => {
                let l = st.len();
                if l >= 2 {
                    st.swap(l - 1, l - 2);
                }
            }
            Op::Pop
            | Op::PushScope
            | Op::IfTrue { .. }
            | Op::IfFalse { .. }
            | Op::SetGlobalSlot { .. }
            | Op::DxnsLate
            | Op::LookupSwitch(_) => {
                if matches!(op, Op::DxnsLate) {
                    inv.feature("E4X (dxns/checkfilter)", at);
                }
                pop(&mut st, 1);
            }
            Op::PushWith => {
                inv.feature("with", at);
                pop(&mut st, 1);
            }
            Op::GetSlot { .. } => {
                pop(&mut st, 1);
                st.push(None);
            }
            Op::SetSlot { .. } | Op::Si8 | Op::Si16 | Op::Si32 | Op::Sf32 | Op::Sf64 => {
                pop(&mut st, 2);
            }
            Op::IfEq { .. }
            | Op::IfNe { .. }
            | Op::IfGe { .. }
            | Op::IfGt { .. }
            | Op::IfLe { .. }
            | Op::IfLt { .. }
            | Op::IfNge { .. }
            | Op::IfNgt { .. }
            | Op::IfNle { .. }
            | Op::IfNlt { .. }
            | Op::IfStrictEq { .. }
            | Op::IfStrictNe { .. } => {
                pop(&mut st, 2);
            }
            Op::Jump { .. } | Op::ReturnValue | Op::ReturnVoid | Op::Throw => {
                if matches!(op, Op::Throw) {
                    inv.feature("throw", at);
                }
                st.clear();
            }
        }
    }
    // Exception handlers.
    if let Some(body) = m
        .body
        .and_then(|b| abc.file.method_bodies.get(b.0 as usize))
    {
        for e in &body.exceptions {
            inv.exceptions
                .push(format!("{at} catch({})", abc.name(e.type_name)));
        }
    }
}

#[allow(clippy::too_many_lines)]
fn inventory(name: &str, data: &[u8]) -> Result<Inv> {
    let mut inv = Inv::default();
    // Timeline: SymbolClass bindings, sprites, frames.
    let buf = swf::decompress_swf(data).map_err(|e| anyhow!("{e}"))?;
    let parsed = swf::parse_swf(&buf).map_err(|e| anyhow!("{e}"))?;
    let mut sprites: BTreeMap<u16, u16> = BTreeMap::new();
    let mut kinds: BTreeMap<u16, &str> = BTreeMap::new();
    let mut labels = 0usize;
    for t in &parsed.tags {
        match t {
            swf::Tag::DefineSprite(s) => {
                sprites.insert(s.id, s.num_frames);
                labels += s
                    .tags
                    .iter()
                    .filter(|t| matches!(t, swf::Tag::FrameLabel(_)))
                    .count();
            }
            swf::Tag::DefineBitsLossless(b) => {
                kinds.insert(b.id, "bitmap");
            }
            swf::Tag::DefineBitsJpeg3(b) => {
                kinds.insert(b.id, "bitmap");
            }
            swf::Tag::DefineBits { id, .. } => {
                kinds.insert(*id, "bitmap");
            }
            swf::Tag::DefineFont2(f) => {
                kinds.insert(f.id, "font");
            }
            swf::Tag::DefineButton2(b) => {
                kinds.insert(b.id, "button");
            }
            swf::Tag::DefineShape(s) => {
                kinds.insert(s.id, "shape");
            }
            swf::Tag::DefineSound(s) => {
                kinds.insert(s.id, "sound");
            }
            swf::Tag::FrameLabel(_) => labels += 1,
            _ => {}
        }
    }
    for t in &parsed.tags {
        if let swf::Tag::SymbolClass(links) = t {
            for l in links {
                let what = if l.id == 0 {
                    "document (main timeline)".to_owned()
                } else if let Some(f) = sprites.get(&l.id) {
                    format!("sprite, {f} frames")
                } else {
                    kinds.get(&l.id).map_or("other", |k| *k).to_owned()
                };
                inv.symbols.push((
                    l.id,
                    l.class_name.to_str_lossy(swf::UTF_8).into_owned(),
                    what,
                ));
            }
        }
    }
    inv.timeline = format!(
        "{} frames at {} fps, {} sprites, {} frame labels",
        parsed.header.num_frames(),
        parsed.header.frame_rate(),
        sprites.len(),
        labels
    );
    let movie = ffx_swf::abc::Movie::from_swf(data)?;
    inv.offers
        .extend(movie.callbacks.iter().map(|c| format!("{name}:{c}")));
    inv.calls_in
        .extend(movie.calls.iter().map(|c| format!("{name}:{c}")));
    for abc in blocks(data)? {
        let ctx = build_ctx(&abc);
        inv.scripts += abc.file.scripts.len();
        inv.classes += abc.file.instances.len();
        inv.methods += abc.file.methods.len();
        inv.bodies += abc.file.method_bodies.len();
        for (inst, _) in abc.file.instances.iter().zip(&abc.file.classes) {
            let q = ctx.ty(inst.name).unwrap_or_default();
            if !inst.is_sealed {
                inv.feature("dynamic class (not sealed)", &q);
            }
            if inst.is_interface {
                inv.feature("interface", &q);
            }
            inv.supers
                .insert(q, ctx.ty(inst.super_name).unwrap_or_else(|| "-".into()));
            // Builtin superclasses and interfaces count as uses.
            let s = ctx.ty(inst.super_name).unwrap_or_default();
            if !s.is_empty() && !ctx.own.contains_key(&s) {
                inv.builtin(&s, "<extends>");
            }
        }
        // Every method with a body, named by its trait where it has one.
        let mut named: BTreeMap<u32, (String, String, bool)> = BTreeMap::new();
        for (o, n, mi) in abc.all_methods() {
            let this = o != "-" && n != "<cinit>";
            named.entry(mi.0).or_insert((o, n, this));
        }
        for (i, s) in abc.file.scripts.iter().enumerate() {
            named
                .entry(s.init_method.0)
                .or_insert((format!("script{i}"), "<sinit>".into(), false));
        }
        // Closures: owner of the enclosing method.
        for _ in 0..4 {
            let snapshot: Vec<(u32, (String, String, bool))> =
                named.iter().map(|(k, v)| (*k, v.clone())).collect();
            for (k, (o, n, _)) in snapshot {
                for op in abc.ops(Index::new(k)) {
                    if let Op::NewFunction { index } = op {
                        named
                            .entry(index.0)
                            .or_insert((o.clone(), format!("{n}$closure"), false));
                    }
                }
            }
        }
        for (i, m) in abc.file.methods.iter().enumerate() {
            if m.body.is_none() {
                continue;
            }
            let k = u32::try_from(i)?;
            let (o, n, this) = named
                .get(&k)
                .cloned()
                .unwrap_or_else(|| ("?".into(), format!("method{i}"), false));
            let short = o.rsplit('.').next().unwrap_or(&o).to_owned();
            let at = format!("{short}/{n}");
            let owner = if o.contains("script") {
                String::new()
            } else {
                o.clone()
            };
            scan(&ctx, &mut inv, Index::new(k), &owner, &at, this);
        }
    }
    Ok(inv)
}

fn print_detail(inv: &Inv, all_locs: bool) {
    println!("  opcodes ({} distinct):", inv.ops.len());
    let mut ops: Vec<_> = inv.ops.iter().collect();
    ops.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    for chunk in ops.chunks(6) {
        let s: Vec<String> = chunk.iter().map(|(k, v)| format!("{k} {v}")).collect();
        println!("    {}", s.join(", "));
    }
    println!("  builtins ({} classes):", inv.builtins.len());
    for (c, ms) in &inv.builtins {
        let s: Vec<String> = ms.iter().map(|(k, v)| format!("{k} {v}")).collect();
        println!("    {c}: {}", s.join(", "));
    }
    println!("  dynamic features:");
    for (f, at) in &inv.dynamic {
        let mut uniq: Vec<&String> = at.iter().collect::<BTreeSet<_>>().into_iter().collect();
        let more = uniq.len().saturating_sub(3);
        if !all_locs {
            uniq.truncate(3);
        }
        let tail = if all_locs || more == 0 {
            String::new()
        } else {
            format!(" (+{more} more)")
        };
        let s: Vec<&str> = uniq.iter().map(|s| s.as_str()).collect();
        println!("    {f}: {} uses; {}{tail}", at.len(), s.join(", "));
    }
    println!("  namespace-set lookups: {}", inv.ns_set);
    println!("  exception handlers: {}", inv.exceptions.len());
    for e in inv
        .exceptions
        .iter()
        .take(if all_locs { usize::MAX } else { 5 })
    {
        println!("    {e}");
    }
    println!("  addFrameScript calls: {}", inv.frame_scripts.len());
    for e in &inv.frame_scripts {
        println!("    {e}");
    }
}

fn main() -> Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut take = |flag: &str| -> Option<String> {
        let i = args.iter().position(|a| a == flag)?;
        let v = args.get(i + 1).cloned();
        args.drain(i..(i + 2).min(args.len()));
        v
    };
    let vbf = take("--vbf")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("FFX_GAME_DIR").map(|d| PathBuf::from(d).join("data/FFX_Data.vbf"))
        })
        .context("no FFX_Data.vbf (set FFX_GAME_DIR or pass --vbf)")?;
    let pick = take("--movie").map(|s| s.to_ascii_lowercase());
    let all_locs = args.iter().any(|a| a == "--locations");
    let movies = ffx_swf::flash_movies(&vbf)?;
    let mut total = Inv::default();
    let mut count = 0;
    for (name, data) in &movies {
        if pick.as_ref().is_some_and(|p| p != name) {
            continue;
        }
        let inv = inventory(name, data).with_context(|| name.clone())?;
        count += 1;
        let dynamic: Vec<String> = inv
            .dynamic
            .iter()
            .map(|(f, a)| format!("{f} {}", a.len()))
            .collect();
        println!(
            "{name}: {} scripts, {} classes, {} methods ({} bodies), {} ops ({} distinct), {} builtin classes, {} exception handlers, {} addFrameScript; {}",
            inv.scripts,
            inv.classes,
            inv.methods,
            inv.bodies,
            inv.ops.values().sum::<u64>(),
            inv.ops.len(),
            inv.builtins
                .keys()
                .filter(|k| !k.starts_with(['<', '?']))
                .count(),
            inv.exceptions.len(),
            inv.frame_scripts.len(),
            inv.timeline,
        );
        println!(
            "  dynamic: {}",
            if dynamic.is_empty() {
                "-".into()
            } else {
                dynamic.join(", ")
            }
        );
        let mut plain = Vec::new();
        for (id, class, what) in &inv.symbols {
            let sup = inv.supers.get(class).map_or("?", String::as_str);
            if sup == "flash.display.MovieClip" && pick.is_none() && what.contains(", 1 frames") {
                plain.push(class.as_str());
                continue;
            }
            println!("  symbol {id} -> {class} extends {sup} ({what})");
        }
        if !plain.is_empty() {
            println!(
                "  symbols: {} more one-frame sprites bound to direct MovieClip subclasses, e.g. {}",
                plain.len(),
                plain.iter().take(4).copied().collect::<Vec<_>>().join(", ")
            );
        }
        if pick.is_some() {
            println!("  classes:");
            for (c, s) in &inv.supers {
                println!("    {c} extends {s}");
            }
            print_detail(&inv, all_locs);
        }
        total.merge(&inv, name);
    }
    println!(
        "TOTAL {count} movies: {} scripts, {} classes, {} methods ({} bodies), {} ops ({} distinct opcodes), {} builtin classes, {} exception handlers, {} addFrameScript, {} offered / {} called external names",
        total.scripts,
        total.classes,
        total.methods,
        total.bodies,
        total.ops.values().sum::<u64>(),
        total.ops.len(),
        total
            .builtins
            .keys()
            .filter(|k| !k.starts_with(['<', '?']))
            .count(),
        total.exceptions.len(),
        total.frame_scripts.len(),
        total.offers.len(),
        total.calls_in.len(),
    );
    print_detail(&total, all_locs);
    Ok(())
}
