//! The ffx-rust settings screen (an ffx-rust addition; the original
//! launcher has none): everything a player would otherwise edit in
//! `GameSetting.ini` or a mod's `settings.toml`, on one page, opened from
//! the SETTING window.
//!
//! - Graphics: the graphics API (`GraphicsBackend=`), the resolution and
//!   the window mode (`Resolution=`, `ScreenMode=`), the frame rate (the
//!   FPS unlock mod's `frames.target` and `frames.fixed_fps`).
//! - Sound: the voice language (`VoiceLanguage=`), the volume and mute.
//! - Game fixes: one switch per fix, from the `ffx-rust.fixes` mod's
//!   `settings.default.toml` (its name, description and default).
//! - Mods: each mod's switch and its own settings.
//!
//! OK and Apply write them where the game reads them; they take effect at
//! the game's next start. The window works on copies: Cancel drops them.

use eframe::egui::{self, Color32, Pos2, Rect, RichText, Vec2};
use ffx_mod_settings::{Kind, Setting, Value};

use crate::mods::State;
use crate::settings::{Dialog, VOICE_LANGUAGES, backends};

/// The mod whose settings are the game fixes.
pub const FIXES_MOD: &str = "ffx-rust.fixes";
/// The mod whose settings are the frame rate.
pub const FPS_MOD: &str = "yuta.fps-unlock";

/// The window's first size.
const SIZE: Vec2 = Vec2::new(600.0, 720.0);
/// The headings' colour (the SETTING window's).
const HEADING: Color32 = Color32::from_rgb(2, 56, 130);

/// What the player did this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Still open.
    Open,
    /// OK: save and close.
    Ok,
    /// Apply: save, stay open.
    Apply,
    /// Cancel or the close button.
    Cancel,
}

/// The open window.
pub struct SettingsWindow {
    /// The SETTING window's choices, as edited here.
    pub dialog: Dialog,
    /// The mods and the player's edits.
    pub state: State,
    icon: std::sync::Arc<egui::IconData>,
}

impl SettingsWindow {
    /// The window over copies of the SETTING window's choices and the mods.
    #[must_use]
    pub fn new(dialog: Dialog, state: State, icon: std::sync::Arc<egui::IconData>) -> Self {
        Self {
            dialog,
            state,
            icon,
        }
    }

    /// Shows the window in its own viewport, centred on `over`.
    pub fn show(&mut self, ctx: &egui::Context, over: Option<Rect>) -> Outcome {
        let mut builder = egui::ViewportBuilder::default()
            .with_title("ffx-rust settings")
            .with_icon(self.icon.clone())
            .with_inner_size(SIZE)
            .with_min_inner_size(Vec2::new(460.0, 400.0));
        if let Some(r) = over {
            builder = builder.with_position(Pos2::new(
                r.center().x - SIZE.x / 2.0,
                (r.center().y - SIZE.y / 2.0).max(0.0),
            ));
        }
        let mut outcome = Outcome::Open;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("ffx-launcher-ffx-settings"),
            builder,
            |ui, _| {
                outcome = self.ui(ui);
                let (close, esc) = ui.ctx().input(|i| {
                    (
                        i.viewport().close_requested(),
                        i.key_pressed(egui::Key::Escape),
                    )
                });
                if close || esc {
                    outcome = Outcome::Cancel;
                }
            },
        );
        outcome
    }

    /// The page: the buttons below, the sections in a scroll area.
    fn ui(&mut self, ui: &mut egui::Ui) -> Outcome {
        let mut outcome = Outcome::Open;
        egui::Panel::bottom("ffx-settings-buttons")
            .frame(
                egui::Frame::NONE
                    .fill(Color32::from_gray(240))
                    .inner_margin(10.0),
            )
            .show(ui, |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let size = Vec2::new(90.0, 26.0);
                    if ui.add_sized(size, egui::Button::new("Apply")).clicked() {
                        outcome = Outcome::Apply;
                    }
                    if ui.add_sized(size, egui::Button::new("Cancel")).clicked() {
                        outcome = Outcome::Cancel;
                    }
                    if ui.add_sized(size, egui::Button::new("OK")).clicked() {
                        outcome = Outcome::Ok;
                    }
                });
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(Color32::WHITE).inner_margin(14.0))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink(false)
                    .show(ui, |ui| self.sections(ui));
            });
        outcome
    }

    fn sections(&mut self, ui: &mut egui::Ui) {
        ui.label(
            RichText::new("Changes take effect when the game starts next.")
                .color(Color32::from_gray(90)),
        );
        self.graphics(ui);
        self.sound(ui);
        self.fixes(ui);
        heading(ui, "Mods");
        crate::mods_window::mods(ui, &mut self.state, &[FIXES_MOD]);
    }

    fn graphics(&mut self, ui: &mut egui::Ui) {
        heading(ui, "Graphics");
        let d = &mut self.dialog;
        egui::Grid::new("ffx-graphics")
            .num_columns(2)
            .spacing(Vec2::new(16.0, 8.0))
            .show(ui, |ui| {
                ui.label("Graphics API").on_hover_text(
                    "Automatic draws with Direct3D 11 on Windows, as the original game does. \
                     Direct3D 12 and Vulkan draw the same picture with another API; \
                     use one if Automatic shows a black window or tears.",
                );
                let apis = backends();
                combo(
                    ui,
                    "ffx-api",
                    &mut d.backend,
                    &apis.iter().map(|a| a.1.to_owned()).collect::<Vec<_>>(),
                );
                ui.end_row();

                ui.label("Resolution");
                if let Some(sel) = &mut d.resolution {
                    combo(ui, "ffx-resolution", sel, &d.resolutions);
                } else {
                    combo(
                        ui,
                        "ffx-resolution",
                        &mut 0,
                        std::slice::from_ref(&d.resolution_fallback),
                    );
                }
                ui.end_row();

                ui.label("Window mode");
                let modes: Vec<String> = d.screen_modes.iter().map(|m| m.text.clone()).collect();
                combo(ui, "ffx-window-mode", &mut d.screen_mode, &modes);
                ui.end_row();
            });
        self.frame_rate(ui);
    }

    /// The FPS unlock mod's target and, for "fixed", its rate.
    fn frame_rate(&mut self, ui: &mut egui::Ui) {
        let Some((i, target)) = self
            .state
            .setting(FPS_MOD, "frames", "target")
            .map(|(i, s)| (i, s.clone()))
        else {
            ui.add_space(4.0);
            ui.label(
                RichText::new("Frame rate: the FPS unlock mod is not installed, so the game keeps its own 30 frames a second.")
                    .color(Color32::from_gray(90)),
            );
            return;
        };
        let fixed = self
            .state
            .setting(FPS_MOD, "frames", "fixed_fps")
            .map(|(_, s)| s.clone());
        let on = self.state.enabled[i];
        ui.add_space(4.0);
        if !on {
            ui.label(
                RichText::new("The FPS unlock mod is off (see Mods below), so the game keeps its own 30 frames a second.")
                    .color(Color32::from_gray(90)),
            );
        }
        ui.add_enabled_ui(on, |ui| {
            egui::Grid::new("ffx-frame-rate")
                .num_columns(2)
                .spacing(Vec2::new(16.0, 8.0))
                .show(ui, |ui| {
                    ui.label("Frame rate");
                    let key = ("frames".to_owned(), "target".to_owned());
                    let value = self.state.values[i]
                        .entry(key)
                        .or_insert_with(|| target.default.clone());
                    crate::mods_window::control(ui, FPS_MOD, &target, value);
                    ui.end_row();
                    let is_fixed = matches!(
                        self.state.values[i].get(&("frames".to_owned(), "target".to_owned())),
                        Some(Value::Str(t)) if t == "fixed"
                    );
                    if let (true, Some(f)) = (is_fixed, fixed) {
                        ui.label("Fixed frame rate");
                        let key = ("frames".to_owned(), "fixed_fps".to_owned());
                        let value = self.state.values[i]
                            .entry(key)
                            .or_insert_with(|| f.default.clone());
                        crate::mods_window::control(ui, FPS_MOD, &f, value);
                        ui.end_row();
                    }
                });
        });
    }

    fn sound(&mut self, ui: &mut egui::Ui) {
        heading(ui, "Sound");
        let d = &mut self.dialog;
        egui::Grid::new("ffx-sound")
            .num_columns(2)
            .spacing(Vec2::new(16.0, 8.0))
            .show(ui, |ui| {
                ui.label("Voice language").on_hover_text(
                    "The language of the voices, sound effects and movies. \
                     Same as text plays those of the text language, as the original game; \
                     Japanese plays the Japanese ones with any text language.",
                );
                combo(
                    ui,
                    "ffx-voice",
                    &mut d.voice,
                    &VOICE_LANGUAGES.map(|l| l.1.to_owned()),
                );
                ui.end_row();
                ui.label("Volume");
                ui.add_enabled(
                    !d.mute,
                    egui::Slider::new(&mut d.volume, 0..=100).suffix("%"),
                );
                ui.end_row();
                ui.label("Mute");
                ui.checkbox(&mut d.mute, "");
                ui.end_row();
            });
    }

    fn fixes(&mut self, ui: &mut egui::Ui) {
        heading(ui, "Game fixes");
        let Some(i) = self.state.index(FIXES_MOD) else {
            ui.label(
                RichText::new(
                    "The game fixes are not installed. Every fix then runs as built in: on.",
                )
                .color(Color32::from_gray(90)),
            );
            return;
        };
        ui.label(
            RichText::new(
                "Each fix corrects a defect of the original game. All are on by default; \
                 turn one off if it changes something you want as it was.",
            )
            .color(Color32::from_gray(70)),
        );
        ui.checkbox(
            &mut self.state.enabled[i],
            RichText::new("Use the game fixes").strong(),
        )
        .on_hover_text("Off runs the game as the original, with none of the fixes.");
        let on = self.state.enabled[i];
        let settings: Vec<Setting> = fix_settings(&self.state, i).cloned().collect();
        ui.add_enabled_ui(on, |ui| {
            for s in &settings {
                let key = (s.table.clone(), s.key.clone());
                let value = self.state.values[i]
                    .entry(key)
                    .or_insert_with(|| s.default.clone());
                fix_row(ui, s, value);
            }
            if ui.button("Restore the defaults").clicked() {
                for s in &settings {
                    self.state.values[i]
                        .insert((s.table.clone(), s.key.clone()), s.default.clone());
                }
            }
        });
    }
}

/// The settings of the fixes mod `i`: the booleans of its `fixes` table.
pub fn fix_settings(state: &State, i: usize) -> impl Iterator<Item = &Setting> {
    state.mods[i]
        .groups
        .iter()
        .flat_map(|g| &g.settings)
        .filter(|s| matches!(s.kind, Kind::Bool))
}

/// One fix: its switch and name with ON or OFF, its description under.
fn fix_row(ui: &mut egui::Ui, s: &Setting, value: &mut Value) {
    ui.add_space(4.0);
    if let Value::Bool(b) = value {
        ui.horizontal(|ui| {
            ui.checkbox(b, RichText::new(&s.label).strong());
            let (text, color) = if *b {
                ("ON", Color32::from_rgb(0, 120, 40))
            } else {
                ("OFF", Color32::from_rgb(170, 30, 30))
            };
            ui.label(RichText::new(text).strong().color(color));
            if s.default != Value::Bool(*b) {
                ui.label(
                    RichText::new(format!(
                        "(default {})",
                        if s.default == Value::Bool(true) {
                            "on"
                        } else {
                            "off"
                        }
                    ))
                    .color(Color32::from_gray(110)),
                );
            }
        });
    }
    if !s.help.is_empty() {
        ui.label(RichText::new(&s.help).color(Color32::from_gray(70)));
    }
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.add_space(14.0);
    ui.label(RichText::new(text).size(20.0).color(HEADING));
    ui.add_space(2.0);
}

/// A drop-down list.
fn combo(ui: &mut egui::Ui, id: &str, selected: &mut usize, items: &[String]) {
    let shown = items.get(*selected).cloned().unwrap_or_default();
    egui::ComboBox::from_id_salt(id)
        .width(230.0)
        .selected_text(shown)
        .show_ui(ui, |ui| {
            for (i, item) in items.iter().enumerate() {
                ui.selectable_value(selected, i, item);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws the window once headless and returns every text it painted.
    fn painted_text(window: &mut SettingsWindow) -> String {
        let ctx = egui::Context::default();
        let raw = || egui::RawInput {
            // tall: the scroll area paints only what is in view
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(SIZE.x, 5000.0))),
            ..Default::default()
        };
        let mut frame = || {
            ctx.run_ui(raw(), |ui| {
                window.ui(ui);
            })
        };
        frame().textures_delta.clear();
        let mut full = frame();
        full.textures_delta.clear();
        let mut text = String::new();
        for clipped in full.shapes {
            collect(&clipped.shape, &mut text);
        }
        text
    }

    fn collect(shape: &egui::Shape, out: &mut String) {
        match shape {
            egui::Shape::Text(t) => {
                out.push_str(t.galley.text());
                out.push('\n');
            }
            egui::Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
            _ => {}
        }
    }

    /// The repository's own mods, as a package holds them.
    fn repo_mods() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../mods")
    }

    #[test]
    fn the_screen_lists_every_section_and_every_fix() {
        let state = State::load(&[repo_mods()], None);
        let fixes: Vec<String> = fix_settings(&state, state.index(FIXES_MOD).unwrap())
            .map(|s| s.label.clone())
            .collect();
        assert!(fixes.len() >= 8, "{fixes:?}");
        let dialog = Dialog::new(None, &|_| None, &["1280x720".to_owned()]);
        let mut w = SettingsWindow::new(dialog, state, std::sync::Arc::default());
        let text = painted_text(&mut w);
        for part in [
            "Graphics API",
            "Resolution",
            "Window mode",
            "Frame rate",
            "Voice language",
            "Game fixes",
            "Mods",
        ] {
            assert!(text.contains(part), "{part} missing from:\n{text}");
        }
        for f in &fixes {
            assert!(text.contains(f), "fix {f} missing from:\n{text}");
        }
        assert!(text.contains("ON"), "no ON in:\n{text}");
    }
}
