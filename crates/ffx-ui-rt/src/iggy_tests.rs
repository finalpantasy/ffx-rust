//! Tests that pin Iggy's AS3 behavior (read from `iggy_w32.dll`, image base
//! 0x10000000; see "Iggy runtime semantics" in `docs/formats/pc-ui-abc.md`).
//! A test marked `#[ignore]` states Iggy's rule where the runtime still
//! differs: the change is larger than a local fix.

use super::*;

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

thread_local! {
    static SEEN: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[allow(clippy::unnecessary_wraps)]
fn hit_a(_: &mut Rt, _: Value, _: &[Value]) -> AsResult<Value> {
    SEEN.with(|s| s.borrow_mut().push("a"));
    Ok(Value::Undefined)
}

#[allow(clippy::unnecessary_wraps)]
fn hit_b(_: &mut Rt, _: Value, _: &[Value]) -> AsResult<Value> {
    SEEN.with(|s| s.borrow_mut().push("b"));
    Ok(Value::Undefined)
}

fn listen(rt: &mut Rt, o: &Value, f: MethodFn) {
    let f = rt.new_function(f, Vec::new());
    rt.call_prop(o, "addEventListener", &[Value::str("enterFrame"), f])
        .unwrap();
}

/// `iggy_w32.dll` 0x1000f3e0 / 0x100392c0 (phase 3 = enterFrame, filed by
/// `addEventListener` 0x10037fd0 at the TAIL of the phase list): a
/// dispatcher that registered first hears `enterFrame` first, whatever its
/// place in the display list.
#[test]
fn enter_frame_goes_in_registration_order() {
    for order in [[0usize, 1], [1, 0]] {
        let mut rt = Rt::new(&EMPTY);
        let clips = [rt.new_empty_clip(), rt.new_empty_clip()];
        let fns: [MethodFn; 2] = [hit_a, hit_b];
        for i in order {
            listen(&mut rt, &clips[i], fns[i]);
        }
        SEEN.with(|s| s.borrow_mut().clear());
        rt.broadcast("enterFrame");
        let want: Vec<&str> = order.iter().map(|&i| ["a", "b"][i]).collect();
        assert_eq!(SEEN.with(|s| s.borrow().clone()), want);
    }
}

/// `getDefinitionByName` 0x10086b20: a plain name that is not defined
/// returns null (the `&DAT_100c8091` return at 0x10086c4d); a qualified
/// name (`.` or `::`) that is not found throws (0x10086c0a, error id 0x76).
#[test]
fn get_definition_by_name_missing() {
    let mut rt = Rt::new(&EMPTY);
    let plain = rt
        .lang_builtin("getDefinitionByName", 0, &[Value::str("NoSuchClass")])
        .unwrap();
    assert_eq!(plain, Ok(Value::Null));
    for q in ["pkg.NoSuchClass", "pkg::NoSuchClass"] {
        let r = rt
            .lang_builtin("getDefinitionByName", 0, &[Value::str(q)])
            .unwrap();
        assert!(r.is_err(), "{q} must throw");
    }
}

/// `DisplayObject.x` getter 0x1006b8c0 returns `(double)*(float*)(obj+0x90)`,
/// the setter 0x1006b940 stores `(float)value` (NaN becomes 0) with no twip
/// rounding on either side; `y` is the same at +0x94. The runtime keeps the
/// matrix in twips and truncates, so 0.37 reads back 0.35.
#[test]
#[ignore = "proposed: x/y stored as f32 pixels (needs a pixel-valued translation next to the twip matrix)"]
fn x_y_are_f32_pixels_not_twips() {
    let mut rt = Rt::new(&EMPTY);
    let mc = rt.new_empty_clip();
    rt.set_prop(&mc, "x", Value::Number(0.37)).unwrap();
    let want = f64::from(0.37_f64 as f32);
    assert_eq!(rt.get_prop(&mc, "x").unwrap(), Value::Number(want));
}
