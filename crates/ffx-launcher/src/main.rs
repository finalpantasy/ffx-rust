//! `ffx-rust-launcher`: choose the language and the settings, then play
//! (docs/player.md; docs/formats/launcher.md).
#![cfg_attr(windows, windows_subsystem = "windows")]

use eframe::egui;
use std::process::ExitCode;

fn main() -> ExitCode {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("FINAL FANTASY X/X-2 Launcher")
            .with_app_id("ffx-rust-launcher")
            .with_inner_size([1280.0, 720.0])
            // fixed once the menu's size is known (`Launcher::ui`)
            .with_resizable(true)
            .with_maximize_button(false),
        centered: true,
        ..Default::default()
    };
    match eframe::run_native(
        "ffx-rust-launcher",
        options,
        Box::new(|cc| Ok(Box::new(ffx_launcher::app::Launcher::new(cc)))),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ffx-rust-launcher: {e}");
            ExitCode::FAILURE
        }
    }
}
