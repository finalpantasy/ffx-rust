//! Offline replayer for `screen-path` captures: reads a `stages.jsonl` that
//! `ffx-iggydump` wrote (the `screen-call` and `screen-draw` lines), runs
//! `ffx_iggy_draw::screen::stroke` on each call and compares its nodes with
//! the recorded draws vertex for vertex and index for index. Host target,
//! no game needed once a capture exists:
//!
//! `cargo run --release -p ffx-iggydump --example sharness -- <stages.jsonl> [shown]`
//!
//! `shown` (default 1) is how many mismatches to print; above 50 the call's
//! raw line is printed too. Captures stay out of git.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_lossless,
    clippy::float_cmp,
    clippy::too_many_lines,
    clippy::print_stdout,
    clippy::missing_panics_doc
)]

use ffx_iggy_draw::screen::{LineStyle, ScreenPath, stroke};
use ffx_iggy_draw::shape::{Edge, EdgeKind, Shape};
use serde_json::Value;

fn f(v: &Value) -> f32 {
    v.as_f64().unwrap() as f32
}
fn kind(k: u64) -> EdgeKind {
    match k {
        0 => EdgeKind::Move,
        1 => EdgeKind::Line,
        _ => EdgeKind::Curve,
    }
}
fn hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let verbose: usize = args.get(2).map_or(1, |s| s.parse().unwrap());
    let text = std::fs::read_to_string(&args[1]).unwrap();
    let mut port: Vec<ffx_iggy_draw::Segment> = vec![];
    let mut perr: Option<String> = None;
    let (mut ok, mut tot, mut shown) = (0, 0, 0usize);
    let mut call = 0u64;
    let mut cur_call = String::new();
    for l in text.lines() {
        if !l.contains("\"f\":\"screen-") {
            continue;
        }
        let v: Value = serde_json::from_str(l).unwrap();
        match v["f"].as_str().unwrap() {
            "screen-call" => {
                call = v["call"].as_u64().unwrap();
                l.clone_into(&mut cur_call);
                let mut edges = vec![];
                let mut ls = vec![];
                for e in v["edges"].as_array().unwrap() {
                    let e = e.as_array().unwrap();
                    edges.push(Edge {
                        kind: kind(e[0].as_u64().unwrap()),
                        x: f(&e[1]),
                        y: f(&e[2]),
                        cx: f(&e[3]),
                        cy: f(&e[4]),
                        fill0: e[5].as_u64().unwrap() as u16,
                        fill1: e[6].as_u64().unwrap() as u16,
                    });
                    ls.push(e[7].as_u64().unwrap() as u16);
                }
                let end: Vec<Vec<Edge>> = v["end"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|a| {
                        a.as_array()
                            .unwrap()
                            .iter()
                            .map(|e| {
                                let e = e.as_array().unwrap();
                                Edge {
                                    kind: kind(e[0].as_u64().unwrap()),
                                    x: f(&e[1]),
                                    y: f(&e[2]),
                                    cx: f(&e[3]),
                                    cy: f(&e[4]),
                                    fill0: 0,
                                    fill1: 0,
                                }
                            })
                            .collect()
                    })
                    .collect();
                let a4 = |k: &str| {
                    let a = v[k].as_array().unwrap();
                    [f(&a[0]), f(&a[1]), f(&a[2]), f(&a[3])]
                };
                let t = v["t"].as_array().unwrap();
                let p = ScreenPath {
                    start: Shape {
                        edges,
                        fill_types: vec![],
                        bitmap_chars: vec![],
                    },
                    line_styles: ls,
                    end,
                    ratio: f(&v["ratio"]),
                    m: a4("m"),
                    t: [f(&t[0]), f(&t[1])],
                    table: a4("table"),
                    styles: v["styles"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|s| LineStyle {
                            raw: hex(s.as_str().unwrap()),
                        })
                        .collect(),
                    aa: v["aa"].as_u64().unwrap() as u32,
                    a10: v["a10"].as_u64().unwrap() as u32,
                    tol: f(&v["tol"]),
                };
                match stroke(&p) {
                    Ok(s) => {
                        port = s;
                        perr = None;
                    }
                    Err(e) => {
                        port.clear();
                        perr = Some(e.to_string());
                    }
                }
                port.reverse();
            }
            "screen-draw" => {
                tot += 1;
                let vs: Vec<[f64; 6]> = v["v"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| {
                        let a = x.as_array().unwrap();
                        std::array::from_fn(|i| a[i].as_f64().unwrap())
                    })
                    .collect();
                let is: Vec<u64> = v["i"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x.as_u64().unwrap())
                    .collect();
                let Some(s) = port.pop() else {
                    if shown < verbose {
                        println!("call {call}: no port node ({perr:?})");
                        shown += 1;
                    }
                    continue;
                };
                let mut bad = vs.len() != s.vertices.len() || is.len() != s.indices.len();
                let mut first = None;
                for (k, (a, b)) in vs.iter().zip(&s.vertices).enumerate() {
                    if a[0] as f32 != b.x
                        || a[1] as f32 != b.y
                        || a[2] as i16 != b.aa
                        || a[3] as i16 != b.ox
                        || a[4] as i16 != b.oy
                    {
                        bad = true;
                        first.get_or_insert(k);
                    }
                }
                let fi = is
                    .iter()
                    .zip(&s.indices)
                    .position(|(a, b)| *a != u64::from(*b));
                if fi.is_some() {
                    bad = true;
                }
                if !bad {
                    ok += 1;
                    continue;
                }
                if shown < verbose {
                    shown += 1;
                    println!(
                        "call {call} draw {}: verts {} vs port {}, idx {} vs {}; first vtx diff {first:?}, first idx diff {fi:?}",
                        v["draw"],
                        vs.len(),
                        s.vertices.len(),
                        is.len(),
                        s.indices.len()
                    );
                    let win: usize = std::env::var("WIN")
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(8);
                    let k0 = first
                        .unwrap_or(0)
                        .saturating_sub(if win > 8 { 16 } else { 2 });
                    for k in k0..(k0 + win).min(vs.len().max(s.vertices.len())) {
                        let a = vs
                            .get(k)
                            .map(|a| format!("{:?} {:?} {}", a[0] as f32, a[1] as f32, a[2]))
                            .unwrap_or_default();
                        let b = s
                            .vertices
                            .get(k)
                            .map(|b| format!("{:?} {:?} {}", b.x, b.y, b.aa))
                            .unwrap_or_default();
                        println!("  v{k}: exp {a:40} got {b}");
                    }
                    if let Some(fi) = fi {
                        println!(
                            "  idx exp {:?}\n  idx got {:?}",
                            &is[fi.saturating_sub(3)..(fi + 12).min(is.len())],
                            &s.indices[fi.saturating_sub(3)..(fi + 12).min(s.indices.len())]
                        );
                    }
                    if verbose > 50 {
                        println!("  CALL {}", &cur_call[..cur_call.len().min(1500)]);
                    }
                }
            }
            _ => {}
        }
    }
    println!("screen-path {ok}/{tot}");
}
