//! The AS3 event model with Ruffle's semantics (`core/src/avm2/events.rs`,
//! `globals/flash/events/*`, `frame_lifecycle.rs`, `timer.rs`), the
//! comparison target: listener lists per object (priority, then
//! registration order; a listener is added once per capture flag),
//! dispatch with capture, target and bubble phases over the display
//! parents (the stage above the root), `stopPropagation` /
//! `stopImmediatePropagation`, the broadcast list for `enterFrame`,
//! `frameConstructed` and `exitFrame` (every display object that ever
//! registered one, in first-registration order, on or off the stage),
//! `added`/`addedToStage`/`removed`/`removedFromStage`, `Timer`,
//! `setTimeout`/`setInterval` on the tick clock. Listeners run with
//! `this` the global object; an error in one is logged and the dispatch
//! goes on (Ruffle's `uncaught_error`).

use std::collections::BTreeMap;

use super::{AsResult, DKind, Kind, ObjRef, Rt, Value, arg, type_error};

/// The events that go to the broadcast list (Ruffle's `BROADCAST_WHITELIST`).
const BROADCAST: [&str; 4] = ["enterFrame", "exitFrame", "frameConstructed", "render"];

/// Builtin method names are prefixed so they never meet the movie's own.
const EV_PREFIX: &str = "ev.";

const DISPATCHER_FNS: &[&str] = &[
    "addEventListener",
    "removeEventListener",
    "hasEventListener",
    "willTrigger",
    "dispatchEvent",
];
const EVENT_FNS: &[&str] = &[
    "clone",
    "toString",
    "isDefaultPrevented",
    "preventDefault",
    "stopPropagation",
    "stopImmediatePropagation",
    "updateAfterEvent",
];
const TIMER_FNS: &[&str] = &["start", "stop", "reset"];
const MOUSE_FNS: &[&str] = &["hide", "show"];

/// `EventPhase`.
pub const CAPTURING_PHASE: u8 = 1;
pub const AT_TARGET: u8 = 2;
pub const BUBBLING_PHASE: u8 = 3;

#[derive(Clone)]
struct Listener {
    ty: String,
    f: Value,
    capture: bool,
    priority: i32,
}

/// An `Event` (or subclass) object's builtin part.
#[derive(Clone)]
pub(super) struct Ev {
    ty: String,
    bubbles: bool,
    cancelable: bool,
    target: Option<u32>,
    current: Option<u32>,
    phase: u8,
    stop: bool,
    stop_now: bool,
    cancelled: bool,
    /// The builtin class (`Event`, `MouseEvent`, ...).
    class: &'static str,
    /// The subclass fields (`keyCode`, `localX`, ...).
    extra: Vec<(&'static str, Value)>,
}

struct TimerState {
    /// `Timer` object, or `None` for `setTimeout`/`setInterval`.
    obj: Option<u32>,
    id: i32,
    f: Value,
    args: Vec<Value>,
    due: f64,
    interval: f64,
    timeout: bool,
}

/// The event side tables of a movie.
#[derive(Default)]
pub(super) struct Events {
    listeners: BTreeMap<u32, Vec<Listener>>,
    broadcast: Vec<(String, u32)>,
    evs: BTreeMap<u32, Ev>,
    stage: Option<u32>,
    focus: Value,
    timers: Vec<TimerState>,
    timer_counter: i32,
    /// `Timer` objects: delay, repeat count, current count, running id.
    timer_objs: BTreeMap<u32, (f64, i32, i32, Option<i32>)>,
    /// Ruffle's timer clock (ms).
    now: f64,
}

fn event_const(class: &str, name: &str) -> Option<&'static str> {
    Some(match (class, name) {
        ("Event", "ACTIVATE") => "activate",
        ("Event", "ADDED") => "added",
        ("Event", "ADDED_TO_STAGE") => "addedToStage",
        ("Event", "CANCEL") => "cancel",
        ("Event", "CHANGE") => "change",
        ("Event", "CLOSE") => "close",
        ("Event", "COMPLETE") => "complete",
        ("Event", "DEACTIVATE") => "deactivate",
        ("Event", "ENTER_FRAME") => "enterFrame",
        ("Event", "EXIT_FRAME") => "exitFrame",
        ("Event", "FRAME_CONSTRUCTED") => "frameConstructed",
        ("Event", "INIT") => "init",
        ("Event", "MOUSE_LEAVE") => "mouseLeave",
        ("Event", "OPEN") => "open",
        ("Event", "REMOVED") => "removed",
        ("Event", "REMOVED_FROM_STAGE") => "removedFromStage",
        ("Event", "RENDER") => "render",
        ("Event", "RESIZE") => "resize",
        ("Event", "SCROLL") => "scroll",
        ("Event", "SELECT") => "select",
        ("Event", "SOUND_COMPLETE") => "soundComplete",
        ("Event", "UNLOAD") => "unload",
        ("MouseEvent", "CLICK") => "click",
        ("MouseEvent", "DOUBLE_CLICK") => "doubleClick",
        ("MouseEvent", "MOUSE_DOWN") => "mouseDown",
        ("MouseEvent", "MOUSE_MOVE") => "mouseMove",
        ("MouseEvent", "MOUSE_OUT") => "mouseOut",
        ("MouseEvent", "MOUSE_OVER") => "mouseOver",
        ("MouseEvent", "MOUSE_UP") => "mouseUp",
        ("MouseEvent", "MOUSE_WHEEL") => "mouseWheel",
        ("MouseEvent", "ROLL_OUT") => "rollOut",
        ("MouseEvent", "ROLL_OVER") => "rollOver",
        ("MouseEvent", "RELEASE_OUTSIDE") => "releaseOutside",
        ("MouseEvent", "RIGHT_CLICK") => "rightClick",
        ("MouseEvent", "MIDDLE_CLICK") => "middleClick",
        ("KeyboardEvent", "KEY_DOWN") => "keyDown",
        ("KeyboardEvent", "KEY_UP") => "keyUp",
        ("TimerEvent", "TIMER") => "timer",
        ("TimerEvent", "TIMER_COMPLETE") => "timerComplete",
        ("IOErrorEvent", "IO_ERROR") => "ioError",
        _ => return None,
    })
}

/// `flash.ui.Keyboard` key codes.
fn key_code(name: &str) -> Option<i32> {
    let b = name.as_bytes();
    if b.len() == 1 && b[0].is_ascii_uppercase() {
        return Some(i32::from(b[0]));
    }
    if let Some(n) = name
        .strip_prefix("NUMBER_")
        .and_then(|d| d.parse::<i32>().ok())
    {
        return (0..=9).contains(&n).then_some(48 + n);
    }
    if let Some(n) = name
        .strip_prefix("NUMPAD_")
        .and_then(|d| d.parse::<i32>().ok())
    {
        return (0..=9).contains(&n).then_some(96 + n);
    }
    if let Some(n) = name.strip_prefix('F').and_then(|d| d.parse::<i32>().ok()) {
        return (1..=15).contains(&n).then_some(111 + n);
    }
    Some(match name {
        "BACKSPACE" => 8,
        "TAB" => 9,
        "ENTER" => 13,
        "COMMAND" => 15,
        "SHIFT" => 16,
        "CONTROL" => 17,
        "ALTERNATE" => 18,
        "CAPS_LOCK" => 20,
        "ESCAPE" => 27,
        "SPACE" => 32,
        "PAGE_UP" => 33,
        "PAGE_DOWN" => 34,
        "END" => 35,
        "HOME" => 36,
        "LEFT" => 37,
        "UP" => 38,
        "RIGHT" => 39,
        "DOWN" => 40,
        "INSERT" => 45,
        "DELETE" => 46,
        "NUMPAD_MULTIPLY" => 106,
        "NUMPAD_ADD" => 107,
        "NUMPAD_ENTER" => 108,
        "NUMPAD_SUBTRACT" => 109,
        "NUMPAD_DECIMAL" => 110,
        "NUMPAD_DIVIDE" => 111,
        "SEMICOLON" => 186,
        "EQUAL" => 187,
        "COMMA" => 188,
        "MINUS" => 189,
        "PERIOD" => 190,
        "SLASH" => 191,
        "BACKQUOTE" => 192,
        "LEFTBRACKET" => 219,
        "BACKSLASH" => 220,
        "RIGHTBRACKET" => 221,
        "QUOTE" => 222,
        _ => return None,
    })
}

/// Whether builtin class `kind` is (or extends) builtin class `n`.
pub(super) fn builtin_is(kind: &str, n: &str) -> bool {
    if kind == n || n == "Object" {
        return true;
    }
    let up: &[&str] = match kind {
        "Event" | "EventDispatcher" => &[],
        "MouseEvent" | "KeyboardEvent" | "TimerEvent" | "IOErrorEvent" => &["Event"],
        "Timer" => &["EventDispatcher"],
        "Stage" => &[
            "DisplayObjectContainer",
            "InteractiveObject",
            "DisplayObject",
            "EventDispatcher",
        ],
        "MovieClip" => &[
            "Sprite",
            "DisplayObjectContainer",
            "InteractiveObject",
            "DisplayObject",
            "EventDispatcher",
        ],
        "Sprite" => &[
            "DisplayObjectContainer",
            "InteractiveObject",
            "DisplayObject",
            "EventDispatcher",
        ],
        "DisplayObjectContainer" | "TextField" => {
            &["InteractiveObject", "DisplayObject", "EventDispatcher"]
        }
        "InteractiveObject" | "Shape" => &["DisplayObject", "EventDispatcher"],
        "DisplayObject" => &["EventDispatcher"],
        _ => &[],
    };
    up.contains(&n)
}

pub(super) fn is_event_class(n: &str) -> bool {
    builtin_is(n, "Event") && n != "Object"
}

impl Rt {
    /// The builtin base of an object's movie class (`Event` for a
    /// `TweenEvent`), if any.
    fn builtin_base(&self, o: u32) -> Option<&'static str> {
        let c = self.objs[o as usize].class?;
        let last = *self.chain(c).last()?;
        Some(self.movie.classes[last].super_name)
    }

    fn is_dispatcher(&self, o: u32) -> bool {
        match &self.objs[o as usize].kind {
            Kind::Display(_) => true,
            Kind::Instance(k) => builtin_is(k, "EventDispatcher"),
            _ => self
                .builtin_base(o)
                .is_some_and(|b| builtin_is(b, "EventDispatcher")),
        }
    }

    /// The stage: the parent of the root for events, `stage` and `parent`.
    pub(super) fn stage(&mut self) -> u32 {
        if let Some(s) = self.ev.stage {
            return s;
        }
        let s = self.alloc(None, Kind::Instance("Stage"));
        self.ev.stage = Some(s);
        s
    }

    /// The event parent: the display parent, the stage above the root.
    fn event_parent(&mut self, o: u32) -> Option<u32> {
        let d = self.disp(o)?;
        if d.removed {
            return None;
        }
        match d.parent {
            Some(p) => Some(p),
            None if Some(o) == self.root => Some(self.stage()),
            None => None,
        }
    }

    /// On the stage: the root's tree.
    pub(super) fn on_stage(&self, mut o: u32) -> bool {
        loop {
            if Some(o) == self.root {
                return true;
            }
            let Some(d) = self.disp(o) else { return false };
            if d.removed {
                return false;
            }
            match d.parent {
                Some(p) => o = p,
                None => return false,
            }
        }
    }

    /// Builds an event of a builtin class from the host (input.rs): `args` are
    /// the constructor's after `type`, `bubbles` and `cancelable`.
    pub(super) fn host_event(&mut self, class: &'static str, ty: &str, extra: &[Value]) -> u32 {
        let o = self.alloc(None, Kind::Instance(class));
        let mut args = vec![Value::str(ty), Value::Bool(true), Value::Bool(false)];
        args.extend_from_slice(extra);
        let _ = self.init_event(o, class, &args);
        o
    }

    /// Dispatches a host event at the stage (no focus, no hit target).
    pub(super) fn dispatch_at_stage(&mut self, e: u32) {
        let s = self.stage();
        self.dispatch(s, e);
    }

    fn new_event(&mut self, class: &'static str, ty: &str, bubbles: bool) -> u32 {
        let o = self.alloc(None, Kind::Instance(class));
        self.ev.evs.insert(o, Ev::new(class, ty, bubbles, false));
        o
    }

    /// The members the event model adds to an object (`None`: not one).
    pub(super) fn event_get(&mut self, o: u32, name: &str) -> Option<Value> {
        let this = Value::Object(ObjRef(o));
        if let Kind::BuiltinClass(c) = self.objs[o as usize].kind {
            return match c {
                "Keyboard" => key_code(name).map(Value::Int),
                "EventPhase" => match name {
                    "CAPTURING_PHASE" => Some(Value::Int(CAPTURING_PHASE.into())),
                    "AT_TARGET" => Some(Value::Int(AT_TARGET.into())),
                    "BUBBLING_PHASE" => Some(Value::Int(BUBBLING_PHASE.into())),
                    _ => None,
                },
                "Mouse" => MOUSE_FNS.iter().find(|k| **k == name).map(|k| {
                    self.obj(
                        None,
                        Kind::Builtin {
                            name: mouse_fn(k),
                            this,
                        },
                    )
                }),
                _ => event_const(c, name).map(Value::str),
            };
        }
        if let Some(e) = self.ev.evs.get(&o) {
            let obj = |x: Option<u32>| x.map_or(Value::Null, |k| Value::Object(ObjRef(k)));
            let v = match name {
                "type" => Some(Value::str(&e.ty)),
                "bubbles" => Some(Value::Bool(e.bubbles)),
                "cancelable" => Some(Value::Bool(e.cancelable)),
                "target" => Some(obj(e.target)),
                "currentTarget" => Some(obj(e.current)),
                "eventPhase" => Some(Value::Int(e.phase.into())),
                _ => e
                    .extra
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.clone()),
            };
            if v.is_some() {
                return v;
            }
            if let Some(k) = EVENT_FNS.iter().find(|k| **k == name) {
                return Some(self.obj(
                    None,
                    Kind::Builtin {
                        name: event_fn(k),
                        this,
                    },
                ));
            }
        }
        if let Some(&(delay, repeat, count, running)) = self.ev.timer_objs.get(&o) {
            match name {
                "delay" => return Some(Value::Number(delay)),
                "repeatCount" => return Some(Value::Int(repeat)),
                "currentCount" => return Some(Value::Int(count)),
                "running" => return Some(Value::Bool(running.is_some())),
                n if TIMER_FNS.contains(&n) => {
                    let k = *TIMER_FNS.iter().find(|k| **k == n)?;
                    return Some(self.obj(
                        None,
                        Kind::Builtin {
                            name: timer_fn(k),
                            this,
                        },
                    ));
                }
                _ => {}
            }
        }
        if matches!(self.objs[o as usize].kind, Kind::Display(_)) {
            match name {
                "stage" => {
                    return Some(if self.on_stage(o) {
                        Value::Object(ObjRef(self.stage()))
                    } else {
                        Value::Null
                    });
                }
                "parent" if Some(o) == self.root => {
                    return Some(Value::Object(ObjRef(self.stage())));
                }
                "root" => {
                    return Some(if self.on_stage(o) {
                        self.root.map_or(Value::Null, |r| Value::Object(ObjRef(r)))
                    } else {
                        Value::Null
                    });
                }
                _ => {}
            }
        }
        if matches!(self.objs[o as usize].kind, Kind::Instance("Stage")) {
            match name {
                "focus" => return Some(self.ev.focus.clone()),
                "frameRate" => return Some(Value::Number(self.movie.frame_rate)),
                _ => {}
            }
        }
        if self.is_dispatcher(o)
            && let Some(k) = DISPATCHER_FNS.iter().find(|k| **k == name)
        {
            return Some(self.obj(
                None,
                Kind::Builtin {
                    name: dispatcher_fn(k),
                    this,
                },
            ));
        }
        None
    }

    /// Settable event-model members (`stage.focus`, `Timer.delay`).
    pub(super) fn event_set(&mut self, o: u32, name: &str, v: &Value) -> Option<AsResult<()>> {
        if matches!(self.objs[o as usize].kind, Kind::Instance("Stage")) && name == "focus" {
            self.ev.focus = v.clone();
            return Some(Ok(()));
        }
        if self.ev.timer_objs.contains_key(&o) && matches!(name, "delay" | "repeatCount") {
            let x = match self.to_number(v) {
                Ok(x) => x,
                Err(e) => return Some(Err(e)),
            };
            let t = self.ev.timer_objs.get_mut(&o)?;
            if name == "delay" {
                t.0 = x;
            } else {
                #[allow(clippy::cast_possible_truncation)]
                {
                    t.1 = x as i32;
                }
            }
            return Some(Ok(()));
        }
        None
    }

    /// `new` of the event model's builtin classes.
    pub(super) fn event_construct(
        &mut self,
        class: &'static str,
        args: &[Value],
    ) -> Option<AsResult<Value>> {
        if is_event_class(class) {
            let o = self.alloc(None, Kind::Instance(class));
            return Some(
                self.init_event(o, class, args)
                    .map(|()| Value::Object(ObjRef(o))),
            );
        }
        if matches!(class, "Rectangle" | "Point") {
            // flash.geom value objects: their fields as dynamic properties
            let names: &[&str] = if class == "Point" {
                &["x", "y"]
            } else {
                &["x", "y", "width", "height"]
            };
            let o = self.alloc(None, Kind::Plain);
            for (i, n) in names.iter().enumerate() {
                let v = match args.get(i) {
                    Some(v) => match self.to_number(v) {
                        Ok(x) => Value::Number(x),
                        Err(e) => return Some(Err(e)),
                    },
                    None => Value::Int(0),
                };
                super::set_dynamic(&mut self.objs[o as usize].dynamic, n, v);
            }
            return Some(Ok(Value::Object(ObjRef(o))));
        }
        match class {
            "EventDispatcher" => Some(Ok(self.obj(None, Kind::Instance(class)))),
            "Timer" => {
                let delay = match self.to_number(&arg(args, 0)) {
                    Ok(x) => x,
                    Err(e) => return Some(Err(e)),
                };
                let repeat = match args.get(1) {
                    Some(v) => match self.to_int32(v) {
                        Ok(x) => x,
                        Err(e) => return Some(Err(e)),
                    },
                    None => 0,
                };
                let o = self.alloc(None, Kind::Instance("Timer"));
                self.ev.timer_objs.insert(o, (delay, repeat, 0, None));
                Some(Ok(Value::Object(ObjRef(o))))
            }
            _ => None,
        }
    }

    /// The builtin part of an event: `Event(type, bubbles, cancelable)`
    /// and the subclasses' extra arguments (also `super(..)` from a movie
    /// class extending one).
    pub(super) fn init_event(
        &mut self,
        o: u32,
        class: &'static str,
        args: &[Value],
    ) -> AsResult<()> {
        let ty = String::from_utf16_lossy(&self.to_string(&arg(args, 0)));
        // MouseEvent and KeyboardEvent bubble by default
        let bubbles = args.get(1).map_or(
            matches!(class, "MouseEvent" | "KeyboardEvent"),
            Value::to_bool,
        );
        let cancelable = args.get(2).is_some_and(Value::to_bool);
        let mut e = Ev::new(class, &ty, bubbles, cancelable);
        let names: &[&'static str] = match class {
            "MouseEvent" => &[
                "localX",
                "localY",
                "relatedObject",
                "ctrlKey",
                "altKey",
                "shiftKey",
                "buttonDown",
                "delta",
            ],
            "KeyboardEvent" => &[
                "charCode",
                "keyCode",
                "keyLocation",
                "ctrlKey",
                "altKey",
                "shiftKey",
            ],
            "IOErrorEvent" => &["text", "errorID"],
            _ => &[],
        };
        for (i, n) in names.iter().enumerate() {
            let v = match args.get(3 + i) {
                Some(v) => v.clone(),
                None => match *n {
                    "relatedObject" => Value::Null,
                    "ctrlKey" | "altKey" | "shiftKey" | "buttonDown" => Value::Bool(false),
                    "text" => Value::str(""),
                    "localX" | "localY" => Value::Number(f64::NAN),
                    _ => Value::Int(0),
                },
            };
            e.extra.push((n, v));
        }
        self.ev.evs.insert(o, e);
        Ok(())
    }

    /// The event model's builtin methods (`None`: not one of them).
    pub(super) fn event_builtin(
        &mut self,
        name: &str,
        o: u32,
        args: &[Value],
    ) -> Option<AsResult<Value>> {
        let name = name.strip_prefix(EV_PREFIX)?;
        Some(self.event_call(name, o, args))
    }

    fn event_call(&mut self, name: &str, o: u32, args: &[Value]) -> AsResult<Value> {
        let a0 = arg(args, 0);
        match name {
            "addEventListener" | "removeEventListener" | "hasEventListener" | "willTrigger" => {
                let ty = String::from_utf16_lossy(&self.to_string(&a0));
                let f = arg(args, 1);
                let capture = args.get(2).is_some_and(Value::to_bool);
                match name {
                    "addEventListener" => {
                        if !matches!(f, Value::Object(_)) {
                            return Err(type_error(2007, "Parameter listener must be non-null."));
                        }
                        let priority = match args.get(3) {
                            Some(v) => self.to_int32(v)?,
                            None => 0,
                        };
                        self.add_listener(o, &ty, f, capture, priority);
                    }
                    "removeEventListener" => {
                        let list = self.ev.listeners.get(&o).cloned().unwrap_or_default();
                        if let Some(i) = list.iter().position(|l| {
                            l.ty == ty && l.capture == capture && self.same_fn(&l.f, &f)
                        }) && let Some(l) = self.ev.listeners.get_mut(&o)
                        {
                            l.remove(i);
                        }
                    }
                    "hasEventListener" => return Ok(Value::Bool(self.has_listener(o, &ty))),
                    _ => {
                        let mut k = Some(o);
                        while let Some(x) = k {
                            if self.has_listener(x, &ty) {
                                return Ok(Value::Bool(true));
                            }
                            k = self.event_parent(x);
                        }
                        return Ok(Value::Bool(false));
                    }
                }
                Ok(Value::Undefined)
            }
            "dispatchEvent" => {
                let Value::Object(ObjRef(mut e)) = a0 else {
                    return Err(type_error(2007, "Parameter event must be non-null."));
                };
                // a dispatched event is cloned first (`EventDispatcher.as`)
                if self.ev.evs.get(&e).is_some_and(|x| x.target.is_some()) {
                    match self.call_prop(&Value::Object(ObjRef(e)), "clone", &[])? {
                        Value::Object(ObjRef(c)) if self.ev.evs.contains_key(&c) => e = c,
                        _ => return Err(type_error(1034, "Type Coercion failed.")),
                    }
                }
                if !self.ev.evs.contains_key(&e) {
                    return Err(type_error(1034, "Type Coercion failed."));
                }
                self.dispatch(o, e);
                Ok(Value::Bool(!self.ev.evs[&e].cancelled))
            }
            "clone" => {
                let e = self.ev.evs.get(&o).cloned().ok_or_else(null_event)?;
                let k = self.alloc(None, Kind::Instance(e.class));
                let mut c = Ev::new(e.class, &e.ty, e.bubbles, e.cancelable);
                c.extra = e.extra;
                self.ev.evs.insert(k, c);
                Ok(Value::Object(ObjRef(k)))
            }
            "toString" => {
                let e = self.ev.evs.get(&o).ok_or_else(null_event)?;
                Ok(Value::str(&format!(
                    "[{} type=\"{}\" bubbles={} cancelable={} eventPhase={}]",
                    e.class, e.ty, e.bubbles, e.cancelable, e.phase
                )))
            }
            "isDefaultPrevented" => Ok(Value::Bool(
                self.ev.evs.get(&o).is_some_and(|e| e.cancelled),
            )),
            "preventDefault" | "stopPropagation" | "stopImmediatePropagation" => {
                if let Some(e) = self.ev.evs.get_mut(&o) {
                    match name {
                        "preventDefault" => e.cancelled |= e.cancelable,
                        "stopPropagation" => e.stop = true,
                        _ => {
                            e.stop = true;
                            e.stop_now = true;
                        }
                    }
                }
                Ok(Value::Undefined)
            }
            "updateAfterEvent" | "hide" | "show" => Ok(Value::Undefined),
            "start" => {
                if let Some(&(delay, _, _, None)) = self.ev.timer_objs.get(&o) {
                    let id = self.add_timer(Some(o), Value::Undefined, Vec::new(), delay, false);
                    if let Some(t) = self.ev.timer_objs.get_mut(&o) {
                        t.3 = Some(id);
                    }
                }
                Ok(Value::Undefined)
            }
            "stop" | "reset" => {
                if let Some(t) = self.ev.timer_objs.get_mut(&o) {
                    if let Some(id) = t.3.take() {
                        self.ev.timers.retain(|x| x.id != id);
                    }
                    if name == "reset"
                        && let Some(t) = self.ev.timer_objs.get_mut(&o)
                    {
                        t.2 = 0;
                    }
                }
                Ok(Value::Undefined)
            }
            "setTimeout" | "setInterval" => {
                let delay = self.to_number(&arg(args, 1))?;
                let rest = args.get(2..).unwrap_or(&[]).to_vec();
                let id = self.add_timer(None, a0, rest, delay, name == "setTimeout");
                Ok(Value::Int(id))
            }
            "clearTimeout" | "clearInterval" => {
                let id = self.to_int32(&a0)?;
                self.ev.timers.retain(|t| t.id != id || t.obj.is_some());
                Ok(Value::Undefined)
            }
            _ => Ok(Value::Undefined),
        }
    }

    fn has_listener(&self, o: u32, ty: &str) -> bool {
        self.ev
            .listeners
            .get(&o)
            .is_some_and(|l| l.iter().any(|x| x.ty == ty))
    }

    /// The same listener: the same function object, or the same method of
    /// the same object (AVM2 caches a method closure per object).
    fn same_fn(&self, a: &Value, b: &Value) -> bool {
        let (Value::Object(x), Value::Object(y)) = (a, b) else {
            return false;
        };
        if x == y {
            return true;
        }
        match (&self.objs[x.0 as usize].kind, &self.objs[y.0 as usize].kind) {
            (Kind::Method { f: f1, this: t1 }, Kind::Method { f: f2, this: t2 }) => {
                std::ptr::fn_addr_eq(*f1, *f2) && t1 == t2
            }
            (Kind::Builtin { name: n1, this: t1 }, Kind::Builtin { name: n2, this: t2 }) => {
                n1 == n2 && t1 == t2
            }
            _ => false,
        }
    }

    fn add_listener(&mut self, o: u32, ty: &str, f: Value, capture: bool, priority: i32) {
        let list = self.ev.listeners.get(&o).cloned().unwrap_or_default();
        if list
            .iter()
            .any(|l| l.ty == ty && l.capture == capture && self.same_fn(&l.f, &f))
        {
            return;
        }
        self.ev.listeners.entry(o).or_default().push(Listener {
            ty: ty.to_owned(),
            f,
            capture,
            priority,
        });
        if BROADCAST.contains(&ty) && !self.ev.broadcast.iter().any(|(t, k)| t == ty && *k == o) {
            self.ev.broadcast.push((ty.to_owned(), o));
        }
    }

    /// Ruffle's `dispatch_event`: capture from the stage down, the target,
    /// then (bubbling events) back up. The ancestors are fixed before the
    /// first listener runs.
    pub(super) fn dispatch(&mut self, target: u32, e: u32) {
        let mut ancestors = Vec::new();
        let mut p = self.event_parent(target);
        while let Some(x) = p {
            ancestors.push(x);
            p = self.event_parent(x);
        }
        self.set_phase(e, CAPTURING_PHASE);
        for &a in ancestors.iter().rev() {
            if self.ev.evs[&e].stop {
                break;
            }
            self.to_target(a, target, e);
        }
        self.set_phase(e, AT_TARGET);
        if !self.ev.evs[&e].stop {
            self.to_target(target, target, e);
        }
        self.set_phase(e, BUBBLING_PHASE);
        if self.ev.evs[&e].bubbles {
            for &a in &ancestors {
                if self.ev.evs[&e].stop {
                    break;
                }
                self.to_target(a, target, e);
            }
        }
    }

    fn set_phase(&mut self, e: u32, phase: u8) {
        if let Some(x) = self.ev.evs.get_mut(&e) {
            x.phase = phase;
        }
    }

    /// The listeners of one object for the event's type and phase,
    /// priority first, then registration order; the list is fixed before
    /// the first runs.
    fn to_target(&mut self, current: u32, target: u32, e: u32) {
        let (ty, capture) = {
            let x = &self.ev.evs[&e];
            (x.ty.clone(), x.phase == CAPTURING_PHASE)
        };
        let mut handlers: Vec<(i32, Value)> = self
            .ev
            .listeners
            .get(&current)
            .map(|l| {
                l.iter()
                    .filter(|x| x.ty == ty && x.capture == capture)
                    .map(|x| (x.priority, x.f.clone()))
                    .collect()
            })
            .unwrap_or_default();
        if handlers.is_empty() {
            return;
        }
        handlers.sort_by_key(|(p, _)| std::cmp::Reverse(*p));
        if let Some(x) = self.ev.evs.get_mut(&e) {
            x.target = Some(target);
            x.current = Some(current);
        }
        let global = Value::Object(ObjRef(self.global));
        for (_, f) in handlers {
            if self.ev.evs[&e].stop_now {
                break;
            }
            if let Err(err) = self.call_value(&f, &global, &[Value::Object(ObjRef(e))]) {
                self.errors.push(format!("event {ty}: {err}"));
            }
        }
    }

    /// A new event of `ty` dispatched on `o` when anything listens for it.
    fn fire(&mut self, o: u32, ty: &str, bubbles: bool) {
        if !self
            .ev
            .listeners
            .values()
            .any(|l| l.iter().any(|x| x.ty == ty))
        {
            return;
        }
        let e = self.new_event("Event", ty, bubbles);
        self.dispatch(o, e);
    }

    /// A timeline object constructed: `added`, then `addedToStage` on it
    /// alone when it is on the stage (Ruffle's `fire_added_events`).
    pub(super) fn fire_added_only(&mut self, o: u32) {
        self.fire(o, "added", true);
        if self.on_stage(o) {
            self.fire(o, "addedToStage", false);
        }
    }

    /// `addChild`: `added`, then `addedToStage` on the child and its
    /// subtree when it joined the stage (Ruffle's `dispatch_added_event`).
    pub(super) fn fire_added(&mut self, o: u32, was_on_stage: bool) {
        self.fire(o, "added", true);
        if !was_on_stage && self.on_stage(o) {
            self.fire_tree(o, "addedToStage");
        }
    }

    /// Before a child leaves its parent: `removed`, then
    /// `removedFromStage` on its subtree when it was on the stage.
    pub(super) fn fire_removed(&mut self, o: u32) {
        self.fire(o, "removed", true);
        if self.on_stage(o) {
            self.fire_tree(o, "removedFromStage");
        }
    }

    fn fire_tree(&mut self, o: u32, ty: &str) {
        self.fire(o, ty, false);
        let kids: Vec<u32> = match self.disp(o).map(|d| &d.kind) {
            Some(DKind::Clip(c)) => c.children.values().copied().collect(),
            _ => Vec::new(),
        };
        for k in kids {
            self.fire_tree(k, ty);
        }
    }

    /// `enterFrame`/`frameConstructed`/`exitFrame` to the display objects
    /// of the broadcast list, at-target only, one event object (Ruffle's
    /// `Avm2::broadcast_event`); objects registered meanwhile wait for the
    /// next one.
    pub(super) fn broadcast(&mut self, ty: &'static str) {
        let n = self.ev.broadcast.len();
        let mut e = None;
        for i in 0..n {
            let (t, o) = &self.ev.broadcast[i];
            if t != ty || self.disp(*o).is_none() {
                continue;
            }
            let o = *o;
            let ev = match e {
                Some(x) => x,
                None => {
                    let x = self.new_event("Event", ty, false);
                    e = Some(x);
                    x
                }
            };
            self.set_phase(ev, AT_TARGET);
            self.to_target(o, o, ev);
        }
    }

    fn add_timer(
        &mut self,
        obj: Option<u32>,
        f: Value,
        args: Vec<Value>,
        delay: f64,
        timeout: bool,
    ) -> i32 {
        // Ruffle: at least 10 ms; ids from 1
        let interval = delay.max(10.0).trunc();
        self.ev.timer_counter = self.ev.timer_counter.wrapping_add(1);
        let id = self.ev.timer_counter;
        self.ev.timers.push(TimerState {
            obj,
            id,
            f,
            args,
            due: self.ev.now + interval,
            interval,
            timeout,
        });
        id
    }

    /// Ruffle's `update_timers` after the frame: the clock advances by the
    /// tick, then every timer due before it fires, earliest first.
    pub(super) fn run_timers(&mut self, dt: f64) {
        self.ev.now += dt;
        for _ in 0..10_000 {
            let Some(i) = (0..self.ev.timers.len())
                .filter(|&i| self.ev.timers[i].due < self.ev.now)
                .min_by(|&a, &b| self.ev.timers[a].due.total_cmp(&self.ev.timers[b].due))
            else {
                return;
            };
            let t = &mut self.ev.timers[i];
            let (id, obj, f, args) = (t.id, t.obj, t.f.clone(), t.args.clone());
            if t.timeout {
                self.ev.timers.remove(i);
            } else {
                t.due += t.interval;
            }
            match obj {
                None => {
                    let global = Value::Object(ObjRef(self.global));
                    if let Err(e) = self.call_value(&f, &global, &args) {
                        self.errors.push(format!("timer: {e}"));
                    }
                }
                Some(o) => self.timer_fired(o, id),
            }
        }
    }

    /// `Timer`: count, `timer`, and at the repeat count stop and
    /// `timerComplete` (Ruffle's `Timer.as` `onUpdate`).
    fn timer_fired(&mut self, o: u32, id: i32) {
        let Some(t) = self.ev.timer_objs.get_mut(&o) else {
            return;
        };
        t.2 += 1;
        let done = t.1 != 0 && t.2 >= t.1;
        let e = self.new_event("TimerEvent", "timer", false);
        self.dispatch(o, e);
        if done {
            self.ev.timers.retain(|x| x.id != id);
            if let Some(t) = self.ev.timer_objs.get_mut(&o) {
                t.3 = None;
            }
            let e = self.new_event("TimerEvent", "timerComplete", false);
            self.dispatch(o, e);
        }
    }

    /// `new MovieClip()` / `new Sprite()`: an empty clip off the stage.
    pub(super) fn new_empty_clip(&mut self) -> Value {
        self.instances += 1;
        let name = format!("instance{}", self.instances);
        let o = self.alloc(None, Kind::Display(Box::new(super::Disp::empty(name))));
        Value::Object(ObjRef(o))
    }
}

impl Ev {
    fn new(class: &'static str, ty: &str, bubbles: bool, cancelable: bool) -> Self {
        Ev {
            ty: ty.to_owned(),
            bubbles,
            cancelable,
            target: None,
            current: None,
            phase: AT_TARGET,
            stop: false,
            stop_now: false,
            cancelled: false,
            class,
            extra: Vec::new(),
        }
    }
}

fn null_event() -> super::AsError {
    type_error(
        1009,
        "Cannot access a property or method of a null object reference.",
    )
}

fn dispatcher_fn(k: &str) -> &'static str {
    match k {
        "addEventListener" => "ev.addEventListener",
        "removeEventListener" => "ev.removeEventListener",
        "hasEventListener" => "ev.hasEventListener",
        "willTrigger" => "ev.willTrigger",
        _ => "ev.dispatchEvent",
    }
}

fn event_fn(k: &str) -> &'static str {
    match k {
        "clone" => "ev.clone",
        "toString" => "ev.toString",
        "isDefaultPrevented" => "ev.isDefaultPrevented",
        "preventDefault" => "ev.preventDefault",
        "stopPropagation" => "ev.stopPropagation",
        "stopImmediatePropagation" => "ev.stopImmediatePropagation",
        _ => "ev.updateAfterEvent",
    }
}

fn timer_fn(k: &str) -> &'static str {
    match k {
        "start" => "ev.start",
        "stop" => "ev.stop",
        _ => "ev.reset",
    }
}

fn mouse_fn(k: &str) -> &'static str {
    if k == "hide" { "ev.hide" } else { "ev.show" }
}

/// The global functions the event model adds.
pub(super) fn global_fn(name: &str) -> Option<&'static str> {
    Some(match name {
        "setTimeout" => "ev.setTimeout",
        "clearTimeout" => "ev.clearTimeout",
        "setInterval" => "ev.setInterval",
        "clearInterval" => "ev.clearInterval",
        _ => return None,
    })
}

impl Rt {
    /// `addChild` of a child that has a parent: `removed` from the old one.
    pub(super) fn fire_reparent(&mut self, o: u32) {
        self.fire(o, "removed", true);
    }
}

#[cfg(test)]
mod tests {
    use super::super::{AsResult, MovieDef, Rt, TimelineDef, Value};
    use super::{Kind, ObjRef};
    use std::cell::RefCell;

    static EMPTY: MovieDef = MovieDef {
        name: "events",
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

    thread_local! {
        static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    /// Logs `<currentTarget name>:<eventPhase>`.
    fn log(rt: &mut Rt, _: Value, args: &[Value]) -> AsResult<Value> {
        let cur = rt.get_prop(&args[0], "currentTarget")?;
        let name = rt.get_prop(&cur, "name")?.as_string().unwrap_or_default();
        let phase = rt.get_prop(&args[0], "eventPhase")?;
        LOG.with(|l| l.borrow_mut().push(format!("{name}:{phase:?}")));
        Ok(Value::Undefined)
    }

    fn log_stop(rt: &mut Rt, this: Value, args: &[Value]) -> AsResult<Value> {
        log(rt, this, args)?;
        rt.call_prop(&args[0], "stopPropagation", &[])
    }

    fn log_stop_now(rt: &mut Rt, this: Value, args: &[Value]) -> AsResult<Value> {
        log(rt, this, args)?;
        rt.call_prop(&args[0], "stopImmediatePropagation", &[])
    }

    /// root > a > b, all on the stage.
    fn tree() -> (Rt, [Value; 3]) {
        let mut rt = Rt::new(&EMPTY);
        let mut objs = Vec::new();
        for name in ["root", "a", "b"] {
            let v = rt.new_empty_clip();
            let Value::Object(ObjRef(o)) = v else {
                unreachable!()
            };
            if let Some(d) = rt.disp_mut(o) {
                d.name = name.to_owned();
            }
            if let Some(&Value::Object(ObjRef(p))) = objs.last() {
                if let Some(c) = rt.clip_mut(p) {
                    c.children.insert(1, o);
                }
                if let Some(d) = rt.disp_mut(o) {
                    d.parent = Some(p);
                }
            } else {
                rt.root = Some(o);
            }
            objs.push(v);
        }
        (rt, [objs[0].clone(), objs[1].clone(), objs[2].clone()])
    }

    fn listen(rt: &mut Rt, o: &Value, f: super::super::MethodFn, capture: bool, prio: i32) {
        let f = rt.new_function(f, Vec::new());
        rt.call_prop(
            o,
            "addEventListener",
            &[Value::str("x"), f, Value::Bool(capture), Value::Int(prio)],
        )
        .unwrap();
    }

    fn dispatch(rt: &mut Rt, o: &Value, bubbles: bool) -> Vec<String> {
        LOG.with(|l| l.borrow_mut().clear());
        let ev = rt.get_prop(&rt.global_object(), "Event").unwrap();
        let e = rt
            .construct(&ev, &[Value::str("x"), Value::Bool(bubbles)])
            .unwrap();
        rt.call_prop(o, "dispatchEvent", &[e]).unwrap();
        assert!(rt.errors.is_empty(), "{:?}", rt.errors);
        LOG.with(|l| l.borrow().clone())
    }

    #[test]
    fn phase_order() {
        let (mut rt, [root, a, b]) = tree();
        listen(&mut rt, &root, log, false, 0);
        listen(&mut rt, &root, log, true, 0);
        listen(&mut rt, &a, log, true, 0);
        listen(&mut rt, &a, log, false, 0);
        listen(&mut rt, &b, log, false, 0);
        // capture from the top, the target, bubbling back up
        assert_eq!(
            dispatch(&mut rt, &b, true),
            [
                "root:Int(1)",
                "a:Int(1)",
                "b:Int(2)",
                "a:Int(3)",
                "root:Int(3)"
            ]
        );
        // no bubbling: the capture phase still runs
        assert_eq!(
            dispatch(&mut rt, &b, false),
            ["root:Int(1)", "a:Int(1)", "b:Int(2)"]
        );
        // capture listeners do not run at the target
        assert_eq!(
            dispatch(&mut rt, &a, true),
            ["root:Int(1)", "a:Int(2)", "root:Int(3)"]
        );
    }

    #[test]
    fn priority_duplicates_and_stops() {
        let (mut rt, [root, a, b]) = tree();
        listen(&mut rt, &root, log, false, 0);
        listen(&mut rt, &a, log_stop, false, 0);
        let f = rt.new_function(log, Vec::new());
        for prio in [0, 9] {
            // the second add of the same function is ignored, even at another priority
            rt.call_prop(
                &b,
                "addEventListener",
                &[
                    Value::str("x"),
                    f.clone(),
                    Value::Bool(false),
                    Value::Int(prio),
                ],
            )
            .unwrap();
        }
        listen(&mut rt, &b, log_stop_now, false, 5);
        // priority 5 first; its stopImmediatePropagation skips the rest
        assert_eq!(dispatch(&mut rt, &b, true), ["b:Int(2)"]);
        let f = rt.new_function(log_stop_now, Vec::new());
        rt.call_prop(&b, "removeEventListener", &[Value::str("x"), f])
            .unwrap();
        // a closure is its own identity: a new one removes nothing
        assert_eq!(dispatch(&mut rt, &b, true), ["b:Int(2)"]);
        let (mut rt, [_, a2, b2]) = tree();
        listen(&mut rt, &a2, log_stop, false, 0);
        listen(&mut rt, &b2, log, false, 0);
        // stopPropagation lets the current object finish, then ends
        assert_eq!(dispatch(&mut rt, &b2, true), ["b:Int(2)", "a:Int(3)"]);
        let _ = (root, a);
    }

    #[test]
    fn broadcast_reaches_orphans_once_per_object() {
        let mut rt = Rt::new(&EMPTY);
        let mc = rt.new_empty_clip();
        listen_type(&mut rt, &mc, "enterFrame");
        listen_type(&mut rt, &mc, "exitFrame");
        LOG.with(|l| l.borrow_mut().clear());
        rt.broadcast("enterFrame");
        assert_eq!(LOG.with(|l| l.borrow().len()), 1);
        let Value::Object(ObjRef(o)) = mc else {
            unreachable!()
        };
        assert!(matches!(rt.objs[o as usize].kind, Kind::Display(_)));
    }

    fn listen_type(rt: &mut Rt, o: &Value, ty: &str) {
        let f = rt.new_function(log, Vec::new());
        rt.call_prop(o, "addEventListener", &[Value::str(ty), f])
            .unwrap();
    }
}
