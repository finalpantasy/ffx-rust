//! Plays `box.swf` (then `box_kr.swf`, `box_ch.swf`) through the game's own
//! `iggy_w32.dll` (Iggy 1.2.37) with a GDraw function table that records
//! every call: vertex and index buffers, texture uploads, draws and their
//! state. Ground truth for the native port of Iggy's drawing
//! (`docs/formats/iggy-draw.md`, "Ground truth: ffx-iggydump").
//!
//! ```text
//! FFX_GAME_DIR=<game dir> ffx-iggydump [<out dir>] [<frames>] [<text>]
//! FFX_GAME_DIR=<game dir> ffx-iggydump shapes <movie> [<shape id>] [<tolerance px>]
//! ```
//!
//! The dump needs an i686-pc-windows-msvc build (the DLL is 32-bit); the
//! `shapes` listing (the SWF's own edges, via the `swf` crate) runs anywhere.

// A diagnostic FFI tool: casts between guest-sized integers and function
// addresses are its whole job.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_ptr_alignment,
    clippy::fn_to_numeric_cast,
    clippy::fn_to_numeric_cast_any,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::manual_midpoint,
    clippy::missing_errors_doc,
    clippy::chunks_exact_to_as_chunks,
    clippy::doc_markdown,
    function_casts_as_integer
)]

mod filters;
mod shapes;
#[cfg(all(windows, target_arch = "x86"))]
mod swfshape;

#[cfg(all(windows, target_arch = "x86"))]
mod dump;
#[cfg(all(windows, target_arch = "x86"))]
mod hooks;
#[cfg(all(windows, target_arch = "x86"))]
mod fillstyle;
mod screen;
mod text;
#[cfg(all(windows, target_arch = "x86"))]
mod filterhook;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("shapes") {
        return shapes::main(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("filters") {
        return filters::main(&args[1..]);
    }
    #[cfg(all(windows, target_arch = "x86"))]
    {
        dump::main(&args)
    }
    #[cfg(not(all(windows, target_arch = "x86")))]
    {
        anyhow::bail!("the dump needs --target i686-pc-windows-msvc (iggy_w32.dll is 32-bit)")
    }
}

/// The movie `name` (lowercase, e.g. `box.swf`) from `FFX_Data.vbf` under
/// `FFX_GAME_DIR`.
pub fn movie(name: &str) -> anyhow::Result<Vec<u8>> {
    use anyhow::Context;
    let game = std::env::var_os("FFX_GAME_DIR").context("set FFX_GAME_DIR")?;
    let vbf = std::path::PathBuf::from(game).join("data/FFX_Data.vbf");
    let archive = ffx_vbf::Archive::open(&vbf)?;
    let want = format!("ffx_data/gamedata/ps3data/flash/{name}");
    let e = archive
        .entries()
        .iter()
        .find(|e| e.path.to_ascii_lowercase() == want)
        .with_context(|| format!("no {want} in the archive"))?;
    Ok(archive.read(e)?)
}
