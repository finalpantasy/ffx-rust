//! Plays a translated movie natively into a `RecordSink` and compares the
//! call stream with `ffx-iggydump`'s jsonl of the original.
//!
//! ```text
//! FFX_GAME_DIR=... ui-draw-compare <iggydump out dir> <movie, e.g. speed_2> [<frames, 60>] [<call, default OnEnable>]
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
    // a box movie's setup carries `OnPlay(0, text)` then `GotoFrameRS(0, 0)`
    let setup_text = std::fs::read_to_string(dir.join("setup.jsonl"))?;
    let tip = setup_text
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["f"] == "CallFunctionRS")
        .and_then(|v| v["text"].as_str().map(str::to_owned));
    if let Some(t) = tip {
        let s: std::rc::Rc<[u16]> = t.encode_utf16().collect::<Vec<_>>().into();
        n.rt.call("OnPlay", &[ffx_ui_rt::Value::Int(0), ffx_ui_rt::Value::Str(s)]);
        n.rt.goto_frame(0, false);
    } else {
        n.rt.call(&call, &[]);
    }
    let mut got: Vec<Vec<String>> = vec![std::mem::take(&mut sink.lines)];
    for _ in 0..frames {
        n.rt.tick();
        n.draw(&mut sink)?;
        got.push(std::mem::take(&mut sink.lines));
    }

    // the original: setup.jsonl's SetAntialiasTexture, then frameNNN.jsonl
    let setup: Vec<String> = std::fs::read_to_string(dir.join("setup.jsonl"))?
        .lines()
        .filter(|l| l.contains("\"SetAntialiasTexture\""))
        .map(|l| orig::line(&dir, &serde_json::from_str(l)?).map(Option::unwrap_or_default))
        .collect::<Result<_>>()?;
    let mut want = vec![setup];
    for k in 0..frames {
        want.push(orig::file(&dir, &format!("frame{k:03}.jsonl"))?);
    }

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
