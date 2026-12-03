//! What one Ruffle stage costs at a display size, headless:
//!
//! ```text
//! stage-bench <movie name part> <width> <height> <frames> [<cycles>] [--aa] [--reuse]
//! ```
//!
//! Each cycle makes a stage of the first movie of `FFX_GAME_DIR`'s
//! `FFX_Data.vbf` whose name contains the part, ticks it and draws it
//! `frames` times (the render and the read-back of each, as the game's
//! `IggyPlayerDraw` runs them), prints the milliseconds a frame takes and
//! the device's resources and memory, and drops the stage: the cycles show
//! whether a stage's memory or time grows when stages come and go (the
//! map-change soak, `docs/host.md`).

use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use ffx_swf::stage::{CAPTURE_US, COPY_US, GameFont, Gpu, RENDER_US, Render, Stage};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let usage = "usage: stage-bench <movie name part> <width> <height> <frames> [<cycles>] [--aa] [--reuse]";
    let part = args.next().context(usage)?.to_ascii_lowercase();
    let w: u32 = args.next().context(usage)?.parse()?;
    let h: u32 = args.next().context(usage)?.parse()?;
    let frames: u32 = args.next().context(usage)?.parse()?;
    let rest: Vec<String> = args.collect();
    let aa = rest.iter().any(|a| a == "--aa");
    let reuse = rest.iter().any(|a| a == "--reuse");
    let cycles: u32 = rest
        .iter()
        .find(|a| !a.starts_with("--"))
        .map_or(Ok(1), |a| a.parse())?;
    let game = std::env::var_os("FFX_GAME_DIR").context("FFX_GAME_DIR")?;
    let vbf = std::path::PathBuf::from(game).join("data/FFX_Data.vbf");
    let movies = ffx_swf::flash_movies(&vbf)?;
    let Some((name, swf)) = movies.iter().find(|(n, _)| n.contains(&part)) else {
        let names: Vec<_> = movies.iter().map(|(n, _)| n.as_str()).collect();
        bail!("no movie with {part:?} in its name: {}", names.join(" "));
    };
    let font = movies
        .iter()
        .find(|(n, _)| n == "box.swf")
        .map(|(_, d)| GameFont::from_swf(d))
        .transpose()?;
    let gpu = Gpu::new()?;
    let render = if aa {
        Render::gdraw_for(swf)
    } else {
        Render::gdraw()
    };
    println!("{name} at {w}x{h}, {frames} frames a cycle");
    for c in 0..cycles {
        let t = Instant::now();
        let mut stage = Stage::new(
            &gpu,
            swf,
            "file:///bench.swf",
            (w, h),
            font.as_ref(),
            &render,
        )?;
        let made = t.elapsed();
        let (mut tick, mut draw) = (0.0, 0.0);
        RENDER_US.store(0, Relaxed);
        CAPTURE_US.store(0, Relaxed);
        COPY_US.store(0, Relaxed);
        let mut spare = Vec::new();
        for _ in 0..frames {
            let t = Instant::now();
            stage.tick();
            tick += t.elapsed().as_secs_f64();
            let t = Instant::now();
            let img = if reuse {
                stage.capture_premultiplied_into(std::mem::take(&mut spare))?
            } else {
                stage.capture_premultiplied()?
            };
            draw += t.elapsed().as_secs_f64();
            if reuse {
                spare = img.2;
            }
        }
        let n = f64::from(frames.max(1));
        #[allow(clippy::cast_precision_loss)]
        let ms = |a: &std::sync::atomic::AtomicU64| a.load(Relaxed) as f64 / 1000.0 / n;
        println!(
            "cycle {c}: made {:.0} ms; per frame: tick {:.2} ms, draw {:.2} ms (render {:.2}, capture {:.2} of which copy {:.2}); {}",
            made.as_secs_f64() * 1000.0,
            tick * 1000.0 / n,
            draw * 1000.0 / n,
            ms(&RENDER_US),
            ms(&CAPTURE_US),
            ms(&COPY_US),
            gpu.report()
        );
        drop(stage);
    }
    Ok(())
}
