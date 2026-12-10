//! Reads `ffx-iggydump`'s `.jsonl` (the original's `GDraw` call stream) into the
//! canonical lines [`crate::sink::RecordSink`] writes.

use crate::sink::{Draw, RenderState, draw_line, filter_line, fnv, tdb_begin_line};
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
    // a draw with no such state field (null) reads as zeros
    let Some(a) = v.as_array() else { return Ok([0f32; N]) };
    let mut o = [0f32; N];
    for (i, x) in a.iter().take(N).enumerate() {
        #[allow(clippy::cast_possible_truncation)]
        {
            o[i] = x.as_f64().context("number")? as f32;
        }
    }
    Ok(o)
}

/// The canonical line of one jsonl record (`None`: not a `GDraw` call).
///
/// # Errors
/// A record missing its fields.
#[allow(clippy::too_many_lines)]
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
            // +0x70..+0x7f is the focal vector: with no focal the original leaves stale stack words there
            if st["focal"].is_null() {
                for w in raw.iter_mut().skip(28) {
                    *w = "0".into();
                }
            }
            for i in [6usize, 7, 10, 11] {
                raw[i] = u32::from(raw[i] != "0").to_string();
            }
            l.replace_range(a..b, &raw.join(","));
            l
        }
        "FilterQuad" => {
            let st = &v["st"];
            let r = v["rect"].as_array().context("rect")?;
            let g = |i: usize| i32::try_from(r[i].as_i64().unwrap_or(0)).unwrap_or(0);
            let s = RenderState {
                id: 0,
                flags: 0,
                texgen_on: 0,
                kind: u8::try_from(u(st, "kind")?)?,
                wrap: 0,
                filter: 0,
                blend: u8::try_from(u(st, "blend")?)?,
                blend5_ps: 0,
                stencil_test: 0,
                stencil_write: 0,
                cx_add: None,
                tex: st["tex"].as_str().and_then(|t| t.trim_start_matches('t').parse().ok()).unwrap_or(0),
                c28: [0.0; 4],
                matrix: f32s(&st["matrix"])?,
                cx_mul: f32s(&st["cx_mul"])?,
                scissor: None,
                texgen: [0.0; 8],
                focal: None,
            };
            filter_line([g(0), g(1), g(2), g(3)], &s)
        }
        "TextureDrawBufferBegin" => {
            let r: Vec<u32> = v["rect"].as_array().context("rect")?.iter().map(|x| x.as_str().and_then(|s| u32::from_str_radix(s, 16).ok()).unwrap_or(0)).collect();
            let fl = v["flags"].as_str().and_then(|s| u32::from_str_radix(s, 16).ok()).unwrap_or(0);
            tdb_begin_line([r[0], r[1], r[2], r[3]], u32::try_from(u(v, "fmt")?)?, fl)
        }
        "TextureDrawBufferEnd" => format!("TextureDrawBufferEnd tex={}", u(v, "tex")?),
        "FreeTexture" => format!("FreeTexture tex={}", u(v, "tex")?),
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
        let v: Value = serde_json::from_str(&clean(l)).with_context(|| format!("{name}: {l:.80}"))?;
        if let Some(c) = line(dir, &v)? {
            out.push(c);
        }
    }
    Ok(out)
}

/// The original's handles count up across every movie one `ffx-iggydump`
/// run plays; the native side numbers from 1 per movie. Subtracts the
/// first handle's offset from every `vb=N`, `tex=N` and `=tN`/`tN` in the
/// lines (`MakeVertexBufferEnd`, `MakeTextureEnd`, draws), so a movie
/// compares the same wherever it ran in the dump.
#[must_use]
pub fn rebase_handles(lines: &mut [Vec<String>]) -> u32 {
    let first = |l: &str| -> Option<u32> {
        let k = if l.starts_with("MakeVertexBufferEnd vb=") {
            "vb="
        } else if l.starts_with("MakeTextureEnd tex=") {
            "tex="
        } else {
            return None;
        };
        let a = l.find(k)? + k.len();
        l[a..].split(' ').next()?.parse().ok()
    };
    let Some(base) = lines.iter().flatten().find_map(|l| first(l)).map(|h| h - 1) else {
        return 0;
    };
    for l in lines.iter_mut().flatten() {
        *l = shift(l, base);
    }
    base
}

fn shift(l: &str, base: u32) -> String {
    let b = l.as_bytes();
    let mut o = String::with_capacity(l.len());
    let mut i = 0;
    while i < b.len() {
        let key = ["vb=", "tex=t", "tex=", "=t"].iter().find(|k| l[i..].starts_with(**k));
        if let Some(k) = key {
            o.push_str(k);
            i += k.len();
            let s = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            match l[s..i].parse::<u32>() {
                Ok(n) if i > s => o.push_str(&n.saturating_sub(base).to_string()),
                _ => o.push_str(&l[s..i]),
            }
        } else {
            let c = l[i..].chars().next().unwrap_or(' ');
            o.push(c);
            i += c.len_utf8();
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebase_subtracts_the_first_handle() {
        let mut l = vec![vec![
            "MakeVertexBufferEnd vb=3 fmt=5 v=1/2 i=3/4".to_owned(),
            "MakeTextureEnd tex=4 w=1 h=1 fmt=0 flags=0".to_owned(),
            "DrawIndexedTriangles n=1 fmt=0 nv=4 ni=6 tex=t4 words=[1,3] c28=[0]".to_owned(),
        ]];
        assert_eq!(rebase_handles(&mut l), 2);
        assert_eq!(l[0][0], "MakeVertexBufferEnd vb=1 fmt=5 v=1/2 i=3/4");
        assert_eq!(l[0][1], "MakeTextureEnd tex=2 w=1 h=1 fmt=0 flags=0");
        assert!(l[0][2].contains("tex=t2 words=[1,3]"));
    }
}

/// Makes one of `ffx-iggydump`'s lines parseable: drops the decoded
/// `*_f` float arrays (they print `NaN` and `inf`), a doubled comma and
/// Rust's `Some(..)` around a handle.
fn clean(l: &str) -> String {
    let mut s = l.to_owned();
    for key in ["\"rs_f\":[", "\"prim_f\":[", "\"st_f\":["] {
        while let Some(a) = s.find(key) {
            let end = s[a..].find(']').map_or(s.len(), |e| a + e + 1);
            s.replace_range(a..end, "");
        }
    }
    s.replace(",,", ",").replace("Some(", "").replace(')', "").replace(",}", "}")
}
