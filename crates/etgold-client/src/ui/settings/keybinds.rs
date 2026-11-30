//! Keybind category table, slot remapping helpers, live remap capture, and Controls tab.

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cvar::CvarRegistry;

use crate::input::{BindKeyInput, InputKey, InputSettings, KeyBindTable, PadKeyInput};
use crate::ui::controller_ui;
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_primary_button, et_subwindow_with_header,
};

use super::{SettingsDraft, SettingsTab, switch_tab};

/// Captures the next pressed bindable key, mouse button, wheel direction (`MWHEELUP` /
/// `MWHEELDOWN`), or `PAD0_*` gamepad button while the user is remapping a keybind or controller
/// action. Keys come from [`BindKeyInput`], so the captured
/// key honours the `in_physicalKeys` layout mode exactly like the live bind dispatcher.
pub fn capture_keybind_remap_system(
    bind_keys: Res<BindKeyInput>,
    pad_keys: Res<PadKeyInput>,
    mouse: Res<ButtonInput<MouseButton>>,
    scroll: Option<Res<bevy::input::mouse::AccumulatedMouseScroll>>,
    mut draft: ResMut<SettingsDraft>,
    mut binds: ResMut<KeyBindTable>,
) {
    if draft.remap_cancelled_by_escape {
        draft.remap_cancelled_by_escape = false;
    }
    if bind_keys.keys.just_pressed(KeyCode::Escape) {
        if draft.is_listening_for_remap() {
            draft.listening_for_command = None;
            draft.controller.cancel_listening();
            draft.remap_cancelled_by_escape = true;
        }
        return;
    }

    if let Some(target_cmd) = draft.controller.listening_pad_command.clone() {
        if let Some(&pad) = pad_keys.0.get_just_pressed().next() {
            controller_ui::rebind_pad_command(&mut binds, &target_cmd, pad);
            draft.controller.selected_pad_key = Some(pad);
            draft.controller.cancel_listening();
        }
        return;
    }

    let Some(target_cmd) = draft.listening_for_command.clone() else {
        return;
    };

    let captured = bind_keys
        .keys
        .get_just_pressed()
        .next()
        .map(|&code| InputKey::Key(code))
        .or_else(|| {
            mouse
                .get_just_pressed()
                .next()
                .map(|&btn| InputKey::Mouse(btn))
        })
        .or_else(|| {
            // `MWHEELUP` / `MWHEELDOWN`: any scroll this frame picks the direction.
            let dy = scroll.as_deref().map_or(0.0, |s| s.delta.y);
            if dy > 0.0 {
                Some(InputKey::WheelUp)
            } else if dy < 0.0 {
                Some(InputKey::WheelDown)
            } else {
                None
            }
        })
        .or_else(|| {
            pad_keys
                .0
                .get_just_pressed()
                .next()
                .map(|&pad| InputKey::Pad(pad))
        });

    if let Some(key) = captured {
        rebind_slot(&mut binds, &target_cmd, draft.listening_slot, key);
        draft.listening_for_command = None;
    }
}

pub(super) fn render_controls_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    input: &mut InputSettings,
    binds: &mut KeyBindTable,
    cvars: &mut CvarRegistry,
) {
    let mut open_controller_tab = false;
    et_subwindow_with_header(
        ui,
        "MOUSE & RAW INPUT",
        |ui| {
            if et_primary_button(ui, "CONTROLLER & VISUAL LAYOUT →", egui::vec2(204.0, 16.0))
                .clicked()
            {
                open_controller_tab = true;
            }
        },
        |ui| {
            egui::Grid::new("settings_mouse_grid")
                .num_columns(2)
                .spacing([20.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Mouse Sensitivity (sensitivity)");
                    ui.horizontal(|ui| {
                        let resp = ui.add(
                            egui::Slider::new(&mut input.sensitivity, 0.05..=10.0)
                                .logarithmic(true)
                                .fixed_decimals(2)
                                .step_by(0.01)
                                .clamping(egui::SliderClamping::Never),
                        );
                        if resp.changed() {
                            input.sensitivity = input.sensitivity.clamp(0.01, 50.0);
                            let _ = cvars.set_f32("sensitivity", input.sensitivity);
                        }
                        let deg_per_count = input.sensitivity * input.m_yaw.abs();
                        ui.label(
                            egui::RichText::new(format!("{deg_per_count:.4}°/count"))
                                .monospace()
                                .size(11.0)
                                .color(egui_colors::TEXT_MUTED),
                        )
                        .on_hover_text(
                            "Matches W:ET / ET:Legacy m_yaw (0.022°/count at sensitivity 1.0). \
                             Click the number to type values outside 0.05–10.0.",
                        );
                    });
                    ui.end_row();

                    ui.label("Mouse Acceleration (cl_mouseAccel)");
                    if ui
                        .add(egui::Slider::new(&mut input.cl_mouse_accel, 0.0..=5.0))
                        .changed()
                    {
                        let _ = cvars.set_f32("cl_mouseAccel", input.cl_mouse_accel);
                    }
                    ui.end_row();

                    ui.label("Raw Unfiltered Mouse Input (in_raw)");
                    if ui
                        .checkbox(&mut input.raw_input, "Enabled (Recommended)")
                        .changed()
                    {
                        let _ = cvars.set_bool("in_raw", input.raw_input);
                    }
                    ui.end_row();

                    ui.label("Invert Vertical Pitch (m_pitch)");
                    let mut invert_y = input.invert_y;
                    if ui.checkbox(&mut invert_y, "Inverted").changed() {
                        input.set_invert_y(invert_y);
                        let _ = cvars.set_f32("m_pitch", input.m_pitch);
                    }
                    ui.end_row();
                });
        },
    );
    if open_controller_tab {
        switch_tab(draft, SettingsTab::Controller, cvars);
        return;
    }

    ui.add_space(6.0);

    let mut reset_defaults = false;
    et_subwindow_with_header(
        ui,
        "KEYBIND REMAPPER",
        |ui| {
            if et_button(ui, "RESET W:ET DEFAULTS", egui::vec2(142.0, 16.0)).clicked() {
                reset_defaults = true;
            }
        },
        |ui| {
            if let Some(cmd) = &draft.listening_for_command {
                let slot_label = if draft.listening_slot == 0 {
                    "primary"
                } else {
                    "secondary"
                };
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("Listening for '{cmd}' ({slot_label})"))
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                    );
                    ui.separator();
                    crate::ui::input_hints::render_input_hint(ui, "ESCAPE", "Cancel", 11.5);
                });
                ui.add_space(4.0);
            }

            for (category, actions) in KEYBIND_CATEGORIES {
                egui::CollapsingHeader::new(*category)
                    .default_open(*category == "Move")
                    .show(ui, |ui| {
                        egui::Grid::new(format!("keybind_grid_{category}"))
                            .num_columns(4)
                            .striped(true)
                            .spacing([14.0, 4.0])
                            .show(ui, |ui| {
                                for &(label, command) in *actions {
                                    ui.label(label);
                                    let keys = keyboard_keys_for_command(binds, command);
                                    for slot in 0..2 {
                                        let listening = draft.listening_for_command.as_deref()
                                            == Some(command)
                                            && draft.listening_slot == slot;
                                        let text = if listening {
                                            "...".to_owned()
                                        } else {
                                            keys.get(slot)
                                                .map_or("---", |k| k.to_quake_name())
                                                .to_owned()
                                        };
                                        let resp = et_button(ui, &text, egui::vec2(92.0, 20.0))
                                            .on_hover_text(if slot == 0 {
                                                "Primary key: click, then press a key"
                                            } else {
                                                "Secondary key: click, then press a key"
                                            });
                                        if resp.clicked() {
                                            draft.listening_for_command = Some(command.to_owned());
                                            draft.listening_slot = slot;
                                        }
                                    }
                                    ui.add_enabled_ui(!keys.is_empty(), |ui| {
                                        if et_cancel_button(ui, "CLEAR", egui::vec2(54.0, 20.0))
                                            .clicked()
                                        {
                                            clear_keyboard_command(binds, command);
                                        }
                                    });
                                    ui.end_row();
                                }
                            });
                    });
            }
        },
    );
    if reset_defaults {
        *binds = KeyBindTable::default_et();
        draft.listening_for_command = None;
    }
}

/// Categorised bindable actions (`etmain/ui/options_controls_*.menu`); covers every command
/// bound by [`KeyBindTable::default_et`].
pub const KEYBIND_CATEGORIES: &[(&str, &[(&str, &str)])] = &[
    (
        "Move",
        &[
            ("Forward", "+forward"),
            ("Back", "+back"),
            ("Move Left", "+moveleft"),
            ("Move Right", "+moveright"),
            ("Lean Left", "+leanleft"),
            ("Lean Right", "+leanright"),
            ("Jump", "+moveup"),
            ("Crouch", "+movedown"),
            ("Prone", "+prone"),
            ("Walk", "+speed"),
            ("Sprint", "+sprint"),
            ("Center View", "centerview"),
        ],
    ),
    (
        "Weapons",
        &[
            ("Attack", "+attack"),
            ("Switch to Alternate", "weapalt"),
            ("Reload Weapon", "+reload"),
            ("Binoculars Zoom", "+zoom"),
            ("Weapon Zoom", "+weapzoom"),
            ("Use (Activate)", "+activate"),
            ("Drop Objective", "dropobj"),
            ("Selfkill", "kill"),
            ("Next Weapon", "weapnext"),
            ("Previous Weapon", "weapprev"),
            ("Slot 1 - Melee", "weaponbank 1"),
            ("Slot 2 - One Handed", "weaponbank 2"),
            ("Slot 3 - Two Handed", "weaponbank 3"),
            ("Slot 4 - Grenade", "weaponbank 4"),
            ("Slot 5 - Special 1", "weaponbank 5"),
            ("Slot 6 - Special 2", "weaponbank 6"),
            ("Slot 7 - Special 3", "weaponbank 7"),
            ("Slot 8 - Binoculars", "weaponbank 8"),
            ("Slot 9", "weaponbank 9"),
            ("Slot 10", "weaponbank 10"),
            ("Zoom In", "zoomin"),
            ("Zoom Out", "zoomout"),
        ],
    ),
    (
        "Chat",
        &[
            ("Chat", "messagemode"),
            ("Team Chat", "messagemode2"),
            ("Fireteam Chat", "messagemode3"),
            ("Quick Chat", "mp_quickmessage"),
            ("Fireteam Quick Chat", "mp_fireteammsg"),
        ],
    ),
    (
        "Fireteam",
        &[
            ("Fire-Team Admin", "mp_fireteamadmin"),
            ("Select All Members", "selectbuddy -2"),
            ("Deselect All Members", "selectbuddy -1"),
            ("Select Member #1", "selectbuddy 0"),
            ("Select Member #2", "selectbuddy 1"),
            ("Select Member #3", "selectbuddy 2"),
            ("Select Member #4", "selectbuddy 3"),
            ("Select Member #5", "selectbuddy 4"),
            ("Select Member #6", "selectbuddy 5"),
        ],
    ),
    (
        "Popups & Menus",
        &[
            ("Show Scores", "+scores"),
            ("Show Limbo Menu", "OpenLimboMenu"),
            ("Show Command Map", "+mapexpand"),
            ("Compass Map Zoom In", "MapZoomIn"),
            ("Compass Map Zoom Out", "MapZoomOut"),
            ("Player Stats", "+stats"),
            ("Top Shots", "+topshots"),
            ("Objectives", "+objectives"),
            ("Team Selection", "teammenu"),
            ("Class Selection", "classmenu"),
            ("Call Vote Menu", "callvotemenu"),
            ("Pause / In-Game Menu", "togglemenu"),
        ],
    ),
    (
        "Miscellaneous",
        &[
            ("Vote Yes", "vote yes"),
            ("Vote No", "vote no"),
            ("Ready", "ready"),
            ("Not Ready", "notready"),
            ("Take Screenshot", "autoScreenshot"),
            ("Record Replay", "autoRecord"),
            ("Enemy Spawntimer Reset", "timerReset"),
            ("Console", "toggleconsole"),
        ],
    ),
];

/// Keys bound to `command` (ASCII case-insensitive), ordered by key name.
#[must_use]
pub fn keys_for_command(binds: &KeyBindTable, command: &str) -> Vec<InputKey> {
    let mut keys: Vec<InputKey> = binds
        .iter()
        .filter(|(_, cmd)| cmd.trim().eq_ignore_ascii_case(command))
        .map(|(key, _)| key)
        .collect();
    keys.sort_unstable_by_key(|k| k.to_quake_name());
    keys
}

/// Non-gamepad (keyboard & mouse) keys bound to `command`, ordered by key name.
#[must_use]
pub fn keyboard_keys_for_command(binds: &KeyBindTable, command: &str) -> Vec<InputKey> {
    let mut keys: Vec<InputKey> = binds
        .iter()
        .filter(|(k, cmd)| {
            !matches!(k, InputKey::Pad(_)) && cmd.trim().eq_ignore_ascii_case(command)
        })
        .map(|(key, _)| key)
        .collect();
    keys.sort_unstable_by_key(|k| k.to_quake_name());
    keys
}

/// Binds `key` as the `slot`-th key of `command`, replacing the key currently in that slot.
pub fn rebind_slot(binds: &mut KeyBindTable, command: &str, slot: usize, key: InputKey) {
    let keys = if matches!(key, InputKey::Pad(_)) {
        keys_for_command(binds, command)
    } else {
        keyboard_keys_for_command(binds, command)
    };
    if keys.contains(&key.canonical()) {
        return;
    }
    if let Some(&old) = keys.get(slot) {
        binds.unbind(old);
    }
    binds.bind(key, command);
}

/// Unbinds every key bound to `command`.
pub fn clear_command(binds: &mut KeyBindTable, command: &str) {
    for key in keys_for_command(binds, command) {
        binds.unbind(key);
    }
}

/// Unbinds every keyboard/mouse key bound to `command`, preserving gamepad bindings.
pub fn clear_keyboard_command(binds: &mut KeyBindTable, command: &str) {
    for key in keyboard_keys_for_command(binds, command) {
        binds.unbind(key);
    }
}
