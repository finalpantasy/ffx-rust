//! The mods list of the settings screen (`crate::settings_window`): every
//! mod with its on/off switch and its settings as its
//! `settings.default.toml` describes them (docs/mods.md, "Settings for
//! players to change"). The screen's OK and Apply write them; they take
//! effect at the game's next start.

use std::collections::BTreeMap;

use eframe::egui::{self, Color32, RichText, Vec2};
use ffx_mod_settings::{Group, Kind, Setting, Value};

use crate::mods::{Key, State};

/// The mods of `state` but those in `skip` (the screen shows them in
/// sections of their own), each with its switch and settings.
pub fn mods(ui: &mut egui::Ui, state: &mut State, skip: &[&str]) {
    let shown: Vec<usize> = (0..state.mods.len())
        .filter(|&i| !skip.contains(&state.mods[i].id.as_str()))
        .collect();
    if shown.is_empty() {
        ui.label("No mods are installed. Mods go into the mods folder beside ffx-rust.");
        return;
    }
    // the first mod with settings starts unfolded
    let first = shown
        .iter()
        .copied()
        .find(|&i| !state.mods[i].groups.is_empty());
    for i in shown {
        let m = &state.mods[i];
        ui.add_space(4.0);
        ui.checkbox(
            &mut state.enabled[i],
            RichText::new(&m.name).size(16.0).strong(),
        )
        .on_hover_text(&m.id);
        if !m.description.is_empty() {
            ui.label(RichText::new(&m.description).color(Color32::from_gray(70)));
        }
        if !m.groups.is_empty() {
            let enabled = state.enabled[i];
            egui::CollapsingHeader::new("Settings")
                .id_salt(("mod-settings", &m.id))
                .default_open(Some(i) == first)
                .show(ui, |ui| {
                    ui.add_enabled_ui(enabled, |ui| {
                        groups(ui, &m.id, &m.groups, &mut state.values[i]);
                    });
                });
        }
        ui.add_space(6.0);
        ui.separator();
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
pub fn control(ui: &mut egui::Ui, id: &str, s: &Setting, value: &mut Value) {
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
