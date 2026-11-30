//! Interactive tactical controller schematic, live response-curve visualizer, and controller
//! configuration panel for the ETGold Options window.
//!
//! All controls perform live two-way sync with [`CvarRegistry`], [`InputSettings`], and
//! [`KeyBindTable`] while leaving keyboard and mouse bindings untouched.

mod schematic;
mod sections;

use bevy_egui::egui::{self, Color32};
use etgold_cvar::CvarRegistry;

use crate::input::{
    ControllerGlyphStyle, ControllerRumbleQueue, GamepadTelemetry, InputKey, InputSettings,
    KeyBindTable, PadKey,
};

use schematic::render_visual_controller_section;
use sections::{
    render_advanced_axes_section, render_aim_and_curve_section, render_controller_bindings_section,
    render_deadzones_and_rumble_section, render_device_header_section, render_presets_section,
};

/// UI-only transient interaction state for the Controller tab.
#[derive(Debug, Clone, Default)]
pub struct ControllerUiState {
    /// Currently selected button on the visual controller schematic for inspection/remapping.
    pub selected_pad_key: Option<PadKey>,
    /// Currently hovered button (synced between schematic, callouts, and binding rows).
    pub hovered_pad_key: Option<PadKey>,
    /// Command currently waiting for the user to press a physical controller button.
    pub listening_pad_command: Option<String>,
    /// Whether clicking "Bind to Selected Button" is waiting for a physical press to pick a button.
    pub listening_for_select: bool,
}

impl ControllerUiState {
    /// Returns `true` if any remap listener is active.
    #[must_use]
    pub const fn is_listening(&self) -> bool {
        self.listening_pad_command.is_some() || self.listening_for_select
    }

    /// Cancels all active remap listeners.
    pub fn cancel_listening(&mut self) {
        self.listening_pad_command = None;
        self.listening_for_select = false;
    }
}

/// Baseline `j_yaw` / `j_pitch` magnitude corresponding to intuitive sensitivity `1.0` (~720°/s * 0.022).
/// At `0.022`, full stick turns at `0.022 * 32767 = 720.8 deg/s`; we scale `1.0` sensitivity to `0.008`
/// (~262 deg/s, comfortable modern FPS speed) while allowing `0.2..=4.0` (`~52..1050 deg/s`).
const BASE_LOOK_J_SCALE: f32 = 0.008;

/// Recessed dark slate surface matching W:ET tactical panels (`#111511`).
const SCHEMATIC_BG: Color32 = Color32::from_rgb(0x11, 0x15, 0x11);
/// Subtle recessed inset strip fill (`#151a15`).
const STRIP_BG: Color32 = Color32::from_rgb(0x15, 0x1a, 0x15);

/// Converts stored `j_yaw` / `j_pitch` magnitude into an intuitive `0.2..=4.0` slider value.
#[must_use]
pub fn j_to_look_sens(j_val: f32) -> f32 {
    (j_val.abs() / BASE_LOOK_J_SCALE).clamp(0.2, 4.0)
}

/// Converts intuitive `0.2..=4.0` look sensitivity + inversion flag back to `j_yaw` / `j_pitch`.
#[must_use]
pub fn look_sens_to_j(sens: f32, negative: bool) -> f32 {
    let mag = sens.clamp(0.2, 4.0) * BASE_LOOK_J_SCALE;
    if negative { -mag } else { mag }
}

/// Renders the full **CONTROLS > CONTROLLER** Options page.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn render_controller_tab(
    ui: &mut egui::Ui,
    ui_state: &mut ControllerUiState,
    input: &mut InputSettings,
    binds: &mut KeyBindTable,
    cvars: &mut CvarRegistry,
    telemetry: &GamepadTelemetry,
    rumble_queue: Option<&mut ControllerRumbleQueue>,
) {
    let glyph_pref = ControllerGlyphStyle::from_cvar(input.joy.glyph_style);
    let active_glyph = telemetry.effective_glyph_style(glyph_pref);

    render_device_header_section(ui, input, cvars, telemetry, glyph_pref, active_glyph);
    ui.add_space(6.0);

    render_visual_controller_section(ui, ui_state, input, binds, telemetry, active_glyph);
    ui.add_space(6.0);

    render_presets_section(ui, ui_state, input, binds, cvars);
    ui.add_space(6.0);

    render_aim_and_curve_section(ui, input, cvars, telemetry);
    ui.add_space(6.0);

    render_deadzones_and_rumble_section(ui, input, cvars, telemetry, rumble_queue);
    ui.add_space(6.0);

    render_controller_bindings_section(ui, ui_state, binds, active_glyph);
    ui.add_space(6.0);

    render_advanced_axes_section(ui, input, cvars);
}

pub fn pad_key_for_command(binds: &KeyBindTable, command: &str) -> Option<PadKey> {
    let mut best: Option<(PadKey, &'static str)> = None;
    for (k, cmd) in binds.iter() {
        if let InputKey::Pad(pk) = k
            && cmd.trim().eq_ignore_ascii_case(command)
        {
            let name = pk.name();
            if best.is_none_or(|(_, best_name)| name < best_name) {
                best = Some((pk, name));
            }
        }
    }
    best.map(|(pk, _)| pk)
}

/// Removes all `PAD0_*` bindings pointing to `command` without touching keyboard/mouse binds.
pub fn clear_pad_command(binds: &mut KeyBindTable, command: &str) {
    let to_remove: Vec<InputKey> = binds
        .iter()
        .filter_map(|(k, cmd)| {
            if matches!(k, InputKey::Pad(_)) && cmd.trim().eq_ignore_ascii_case(command) {
                Some(k)
            } else {
                None
            }
        })
        .collect();
    for key in to_remove {
        binds.unbind(key);
    }
}

/// Replaces any previous `PAD0_*` binding for `command` with `new_pad_key`.
pub fn rebind_pad_command(binds: &mut KeyBindTable, command: &str, new_pad_key: PadKey) {
    clear_pad_command(binds, command);
    binds.bind(InputKey::Pad(new_pad_key), command);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn look_sensitivity_conversion_preserves_sign_and_range() {
        let j_neg = look_sens_to_j(2.0, true);
        assert!(j_neg < 0.0);
        assert!((j_to_look_sens(j_neg) - 2.0).abs() < 1e-4);

        let j_pos = look_sens_to_j(1.5, false);
        assert!(j_pos > 0.0);
        assert!((j_to_look_sens(j_pos) - 1.5).abs() < 1e-4);
    }

    #[test]
    fn pad_rebind_and_clear_do_not_disturb_keyboard_binds() {
        let mut binds = KeyBindTable::default_et();
        assert_eq!(binds.get_by_name("SPACE"), Some("+moveup"));
        assert_eq!(pad_key_for_command(&binds, "+moveup"), Some(PadKey::A));

        rebind_pad_command(&mut binds, "+moveup", PadKey::LeftShoulder);
        assert_eq!(
            pad_key_for_command(&binds, "+moveup"),
            Some(PadKey::LeftShoulder)
        );
        assert_eq!(binds.get(InputKey::Pad(PadKey::A)), None);
        assert_eq!(
            binds.get_by_name("SPACE"),
            Some("+moveup"),
            "keyboard jump bind must remain intact"
        );

        clear_pad_command(&mut binds, "+moveup");
        assert_eq!(pad_key_for_command(&binds, "+moveup"), None);
        assert_eq!(binds.get_by_name("SPACE"), Some("+moveup"));
    }
}
