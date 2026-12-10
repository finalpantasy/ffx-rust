//! Reads `ffx-iggydump`'s jsonl (the original's GDraw call stream) into the
//! canonical lines [`crate::sink::RecordSink`] writes.

use crate::sink::{Draw, RenderState, draw_line, fnv};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::Path;

fn u(v: &Value, k: &str) -> Result<u64> {
    v.get(k).and_then(Value::as_u64).with_context(|| format!("no {k}"))
}
fn hex(v: &Value, i: usize) -> u32 {
    v.as_array()
        .and_then(|a| a.get(i))
        .and_then(Value::as_str)
        .and_then(|s| u32::from_str_radix(s, 16).ok())
        .unwrap_or(0)
}
fn f32s<const N: usize>(v: &Value) -> Result<[f32; N]> {
    let a = v.as_array().context("array")?;
    let mut o = [0f32; N];
    for (i, x) in a.iter().take(N).enumerate() {
        #[allow(clippy::cast_possible_truncation)]
        {
            o[i] = x.as_f64().context("number")? as f32;
        }
    }
    Ok(o)
}

/// The canonical line of one jsonl record (`None`: not a GDraw call).
///
/// # Errors
/// A record missing its fields.
pub fn line(dir: &Path, v: &Value) -> Result<Option<String>> {
    let f = v.get("f").and_then(Value::as_str).context("f")?;
    let sizes = |k: &str| -> Result<String> { Ok(u(v, k)?.to_string()) };
    Ok(Some(match f {
        "GetInfo" | "RenderingBegin" | "RenderingEnd" | "RenderTileEnd" => f.to_owned(),
        "SetViewSizeAndWorldScale" => {
            let n = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
            #[allow(clippy::cast_possible_truncation)]
            let (sx, sy) = (n("sx") as f32, n("sy") as f32);
            format!("SetViewSizeAndWorldScale {} {} {sx} {sy}", sizes("w")?, sizes("h")?)
        }
        "RenderTileBegin" => {
            let r = v["rect"].as_array().context("rect")?;
            let g = |i: usize| r[i].as_i64().unwrap_or(0);
            format!("RenderTileBegin {} {} {} {} pad={}", g(0), g(1), g(2), g(3), v["pad"].as_i64().unwrap_or(0))
        }
        "SetAntialiasTexture" => {
            let t: Vec<String> = v["texels"].as_array().context("texels")?.iter().filter_map(Value::as_str).map(str::to_owned).collect();
            format!("SetAntialiasTexture w={} texels=[{}]", u(v, "w")?, t.join(","))
        }
        "MakeVertexBufferBegin" => format!("MakeVertexBufferBegin fmt={} vsize={} isize={}", u(v, "fmt")?, u(v, "vsize")?, u(v, "isize")?),
        "MakeVertexBufferEnd" => {
            let id = u(v, "vb")?;
            let vb = std::fs::read(dir.join(format!("vb{id}.vtx")))?;
            let ib = std::fs::read(dir.join(format!("vb{id}.idx")))?;
            format!("MakeVertexBufferEnd vb={id} fmt={} v={:x}/{} i={:x}/{}", u(v, "fmt")?, fnv(&vb), vb.len(), fnv(&ib), ib.len())
        }
        "MakeTextureBegin" => format!(
            "MakeTextureBegin w={} h={} fmt={} flags={}",
            u(v, "w")?, u(v, "h")?, u(v, "fmt")?, v["flags"].as_str().unwrap_or("0")
        ),
        "MakeTextureEnd" => format!(
            "MakeTextureEnd tex={} w={} h={} fmt={} flags={}",
            u(v, "tex")?, u(v, "w")?, u(v, "h")?, u(v, "fmt")?, v["flags"].as_str().unwrap_or("0")
        ),
        "DrawIndexedTriangles" => {
            let st = &v["st"];
            let rs = &v["rs"];
            let tex = st["tex"].as_str().and_then(|t| t.trim_start_matches('t').parse().ok()).unwrap_or(0);
            let w2 = hex(rs, 2);
            let w3 = hex(rs, 3);
            let w4 = hex(rs, 4);
            let sc = hex(rs, 16);
            let d = Draw {
                n: u32::try_from(u(v, "n")?)?,
                vb: 0,
                fmt: u32::try_from(u(v, "fmt")?)?,
                nv: u32::try_from(u(v, "nv")?)?,
                ni: u32::try_from(u(v, "ni")?)?,
                state: RenderState {
                    id: hex(rs, 0),
                    flags: hex(rs, 1),
                    texgen_on: (w2 & 0xff) as u8,
                    kind: (w2 >> 8 & 0xff) as u8,
                    wrap: (w2 >> 16 & 0xff) as u8,
                    filter: (w2 >> 24) as u8,
                    blend: (w3 & 0xff) as u8,
                    blend5_ps: (w3 >> 8 & 0xff) as u8,
                    stencil_test: (w4 & 0xff) as u8,
                    stencil_write: (w4 >> 8 & 0xff) as u8,
                    cx_add: (hex(rs, 6) != 0).then_some([0; 4]),
                    tex,
                    c28: f32s(&st["c28"])?,
                    matrix: f32s(&st["matrix"])?,
                    cx_mul: f32s(&st["cx_mul"])?,
                    scissor: (sc != 0 || !st["scissor"].is_null()).then_some([0; 4]),
                    texgen: f32s(&st["texgen"])?,
                    focal: (!st["focal"].is_null()).then_some([0.0; 4]),
                },
            };
            // the words come from the original's own `rs`, not the decoded
            // fields: rebuild the line, then put its raw words in
            let mut l = draw_line(&d);
            let raw: Vec<String> = (0..32).map(|i| format!("{:x}", hex(rs, i))).collect();
            let a = l.find("words=[").context("words")? + 7;
            let b = l[a..].find(']').context("]")? + a;
            // pointer words (+0x18, +0x1c, +0x28, +0x2c) reduce to null / not null
            let mut raw = raw;
            for i in [6usize, 7, 10, 11] {
                raw[i] = u32::from(raw[i] != "0").to_string();
            }
            l.replace_range(a..b, &raw.join(","));
            l
        }
        "TickRS" => return Ok(None),
        other => bail!("unknown record {other}"),
    }))
}

/// All canonical lines of a jsonl file.
///
/// # Errors
/// An unreadable or unparsable file.
pub fn file(dir: &Path, name: &str) -> Result<Vec<String>> {
    let text = std::fs::read_to_string(dir.join(name))?;
    let mut out = Vec::new();
    for l in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(l).with_context(|| format!("{name}: {l:.80}"))?;
        if let Some(c) = line(dir, &v)? {
            out.push(c);
        }
    }
    Ok(out)
}
