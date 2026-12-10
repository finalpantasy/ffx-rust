//! Translates the native movies (`NATIVE`) from the player's
//! `FFX_GAME_DIR/data/FFX_Data.vbf` into `OUT_DIR/movies.rs`. Without
//! `FFX_GAME_DIR` the registry is empty. `FFX_UI_DUMP=<dir>` also writes
//! each movie's Rust there for review (keep it out of git).

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Instant;

const NATIVE: &[&str] = &[
    "box.swf",
    "box_kr.swf",
    "box_ch.swf",
    "autobattle.swf",
    "autobattle_disable.swf",
    "enemy_0.swf",
    "enemy_1.swf",
    "invincible.swf",
    "freecamera.swf",
    "time_stop.swf",
    "speed_2.swf",
    "speed_4.swf",
    "chocobo.swf",
    "openingscreen.swf",
    "pausemenu.swf",
    "saveload_jp.swf",
    "saveload_kr.swf",
    "saveload_ch.swf",
];

#[allow(clippy::cast_precision_loss)]
fn main() {
    println!("cargo:rerun-if-env-changed=FFX_GAME_DIR");
    println!("cargo:rerun-if-env-changed=FFX_UI_DUMP");
    println!("cargo:rerun-if-env-changed=FFX_UI_TRACE");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    let mut src = String::new();
    let mut registry = String::new();
    let mut stats = String::new();
    if let Some(game) = std::env::var_os("FFX_GAME_DIR") {
        let vbf = PathBuf::from(game).join("data/FFX_Data.vbf");
        println!("cargo:rerun-if-changed={}", vbf.display());
        let t = Instant::now();
        let movies = ffx_ui_abc::flash_movies(&vbf).expect("FFX_Data.vbf");
        for (name, data) in movies.iter().filter(|(n, _)| NATIVE.contains(&n.as_str())) {
            let g = ffx_ui_abc::generate(name, data).unwrap_or_else(|e| panic!("{name}: {e:#}"));
            let module = name.replace(['.', '-'], "_");
            let _ = writeln!(src, "pub mod {module} {{\n{}\n}}", g.source);
            let _ = writeln!(registry, "    ({name:?}, &{module}::MOVIE),");
            let _ = writeln!(
                stats,
                "{name}: {} methods, {} ops, {} lines of method code ({:.2} lines/op), {} bytes of source",
                g.methods,
                g.ops,
                g.code_lines,
                g.code_lines as f64 / g.ops.max(1) as f64,
                g.source.len()
            );
            if let Some(dir) = std::env::var_os("FFX_UI_DUMP") {
                let dir = PathBuf::from(dir);
                std::fs::create_dir_all(&dir).expect("dump dir");
                std::fs::write(dir.join(format!("{module}.rs")), &g.source).expect("dump");
            }
        }
        let _ = writeln!(
            stats,
            "translation: {:.0} ms",
            t.elapsed().as_secs_f64() * 1000.0
        );
    }
    let _ = writeln!(
        src,
        "/// (movie name, movie) for every translated movie.\npub static MOVIES: &[(&str, &ffx_ui_rt::MovieDef)] = &[\n{registry}];"
    );
    std::fs::write(out.join("movies.rs"), src).expect("movies.rs");
    std::fs::write(out.join("stats.txt"), stats).expect("stats.txt");
}
