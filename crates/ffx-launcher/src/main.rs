//! `ffx-rust-launcher`: choose the language and the settings, then play
//! (docs/player.md; docs/formats/launcher.md).
#![cfg_attr(windows, windows_subsystem = "windows")]

use eframe::egui;
use std::process::ExitCode;

fn main() -> ExitCode {
    // the original's window icons, from the player's launcher (icon.rs)
    let icons = ffx_launcher::icon::Icons::load(ffx_launcher::system::find_game().as_deref());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("FINAL FANTASY X/X-2 Launcher")
            .with_icon(ffx_launcher::app::icon_data(&icons.menu))
            .with_app_id("ffx-rust-launcher")
            .with_inner_size([1280.0, 720.0])
            // fixed once the menu's size is known (`Launcher::ui`)
            .with_resizable(true)
            .with_maximize_button(false),
        centered: true,
        wgpu_options: wgpu_options(),
        ..Default::default()
    };
    match eframe::run_native(
        "ffx-rust-launcher",
        options,
        Box::new(move |cc| Ok(Box::new(ffx_launcher::app::Launcher::new(cc, &icons)))),
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ffx-rust-launcher: {e}");
            // a start from Explorer has nowhere to print: without the box
            // the launcher just does nothing
            #[cfg(windows)]
            ffx_launcher::shell::message_box(
                "FINAL FANTASY X/X-2 Launcher",
                &format!(
                    "The launcher could not open its window:\n\n{e}\n\nUpdating the graphics \
                     driver may help. The game starts without the launcher too: double-click \
                     ffx-rust.exe."
                ),
                false,
            );
            ExitCode::FAILURE
        }
    }
}

/// egui's wgpu set-up, on Windows on Direct3D 12. wgpu's first choice there
/// is Vulkan, and with Vulkan the SETTING window (a second window) showed
/// whole black frames now and then, most visibly while its lists open
/// (2026-11-29: 12 to 20 in 600 captured frames; 0 in 1800 on Direct3D 12).
/// `WGPU_BACKEND` still picks another.
fn wgpu_options() -> eframe::egui_wgpu::WgpuConfiguration {
    #[allow(unused_mut)] // changed on Windows only
    let mut options = eframe::egui_wgpu::WgpuConfiguration::default();
    #[cfg(windows)]
    if std::env::var_os("WGPU_BACKEND").is_none()
        && let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut options.wgpu_setup
    {
        // OpenGL only if Direct3D 12 has no adapter (wgpu tries it after)
        setup.instance_descriptor.backends = wgpu::Backends::DX12 | wgpu::Backends::GL;
    }
    options
}
