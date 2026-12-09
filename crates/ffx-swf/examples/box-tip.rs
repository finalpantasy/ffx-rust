//! `box.swf`'s HUD tip as `TipSystem::PlayTip` plays it right after the
//! player is made: one tick (`IggyPlayerInitializeAndTickRS`), the AS3
//! `OnPlay(0, text)`, `IggyPlayerGotoFrameRS(0, 0)`, then ticks. Fails when
//! `OnPlay` is not registered yet (the tip would keep the movie's authored
//! "Freecamera on"); with an output directory, writes the next frames.
//!
//! ```text
//! box-tip [<out dir>] [<ticks before OnPlay>]
//! ```

use anyhow::{Context, Result, bail};
use ffx_swf::stage::{GameFont, Gpu, Render, Stage};
use ruffle_core::external::Value;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let out = args.next().map(std::path::PathBuf::from);
    let pre: u32 = args.next().map_or(Ok(1), |a| a.parse())?;
    let game = std::env::var_os("FFX_GAME_DIR").context("FFX_GAME_DIR")?;
    let vbf = std::path::PathBuf::from(game).join("data/FFX_Data.vbf");
    let movies = ffx_swf::flash_movies(&vbf)?;
    let (_, swf) = movies
        .iter()
        .find(|(n, _)| n == "box.swf")
        .context("no box.swf")?;
    let font = GameFont::from_swf(swf)?;
    let gpu = Gpu::new()?;
    let mut st = Stage::new(
        &gpu,
        swf,
        "file:///box.swf",
        (1280, 720),
        Some(&font),
        &Render::gdraw(),
    )?;
    for _ in 0..pre {
        st.tick();
    }
    let r = st.call_values(
        "OnPlay",
        vec![Value::Number(0.0), Value::String("Turbo x2".into())],
    );
    // Ruffle answers an unregistered callback with `Null`, `OnPlay` itself
    // with `Undefined`.
    if r == Value::Null {
        bail!("OnPlay is not registered after {pre} tick(s)");
    }
    st.goto_frame(0, false);
    if let Some(out) = out {
        std::fs::create_dir_all(&out)?;
        for i in 0..4 {
            st.tick();
            let (w, h, px) = st.capture_premultiplied()?;
            image::RgbaImage::from_raw(w, h, px)
                .context("image size")?
                .save(out.join(format!("f{i}.png")))?;
        }
    }
    println!("OnPlay registered after {pre} tick(s)");
    Ok(())
}
