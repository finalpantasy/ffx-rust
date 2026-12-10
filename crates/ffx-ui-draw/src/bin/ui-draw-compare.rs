#![allow(clippy::many_single_char_names)]
//! Plays a translated movie natively into a `RecordSink` and compares the
//! call stream with `ffx-iggydump`'s jsonl of the original.
//!
//! ```text
//! FFX_GAME_DIR=... ui-draw-compare <iggydump out dir> <movie, e.g. speed_2> [<frames, 60>] [<call, default OnEnable; - for none>]
//! ```

use anyhow::Result;
use ffx_ui_draw::{Native, orig, sink::RecordSink};
use std::path::PathBuf;

fn main() -> Result<()> {
    let mut a = std::env::args().skip(1);
    let dir = PathBuf::from(a.next().ok_or_else(|| anyhow::anyhow!("usage: <dump dir> <movie> [frames] [call]"))?);
    let movie = a.next().ok_or_else(|| anyhow::anyhow!("movie"))?;
    let frames: usize = a.next().map_or(Ok(60), |f| f.parse())?;
    let call = a.next().unwrap_or_else(|| "OnEnable".into());
    let dir = dir.join(&movie);

    let mut sink = RecordSink::new();
    let mut n = Native::new(&format!("{movie}.swf"), (1280, 720), &mut sink)?;
    if call != "-" {
        n.rt.call(&call, &[]);
    }
    let mut got: Vec<Vec<String>> = vec![std::mem::take(&mut sink.lines)];
    for _ in 0..frames {
        n.rt.tick();
        if let Err(e) = n.draw(&mut sink) {
            // keep comparing: the first difference then names what is not drawn yet
            sink.lines.push(format!("NOT DRAWN: {e}"));
        }
        got.push(std::mem::take(&mut sink.lines));
    }

    // the original: setup.jsonl's SetAntialiasTexture, then frameNNN.jsonl
    let setup: Vec<String> = std::fs::read_to_string(dir.join("setup.jsonl"))?
        .lines()
        .filter(|l| l.contains("\"SetAntialiasTexture\""))
        .map(|l| orig::line(&dir, &serde_json::from_str(l)?).map(Option::unwrap_or_default))
        .collect::<Result<_>>()?;
    // one ffx-iggydump run records SetAntialiasTexture once (the first movie's setup): later movies reuse it
    if setup.is_empty() {
        got[0].retain(|l| !l.starts_with("SetAntialiasTexture"));
    }
    let mut want = vec![setup];
    for k in 0..frames {
        want.push(orig::file(&dir, &format!("frame{k:03}.jsonl"))?);
    }

    let _ = orig::rebase_handles(&mut want);
    let (mut calls, mut diffs) = (0usize, 0usize);
    for (k, (g, w)) in got.iter().zip(&want).enumerate() {
        calls += w.len();
        for i in 0..g.len().max(w.len()) {
            let (x, y) = (g.get(i), w.get(i));
            if x != y {
                diffs += 1;
                if diffs <= 8 {
                    println!("frame {} call {i}:\n  native   {}\n  original {}", k.wrapping_sub(1), x.map_or("-", |s| s), y.map_or("-", |s| s));
                }
            }
        }
    }
    println!("compare {movie}: {frames} frames, {calls} calls, {diffs} differences");
    std::process::exit(i32::from(diffs != 0));
}
