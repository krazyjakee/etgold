//! SYSTEM > Audio page: bus mixer, output device and gameplay audio cvars.

use super::*;

/// Resolves the effective master volume from `s_volume` (ET:Legacy / `etconfig.cfg`) and
/// `s_masterVolume`, preferring whichever was explicitly modified most recently.
#[must_use]
pub fn effective_master_volume(cvars: &CvarRegistry) -> f32 {
    let s_vol = cvars.get("s_volume");
    let s_master = cvars.get("s_masterVolume");
    let val = match (s_vol, s_master) {
        (Some(v), Some(m)) => {
            let v_changed = v.value() != v.reset_value();
            let m_changed = m.value() != m.reset_value();
            if v.modification_count() > m.modification_count() || (v_changed && !m_changed) {
                v.as_f32()
            } else {
                m.as_f32()
            }
        }
        (Some(v), None) => v.as_f32(),
        (None, Some(m)) => m.as_f32(),
        (None, None) => 0.85,
    };
    if val.is_finite() {
        val.clamp(0.0, 1.0)
    } else {
        0.85
    }
}

/// Enumerates host CPAL audio output devices as `(s_device_value, display_label)` entries.
#[must_use]
pub fn enumerate_audio_output_devices() -> Vec<(String, String)> {
    let mut out = vec![(String::new(), "System Default".to_owned())];
    for dev in default_host_enumerator().output_devices() {
        let id = dev.id.to_string();
        let value = dev.name.clone().unwrap_or_else(|| id.clone());
        let label = match (&dev.name, dev.is_default) {
            (Some(name), true) => format!("{name} (Default)"),
            (Some(name), false) => name.clone(),
            (None, true) => format!("{id} (Default)"),
            (None, false) => id,
        };
        if !out.iter().any(|(v, _)| v.eq_ignore_ascii_case(&value)) {
            out.push((value, label));
        }
    }
    out
}

pub(super) fn render_audio_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
) {
    et_subwindow(ui, &tr("5-BUS SPATIAL AUDIO MIXER"), |ui| {
        egui::Grid::new("settings_audio_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr("1. Master Volume (s_volume)"));
                let mut master = draft.master_volume;
                if ui.add(egui::Slider::new(&mut master, 0.0..=1.0)).changed() {
                    draft.set_master_volume(master, cvars);
                }
                ui.end_row();

                ui.label(tr("2. Combat & World SFX (s_sfxVolume)"));
                if ui
                    .add(egui::Slider::new(&mut draft.sfx_volume, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("s_sfxVolume", &format!("{:.2}", draft.sfx_volume));
                }
                ui.end_row();

                ui.label(tr("3. Music (s_musicVolume)"));
                if ui
                    .add(egui::Slider::new(&mut draft.music_volume, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("s_musicVolume", &format!("{:.2}", draft.music_volume));
                }
                ui.end_row();

                ui.label(tr("4. Voice & Announcer (s_voiceVolume)"));
                if ui
                    .add(egui::Slider::new(&mut draft.voice_volume, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("s_voiceVolume", &format!("{:.2}", draft.voice_volume));
                }
                ui.end_row();

                ui.label(tr("5. UI & Menu Feedback (s_uiVolume)"));
                if ui
                    .add(egui::Slider::new(&mut draft.ui_volume, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("s_uiVolume", &format!("{:.2}", draft.ui_volume));
                }
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    let mut refresh_devices = false;
    et_subwindow_with_header(
        ui,
        &tr("OUTPUT DEVICE & FOCUS MUTE"),
        |ui| {
            if et_button(ui, &tr("REFRESH"), egui::vec2(68.0, 16.0)).clicked() {
                refresh_devices = true;
            }
        },
        |ui| {
            egui::Grid::new("settings_audio_device_grid")
                .num_columns(2)
                .spacing([20.0, 8.0])
                .show(ui, |ui| {
                    ui.label(tr("Output Device (s_device)"));
                    let selected_label = draft
                        .available_audio_devices
                        .iter()
                        .find(|(val, _)| val.eq_ignore_ascii_case(&draft.audio_device))
                        .map(|(val, label)| {
                            if val.is_empty() {
                                tr("System Default")
                            } else {
                                label.clone()
                            }
                        })
                        .unwrap_or_else(|| {
                            if draft.audio_device.is_empty() {
                                tr("System Default")
                            } else {
                                draft.audio_device.clone()
                            }
                        });
                    egui::ComboBox::from_id_salt("settings_s_device_combo")
                        .selected_text(selected_label)
                        .width(ui.available_width().clamp(140.0, 260.0))
                        .show_ui(ui, |ui| {
                            for (val, label) in &draft.available_audio_devices {
                                let selected = val.eq_ignore_ascii_case(&draft.audio_device);
                                let display = if val.is_empty() {
                                    tr("System Default")
                                } else {
                                    label.clone()
                                };
                                if ui.selectable_label(selected, display).clicked() {
                                    draft.audio_device = val.clone();
                                    // `s_device` is `CVAR_LATCH`: the menu applies it like
                                    // `snd_restart`, and the output stream restarts on the
                                    // new device (`apply_output_device`).
                                    let _ = cvars.set("s_device", val);
                                    cvars.apply_latched_cvar("s_device");
                                }
                            }
                        });
                    ui.end_row();

                    ui.label(tr("Mute When Unfocused (s_muteWhenUnfocused)"));
                    if ui
                        .checkbox(&mut draft.mute_when_unfocused, tr("Enabled"))
                        .changed()
                    {
                        let _ = cvars.set_bool("s_muteWhenUnfocused", draft.mute_when_unfocused);
                    }
                    ui.end_row();

                    ui.label(tr("Mute When Minimized (s_muteWhenMinimized)"));
                    if ui
                        .checkbox(&mut draft.mute_when_minimized, tr("Enabled"))
                        .changed()
                    {
                        let _ = cvars.set_bool("s_muteWhenMinimized", draft.mute_when_minimized);
                    }
                    ui.end_row();
                });
        },
    );
    if refresh_devices {
        draft.refresh_audio_devices();
    }

    ui.add_space(6.0);
    render_gameplay_audio(ui, cvars);
}

/// Gameplay audio cues: hit sounds, announcer, voice chats and reinforcement warning.
pub(super) fn render_gameplay_audio(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    use crate::ui::damage::{
        HITSOUNDS_NOBODYSHOT, HITSOUNDS_NOHEADSHOT, HITSOUNDS_NOTEAMSHOT, HITSOUNDS_ON,
    };
    et_subwindow(ui, &tr("GAMEPLAY AUDIO"), |ui| {
        egui::Grid::new("settings_audio_gameplay_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr("Hit Sounds (cg_hitSounds)"));
                ui.horizontal_wrapped(|ui| {
                    let flags = cvars.get_i32("cg_hitSounds").unwrap_or(HITSOUNDS_ON);
                    let mut on = flags & HITSOUNDS_ON != 0;
                    if ui.checkbox(&mut on, tr("Enabled")).changed() {
                        let next = if on {
                            flags | HITSOUNDS_ON
                        } else {
                            flags & !HITSOUNDS_ON
                        };
                        let _ = cvars.set_i32("cg_hitSounds", next);
                    }
                    ui.add_enabled_ui(on, |ui| {
                        cvar_bit_inverted(
                            ui,
                            cvars,
                            "cg_hitSounds",
                            HITSOUNDS_NOBODYSHOT,
                            &tr("Body"),
                        );
                        cvar_bit_inverted(
                            ui,
                            cvars,
                            "cg_hitSounds",
                            HITSOUNDS_NOHEADSHOT,
                            &tr("Head"),
                        );
                        cvar_bit_inverted(
                            ui,
                            cvars,
                            "cg_hitSounds",
                            HITSOUNDS_NOTEAMSHOT,
                            &tr("Team"),
                        );
                    });
                });
                ui.end_row();

                ui.label(tr("Announcer (cg_announcer)"));
                cvar_checkbox(ui, cvars, "cg_announcer", &tr("Enabled"));
                ui.end_row();

                ui.label(tr("Voice Chats (cg_voiceChats)"));
                cvar_checkbox(ui, cvars, "cg_voiceChats", &tr("Play voice chats"));
                ui.end_row();

                ui.label(tr("Voice Chat Text (cg_voiceText)"));
                cvar_checkbox(ui, cvars, "cg_voiceText", &tr("Show text"));
                ui.end_row();

                ui.label(tr("Team Voice Only (cg_teamVoiceChatsOnly)"));
                cvar_checkbox(ui, cvars, "cg_teamVoiceChatsOnly", &tr("Team only"));
                ui.end_row();

                ui.label(tr("Positional Voice (cg_voiceChatsPositional)"));
                cvar_checkbox(
                    ui,
                    cvars,
                    "cg_voiceChatsPositional",
                    &tr("Nearby players speak from their position"),
                );
                ui.end_row();

                ui.label(tr("Reinforcement Warning (cg_reinforceWarningAudio)"));
                cvar_checkbox(ui, cvars, "cg_reinforceWarningAudio", &tr("Beep"));
                ui.end_row();

                ui.label(tr("Warning Time (cg_reinforceWarningTime)"));
                ui.horizontal(|ui| {
                    cvar_slider_i32(ui, cvars, "cg_reinforceWarningTime", 0..=30);
                    ui.label(
                        egui::RichText::new(tr("s before respawn (0 = off)"))
                            .size(11.0)
                            .color(egui_colors::TEXT_MUTED),
                    );
                });
                ui.end_row();
            });
    });
}
