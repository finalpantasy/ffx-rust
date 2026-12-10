//! Host input, as the Flash player delivers it (the comparison target is
//! Ruffle's `Player::handle_event`): keyboard events to the focus or, with
//! none, the stage; mouse events to the object under the pointer or, over
//! nothing, the stage.
//!
//! The game itself sends the movies only a mouse move per frame (pc-ui.md,
//! "Input", Harness games park the cursor at -32108, -32131) and, for the
//! pointer, button and wheel events; keys reach them as AS3 calls. A
//! movie's own `KeyboardEvent` listeners (`commen_script.Input` listens on
//! the stage) work all the same, so keys are delivered here.
//!
//! No hit testing yet: the pointer is always over nothing, so every mouse
//! event goes to the stage. That is what Ruffle does for a pointer off the
//! movie, and for the movies with no mouse listener below the stage
//! (`openingscreen`, `pausemenu` until a menu attaches a `MouseHandler`).

use super::{Rt, Value};

/// A key: its `flash.ui.Keyboard` code and the character it types.
#[derive(Clone, Copy, Debug)]
pub struct Key {
    pub code: i32,
    pub ch: u32,
}

impl Rt {
    /// A key pressed or let go (`keyDown`/`keyUp`), with the modifiers held.
    pub fn key_event(&mut self, down: bool, key: Key, ctrl: bool, alt: bool, shift: bool) {
        let ty = if down { "keyDown" } else { "keyUp" };
        let e = self.host_event(
            "KeyboardEvent",
            ty,
            &[
                Value::Int(i32::try_from(key.ch).unwrap_or(0)),
                Value::Int(key.code),
                Value::Int(0),
                Value::Bool(ctrl),
                Value::Bool(alt),
                Value::Bool(shift),
            ],
        );
        self.dispatch_at_stage(e);
        self.run_pending();
    }

    /// The pointer moved to `(x, y)` (movie pixels).
    pub fn mouse_move(&mut self, x: f64, y: f64) {
        self.mouse_event("mouseMove", x, y, 0, false);
    }

    /// A button pressed (`mouseDown`) or let go (`mouseUp`, then `click`
    /// where the press began: always the stage here) at `(x, y)`.
    pub fn mouse_button(&mut self, down: bool, x: f64, y: f64) {
        if down {
            self.mouse_event("mouseDown", x, y, 0, true);
        } else {
            self.mouse_event("mouseUp", x, y, 0, false);
        }
    }

    /// The wheel, in lines.
    pub fn mouse_wheel(&mut self, x: f64, y: f64, delta: i32) {
        self.mouse_event("mouseWheel", x, y, delta, false);
    }

    fn mouse_event(&mut self, ty: &str, x: f64, y: f64, delta: i32, button: bool) {
        let e = self.host_event(
            "MouseEvent",
            ty,
            &[
                Value::Number(x),
                Value::Number(y),
                Value::Null,
                Value::Bool(false),
                Value::Bool(false),
                Value::Bool(false),
                Value::Bool(button),
                Value::Int(delta),
            ],
        );
        self.dispatch_at_stage(e);
        self.run_pending();
    }
}

#[cfg(test)]
mod tests {
    use super::{Key, Rt, Value};
    use crate::{AsResult, MovieDef, TimelineDef};
    use std::cell::RefCell;

    static EMPTY: MovieDef = MovieDef {
        name: "input",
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

    fn log(rt: &mut Rt, _: Value, args: &[Value]) -> AsResult<Value> {
        let ty = rt.get_prop(&args[0], "type")?.as_string().unwrap_or_default();
        let code = rt.get_prop(&args[0], "keyCode").unwrap_or(Value::Undefined);
        let shift = rt.get_prop(&args[0], "shiftKey").unwrap_or(Value::Undefined);
        LOG.with(|l| l.borrow_mut().push(format!("{ty}:{code:?}:{shift:?}")));
        Ok(Value::Undefined)
    }

    #[test]
    fn stage_listeners_get_keys_and_mouse() {
        let mut rt = Rt::new(&EMPTY);
        let root = rt.new_empty_clip();
        let Value::Object(crate::ObjRef(o)) = root else {
            unreachable!()
        };
        rt.root = Some(o);
        let stage = rt.get_prop(&root, "parent").unwrap();
        for ty in ["keyDown", "keyUp", "mouseMove", "mouseDown"] {
            let f = rt.new_function(log, Vec::new());
            rt.call_prop(&stage, "addEventListener", &[Value::str(ty), f])
                .unwrap();
        }
        let up = Key { code: 38, ch: 0 };
        rt.key_event(true, up, false, false, true);
        rt.key_event(false, up, false, false, false);
        rt.mouse_move(5.0, 6.0);
        rt.mouse_button(true, 5.0, 6.0);
        rt.mouse_button(false, 5.0, 6.0);
        assert!(rt.errors.is_empty(), "{:?}", rt.errors);
        let got = LOG.with(|l| l.borrow().clone());
        assert_eq!(
            got,
            [
                "keyDown:Int(38):Bool(true)",
                "keyUp:Int(38):Bool(false)",
                "mouseMove:Undefined:Bool(false)",
                "mouseDown:Undefined:Bool(false)",
            ]
        );
    }
}
