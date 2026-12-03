//! Writes the game's Flash movies (or those whose name contains a filter)
//! as raw `.swf` files: `swf-dump <out dir> [name filter]`
//! (`FFX_GAME_DIR/data/FFX_Data.vbf`, or `FFX_VBF`). Each line is the movie's
//! name, its size, its counts of top-level bitmap, text and font tags and
//! whether `Render::gdraw_for` plays it with 8 samples (shapes only).

use std::path::PathBuf;

use anyhow::{Context, Result};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let out = PathBuf::from(args.next().context("usage: swf-dump <out dir> [filter]")?);
    let filter = args.next().unwrap_or_default().to_ascii_lowercase();
    let vbf = std::env::var_os("FFX_VBF")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("FFX_GAME_DIR").map(|d| PathBuf::from(d).join("data/FFX_Data.vbf"))
        })
        .context("set FFX_GAME_DIR or FFX_VBF")?;
    std::fs::create_dir_all(&out)?;
    for (name, data) in ffx_swf::flash_movies(&vbf)? {
        if name.contains(&filter) {
            std::fs::write(out.join(&name), &data)?;
            match ffx_swf::stage::movie_census(&data) {
                Some((bitmaps, text, fonts, shapes_only)) => println!(
                    "{name} {} bitmaps={bitmaps} text={text} fonts={fonts} shapes_only={shapes_only}",
                    data.len()
                ),
                None => println!("{name} {} (not a movie)", data.len()),
            }
        }
    }
    Ok(())
}
