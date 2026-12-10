//! Small cvar-bound egui controls shared by the Options pages.

use super::*;

/// Slider bound to an `f32` cvar with a fixed step (writes only when dragged).
pub(super) fn cvar_slider_step(
    ui: &mut egui::Ui,
    reg: &mut CvarRegistry,
    name: &str,
    range: std::ops::RangeInclusive<f32>,
    step: f64,
) {
    let mut v = reg
        .get_f32(name)
        .filter(|v| v.is_finite())
        .unwrap_or(*range.start())
        .clamp(*range.start(), *range.end());
    if ui
        .add(
            egui::Slider::new(&mut v, range)
                .step_by(step)
                .fixed_decimals(2),
        )
        .changed()
    {
        let _ = reg.set(name, &format!("{v:.2}"));
    }
}

pub(super) fn cvar_checkbox(ui: &mut egui::Ui, reg: &mut CvarRegistry, name: &str, label: &str) {
    let mut on = reg.get_i32(name).unwrap_or(0) != 0;
    if ui.checkbox(&mut on, label).changed() {
        let _ = reg.set_i32(name, i32::from(on));
    }
}

pub(super) fn cvar_slider_i32(
    ui: &mut egui::Ui,
    reg: &mut CvarRegistry,
    name: &str,
    range: std::ops::RangeInclusive<i32>,
) {
    let mut v = reg.get_i32(name).unwrap_or(*range.start());
    if ui.add(egui::Slider::new(&mut v, range)).changed() {
        let _ = reg.set_i32(name, v);
    }
}

pub(super) fn cvar_slider_f32(
    ui: &mut egui::Ui,
    reg: &mut CvarRegistry,
    name: &str,
    range: std::ops::RangeInclusive<f32>,
) {
    let mut v = reg.get_f32(name).unwrap_or(*range.start());
    if ui.add(egui::Slider::new(&mut v, range)).changed() {
        let _ = reg.set(name, &format!("{v:.2}"));
    }
}

pub(super) fn cvar_choice(
    ui: &mut egui::Ui,
    reg: &mut CvarRegistry,
    name: &str,
    choices: &[(&str, i32)],
) {
    let translate = |l: &str| {
        if l.bytes().all(|b| b.is_ascii_digit()) {
            l.to_owned()
        } else {
            tr(l)
        }
    };
    let current = reg.get_i32(name).unwrap_or(0);
    let label = choices
        .iter()
        .find(|(_, v)| *v == current)
        .map_or_else(|| current.to_string(), |(l, _)| translate(l));
    egui::ComboBox::from_id_salt(format!("settings_choice_{name}"))
        .selected_text(label)
        .show_ui(ui, |ui| {
            for &(l, v) in choices {
                if ui.selectable_label(current == v, translate(l)).clicked() {
                    let _ = reg.set_i32(name, v);
                }
            }
        });
}

/// One checkbox per bit of a bitmask cvar (`cg_drawCrosshairInfo`, `cg_hitSounds`, ...).
pub(super) fn cvar_bits(
    ui: &mut egui::Ui,
    reg: &mut CvarRegistry,
    name: &str,
    default: i32,
    bits: &[(i32, &str)],
) {
    ui.horizontal_wrapped(|ui| {
        let mut flags = reg.get_i32(name).unwrap_or(default);
        let mut changed = false;
        for &(bit, label) in bits {
            let mut on = flags & bit != 0;
            if ui.checkbox(&mut on, tr(label)).changed() {
                flags = if on { flags | bit } else { flags & !bit };
                changed = true;
            }
        }
        if changed {
            let _ = reg.set_i32(name, flags);
        }
    });
}

/// Like [`cvar_checkbox`] but the checkbox shows the *inverse* of a "disable" bit.
pub(super) fn cvar_bit_inverted(
    ui: &mut egui::Ui,
    reg: &mut CvarRegistry,
    name: &str,
    bit: i32,
    label: &str,
) {
    let flags = reg.get_i32(name).unwrap_or(0);
    let mut on = flags & bit == 0;
    if ui.checkbox(&mut on, label).changed() {
        let _ = reg.set_i32(name, if on { flags & !bit } else { flags | bit });
    }
}
