//! The SETTING dialog (`ConfigWindow` holding `ConfigForm`): its own
//! window, 425 × 480, centred on the menu, with the original's controls
//! where the original puts them (`ConfigForm.InitializeComponent`) and
//! their texts from `SettingsLoc.xml`. ffx-rust adds an "ffx-rust" section
//! under them (the mods that run, and a button for the settings screen,
//! `crate::settings_window`), so the window is 60 px taller.

use crate::app::{Assets, SANS};
use crate::ini::Settings;
use crate::menu::{self, Texts};
use crate::settings::{Dialog, LANGUAGES, VOICE_LANGUAGES};
use eframe::egui::{self, Color32, FontFamily, FontId, Pos2, Rect, Vec2};

/// The dialog's size: `ConfigForm`'s 425 × 480, 60 for the mods and 30 for
/// the voice language.
pub const SIZE: Vec2 = Vec2::new(425.0, 570.0);
/// How far everything from the "Audio" heading down moved for the voice
/// language's row under the text language.
const VOICE_H: f32 = 30.0;
/// The first y the voice language's row pushes down (the "Audio" heading).
const AUDIO_Y: f32 = 100.0;
/// How far the line and the buttons moved down for the mods.
const MODS_H: f32 = 60.0;
/// The headings' colour (`label1`, `label4`, `label6`).
const HEADING: Color32 = Color32::from_rgb(2, 56, 130);

/// What the player did this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Open,
    /// OK: save and close (`button1_Click`).
    Ok,
    /// Apply: save, stay open (`button3_Click`).
    Apply,
    /// Cancel, Esc or the window's close button (`button2_Click`).
    Cancel,
    /// The "More settings" button (ffx-rust's).
    Mods,
}

/// The dialog's result for a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Out {
    pub outcome: Outcome,
    /// the master volume to hear now (`OnVolumeChanged` from the track bar
    /// and the speaker), when it changed
    pub volume: Option<u8>,
}

/// The open dialog.
pub struct DialogWindow {
    pub dialog: Dialog,
    /// The mods that run, for the "ffx-rust" section.
    pub mods_summary: String,
    texts: Texts,
    icon: std::sync::Arc<egui::IconData>,
}

impl DialogWindow {
    /// `ConfigForm_Load`: the choices named in the player's language, the
    /// display's resolutions, the file's values.
    #[must_use]
    pub fn new(
        file: Option<&Settings>,
        texts: &Texts,
        display: &[String],
        icon: std::sync::Arc<egui::IconData>,
    ) -> Self {
        let names = |k: &str| texts.key(k).map(str::to_owned);
        Self {
            dialog: Dialog::new(file, &names, display),
            mods_summary: String::new(),
            texts: texts.clone(),
            icon,
        }
    }

    fn text<'a>(&'a self, control: &str, default: &'a str) -> &'a str {
        self.texts.control(control).unwrap_or(default)
    }

    /// Shows the dialog in its own window (inside the menu where the
    /// system has no second window).
    pub fn show(&mut self, ctx: &egui::Context, assets: &mut Assets, main: Option<Rect>) -> Out {
        let title = self
            .texts
            .config_title
            .clone()
            .unwrap_or_else(|| "SETTING".to_owned());
        let screen_h = ctx
            .input(|i| i.viewport().monitor_size)
            .map_or(1080.0, |s| s.y);
        let size = Vec2::new(SIZE.x, SIZE.y.min(screen_h));
        let mut builder = egui::ViewportBuilder::default()
            .with_title(title)
            .with_icon(self.icon.clone())
            .with_inner_size(size)
            .with_resizable(false)
            .with_maximize_button(false)
            .with_minimize_button(false);
        if let Some(m) = main {
            // ConfigWindow_Load: centred on the menu
            builder = builder.with_position(Pos2::new(
                m.center().x - size.x / 2.0,
                (m.center().y - size.y / 2.0).max(0.0),
            ));
        }
        let mut out = Out {
            outcome: Outcome::Open,
            volume: None,
        };
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("ffx-launcher-setting"),
            builder,
            |ui, _class| {
                let frame = egui::Frame::NONE.fill(Color32::WHITE);
                egui::CentralPanel::default().frame(frame).show(ui, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        let (rect, _) = ui.allocate_exact_size(SIZE, egui::Sense::hover());
                        self.controls(ui, rect.min, assets, &mut out);
                    });
                });
                let (close, enter, esc) = ui.ctx().input(|i| {
                    (
                        i.viewport().close_requested(),
                        i.key_pressed(egui::Key::Enter),
                        i.key_pressed(egui::Key::Escape),
                    )
                });
                if close || esc {
                    out.outcome = Outcome::Cancel;
                } else if enter && out.outcome == Outcome::Open {
                    out.outcome = Outcome::Ok;
                }
            },
        );
        out
    }

    #[allow(clippy::too_many_lines)] // one control after the other, as InitializeComponent
    fn controls(&mut self, ui: &mut egui::Ui, o: Pos2, assets: &mut Assets, out: &mut Out) {
        // the original's y; from the Audio heading down, ffx-rust's row has
        // pushed it down
        let low = |y: f32| if y >= AUDIO_Y { y + VOICE_H } else { y };
        let at = |x: f32, y: f32, w: f32, h: f32| {
            seen(Rect::from_min_size(
                o + Vec2::new(x, low(y)),
                Vec2::new(w, h),
            ))
        };
        let sans = |px: f32| FontId::new(px, FontFamily::Name(SANS.into()));
        let painter = ui.painter().clone();
        let label = |x: f32, y: f32, text: &str, px: f32, color: Color32| {
            seen(painter.text(
                o + Vec2::new(x, low(y)),
                egui::Align2::LEFT_TOP,
                text,
                sans(px),
                color,
            ));
        };
        // 15.75 pt and 9.75 pt Microsoft Sans Serif at 96 dpi
        let (big, small) = (21.0, 13.0);
        label(20.0, 12.0, self.text("label1", "Language"), big, HEADING);
        label(
            22.0,
            52.0,
            self.text("label2", "Text"),
            small,
            Color32::BLACK,
        );
        label(20.0, 104.0, self.text("label4", "Audio"), big, HEADING);
        label(
            23.0,
            148.0,
            self.text("label5", "Master volume"),
            small,
            Color32::BLACK,
        );
        label(20.0, 238.0, self.text("label6", "Video"), big, HEADING);
        label(
            22.0,
            277.0,
            self.text("label7", "Resolution"),
            small,
            Color32::BLACK,
        );
        label(
            21.0,
            314.0,
            self.text("label8", "Screen mode"),
            small,
            Color32::BLACK,
        );
        label(
            22.0,
            353.0,
            self.text("label9", "Video Quality Setting"),
            small,
            Color32::BLACK,
        );

        ui.style_mut().override_font_id = Some(sans(small));
        let d = &mut self.dialog;
        combo(
            ui,
            at(195.0, 50.0, 199.0, 24.0),
            "language",
            &mut d.language,
            &LANGUAGES.map(|l| l.1.to_owned()),
        );
        // ffx-rust's row: the voices, sound effects and movies' language
        label(22.0, 78.0, "Voice", small, Color32::BLACK);
        combo(
            ui,
            at(195.0, 76.0, 199.0, 24.0),
            "voice-language",
            &mut d.voice,
            &VOICE_LANGUAGES.map(|l| l.1.to_owned()),
        );
        if let Some(sel) = &mut d.resolution {
            combo(
                ui,
                at(235.0, 275.0, 160.0, 24.0),
                "resolution",
                sel,
                &d.resolutions,
            );
        } else {
            combo(
                ui,
                at(235.0, 275.0, 160.0, 24.0),
                "resolution",
                &mut 0,
                std::slice::from_ref(&d.resolution_fallback),
            );
        }
        let modes: Vec<String> = d.screen_modes.iter().map(|m| m.text.clone()).collect();
        combo(
            ui,
            at(235.0, 311.0, 160.0, 24.0),
            "screen-mode",
            &mut d.screen_mode,
            &modes,
        );
        let qualities: Vec<String> = d.qualities.iter().map(|q| q.text.clone()).collect();
        combo(
            ui,
            at(235.0, 350.0, 160.0, 24.0),
            "quality",
            &mut d.quality,
            &qualities,
        );

        // the speaker: mute on a click (pictureBox2_Click)
        let speaker = format!(
            "{}{}",
            menu::MENU,
            if d.mute {
                "speaker_off.png"
            } else {
                "speaker_on.png"
            }
        );
        let sp = at(21.0, 192.0, 32.0, 32.0);
        let resp = ui.allocate_rect(sp, egui::Sense::click());
        match assets.texture(ui.ctx(), &speaker) {
            Some(t) => {
                painter.image(
                    t.id(),
                    sp,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            None => {
                painter.text(
                    sp.center(),
                    egui::Align2::CENTER_CENTER,
                    if d.mute { "🔇" } else { "🔊" },
                    sans(20.0),
                    Color32::BLACK,
                );
            }
        }
        if resp.clicked() {
            d.mute = !d.mute;
            out.volume = Some(if d.mute { 0 } else { d.volume });
        }
        label(65.0, 198.0, "-", 16.0, Color32::BLACK);
        label(231.0, 198.0, "+", 16.0, Color32::BLACK);
        // the track bar: 0..100, ticks every 10 on both sides
        let track = at(83.0, 186.0, 147.0, 45.0);
        for i in 0..=10u8 {
            let x = track.min.x + 13.0 + (track.width() - 26.0) * f32::from(i) / 10.0;
            painter.line_segment(
                [
                    Pos2::new(x, track.min.y + 6.0),
                    Pos2::new(x, track.min.y + 10.0),
                ],
                (1.0, Color32::GRAY),
            );
            painter.line_segment(
                [
                    Pos2::new(x, track.max.y - 14.0),
                    Pos2::new(x, track.max.y - 10.0),
                ],
                (1.0, Color32::GRAY),
            );
        }
        let mut v = d.volume;
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(track.shrink2(Vec2::new(4.0, 12.0))),
            |ui| {
                ui.spacing_mut().slider_width = track.width() - 8.0;
                ui.add(egui::Slider::new(&mut v, 0..=100).show_value(false));
            },
        );
        if v != d.volume {
            d.volume = v;
            out.volume = Some(if d.mute { 0 } else { v });
        }
        // the value (label12: a sunken box, centred)
        let value = at(255.0, 191.0, 46.0, 35.0);
        sunken(&painter, value);
        painter.text(
            value.center(),
            egui::Align2::CENTER_CENTER,
            d.volume.to_string(),
            sans(small),
            Color32::BLACK,
        );
        // the mods (ffx-rust's): which run, and the button for their settings
        label(20.0, 396.0, "ffx-rust", big, HEADING);
        let summary = egui::RichText::new(&self.mods_summary)
            .font(sans(small))
            .color(Color32::BLACK);
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(at(22.0, 430.0, 245.0, 22.0))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| ui.add(egui::Label::new(summary).truncate()),
        );
        if ui
            .put(
                at(275.0, 427.0, 120.0, 26.0),
                egui::Button::new("More settings…"),
            )
            .clicked()
        {
            out.outcome = Outcome::Mods;
        }
        // the line above the buttons (panel1: 4 px, sunken)
        let line = at(0.0, 400.0 + MODS_H, 425.0, 4.0);
        painter.rect_filled(
            Rect::from_min_size(line.min, Vec2::new(line.width(), 2.0)),
            0.0,
            Color32::from_gray(160),
        );
        painter.rect_filled(
            Rect::from_min_size(line.min + Vec2::new(0.0, 2.0), Vec2::new(line.width(), 2.0)),
            0.0,
            Color32::from_gray(250),
        );

        ui.style_mut().override_font_id = Some(sans(13.33));
        let button = |ui: &mut egui::Ui, x: f32, text: &str| {
            ui.put(at(x, 425.0 + MODS_H, 100.0, 28.0), egui::Button::new(text))
                .clicked()
        };
        let (ok, cancel, apply) = (
            self.text("button1", "OK").to_owned(),
            self.text("button2", "Cancel").to_owned(),
            self.text("button3", "Apply").to_owned(),
        );
        if button(ui, 40.0, &ok) {
            out.outcome = Outcome::Ok;
        }
        if button(ui, 160.0, &cancel) {
            out.outcome = Outcome::Cancel;
        }
        if button(ui, 280.0, &apply) {
            out.outcome = Outcome::Apply;
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The rectangle of every control and label `controls` placed (tests).
    static SEEN: std::cell::RefCell<Vec<Rect>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A control's or label's rectangle, kept for the layout test.
#[allow(clippy::missing_const_for_fn)]
#[inline]
fn seen(r: Rect) -> Rect {
    #[cfg(test)]
    SEEN.with(|s| s.borrow_mut().push(r));
    r
}

/// A drop-down list (`ComboBoxStyle.DropDownList`).
fn combo(ui: &mut egui::Ui, r: Rect, id: &str, selected: &mut usize, items: &[String]) {
    ui.scope_builder(egui::UiBuilder::new().max_rect(r), |ui| {
        let shown = items.get(*selected).cloned().unwrap_or_default();
        egui::ComboBox::from_id_salt(id)
            .width(r.width())
            .selected_text(shown)
            .show_ui(ui, |ui| {
                for (i, item) in items.iter().enumerate() {
                    ui.selectable_value(selected, i, item);
                }
            });
    });
}

/// A sunken (3D) border.
fn sunken(p: &egui::Painter, r: Rect) {
    let (dark, light) = (Color32::from_gray(160), Color32::from_gray(250));
    p.line_segment([r.left_top(), r.right_top()], (1.0, dark));
    p.line_segment([r.left_top(), r.left_bottom()], (1.0, dark));
    p.line_segment([r.left_bottom(), r.right_bottom()], (1.0, light));
    p.line_segment([r.right_top(), r.right_bottom()], (1.0, light));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws the dialog once with no archive (headless: egui's own run, no
    /// window) and returns the rectangle of every control and label and the
    /// bounds of everything the frame painted.
    fn render() -> (Vec<Rect>, Rect) {
        let ctx = egui::Context::default();
        let mut defs = egui::FontDefinitions::default();
        let base = defs.families[&FontFamily::Proportional].clone();
        defs.families.insert(FontFamily::Name(SANS.into()), base);
        ctx.set_fonts(defs);
        let mut window = DialogWindow::new(
            None,
            &Texts::default(),
            &["1280x720".to_owned(), "1920x1080".to_owned()],
            std::sync::Arc::default(),
        );
        window.mods_summary = "yuta.fps-unlock, ffx-rust.example".to_owned();
        let mut assets = Assets::empty();
        let raw = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SIZE)),
            ..Default::default()
        };
        let mut out = Out {
            outcome: Outcome::Open,
            volume: None,
        };
        let mut frame = |ctx: &egui::Context| {
            SEEN.with(|s| s.borrow_mut().clear());
            ctx.run_ui(raw(), |ui| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |ui| {
                        window.controls(ui, Pos2::ZERO, &mut assets, &mut out);
                    });
            })
        };
        // the first pass lays the fonts out; the second is the one measured
        frame(&ctx).textures_delta.clear();
        let mut full = frame(&ctx);
        full.textures_delta.clear();
        let rects = SEEN.with(|s| s.borrow().clone());
        let mut painted = Rect::NOTHING;
        for clipped in ctx.tessellate(full.shapes, full.pixels_per_point) {
            if let egui::epaint::Primitive::Mesh(m) = clipped.primitive {
                for v in &m.vertices {
                    painted.extend_with(v.pos);
                }
            }
        }
        (rects, painted)
    }

    #[test]
    fn every_control_fits_inside_the_window() {
        let (rects, painted) = render();
        let window = Rect::from_min_size(Pos2::ZERO, SIZE);
        // labels are measured text: a pixel of slack for the glyph edges
        let slack = window.expand(1.0);
        assert!(rects.len() > 20, "only {} controls placed", rects.len());
        for r in &rects {
            assert!(slack.contains_rect(*r), "{r:?} is outside {window:?}");
        }
        assert!(
            slack.contains_rect(painted),
            "the frame painted {painted:?}, outside {window:?}"
        );
        // the buttons are the last row: the window ends just under them
        let bottom = rects.iter().map(|r| r.max.y).fold(0.0, f32::max);
        assert!(
            bottom <= SIZE.y && bottom > SIZE.y - 40.0,
            "bottom {bottom}"
        );
    }

    #[test]
    fn the_voice_row_sits_between_the_text_row_and_the_audio_heading() {
        let (rects, _) = render();
        let voice = rects
            .iter()
            .find(|r| (r.min.y - 76.0).abs() < 0.5 && (r.width() - 199.0).abs() < 0.5)
            .expect("the voice combo box");
        let text = rects
            .iter()
            .find(|r| (r.min.y - 50.0).abs() < 0.5 && (r.width() - 199.0).abs() < 0.5)
            .expect("the text combo box");
        assert!(voice.min.y >= text.max.y, "{voice:?} under {text:?}");
        // the next thing under it is the Audio heading, moved down by the row
        let audio = rects
            .iter()
            .filter(|r| r.min.y > voice.max.y && r.min.x < 30.0)
            .map(|r| r.min.y)
            .fold(f32::MAX, f32::min);
        assert!(
            voice.max.y <= audio,
            "{voice:?} over the heading at {audio}"
        );
        assert!(
            (audio - (104.0 + VOICE_H)).abs() < 1.0,
            "heading at {audio}"
        );
    }
}
