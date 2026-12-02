//! Gives `ffx-rust.exe` its file icon (`res/ffx-rust.ico`, the project's
//! own artwork; the game's window shows `FFX.exe`'s icon at run time,
//! `platform::windows`' `game_icon`). How: `win_icon.rs`.

mod win_icon;

/// The commit the program is built from, for the hard-stop report
/// (`src/hardstop.rs`): `FFX_BUILD_COMMIT` when set, else, in a release
/// build only (so a commit does not rebuild the crate during development),
/// `git rev-parse`; `dev` otherwise.
fn commit() -> String {
    println!("cargo:rerun-if-env-changed=FFX_BUILD_COMMIT");
    if let Ok(c) = std::env::var("FFX_BUILD_COMMIT")
        && !c.is_empty()
    {
        return c;
    }
    if std::env::var("PROFILE").is_ok_and(|p| p != "release") {
        return "dev".into();
    }
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    // a new commit on the branch or another branch rebuilds the crate
    for r in [
        git(&["rev-parse", "--git-path", "HEAD"]),
        git(&["symbolic-ref", "-q", "HEAD"]).and_then(|r| git(&["rev-parse", "--git-path", &r])),
    ]
    .into_iter()
    .flatten()
    {
        println!("cargo:rerun-if-changed={r}");
    }
    git(&["rev-parse", "--short=9", "HEAD"]).unwrap_or_else(|| "unknown".into())
}

fn main() {
    println!("cargo:rustc-env=FFX_BUILD_COMMIT={}", commit());
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=win_icon.rs");
    let dir = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo"));
    win_icon::embed("ffx-rust", &dir.join("res").join("ffx-rust.ico"));
}
