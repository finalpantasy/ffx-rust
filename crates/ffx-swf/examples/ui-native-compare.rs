//! Plays the native movies (`ffx-ui-native`, built with `FFX_GAME_DIR`)
//! natively and under Ruffle with the calls the game makes, and compares
//! after every step: the display tree (paths, character ids, depths, names,
//! matrices, widths, clip frames, colour transforms, clip depths,
//! visibility, blend modes, ratios, filters), text fields (text,
//! `textWidth`) and the outbound `ExternalInterface` calls. Exit status 1 on
//! a difference.
//!
//! The sequences: `box*` as `TipSystem::PlayTip` (one tick, `OnPlay(0, tip)`,
//! `IggyPlayerGotoFrameRS(0, 0)`, ticks until 2 after `Hide`); the icons
//! as `IconPanel_showIcon` (created, then one tick per game update while
//! shown); `speed_2`/`speed_4` with `SpdCtrl`'s `OnEnable()` /
//! `OnDisable()`; `chocobo` (the autosave icon) ticked past its last frame.
//!
//! ```text
//! FFX_GAME_DIR=... ui-native-compare [<max diffs shown per run>]
//! ```

use anyhow::{Context, Result, bail};
use ffx_swf::stage::{GameFont, Gpu, Probe, Render, Stage};
use ffx_ui_rt::{Filter, Node, Rt, Value};
use ruffle_core::external::Value as RValue;
use ruffle_core::swf;

/// One host action on a movie.
#[derive(Clone, Copy)]
enum Step {
    Tick(usize),
    /// `IggyPlayerCallFunctionRS(name, ..)` with string arguments.
    Call(&'static str, &'static [&'static str]),
    /// A call with typed arguments (the Esc menu's numbers and flags).
    CallA(&'static str, &'static [A]),
    /// `OnPlay(0, tip)`, `IggyPlayerGotoFrameRS(0, 0)`, ticks until 2
    /// after `Hide` (`TipSystem::PlayTip`).
    Tip(&'static str),
    /// Ticks until both players have called this external function (at
    /// most the count given).
    UntilCall(&'static str, usize),
}

/// A typed external-call argument.
#[derive(Clone, Copy)]
enum A {
    N(f64),
    S(&'static str),
    B(bool),
}

const TIP_MOVIES: &[&str] = &["box.swf", "box_kr.swf", "box_ch.swf"];
const TIPS: &[(&str, &[&str])] = &[
    (
        "box.swf",
        &[
            "Turbo x2",
            "Auto-Battle: on. Press the button again to turn it off.",
        ],
    ),
    (
        "box_kr.swf",
        &["Turbo x2", "\u{c790}\u{b3d9} \u{c804}\u{d22c} ON"],
    ),
    (
        "box_ch.swf",
        &["Turbo x2", "\u{81ea}\u{52a8}\u{6218}\u{6597} ON"],
    ),
];
/// The code-less icons: a one-frame timeline, ticked while shown.
const ICONS: &[&str] = &[
    "autobattle.swf",
    "autobattle_disable.swf",
    "enemy_0.swf",
    "enemy_1.swf",
    "invincible.swf",
    "freecamera.swf",
    "time_stop.swf",
];
/// F1 toggles the speed: `OnEnable` when shown, `OnDisable` when hidden.
const SPEED: &[Step] = &[
    Step::Tick(3),
    Step::Call("OnEnable", &[]),
    Step::Tick(20),
    Step::Call("OnDisable", &[]),
    Step::Tick(20),
    Step::Call("OnEnable", &[]),
    Step::Tick(5),
    Step::Call("OnEnable", &[]),
    Step::Tick(5),
    Step::Call("OnDisable", &[]),
    Step::Call("OnDisable", &[]),
    Step::Tick(5),
];
/// 70 frames and a `stop`: past the end twice over.
const CHOCOBO: &[Step] = &[Step::Tick(160)];
/// The title screen: created at boot (`PhyreScene_beginRenderOpeningScreen`),
/// ticked until it calls `Finish` (pc-ui.md, "The 19 movies"); no input.
const OPENING: &[Step] = &[Step::UntilCall("Finish", 3000), Step::Tick(2)];
/// `pausemenu`: `Pause_ShowScreen` (`showPause("pause")`, the menu enabled so
/// it ticks once per update), the pause held, `Pause_HideScreen`
/// (`hidePause()`), ticks until the menu is disabled, then a second pause.
/// The tick counts are a plausible pause, not a recorded one (no replay
/// shows the pause yet).
const PAUSE: &[Step] = &[
    Step::Tick(2),
    Step::Call("showPause", &["pause"]),
    Step::Tick(60),
    Step::Call("hidePause", &[]),
    Step::Tick(30),
    Step::Call("showPause", &["pause"]),
    Step::Tick(20),
    Step::Call("hidePause", &[]),
    Step::Tick(30),
];
/// `escmenu`: the start-up calls, then `showEscMenu` and the keys
/// (`FFEscMenu_update`), as `iggydump`'s `ESC` script.
const ESC: &[Step] = &[
    Step::CallA("SetLanguage", &[A::S("INT")]),
    Step::CallA(
        "setHomePage",
        &[A::S("Resume"), A::S("Settings"), A::S("Quit"), A::S("Keys"), A::S("Pad")],
    ),
    Step::CallA("setSysSettingPage", &[A::S("System"), A::S("Audio"), A::S("Video")]),
    Step::CallA("setAudioPage", &[A::S("Audio")]),
    Step::CallA("setVideoPage", &[A::S("Video")]),
    Step::CallA("setMouseVisible", &[A::B(true)]),
    Step::CallA(
        "addAudioPageItem",
        &[A::N(0.0), A::S("Music"), A::S("50"), A::S("100"), A::N(100.0), A::S("cb")],
    ),
    Step::Tick(2),
    Step::CallA("showEscMenu", &[]),
    Step::Tick(30),
    Step::CallA("setHelpText", &[A::S("Help text")]),
    Step::CallA("nextItem", &[]),
    Step::Tick(10),
    Step::CallA("confirmSelect", &[]),
    Step::Tick(30),
    Step::CallA("showPopUpStd", &[A::S("Popup")]),
    Step::Tick(20),
];
const MAX_TICKS: usize = 400;

fn native_value(v: &Value) -> String {
    match v {
        Value::Str(_) => v.as_string().unwrap_or_default(),
        Value::Int(i) => i.to_string(),
        Value::Number(n) => ffx_ui_rt::number_to_string(*n),
        other => format!("{other:?}"),
    }
}

fn ruffle_value(v: &RValue) -> String {
    match v {
        RValue::String(s) => s.clone(),
        RValue::Number(n) => ffx_ui_rt::number_to_string(*n),
        other => format!("{other:?}"),
    }
}

/// The swf crate's blend mode names in `BlendMode` order (0 and 1 normal).
const BLEND: &[&str] = &[
    "Normal",
    "Normal",
    "Layer",
    "Multiply",
    "Screen",
    "Lighten",
    "Darken",
    "Difference",
    "Add",
    "Subtract",
    "Invert",
    "Alpha",
    "Erase",
    "Overlay",
    "HardLight",
];

fn color(c: [u8; 4]) -> swf::Color {
    swf::Color {
        r: c[0],
        g: c[1],
        b: c[2],
        a: c[3],
    }
}

/// A native filter as the swf crate's filter (Ruffle's render filters wrap
/// the same types), for its `Debug`.
fn filter_debug(f: &Filter) -> String {
    use swf::{Fixed8, Fixed16};
    let x = |v: i32| Fixed16::from_bits(v);
    let f = match *f {
        Filter::DropShadow {
            color: c,
            blur_x,
            blur_y,
            angle,
            distance,
            strength,
            flags,
        } => swf::Filter::DropShadowFilter(Box::new(swf::DropShadowFilter {
            color: color(c),
            blur_x: x(blur_x),
            blur_y: x(blur_y),
            angle: x(angle),
            distance: x(distance),
            strength: Fixed8::from_bits(strength),
            flags: swf::DropShadowFilterFlags::from_bits_retain(flags),
        })),
        Filter::Blur {
            blur_x,
            blur_y,
            flags,
        } => swf::Filter::BlurFilter(Box::new(swf::BlurFilter {
            blur_x: x(blur_x),
            blur_y: x(blur_y),
            flags: swf::BlurFilterFlags::from_bits_retain(flags),
        })),
        Filter::Glow {
            color: c,
            blur_x,
            blur_y,
            strength,
            flags,
        } => swf::Filter::GlowFilter(Box::new(swf::GlowFilter {
            color: color(c),
            blur_x: x(blur_x),
            blur_y: x(blur_y),
            strength: Fixed8::from_bits(strength),
            flags: swf::GlowFilterFlags::from_bits_retain(flags),
        })),
        Filter::Bevel {
            shadow,
            highlight,
            blur_x,
            blur_y,
            angle,
            distance,
            strength,
            flags,
        } => swf::Filter::BevelFilter(Box::new(swf::BevelFilter {
            shadow_color: color(shadow),
            highlight_color: color(highlight),
            blur_x: x(blur_x),
            blur_y: x(blur_y),
            angle: x(angle),
            distance: x(distance),
            strength: Fixed8::from_bits(strength),
            flags: swf::BevelFilterFlags::from_bits_retain(flags),
        })),
        Filter::ColorMatrix(matrix) => {
            swf::Filter::ColorMatrixFilter(Box::new(swf::ColorMatrixFilter { matrix }))
        }
    };
    format!("{f:?}")
}

#[allow(clippy::many_single_char_names)]
fn compare(step: &str, n: &[Node], r: &[Probe], diffs: &mut Vec<String>) {
    if n.len() != r.len() {
        let np: Vec<&str> = n.iter().map(|x| x.path.as_str()).collect();
        let rp: Vec<&str> = r.iter().map(|x| x.path.as_str()).collect();
        diffs.push(format!(
            "{step}: {} nodes native {np:?}, {} Ruffle {rp:?}",
            n.len(),
            r.len()
        ));
        return;
    }
    for (a, b) in n.iter().zip(r) {
        let root = a.path == "root";
        let mut d = Vec::new();
        if a.path != b.path {
            d.push(format!("path {} / {}", a.path, b.path));
        }
        if a.id != b.id {
            d.push(format!("id {} / {}", a.id, b.id));
        }
        if !root && a.depth != b.depth {
            d.push(format!("depth {} / {}", a.depth, b.depth));
        }
        let named = !a.name.starts_with("instance") || !b.name.starts_with("instance");
        if !root && named && a.name != b.name {
            d.push(format!("name {} / {}", a.name, b.name));
        }
        let m = [a.matrix.a, a.matrix.b, a.matrix.c, a.matrix.d];
        if m.map(f32::to_bits) != b.abcd.map(f32::to_bits) || [a.matrix.tx, a.matrix.ty] != b.t {
            d.push(format!(
                "matrix {m:?} {:?} / {:?} {:?}",
                [a.matrix.tx, a.matrix.ty],
                b.abcd,
                b.t
            ));
        }
        if a.text != b.text {
            d.push(format!("text {:?} / {:?}", a.text, b.text));
        }
        if a.text_width != b.text_width {
            d.push(format!("textWidth {:?} / {:?}", a.text_width, b.text_width));
        }
        if a.frame != b.frame {
            d.push(format!("frame {:?} / {:?}", a.frame, b.frame));
        }
        if a.width.to_bits() != b.width.to_bits() {
            d.push(format!("width {} / {}", a.width, b.width));
        }
        let c = (a.color.mult, a.color.add);
        if c != b.color {
            d.push(format!("color {c:?} / {:?}", b.color));
        }
        if a.clip_depth != b.clip_depth {
            d.push(format!("clip depth {} / {}", a.clip_depth, b.clip_depth));
        }
        if a.visible != b.visible {
            d.push(format!("visible {} / {}", a.visible, b.visible));
        }
        let blend = BLEND.get(usize::from(a.blend)).copied().unwrap_or("?");
        if blend != b.blend {
            d.push(format!("blend {blend} / {}", b.blend));
        }
        if a.ratio != b.ratio {
            d.push(format!("ratio {} / {}", a.ratio, b.ratio));
        }
        let fl: Vec<String> = a.filters.iter().map(filter_debug).collect();
        if fl != b.filters {
            d.push(format!("filters {fl:?} / {:?}", b.filters));
        }
        if !d.is_empty() {
            diffs.push(format!("{step} {}: {}", a.path, d.join("; ")));
        }
    }
}

#[derive(Default)]
struct Run {
    steps: usize,
    ticks: usize,
    hide: (Option<usize>, Option<usize>),
    diffs: Vec<String>,
    errors: Vec<String>,
}

struct Pair<'a> {
    rt: Rt,
    st: Stage,
    /// Ruffle's live-answered calls (`Answers::live` does not record them).
    live: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
    /// Every call either side made, `n:` or `r:` and the name.
    seen: Vec<String>,
    out: Run,
    name: &'a str,
}

impl Pair<'_> {
    fn check(&mut self, step: &str) {
        compare(
            step,
            &self.rt.snapshot(),
            &self.st.display_list(),
            &mut self.out.diffs,
        );
        let a: Vec<String> = self
            .rt
            .take_calls()
            .iter()
            .map(|c| {
                let args: Vec<String> = c.args.iter().map(native_value).collect();
                format!("{}({})", c.name, args.join(","))
            })
            .collect();
        let b: Vec<String> = std::mem::take(&mut self.st.answers.borrow_mut().asked)
            .iter()
            .map(|c| {
                let args: Vec<String> = c.args.iter().map(ruffle_value).collect();
                format!("{}({})", c.name, args.join(","))
            })
            .collect();
        let b: Vec<String> = std::mem::take(&mut *self.live.borrow_mut())
            .into_iter()
            .chain(b)
            .collect();
        self.seen.extend(a.iter().map(|c| format!("n:{c}")));
        self.seen.extend(b.iter().map(|c| format!("r:{c}")));
        let t = self.out.ticks;
        if a.iter().any(|c| c.starts_with("Hide(")) && self.out.hide.0.is_none() {
            self.out.hide.0 = Some(t);
        }
        if b.iter().any(|c| c.starts_with("Hide(")) && self.out.hide.1.is_none() {
            self.out.hide.1 = Some(t);
        }
        if a != b {
            self.out
                .diffs
                .push(format!("{step}: calls native {a:?} / Ruffle {b:?}"));
        }
        self.out.steps += 1;
    }

    fn tick(&mut self) {
        self.rt.tick();
        self.st.tick();
        self.out.ticks += 1;
        let s = format!("tick {}", self.out.ticks);
        self.check(&s);
    }

    fn call(&mut self, f: &str, args: &[Value], rargs: Vec<RValue>) -> Result<()> {
        let r = self.rt.call(f, args);
        let missing = self.st.call_values(f, rargs) == RValue::Null;
        if missing {
            // not offered by the movie (the game's own calls to such
            // functions do nothing in Ruffle): native must agree
            if r.is_some() {
                self.out.diffs.push(format!("{f}: native has it, Ruffle not"));
            }
            return Ok(());
        }
        if !matches!(r, Some(Ok(_))) {
            // recorded, not fatal: the other runs still report
            self.out.diffs.push(format!("{f}: native {r:?}"));
        }
        self.check(f);
        Ok(())
    }

    fn step(&mut self, s: Step) -> Result<()> {
        match s {
            Step::Tick(n) => (0..n).for_each(|_| self.tick()),
            Step::Call(f, args) => {
                let n: Vec<Value> = args.iter().map(|a| Value::str(a)).collect();
                let r = args
                    .iter()
                    .map(|a| RValue::String((*a).to_owned()))
                    .collect();
                self.call(f, &n, r)?;
            }
            Step::CallA(f, args) => {
                let n: Vec<Value> = args
                    .iter()
                    .map(|a| match a {
                        A::N(x) => Value::Number(*x),
                        A::S(s) => Value::str(s),
                        A::B(b) => Value::Bool(*b),
                    })
                    .collect();
                let r = args
                    .iter()
                    .map(|a| match a {
                        A::N(x) => RValue::Number(*x),
                        A::S(s) => RValue::String((*s).to_owned()),
                        A::B(b) => RValue::Bool(*b),
                    })
                    .collect();
                self.call(f, &n, r)?;
            }
            Step::UntilCall(f, max) => {
                let done = |s: &Vec<String>| {
                    ['n', 'r']
                        .iter()
                        .all(|p| s.iter().any(|c| c.starts_with(&format!("{p}:{f}("))))
                };
                for _ in 0..max {
                    if done(&self.seen) {
                        break;
                    }
                    self.tick();
                }
                if !done(&self.seen) {
                    self.out
                        .diffs
                        .push(format!("no {f} from both after {max} ticks"));
                }
            }
            Step::Tip(tip) => {
                self.call(
                    "OnPlay",
                    &[Value::Int(0), Value::str(tip)],
                    vec![RValue::Number(0.0), RValue::String(tip.to_owned())],
                )?;
                self.rt.goto_frame(0, false);
                self.st.goto_frame(0, false);
                self.check("goto 0");
                while self.out.ticks < MAX_TICKS {
                    self.tick();
                    if let (Some(a), Some(b)) = self.out.hide
                        && self.out.ticks >= a.max(b) + 2
                    {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Creates the movie both ways (`IggyPlayerCreateFromMemory`, then
/// `InitializeAndTickRS`: the first tick) and plays `steps`.
fn run(gpu: &Gpu, font: Option<&GameFont>, swf: &[u8], name: &str, steps: &[Step]) -> Result<Run> {
    let def = ffx_ui_native::movie(name)
        .with_context(|| format!("{name} not translated (FFX_GAME_DIR at build?)"))?;
    let st = Stage::new(
        gpu,
        swf,
        &format!("file:///{name}"),
        if name == "openingscreen.swf" {
            (1920, 1080)
        } else {
            (1280, 720)
        },
        font,
        &Render::default(),
    )?;
    let live = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = live.clone();
    st.answers.borrow_mut().live = Some(Box::new(move |n: &str, args: &[RValue]| {
        let a: Vec<String> = args.iter().map(ruffle_value).collect();
        log.borrow_mut().push(format!("{n}({})", a.join(",")));
        match answer(n, &args.iter().map(ruffle_value).collect::<Vec<_>>()) {
            Some(s) => RValue::String(s),
            None => RValue::Undefined,
        }
    }));
    let mut p = Pair {
        rt: Rt::new(def),
        st,
        live,
        seen: Vec::new(),
        out: Run::default(),
        name,
    };
    p.rt.answer = Some(Box::new(|n: &str, args: &[Value]| {
        match answer(n, &args.iter().map(native_value).collect::<Vec<_>>()) {
            Some(s) => Value::str(&s),
            None => Value::Undefined,
        }
    }));
    p.rt.tick();
    p.st.tick();
    p.check("init");
    for s in steps {
        p.step(*s)?;
    }
    p.out.errors = std::mem::take(&mut p.rt.errors);
    Ok(p.out)
}

fn main() -> Result<()> {
    let show: usize = std::env::args().nth(1).map_or(Ok(12), |a| a.parse())?;
    print!("{}", ffx_ui_native::STATS);
    let game = std::env::var_os("FFX_GAME_DIR").context("FFX_GAME_DIR")?;
    let vbf = std::path::PathBuf::from(game).join("data/FFX_Data.vbf");
    let movies = ffx_swf::flash_movies(&vbf)?;
    let loc = loc_line(&vbf, 0x1f9)?;
    println!("getLocByStr({LOC_KEY}) = {loc:?}");
    let _ = LOC_SAVELOAD.set(loc);
    let gpu = Gpu::new()?;
    let mut plays: Vec<(&str, String, Vec<Step>)> = Vec::new();
    for (name, tips) in TIPS {
        for tip in *tips {
            plays.push((name, format!("{tip:?}"), vec![Step::Tip(tip)]));
        }
    }
    for name in ICONS {
        plays.push((name, "shown".into(), vec![Step::Tick(30)]));
    }
    for name in ["speed_2.swf", "speed_4.swf"] {
        plays.push((name, "OnEnable/OnDisable".into(), SPEED.to_vec()));
    }
    plays.push(("chocobo.swf", "autosave".into(), CHOCOBO.to_vec()));
    plays.push(("openingscreen.swf", "until Finish".into(), OPENING.to_vec()));
    plays.push(("escmenu.swf", "pages".into(), ESC.to_vec()));
    plays.push(("pausemenu.swf", "show/hide".into(), PAUSE.to_vec()));
    let mut total = 0;
    for (name, what, steps) in &plays {
        let (_, swf) = movies.iter().find(|(n, _)| n == name).context("movie")?;
        let font = if TIP_MOVIES.contains(name) {
            Some(GameFont::from_swf(swf)?)
        } else {
            None
        };
        let r = run(&gpu, font.as_ref(), swf, name, steps)?;
        let hide = if r.hide == (None, None) {
            String::new()
        } else {
            format!(
                ", Hide at tick {:?} native / {:?} Ruffle",
                r.hide.0, r.hide.1
            )
        };
        println!(
            "{name} {what}: {} steps compared{hide}, {} differences, {} native errors",
            r.steps,
            r.diffs.len(),
            r.errors.len()
        );
        for d in r.diffs.iter().take(show) {
            println!("  {d}");
        }
        for e in &r.errors {
            println!("  error: {e}");
        }
        total += r.diffs.len() + r.errors.len();
    }
    println!("TOTAL: {total} differences");
    if total > 0 {
        std::process::exit(1);
    }
    Ok(())
}

/// The one key `InitIggyHelper` (0x006e96c0) puts in the `getLocByStr` map,
/// with localization line 0x1f9.
const LOC_KEY: &str = "Loc_Texture_Saveload_Attention_Before_Game";
static LOC_SAVELOAD: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// `getLocByStr`'s answer as the game builds it: `IggyCallback_lookupName`
/// (0x006e9590) finds the key's line, `GuideMap_setLocationText`
/// (0x006e9870) reads it with `SaveDataGetLoc` (line `id` of
/// `FFX_LOC_KIT_PS3_US.BIN`, CR dropped, `LocalizationManager_getText`)
/// and turns every `@el@` into a newline (`LocText_ConvertLineBreaks`).
fn loc_line(vbf: &std::path::Path, id: usize) -> Result<String> {
    let archive = ffx_vbf::Archive::open(vbf)?;
    let e = archive
        .entries()
        .iter()
        .find(|e| {
            e.path
                .eq_ignore_ascii_case("ffx_data/gamedata/ps3data/lockit/ffx_loc_kit_ps3_us.bin")
        })
        .context("loc kit")?;
    let text = String::from_utf8_lossy(&archive.read(e)?).into_owned();
    let lines: Vec<&str> = text.split('\n').collect();
    let line = lines.get(id).or(lines.last()).copied().unwrap_or_default();
    Ok(line.replace('\r', "").replace("@el@", "\n"))
}

/// The game's answers to a movie's external calls, as `ffx-iggydump`'s
/// (`IggyPlayer_resultLanguageSuffix_006e9510` for the suffix; `getLocByStr`
/// returns its key, English): `None` is `undefined`. Arguments come as the
/// comparison prints them (strings quoted).
fn answer(name: &str, args: &[String]) -> Option<String> {
    match name {
        "getFontBitmapSuffix" => Some("_s".to_owned()),
        "getLocByStr" => LOC_SAVELOAD
            .get()
            .filter(|_| args.first().map(String::as_str) == Some(LOC_KEY))
            .cloned(),
        _ => None,
    }
}
