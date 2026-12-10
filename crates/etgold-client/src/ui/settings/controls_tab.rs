//! CONTROLS page: keybind table and primary/secondary remapper.

use super::*;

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
        &tr("MOUSE & RAW INPUT"),
        |ui| {
            if et_primary_button(
                ui,
                &tr("CONTROLLER & VISUAL LAYOUT →"),
                egui::vec2(204.0, 16.0),
            )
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
                    ui.label(tr("Mouse Sensitivity (sensitivity)"));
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
                        .on_hover_text(tr(
                            "Matches W:ET / ET:Legacy m_yaw (0.022°/count at sensitivity 1.0). \
                             Click the number to type values outside 0.05–10.0.",
                        ));
                    });
                    ui.end_row();

                    ui.label(tr("Mouse Acceleration (cl_mouseAccel)"));
                    if ui
                        .add(egui::Slider::new(&mut input.cl_mouse_accel, 0.0..=5.0))
                        .changed()
                    {
                        let _ = cvars.set_f32("cl_mouseAccel", input.cl_mouse_accel);
                    }
                    ui.end_row();

                    ui.label(tr("Raw Unfiltered Mouse Input (in_raw)"));
                    if ui
                        .checkbox(&mut input.raw_input, tr("Enabled (Recommended)"))
                        .changed()
                    {
                        let _ = cvars.set_bool("in_raw", input.raw_input);
                    }
                    ui.end_row();

                    ui.label(tr("Invert Vertical Pitch (m_pitch)"));
                    let mut invert_y = input.invert_y;
                    if ui.checkbox(&mut invert_y, tr("Inverted")).changed() {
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

    let mut reset_defaults = None;
    et_subwindow_with_header(
        ui,
        &tr("KEYBIND REMAPPER"),
        |ui| {
            // Right-to-left: the last preset is drawn leftmost.
            for scheme in ControlScheme::ALL.into_iter().rev() {
                let label = tr_fmt("RESET %s", &[&scheme.label().to_ascii_uppercase()]);
                if et_button(ui, &label, egui::vec2(104.0, 16.0))
                    .on_hover_text(scheme.summary())
                    .clicked()
                {
                    reset_defaults = Some(scheme);
                }
            }
        },
        |ui| {
            if let Some(cmd) = &draft.listening_for_command {
                let slot_label = if draft.listening_slot == 0 {
                    tr("primary")
                } else {
                    tr("secondary")
                };
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(tr_fmt("Listening for '%s' (%s)", &[cmd, &slot_label]))
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                    );
                    ui.separator();
                    crate::ui::input_hints::render_input_hint(ui, "ESCAPE", &tr("Cancel"), 11.5);
                });
                ui.add_space(4.0);
            }

            for (category, actions) in KEYBIND_CATEGORIES {
                egui::CollapsingHeader::new(tr(category))
                    .id_salt(("keybind_cat", *category))
                    .default_open(*category == "Move")
                    .show(ui, |ui| {
                        egui::Grid::new(format!("keybind_grid_{category}"))
                            .num_columns(4)
                            .striped(true)
                            .spacing([14.0, 4.0])
                            .show(ui, |ui| {
                                for &(label, command) in *actions {
                                    ui.label(tr(label));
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
                                                tr("Primary key: click, then press a key")
                                            } else {
                                                tr("Secondary key: click, then press a key")
                                            });
                                        if resp.clicked() {
                                            draft.listening_for_command = Some(command.to_owned());
                                            draft.listening_slot = slot;
                                        }
                                    }
                                    ui.add_enabled_ui(!keys.is_empty(), |ui| {
                                        if et_cancel_button(
                                            ui,
                                            &tr("CLEAR"),
                                            egui::vec2(54.0, 20.0),
                                        )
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
    if let Some(scheme) = reset_defaults {
        *binds = KeyBindTable::default_for(scheme);
        draft.listening_for_command = None;
    }
}

/// Categorised bindable actions (`etmain/ui/options_controls_*.menu`); covers every command
/// bound by [`KeyBindTable::default_for`] for either [`ControlScheme`].
pub const KEYBIND_CATEGORIES: &[(&str, &[(&str, &str)])] = &[
    (
        tr_noop("Move"),
        &[
            (tr_noop("Forward"), "+forward"),
            (tr_noop("Back"), "+back"),
            (tr_noop("Move Left"), "+moveleft"),
            (tr_noop("Move Right"), "+moveright"),
            (tr_noop("Lean Left"), "+leanleft"),
            (tr_noop("Lean Right"), "+leanright"),
            (tr_noop("Jump"), "+moveup"),
            (tr_noop("Crouch"), "+movedown"),
            (tr_noop("Prone"), "+prone"),
            (tr_noop("Walk"), "+speed"),
            (tr_noop("Sprint"), "+sprint"),
            (tr_noop("Center View"), "centerview"),
        ],
    ),
    (
        tr_noop("Weapons"),
        &[
            (tr_noop("Attack"), "+attack"),
            (tr_noop("Switch to Alternate"), "weapalt"),
            (tr_noop("Reload Weapon"), "+reload"),
            (tr_noop("Binoculars Zoom"), "+zoom"),
            (tr_noop("Weapon Zoom"), "+weapzoom"),
            (tr_noop("Use (Activate)"), "+activate"),
            (tr_noop("Drop Objective"), "dropobj"),
            (tr_noop("Selfkill"), "kill"),
            (tr_noop("Next Weapon"), "weapnext"),
            (tr_noop("Previous Weapon"), "weapprev"),
            (tr_noop("Slot 1 - Melee"), "weaponbank 1"),
            (tr_noop("Slot 2 - One Handed"), "weaponbank 2"),
            (tr_noop("Slot 3 - Two Handed"), "weaponbank 3"),
            (tr_noop("Slot 4 - Grenade"), "weaponbank 4"),
            (tr_noop("Slot 5 - Special 1"), "weaponbank 5"),
            (tr_noop("Slot 6 - Special 2"), "weaponbank 6"),
            (tr_noop("Slot 7 - Special 3"), "weaponbank 7"),
            (tr_noop("Slot 8 - Binoculars"), "weaponbank 8"),
            (tr_noop("Slot 9"), "weaponbank 9"),
            (tr_noop("Slot 10"), "weaponbank 10"),
            (tr_noop("Zoom In"), "zoomin"),
            (tr_noop("Zoom Out"), "zoomout"),
        ],
    ),
    (
        tr_noop("Chat"),
        &[
            (tr_noop("Chat"), "messagemode"),
            (tr_noop("Team Chat"), "messagemode2"),
            (tr_noop("Fireteam Chat"), "messagemode3"),
            (tr_noop("Quick Chat"), "mp_quickmessage"),
            (tr_noop("Fireteam Quick Chat"), "mp_fireteammsg"),
        ],
    ),
    (
        tr_noop("Fireteam"),
        &[
            (tr_noop("Fire-Team Admin"), "mp_fireteamadmin"),
            (tr_noop("Select All Members"), "selectbuddy -2"),
            (tr_noop("Deselect All Members"), "selectbuddy -1"),
            (tr_noop("Select Member #1"), "selectbuddy 0"),
            (tr_noop("Select Member #2"), "selectbuddy 1"),
            (tr_noop("Select Member #3"), "selectbuddy 2"),
            (tr_noop("Select Member #4"), "selectbuddy 3"),
            (tr_noop("Select Member #5"), "selectbuddy 4"),
            (tr_noop("Select Member #6"), "selectbuddy 5"),
        ],
    ),
    (
        tr_noop("Popups & Menus"),
        &[
            (tr_noop("Show Scores"), "+scores"),
            (tr_noop("Show Limbo Menu"), "OpenLimboMenu"),
            (tr_noop("Show Command Map"), "+mapexpand"),
            (tr_noop("Compass Map Zoom In"), "MapZoomIn"),
            (tr_noop("Compass Map Zoom Out"), "MapZoomOut"),
            (tr_noop("Player Stats"), "+stats"),
            (tr_noop("Top Shots"), "+topshots"),
            (tr_noop("Objectives"), "+objectives"),
            (tr_noop("Team Selection"), "teammenu"),
            (tr_noop("Class Selection"), "classmenu"),
            (tr_noop("Call Vote Menu"), "callvotemenu"),
            (tr_noop("Pause / In-Game Menu"), "togglemenu"),
        ],
    ),
    (
        tr_noop("Miscellaneous"),
        &[
            (tr_noop("Vote Yes"), "vote yes"),
            (tr_noop("Vote No"), "vote no"),
            (tr_noop("Ready"), "ready"),
            (tr_noop("Not Ready"), "notready"),
            (tr_noop("Take Screenshot"), "autoScreenshot"),
            (tr_noop("Record Replay"), "autoRecord"),
            (tr_noop("Enemy Spawntimer Reset"), "timerReset"),
            (tr_noop("Spectator Multiview"), "mvactivate"),
            (tr_noop("Console"), "toggleconsole"),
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

/// Unbinds every keyboard/mouse key bound to `command`, preserving gamepad bindings.
pub fn clear_keyboard_command(binds: &mut KeyBindTable, command: &str) {
    for key in keyboard_keys_for_command(binds, command) {
        binds.unbind(key);
    }
}
