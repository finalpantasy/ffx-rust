//! The real Iggy player as the parity reference for the native runtime.
//!
//! ```text
//! ui-iggy-compare record <out dir> [<movie>..]   native run: script, paths, native.jsonl
//! (FFX_GAME_DIR=.. ffx-iggydump iggyref <movie> <out dir>/<movie>)   Iggy: iggy.jsonl
//! ui-iggy-compare diff <out dir> [<movie>..] [--show N]   per-step comparison
//! ```
//!
//! `record` plays each movie natively with the host's calls (as
//! `ui-native-compare`: tips, icons, speed, chocobo, openingscreen,
//! pausemenu) and writes the expanded script (one `tick`/`goto`/`call` per
//! line), every named instance's path, and its state after each line.
//! `diff` reads that and Iggy's `iggy.jsonl` for the same script.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use ffx_ui_rt::{Node, Rt, Value};

#[derive(Clone, Copy)]
enum Step {
    Tick(usize),
    Call(&'static str, &'static [&'static str]),
    Tip(&'static str),
    UntilCall(&'static str, usize),
}

const ICONS: &[&str] = &[
    "autobattle.swf",
    "autobattle_disable.swf",
    "enemy_0.swf",
    "enemy_1.swf",
    "invincible.swf",
    "freecamera.swf",
    "time_stop.swf",
];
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

fn steps_for(name: &str) -> Option<Vec<Step>> {
    Some(match name {
        "box.swf" => vec![Step::Tip("Turbo x2")],
        "box_kr.swf" => vec![Step::Tip("\u{c790}\u{b3d9} \u{c804}\u{d22c} ON")],
        "box_ch.swf" => vec![Step::Tip("\u{81ea}\u{52a8}\u{6218}\u{6597} ON")],
        "speed_2.swf" | "speed_4.swf" => SPEED.to_vec(),
        "chocobo.swf" => vec![Step::Tick(160)],
        "openingscreen.swf" => vec![Step::UntilCall("Finish", 3000), Step::Tick(2)],
        "pausemenu.swf" => PAUSE.to_vec(),
        n if ICONS.contains(&n) => vec![Step::Tick(30)],
        _ => return None,
    })
}

const ALL: &[&str] = &[
    "box.swf",
    "box_kr.swf",
    "box_ch.swf",
    "autobattle.swf",
    "autobattle_disable.swf",
    "enemy_0.swf",
    "enemy_1.swf",
    "invincible.swf",
    "freecamera.swf",
    "time_stop.swf",
    "speed_2.swf",
    "speed_4.swf",
    "chocobo.swf",
    "openingscreen.swf",
    "pausemenu.swf",
];

static LOC: std::sync::OnceLock<String> = std::sync::OnceLock::new();
const LOC_KEY: &str = "Loc_Texture_Saveload_Attention_Before_Game";

fn loc_line(vbf: &Path) -> Result<String> {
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
    let line = lines.get(0x1f9).or(lines.last()).copied().unwrap_or_default();
    Ok(line.replace('\r', "").replace("@el@", "\n"))
}

fn arg_string(v: &Value) -> String {
    match v {
        Value::Str(_) => v.as_string().unwrap_or_default(),
        Value::Int(i) => i.to_string(),
        Value::Number(n) => ffx_ui_rt::number_to_string(*n),
        other => format!("{other:?}"),
    }
}

/// The named chain of a snapshot path (`root/a/b`), or `None` when a
/// component is a depth number (`@n`).
fn named(path: &str) -> Option<&str> {
    path.split('/').all(|c| !c.starts_with('@')).then_some(path)
}

/// One node's observation, in the order `iggyref` writes.
fn obs(n: &Node, nch: usize) -> String {
    let m = &n.matrix;
    let sx = (f64::from(m.a).powi(2) + f64::from(m.b).powi(2)).sqrt();
    let sy = (f64::from(m.c).powi(2) + f64::from(m.d).powi(2)).sqrt();
    let rot = f64::from(m.b).atan2(f64::from(m.a)).to_degrees();
    let al = f64::from(n.color.mult[3]) / 256.0;
    format!(
        "[{:?},{:?},{sx:?},{sy:?},{rot:?},{al:?},{},{},{nch},{:?},{}]",
        f64::from(m.tx) / 20.0,
        f64::from(m.ty) / 20.0,
        u8::from(n.visible),
        n.frame.map_or("null".to_owned(), |f| f.to_string()),
        n.width,
        n.text_width.map_or("null".to_owned(), |t| format!("{t:?}")),
    )
}

fn observe(rt: &Rt, paths: &mut Vec<String>) -> String {
    let snap = rt.snapshot();
    let mut s = String::from("{");
    let mut first = true;
    for n in &snap {
        let Some(p) = named(&n.path) else { continue };
        let prefix = format!("{p}/");
        let nch = snap
            .iter()
            .filter(|c| {
                c.path
                    .strip_prefix(&prefix)
                    .is_some_and(|r| !r.contains('/'))
            })
            .count();
        if !paths.iter().any(|q| q == p) {
            paths.push(p.to_owned());
        }
        if !first {
            s.push(',');
        }
        first = false;
        let _ = write!(s, "{p:?}:{}", obs(n, nch));
    }
    s.push('}');
    s
}

struct Rec<'a> {
    rt: Rt,
    script: String,
    paths: Vec<String>,
    jsonl: String,
    i: usize,
    ticks: usize,
    hide: Option<usize>,
    done_calls: Vec<String>,
    name: &'a str,
}

impl Rec<'_> {
    fn log(&mut self, op: &str) {
        let n = observe(&self.rt, &mut self.paths);
        let _ = writeln!(self.jsonl, "{{\"i\":{},\"op\":{op:?},\"nodes\":{n}}}", self.i);
        for c in self.rt.take_calls() {
            if c.name == "Hide" && self.hide.is_none() {
                self.hide = Some(self.ticks);
            }
            self.done_calls.push(c.name);
        }
        self.i += 1;
    }

    fn tick(&mut self) {
        self.rt.tick();
        self.ticks += 1;
        self.script.push_str("tick\n");
        self.log("tick");
    }

    fn call(&mut self, f: &str, args: &[Value]) {
        let r = self.rt.call(f, args);
        if !matches!(r, Some(Ok(_))) {
            eprintln!("{}: {f}: native {r:?}", self.name);
        }
        let a: Vec<String> = args
            .iter()
            .map(|v| match v {
                Value::Str(_) => format!("s:{}", arg_string(v).replace(' ', "\u{1}")),
                _ => format!("n:{}", arg_string(v)),
            })
            .collect();
        let _ = writeln!(self.script, "call {f} {}", a.join(" "));
        self.log(&format!("call {f}"));
    }

    fn step(&mut self, s: Step) {
        match s {
            Step::Tick(n) => (0..n).for_each(|_| self.tick()),
            Step::Call(f, args) => {
                let v: Vec<Value> = args.iter().map(|a| Value::str(a)).collect();
                self.call(f, &v);
            }
            Step::UntilCall(f, max) => {
                for _ in 0..max {
                    if self.done_calls.iter().any(|c| c == f) {
                        break;
                    }
                    self.tick();
                }
            }
            Step::Tip(t) => {
                self.call("OnPlay", &[Value::Int(0), Value::str(t)]);
                self.rt.goto_frame(0, false);
                self.script.push_str("goto 0\n");
                self.log("goto 0");
                while self.ticks < 400 {
                    self.tick();
                    if let Some(h) = self.hide
                        && self.ticks >= h + 2
                    {
                        break;
                    }
                }
            }
        }
    }
}

fn record(out: &Path, name: &str) -> Result<()> {
    let Some(steps) = steps_for(name) else {
        bail!("no sequence for {name}")
    };
    let def = ffx_ui_native::movie(name).with_context(|| format!("{name} not translated"))?;
    let mut rt = Rt::new(def);
    rt.answer = Some(Box::new(|n: &str, args: &[Value]| match n {
        "getFontBitmapSuffix" => Value::str("_s"),
        "getLocByStr"
            if args.first().and_then(Value::as_string).as_deref() == Some(LOC_KEY) =>
        {
            LOC.get().map_or(Value::Undefined, |s| Value::str(s))
        }
        _ => Value::Undefined,
    }));
    rt.tick();
    let mut r = Rec {
        rt,
        script: String::new(),
        paths: Vec::new(),
        jsonl: String::new(),
        i: 0,
        ticks: 0,
        hide: None,
        done_calls: Vec::new(),
        name,
    };
    r.log("init");
    for s in steps {
        r.step(s);
    }
    let dir = out.join(name);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("script.txt"), &r.script)?;
    if let Some(l) = LOC.get() {
        std::fs::write(dir.join("loc.txt"), l)?;
    }
    std::fs::write(dir.join("paths.txt"), r.paths.join("\n"))?;
    std::fs::write(dir.join("native.jsonl"), &r.jsonl)?;
    println!("{name}: {} steps, {} paths, {} native errors", r.i, r.paths.len(), r.rt.errors.len());
    Ok(())
}

type Row = std::collections::BTreeMap<String, Vec<Option<f64>>>;

fn load(path: &Path) -> Result<Vec<(String, Row)>> {
    let mut out = Vec::new();
    for line in std::fs::read_to_string(path)?.lines() {
        let v: serde_json::Value = serde_json::from_str(line)?;
        let op = v["op"].as_str().unwrap_or_default().to_owned();
        let mut row = Row::new();
        for (k, a) in v["nodes"].as_object().context("nodes")? {
            row.insert(
                k.clone(),
                a.as_array()
                    .context("arr")?
                    .iter()
                    .map(serde_json::Value::as_f64)
                    .collect(),
            );
        }
        out.push((op, row));
    }
    Ok(out)
}

const PROPS: [&str; 11] = [
    "x", "y", "scaleX", "scaleY", "rotation", "alpha", "visible", "frame", "numChildren", "width",
    "textWidth",
];

fn diff(out: &Path, name: &str, show: usize) -> Result<usize> {
    let dir = out.join(name);
    let a = load(&dir.join("native.jsonl"))?;
    let b = load(&dir.join("iggy.jsonl"))?;
    let mut diffs = Vec::new();
    let mut per_prop = [0usize; 11];
    let (mut missing_n, mut missing_i) = (0, 0);
    for (i, ((op, n), (_, g))) in a.iter().zip(&b).enumerate() {
        for (p, nv) in n {
            if p.starts_with('@') {
                continue;
            }
            let Some(gv) = g.get(p) else {
                missing_i += 1;
                if diffs.len() < 4000 {
                    diffs.push((i, format!("step {i} ({op}) {p}: native only")));
                }
                continue;
            };
            for k in 0..11 {
                let (x, y) = (nv.get(k).copied().flatten(), gv.get(k).copied().flatten());
                let bad = match (x, y) {
                    (Some(x), Some(y)) => {
                        let tol = if k == 4 { 0.01 } else if k >= 9 { 0.06 } else { 1e-3 };
                        (x - y).abs() > tol && !(k == 4 && ((x - y).abs() - 360.0).abs() < tol)
                    }
                    (None, None) => false,
                    _ => true,
                };
                if bad {
                    per_prop[k] += 1;
                    if diffs.len() < 4000 {
                        diffs.push((
                            i,
                            format!("step {i} ({op}) {p} {}: native {x:?} / Iggy {y:?}", PROPS[k]),
                        ));
                    }
                }
            }
        }
        for p in g.keys() {
            if p.starts_with('@') {
                continue;
            }
            if !n.contains_key(p) {
                missing_n += 1;
                if diffs.len() < 4000 {
                    diffs.push((i, format!("step {i} ({op}) {p}: Iggy only")));
                }
            }
        }
    }
    let total: usize = per_prop.iter().sum::<usize>() + missing_n + missing_i;
    let props: Vec<String> = PROPS
        .iter()
        .zip(per_prop)
        .filter(|(_, n)| *n > 0)
        .map(|(p, n)| format!("{p} {n}"))
        .collect();
    println!(
        "{name}: {} steps (native {}, Iggy {}), {total} differences ({}; native-only {missing_i}, Iggy-only {missing_n})",
        a.len().min(b.len()),
        a.len(),
        b.len(),
        props.join(", ")
    );
    for (_, d) in diffs.iter().take(show) {
        println!("  {d}");
    }
    Ok(total)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().context("record | diff")?;
    let out = PathBuf::from(args.get(1).context("out dir")?);
    let mut show = 12;
    let mut names: Vec<String> = Vec::new();
    let mut it = args.iter().skip(2);
    while let Some(a) = it.next() {
        if a == "--show" {
            show = it.next().context("N")?.parse()?;
        } else {
            names.push(a.clone());
        }
    }
    if names.is_empty() {
        names = ALL.iter().map(|s| (*s).to_owned()).collect();
    }
    match cmd.as_str() {
        "record" => {
            let game = std::env::var_os("FFX_GAME_DIR").context("FFX_GAME_DIR")?;
            let _ = LOC.set(loc_line(&PathBuf::from(game).join("data/FFX_Data.vbf"))?);
            for n in &names {
                record(&out, n)?;
            }
        }
        "diff" => {
            let mut total = 0;
            for n in &names {
                total += diff(&out, n, show)?;
            }
            println!("TOTAL: {total} differences");
        }
        _ => bail!("record | diff"),
    }
    Ok(())
}
