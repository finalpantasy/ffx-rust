//! Writes the game's Flash movies (or those whose name contains a filter)
//! as raw `.swf` files: `swf-dump <out dir> [name filter]`
//! (`FFX_GAME_DIR/data/FFX_Data.vbf`, or `FFX_VBF`).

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
            println!("{name} {}", data.len());
        }
    }
    Ok(())
}
