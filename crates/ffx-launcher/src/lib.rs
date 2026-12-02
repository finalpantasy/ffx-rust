//! `ffx-rust-launcher`: the FINAL FANTASY X/X-2 HD Remaster launcher
//! (`FFX&X-2_LAUNCHER.exe`) recreated for ffx-rust on Windows, Linux and
//! macOS (docs/formats/launcher.md).
//!
//! The same menu, the same SETTING dialog and the same `GameSetting.ini`
//! as the original, written to the documents folder ffx-rust reads; Play
//! for FINAL FANTASY X starts `ffx-rust` beside the launcher. The menu's
//! pictures, texts, music and staff list come from the player's own
//! `data/metamenu.vbf` at run time, never from this repository.

pub mod app;
pub mod audio;
pub mod credits;
pub mod dialog;
pub mod icon;
pub mod ini;
pub mod menu;
pub mod mods;
pub mod mods_window;
pub mod settings;
pub mod settings_window;
pub mod system;

/// The game folder and the documents folder as ffx-rust finds them: the
/// same file, compiled here too (as `ffx-launch`'s `shell.rs` in ffx-host).
#[path = "../../ffx-host/src/player.rs"]
pub mod player;

/// Windows' documents folder (`SHGetFolderPathW`): `ffx-launch`'s.
#[cfg(windows)]
#[path = "../../ffx-launch/src/shell.rs"]
pub mod shell;
