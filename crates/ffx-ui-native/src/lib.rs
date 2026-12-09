//! The PC UI movies compiled to Rust from their AS3 (`docs/formats/pc-ui-abc.md`):
//! generated at build time from `FFX_GAME_DIR`'s movies, never in git. A
//! movie missing here plays under Ruffle.

#[allow(
    clippy::all,
    clippy::pedantic,
    unused_mut,
    unused_variables,
    unused_assignments,
    unreachable_code,
    non_snake_case
)]
mod generated {
    include!(concat!(env!("OUT_DIR"), "/movies.rs"));
}

pub use generated::MOVIES;

/// What the build translated: per movie, methods, ops, lines per op; the
/// translation time.
pub const STATS: &str = include_str!(concat!(env!("OUT_DIR"), "/stats.txt"));

/// A translated movie by archive name (`box.swf`).
#[must_use]
pub fn movie(name: &str) -> Option<&'static ffx_ui_rt::MovieDef> {
    MOVIES.iter().find(|(n, _)| *n == name).map(|(_, m)| *m)
}
