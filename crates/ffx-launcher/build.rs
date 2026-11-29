//! Gives `ffx-rust-launcher.exe` its file icon: ffx-rust's own
//! (`crates/ffx-host/res/ffx-rust.ico`; the original's is the player's,
//! shown on the windows at run time, `src/icon.rs`). How:
//! `crates/ffx-host/win_icon.rs`.

#[path = "../ffx-host/win_icon.rs"]
mod win_icon;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../ffx-host/win_icon.rs");
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    win_icon::embed(
        "ffx-rust-launcher",
        &dir.join("..")
            .join("ffx-host")
            .join("res")
            .join("ffx-rust.ico"),
    );
}
