//! Writes the generated Rust of the named movies to a directory:
//! `FFX_GAME_DIR=... gen-dump <dir> escmenu.swf`.

fn main() -> anyhow::Result<()> {
    let game = std::env::var_os("FFX_GAME_DIR").ok_or_else(|| anyhow::anyhow!("FFX_GAME_DIR"))?;
    let vbf = std::path::PathBuf::from(game).join("data/FFX_Data.vbf");
    let mut args = std::env::args().skip(1);
    let dir = std::path::PathBuf::from(args.next().ok_or_else(|| anyhow::anyhow!("dir"))?);
    let want: Vec<String> = args.collect();
    for (name, data) in ffx_ui_abc::flash_movies(&vbf)? {
        if want.contains(&name) {
            let g = ffx_ui_abc::generate(&name, &data)?;
            std::fs::write(dir.join(name.replace('.', "_") + ".rs"), g.source)?;
        }
    }
    Ok(())
}
