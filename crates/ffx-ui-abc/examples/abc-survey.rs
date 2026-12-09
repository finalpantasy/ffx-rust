//! Lists every feature the translator does not handle yet in the named
//! movies (default: all), from `FFX_GAME_DIR`'s `FFX_Data.vbf`:
//! `cargo run -p ffx-ui-abc --example abc-survey -- openingscreen.swf`.

fn main() -> anyhow::Result<()> {
    let game = std::env::var_os("FFX_GAME_DIR").ok_or_else(|| anyhow::anyhow!("FFX_GAME_DIR"))?;
    let vbf = std::path::PathBuf::from(game).join("data/FFX_Data.vbf");
    let want: Vec<String> = std::env::args().skip(1).collect();
    for (name, data) in ffx_ui_abc::flash_movies(&vbf)? {
        if !want.is_empty() && !want.contains(&name) {
            continue;
        }
        let list = ffx_ui_abc::survey(&name, &data)?;
        println!("{name}: {} unsupported features", list.len());
        for (what, n, at) in list {
            println!("  {n:6}  {what}  (first: {at})");
        }
    }
    Ok(())
}
