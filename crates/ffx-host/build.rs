//! Gives `ffx-rust.exe` its file icon (`res/ffx-rust.ico`, the project's
//! own artwork; the game's window shows `FFX.exe`'s icon at run time,
//! `platform::windows`' `game_icon`). How: `win_icon.rs`.

mod win_icon;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=win_icon.rs");
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    win_icon::embed("ffx-rust", &dir.join("res").join("ffx-rust.ico"));
}
