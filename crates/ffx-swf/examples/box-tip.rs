//! `box.swf`'s HUD tip as `TipSystem::PlayTip` plays it right after the
//! player is made: one tick (`IggyPlayerInitializeAndTickRS`), the AS3
//! `OnPlay(0, text)`, `IggyPlayerGotoFrameRS(0, 0)`, then ticks. Fails when
//! `OnPlay` is not registered yet (the tip would keep the movie's authored
//! "Freecamera on"); with an output directory, writes the next frames.
//!
//! ```text
//! box-tip [<out dir>] [<ticks before OnPlay>] [<quality>] [<text>]
//! BOX_W=939 BOX_H=528 box-tip ...   # 939x528 gives the tip the width of the iggy-hud shots
//! ```

use anyhow::{Context, Result, bail};
use ffx_swf::stage::{GameFont, Gpu, Render, Stage};
use ruffle_core::external::Value;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let out = args.next().map(std::path::PathBuf::from);
    let pre: u32 = args.next().map_or(Ok(1), |a| a.parse())?;
    let quality = args.next().unwrap_or_else(|| "low".to_owned());
    let text = args.next().unwrap_or_else(|| "Turbo x2".to_owned());
    ffx_swf::stage::gdraw_like();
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
        (
            std::env::var("BOX_W")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(1280),
            std::env::var("BOX_H")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(720),
        ),
        Some(&font),
        &Render {
            quality: Some(quality),
            ss: 0,
        },
    )?;
    for _ in 0..pre {
        st.tick();
    }
    let r = st.call_values(
        "OnPlay",
        vec![Value::Number(0.0), Value::String(text.into())],
    );
    // Ruffle answers an unregistered callback with `Null`, `OnPlay` itself
    // with `Undefined`.
    if r == Value::Null {
        bail!("OnPlay is not registered after {pre} tick(s)");
    }
    st.goto_frame(0, false);
    if let Some(out) = out {
        std::fs::create_dir_all(&out)?;
        for i in 0..30 {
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
