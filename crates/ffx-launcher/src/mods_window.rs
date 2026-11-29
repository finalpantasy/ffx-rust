//! The mod settings window (an ffx-rust addition; the original launcher has
//! no mods): opened from the SETTING window's "Mods" section, every mod
//! with its on/off switch and its settings as its `settings.default.toml`
//! describes them (docs/mods.md, "Settings for players to change"). OK and
//! Apply write them; they take effect at the game's next start.

use std::collections::BTreeMap;

use eframe::egui::{self, Color32, Pos2, Rect, RichText, Vec2};
use ffx_mod_settings::{Group, Kind, Setting, Value};

use crate::mods::{Key, State};

/// The window's first size.
const SIZE: Vec2 = Vec2::new(560.0, 640.0);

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
pub struct ModsWindow {
    /// The mods and the player's edits.
    pub state: State,
    icon: std::sync::Arc<egui::IconData>,
}

impl ModsWindow {
    /// The window over `state`.
    #[must_use]
    pub fn new(state: State, icon: std::sync::Arc<egui::IconData>) -> Self {
        Self { state, icon }
    }

    /// Shows the window in its own viewport, centred on `over`.
    pub fn show(&mut self, ctx: &egui::Context, over: Option<Rect>) -> Outcome {
        let mut builder = egui::ViewportBuilder::default()
            .with_title("Mods")
            .with_icon(self.icon.clone())
            .with_inner_size(SIZE)
            .with_min_inner_size(Vec2::new(420.0, 360.0));
        if let Some(r) = over {
            builder = builder.with_position(Pos2::new(
                r.center().x - SIZE.x / 2.0,
                (r.center().y - SIZE.y / 2.0).max(0.0),
            ));
        }
        let mut outcome = Outcome::Open;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("ffx-launcher-mods"),
            builder,
            |ui, _| {
                egui::Panel::bottom("mods-buttons")
                    .frame(
                        egui::Frame::NONE
                            .fill(Color32::from_gray(240))
                            .inner_margin(10.0),
                    )
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Changes take effect when the game starts next.")
                                    .color(Color32::from_gray(90)),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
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
                                },
                            );
                        });
                    });
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(Color32::WHITE).inner_margin(14.0))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink(false)
                            .show(ui, |ui| self.mods(ui));
                    });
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

    fn mods(&mut self, ui: &mut egui::Ui) {
        if self.state.mods.is_empty() {
            ui.label("No mods are installed. Mods go into the mods folder beside ffx-rust.");
            return;
        }
        let s = &mut self.state;
        for i in 0..s.mods.len() {
            let m = &s.mods[i];
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.checkbox(
                    &mut s.enabled[i],
                    RichText::new(&m.name).size(17.0).strong(),
                );
                ui.label(RichText::new(&m.id).color(Color32::from_gray(130)).small());
            });
            if !m.description.is_empty() {
                ui.label(RichText::new(&m.description).color(Color32::from_gray(70)));
            }
            if !m.groups.is_empty() {
                let enabled = s.enabled[i];
                egui::CollapsingHeader::new("Settings")
                    .id_salt(("mod-settings", &m.id))
                    .default_open(i == 0)
                    .show(ui, |ui| {
                        ui.add_enabled_ui(enabled, |ui| {
                            groups(ui, &m.id, &m.groups, &mut s.values[i]);
                        });
                    });
            }
            ui.add_space(6.0);
            ui.separator();
        }
    }
}

/// A mod's groups: the plain ones, then the advanced ones folded.
fn groups(ui: &mut egui::Ui, id: &str, groups: &[Group], values: &mut BTreeMap<Key, Value>) {
    let mut advanced = Vec::new();
    for g in groups {
        let (plain, adv): (Vec<&Setting>, Vec<&Setting>) =
            g.settings.iter().partition(|s| !s.advanced);
        if !plain.is_empty() {
            group(ui, id, &g.label, &plain, values);
        }
        if !adv.is_empty() {
            advanced.push((g.label.as_str(), adv));
        }
    }
    if !advanced.is_empty() {
        egui::CollapsingHeader::new("Advanced")
            .id_salt(("mod-advanced", id))
            .show(ui, |ui| {
                for (label, settings) in &advanced {
                    group(ui, id, label, settings, values);
                }
            });
    }
}

fn group(
    ui: &mut egui::Ui,
    id: &str,
    label: &str,
    settings: &[&Setting],
    values: &mut BTreeMap<Key, Value>,
) {
    ui.add_space(6.0);
    ui.label(
        RichText::new(label)
            .strong()
            .color(Color32::from_rgb(2, 56, 130)),
    );
    egui::Grid::new(("mod-group", id, label))
        .num_columns(2)
        .spacing(Vec2::new(16.0, 6.0))
        .show(ui, |ui| {
            for s in settings {
                let key = (s.table.clone(), s.key.clone());
                let mut name = s.label.clone();
                if s.restart {
                    name.push_str(" (next start)");
                }
                let r = ui.label(&name);
                if !s.help.is_empty() {
                    r.on_hover_text(&s.help);
                }
                let value = values.entry(key).or_insert_with(|| s.default.clone());
                control(ui, id, s, value);
                ui.end_row();
            }
        });
}

/// The control for one setting.
fn control(ui: &mut egui::Ui, id: &str, s: &Setting, value: &mut Value) {
    let r = match (&s.kind, &mut *value) {
        (Kind::Bool, Value::Bool(b)) => ui.checkbox(b, ""),
        (Kind::Choice(choices), Value::Str(cur)) => {
            let shown = choices
                .iter()
                .find(|(v, _)| v == cur)
                .map_or_else(|| cur.clone(), |(_, l)| l.clone());
            egui::ComboBox::from_id_salt(("mod-choice", id, &s.table, &s.key))
                .width(230.0)
                .selected_text(shown)
                .show_ui(ui, |ui| {
                    for (v, l) in choices {
                        ui.selectable_value(cur, v.clone(), l);
                    }
                })
                .response
        }
        (
            Kind::Number {
                range,
                step,
                integer,
            },
            v,
        ) => number(ui, *range, *step, *integer, v),
        (_, Value::Str(text)) => ui.add(egui::TextEdit::singleline(text).desired_width(230.0)),
        (_, other) => ui.label(other.to_toml()),
    };
    if !s.help.is_empty() {
        r.on_hover_text(&s.help);
    }
}

/// A number: a slider over its range, else a field you drag or type in.
#[allow(clippy::cast_possible_truncation)] // settings' whole numbers are small
fn number(
    ui: &mut egui::Ui,
    range: Option<(f64, f64)>,
    step: Option<f64>,
    integer: bool,
    v: &mut Value,
) -> egui::Response {
    let mut x = v.as_f64().unwrap_or(0.0);
    let whole = integer || step.is_some_and(|s| s >= 1.0 && s.fract() == 0.0);
    let r = if let Some((lo, hi)) = range {
        let mut slider = egui::Slider::new(&mut x, lo..=hi).clamping(egui::SliderClamping::Always);
        if hi / lo.max(1e-6) >= 100.0 {
            slider = slider.logarithmic(true);
        }
        if let Some(st) = step {
            slider = slider.step_by(st);
        }
        if whole {
            slider = slider.fixed_decimals(0);
        }
        ui.spacing_mut().slider_width = 180.0;
        ui.add(slider)
    } else {
        let mut d = egui::DragValue::new(&mut x).speed(if whole { 1.0 } else { 0.05 });
        if whole {
            d = d.fixed_decimals(0);
        }
        ui.add(d)
    };
    if r.changed() {
        *v = if integer {
            Value::Int(x.round() as i64)
        } else {
            Value::Float(if whole { x.round() } else { x })
        };
    }
    r
}
