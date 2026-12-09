//! Plays `box.swf`, `box_kr.swf` and `box_ch.swf` translated to Rust
//! (`ffx-ui-native`, built with `FFX_GAME_DIR`) and under Ruffle with the
//! same calls as `TipSystem::PlayTip` (one tick, `OnPlay(0, tip)`,
//! `IggyPlayerGotoFrameRS(0, 0)`, then ticks until the movie calls `Hide`),
//! and compares after every step: the display tree (paths, character ids,
//! depths, names, matrices, widths), text fields (text, `textWidth`) and
//! the outbound `ExternalInterface` calls. Exit status 1 on a difference.
//!
//! ```text
//! FFX_GAME_DIR=... ui-native-compare [<max diffs shown per run>]
//! ```

use anyhow::{Context, Result, bail};
use ffx_swf::stage::{GameFont, Gpu, Probe, Render, Stage};
use ffx_ui_rt::{Node, Rt, Value};
use ruffle_core::external::Value as RValue;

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
        if !d.is_empty() {
            diffs.push(format!("{step} {}: {}", a.path, d.join("; ")));
        }
    }
}

struct Run {
    steps: usize,
    hide: (Option<usize>, Option<usize>),
    diffs: Vec<String>,
    errors: Vec<String>,
}

fn run(gpu: &Gpu, font: &GameFont, swf: &[u8], name: &str, tip: &str) -> Result<Run> {
    let def = ffx_ui_native::movie(name)
        .with_context(|| format!("{name} not translated (FFX_GAME_DIR at build?)"))?;
    let mut rt = Rt::new(def);
    let mut st = Stage::new(
        gpu,
        swf,
        &format!("file:///{name}"),
        (1280, 720),
        Some(font),
        &Render::default(),
    )?;
    let mut out = Run {
        steps: 0,
        hide: (None, None),
        diffs: Vec::new(),
        errors: Vec::new(),
    };
    let calls = |step: &str, rt: &mut Rt, st: &mut Stage, out: &mut Run, tick: usize| {
        let a: Vec<String> = rt
            .take_calls()
            .iter()
            .map(|c| {
                format!(
                    "{}({})",
                    c.name,
                    c.args
                        .iter()
                        .map(native_value)
                        .collect::<Vec<_>>()
                        .join(",")
                )
            })
            .collect();
        let b: Vec<String> = std::mem::take(&mut st.answers.borrow_mut().asked)
            .iter()
            .map(|c| {
                format!(
                    "{}({})",
                    c.name,
                    c.args
                        .iter()
                        .map(ruffle_value)
                        .collect::<Vec<_>>()
                        .join(",")
                )
            })
            .collect();
        if a.iter().any(|c| c.starts_with("Hide(")) && out.hide.0.is_none() {
            out.hide.0 = Some(tick);
        }
        if b.iter().any(|c| c.starts_with("Hide(")) && out.hide.1.is_none() {
            out.hide.1 = Some(tick);
        }
        if a != b {
            out.diffs
                .push(format!("{step}: calls native {a:?} / Ruffle {b:?}"));
        }
    };
    let check = |step: &str, rt: &mut Rt, st: &mut Stage, out: &mut Run, tick: usize| {
        compare(step, &rt.snapshot(), &st.display_list(), &mut out.diffs);
        calls(step, rt, st, out, tick);
        out.steps += 1;
    };
    rt.tick();
    st.tick();
    check("init", &mut rt, &mut st, &mut out, 0);
    let r = rt.call("OnPlay", &[Value::Int(0), Value::str(tip)]);
    if !matches!(r, Some(Ok(_))) {
        bail!("{name}: native OnPlay {r:?}");
    }
    let rr = st.call_values(
        "OnPlay",
        vec![RValue::Number(0.0), RValue::String(tip.to_owned())],
    );
    if rr == RValue::Null {
        bail!("{name}: Ruffle has no OnPlay");
    }
    check("OnPlay", &mut rt, &mut st, &mut out, 0);
    rt.goto_frame(0, false);
    st.goto_frame(0, false);
    check("goto 0", &mut rt, &mut st, &mut out, 0);
    for t in 1..=MAX_TICKS {
        rt.tick();
        st.tick();
        check(&format!("tick {t}"), &mut rt, &mut st, &mut out, t);
        if let (Some(a), Some(b)) = out.hide
            && t >= a.max(b) + 2
        {
            break;
        }
    }
    out.errors = std::mem::take(&mut rt.errors);
    Ok(out)
}

fn main() -> Result<()> {
    let show: usize = std::env::args().nth(1).map_or(Ok(12), |a| a.parse())?;
    print!("{}", ffx_ui_native::STATS);
    let game = std::env::var_os("FFX_GAME_DIR").context("FFX_GAME_DIR")?;
    let movies = ffx_swf::flash_movies(&std::path::PathBuf::from(game).join("data/FFX_Data.vbf"))?;
    let gpu = Gpu::new()?;
    let mut total = 0;
    for (name, tips) in TIPS {
        let (_, swf) = movies.iter().find(|(n, _)| n == name).context("movie")?;
        let font = GameFont::from_swf(swf)?;
        for tip in *tips {
            let r = run(&gpu, &font, swf, name, tip)?;
            println!(
                "{name} {tip:?}: {} steps compared, Hide at tick {:?} native / {:?} Ruffle, {} differences, {} native errors",
                r.steps,
                r.hide.0,
                r.hide.1,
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
    }
    println!("TOTAL: {total} differences");
    if total > 0 {
        std::process::exit(1);
    }
    Ok(())
}
