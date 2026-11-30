//! System Options tabs: Graphics, Display, Audio, Network, Downloads, Screenshots, and Console.

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cvar::CvarRegistry;

use crate::ui::state::{GraphicsPreset, GraphicsPresetChangedEvent};
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_primary_button, et_subwindow,
    et_subwindow_with_header,
};
use crate::ui::video::{
    self, VideoSettings, VideoState, mode_label, parse_window_location, snapshot_video_cvars,
};

use super::{
    AntiAliasingMode, SettingsDraft, SettingsTab, cvar_bit_inverted, cvar_checkbox, cvar_choice,
    cvar_slider_f32, cvar_slider_i32, switch_tab,
};

pub(super) fn render_graphics_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
    preset_writer: &mut MessageWriter<GraphicsPresetChangedEvent>,
) {
    et_subwindow(ui, "GRAPHICS PRESETS", |ui| {
        ui.horizontal_wrapped(|ui| {
            let size = egui::vec2(148.0, 24.0);
            for preset in [GraphicsPreset::EtGold, GraphicsPreset::Classic] {
                let selected = draft.preset == preset;
                let resp = if selected {
                    et_primary_button(ui, preset.label(), size)
                } else {
                    et_button(ui, preset.label(), size)
                };
                if resp.clicked() {
                    draft.apply_preset(preset, cvars);
                    preset_writer.write(GraphicsPresetChangedEvent(preset));
                }
            }
            if draft.preset == GraphicsPreset::Custom {
                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                ui.painter().rect_filled(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui_colors::ET_BUTTON_PRIMARY,
                );
                ui.painter().rect_stroke(
                    rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(1.0, egui_colors::ACCENT_GOLD),
                    egui::StrokeKind::Inside,
                );
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    GraphicsPreset::Custom.label(),
                    egui::FontId::monospace(12.0),
                    egui_colors::ET_TEXT_HOVER,
                );
            }
        });
    });

    ui.add_space(6.0);

    let mut open_visual_lab = false;
    et_subwindow_with_header(
        ui,
        "QUALITY & POST-PROCESSING",
        |ui| {
            if et_primary_button(ui, "VISUAL LAB (EXPERIMENTAL) →", egui::vec2(196.0, 16.0))
                .clicked()
            {
                open_visual_lab = true;
            }
        },
        |ui| {
            egui::Grid::new("settings_gfx_grid")
                .num_columns(2)
                .spacing([20.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Field of View (cg_fov)");
                    let mut fov = draft.fov_deg;
                    if ui
                        .add(egui::Slider::new(&mut fov, 75..=120).suffix("°"))
                        .changed()
                    {
                        draft.set_fov(fov, cvars);
                    }
                    ui.end_row();

                    ui.label("Dynamic Shadows (r_shadowQuality)");
                    let mut shadow = draft.shadow_quality;
                    if ui
                        .add(egui::Slider::new(&mut shadow, 0..=3).text("0=Off .. 3=Ultra"))
                        .changed()
                    {
                        draft.set_shadow_quality(shadow, cvars);
                    }
                    ui.end_row();

                    ui.label("Ambient Occlusion (r_ssao)");
                    let mut ssao = draft.ssao_enabled;
                    if ui.checkbox(&mut ssao, "Enabled").changed() {
                        draft.set_ssao(ssao, cvars);
                    }
                    ui.end_row();

                    ui.label("HDR Bloom Intensity (r_bloomIntensity)");
                    let mut bloom = draft.bloom_intensity;
                    if ui.add(egui::Slider::new(&mut bloom, 0.0..=1.0)).changed() {
                        draft.set_bloom_intensity(bloom, cvars);
                    }
                    ui.end_row();

                    ui.label("Anti-Aliasing (r_antialiasing)");
                    let mut aa = draft.anti_aliasing;
                    egui::ComboBox::from_id_salt("settings_aa_combo")
                        .selected_text(aa.label())
                        .show_ui(ui, |ui| {
                            for mode in [
                                AntiAliasingMode::Off,
                                AntiAliasingMode::Fxaa,
                                AntiAliasingMode::Msaa4x,
                            ] {
                                if ui.selectable_value(&mut aa, mode, mode.label()).changed() {
                                    draft.set_anti_aliasing(aa, cvars);
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("Water Shader Quality (r_waterQuality)");
                    let mut water = draft.water_quality;
                    if ui
                        .add(egui::Slider::new(&mut water, 0..=2).text("0=Classic .. 2=High"))
                        .changed()
                    {
                        draft.set_water_quality(water, cvars);
                    }
                    ui.end_row();

                    ui.label("GPU Particle Quality (r_particleQuality)");
                    let mut particle = draft.particle_quality;
                    if ui
                        .add(egui::Slider::new(&mut particle, 0..=3).text("0=Low .. 3=Ultra"))
                        .changed()
                    {
                        draft.set_particle_quality(particle, cvars);
                    }
                    ui.end_row();
                });
        },
    );
    if open_visual_lab {
        switch_tab(draft, SettingsTab::VisualLab, cvars);
    }
}

pub(super) fn render_audio_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
) {
    et_subwindow(ui, "5-BUS SPATIAL AUDIO MIXER", |ui| {
        egui::Grid::new("settings_audio_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("1. Master Volume (s_volume)");
                let mut master = draft.master_volume;
                if ui.add(egui::Slider::new(&mut master, 0.0..=1.0)).changed() {
                    draft.set_master_volume(master, cvars);
                }
                ui.end_row();

                ui.label("2. Combat & World SFX (s_sfxVolume)");
                if ui
                    .add(egui::Slider::new(&mut draft.sfx_volume, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("s_sfxVolume", &format!("{:.2}", draft.sfx_volume));
                }
                ui.end_row();

                ui.label("3. Music (s_musicVolume)");
                if ui
                    .add(egui::Slider::new(&mut draft.music_volume, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("s_musicVolume", &format!("{:.2}", draft.music_volume));
                }
                ui.end_row();

                ui.label("4. Voice & Announcer (s_voiceVolume)");
                if ui
                    .add(egui::Slider::new(&mut draft.voice_volume, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("s_voiceVolume", &format!("{:.2}", draft.voice_volume));
                }
                ui.end_row();

                ui.label("5. UI & Menu Feedback (s_uiVolume)");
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
        "OUTPUT DEVICE & FOCUS MUTE",
        |ui| {
            if et_button(ui, "REFRESH", egui::vec2(68.0, 16.0)).clicked() {
                refresh_devices = true;
            }
        },
        |ui| {
            egui::Grid::new("settings_audio_device_grid")
                .num_columns(2)
                .spacing([20.0, 8.0])
                .show(ui, |ui| {
                    ui.label("Output Device (s_device)");
                    let selected_label = draft
                        .available_audio_devices
                        .iter()
                        .find(|(val, _)| val.eq_ignore_ascii_case(&draft.audio_device))
                        .map(|(_, label)| label.clone())
                        .unwrap_or_else(|| {
                            if draft.audio_device.is_empty() {
                                "System Default".to_owned()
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
                                if ui.selectable_label(selected, label).clicked() {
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

                    ui.label("Mute When Unfocused (s_muteWhenUnfocused)");
                    if ui
                        .checkbox(&mut draft.mute_when_unfocused, "Enabled")
                        .changed()
                    {
                        let _ = cvars.set_bool("s_muteWhenUnfocused", draft.mute_when_unfocused);
                    }
                    ui.end_row();

                    ui.label("Mute When Minimized (s_muteWhenMinimized)");
                    if ui
                        .checkbox(&mut draft.mute_when_minimized, "Enabled")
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
fn render_gameplay_audio(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    use crate::ui::damage::{
        HITSOUNDS_NOBODYSHOT, HITSOUNDS_NOHEADSHOT, HITSOUNDS_NOTEAMSHOT, HITSOUNDS_ON,
    };
    et_subwindow(ui, "GAMEPLAY AUDIO", |ui| {
        egui::Grid::new("settings_audio_gameplay_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Hit Sounds (cg_hitSounds)");
                ui.horizontal_wrapped(|ui| {
                    let flags = cvars.get_i32("cg_hitSounds").unwrap_or(HITSOUNDS_ON);
                    let mut on = flags & HITSOUNDS_ON != 0;
                    if ui.checkbox(&mut on, "Enabled").changed() {
                        let next = if on {
                            flags | HITSOUNDS_ON
                        } else {
                            flags & !HITSOUNDS_ON
                        };
                        let _ = cvars.set_i32("cg_hitSounds", next);
                    }
                    ui.add_enabled_ui(on, |ui| {
                        cvar_bit_inverted(ui, cvars, "cg_hitSounds", HITSOUNDS_NOBODYSHOT, "Body");
                        cvar_bit_inverted(ui, cvars, "cg_hitSounds", HITSOUNDS_NOHEADSHOT, "Head");
                        cvar_bit_inverted(ui, cvars, "cg_hitSounds", HITSOUNDS_NOTEAMSHOT, "Team");
                    });
                });
                ui.end_row();

                ui.label("Announcer (cg_announcer)");
                cvar_checkbox(ui, cvars, "cg_announcer", "Enabled");
                ui.end_row();

                ui.label("Voice Chats (cg_voiceChats)");
                cvar_checkbox(ui, cvars, "cg_voiceChats", "Play voice chats");
                ui.end_row();

                ui.label("Voice Chat Text (cg_voiceText)");
                cvar_checkbox(ui, cvars, "cg_voiceText", "Show text");
                ui.end_row();

                ui.label("Team Voice Only (cg_teamVoiceChatsOnly)");
                cvar_checkbox(ui, cvars, "cg_teamVoiceChatsOnly", "Team only");
                ui.end_row();

                ui.label("Reinforcement Warning (cg_reinforceWarningAudio)");
                cvar_checkbox(ui, cvars, "cg_reinforceWarningAudio", "Beep");
                ui.end_row();

                ui.label("Warning Time (cg_reinforceWarningTime)");
                ui.horizontal(|ui| {
                    cvar_slider_i32(ui, cvars, "cg_reinforceWarningTime", 0..=30);
                    ui.label(
                        egui::RichText::new("s before respawn (0 = off)")
                            .size(11.0)
                            .color(egui_colors::TEXT_MUTED),
                    );
                });
                ui.end_row();
            });
    });
}

/// Window mode choice of the Display tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayWindowMode {
    /// `r_fullscreen 0; r_noborder 0`.
    Windowed,
    /// `r_fullscreen 0; r_noborder 1`.
    Borderless,
    /// `r_fullscreen 1`.
    Fullscreen,
}

/// Unapplied Display tab values.
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayDraft {
    /// `r_mode`.
    pub mode: i32,
    /// `r_customwidth`.
    pub custom_width: u32,
    /// `r_customheight`.
    pub custom_height: u32,
    /// Window mode.
    pub window_mode: DisplayWindowMode,
    /// Monitor index (`r_windowLocation`).
    pub monitor: usize,
    /// `r_centerWindow`.
    pub center: bool,
    /// `r_scale`.
    pub scale: f32,
}

impl DisplayDraft {
    /// Reads the current display cvars.
    #[must_use]
    pub fn from_cvars(reg: &CvarRegistry) -> Self {
        let v = VideoSettings::from_cvars(reg);
        Self {
            mode: v.mode,
            custom_width: v.custom.0,
            custom_height: v.custom.1,
            window_mode: if v.fullscreen {
                DisplayWindowMode::Fullscreen
            } else if v.noborder {
                DisplayWindowMode::Borderless
            } else {
                DisplayWindowMode::Windowed
            },
            monitor: v.monitor,
            center: v.center,
            scale: v.scale,
        }
    }

    /// Writes the draft to the display cvars.
    pub fn write_cvars(&self, reg: &mut CvarRegistry) {
        let _ = reg.set_i32("r_mode", self.mode);
        let _ = reg.set("r_customwidth", &self.custom_width.to_string());
        let _ = reg.set("r_customheight", &self.custom_height.to_string());
        let (fullscreen, noborder) = match self.window_mode {
            DisplayWindowMode::Windowed => (0, 0),
            DisplayWindowMode::Borderless => (0, 1),
            DisplayWindowMode::Fullscreen => (1, 0),
        };
        let _ = reg.set_i32("r_fullscreen", fullscreen);
        let _ = reg.set_i32("r_noborder", noborder);
        let _ = reg.set_i32("r_centerWindow", i32::from(self.center));
        let (monitor, x, y) = parse_window_location(reg.get_str("r_windowLocation").unwrap_or(""));
        let location = if monitor == self.monitor {
            format!("{monitor},{x},{y}")
        } else {
            format!("{},-1,-1", self.monitor)
        };
        let _ = reg.set("r_windowLocation", &location);
        let _ = reg.set("r_scale", &format!("{:.2}", self.scale.clamp(0.2, 4.0)));
    }
}

pub(super) fn monitor_names(
    monitors: &Query<(
        Entity,
        &bevy::window::Monitor,
        Has<bevy::window::PrimaryMonitor>,
    )>,
) -> Vec<String> {
    let ordered = video::order_monitors(
        monitors
            .iter()
            .map(|(e, m, primary)| (e, m.physical_position, primary))
            .collect(),
    );
    ordered
        .into_iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let (_, m, primary) = monitors.get(e).ok()?;
            Some(format!(
                "{i}: {} ({}x{}){}",
                m.name.as_deref().unwrap_or("Display"),
                m.physical_width,
                m.physical_height,
                if primary { " — primary" } else { "" }
            ))
        })
        .collect()
}

/// Connection presets: `(label, rate, snaps, cl_maxpackets)`.
pub const NETWORK_PRESETS: &[(&str, i32, i32, i32)] = &[
    ("Modem", 5000, 20, 30),
    ("ISDN", 10000, 20, 40),
    ("DSL / Cable", 25000, 20, 60),
    ("Fibre / LAN", 90000, 40, 125),
];

/// Applies a [`NETWORK_PRESETS`] entry.
pub fn apply_network_preset(reg: &mut CvarRegistry, index: usize) {
    if let Some(&(_, rate, snaps, maxpackets)) = NETWORK_PRESETS.get(index) {
        let _ = reg.set_i32("rate", rate);
        let _ = reg.set_i32("snaps", snaps);
        let _ = reg.set_i32("cl_maxpackets", maxpackets);
    }
}

#[allow(clippy::too_many_lines)]
pub(super) fn render_display_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
    mut video: Option<&mut VideoState>,
    now: f64,
    monitors: &[String],
) {
    let display = draft
        .display
        .get_or_insert_with(|| DisplayDraft::from_cvars(cvars));

    et_subwindow(ui, "RESOLUTION & WINDOW", |ui| {
        egui::Grid::new("settings_display_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                let is_borderless = display.window_mode == DisplayWindowMode::Borderless;
                let borderless_tip = "Borderless Fullscreen always fills the selected monitor.";

                ui.label("Window mode");
                ui.horizontal(|ui| {
                    ui.radio_value(
                        &mut display.window_mode,
                        DisplayWindowMode::Windowed,
                        "Windowed",
                    );
                    ui.radio_value(
                        &mut display.window_mode,
                        DisplayWindowMode::Borderless,
                        "Borderless Fullscreen",
                    );
                    ui.radio_value(
                        &mut display.window_mode,
                        DisplayWindowMode::Fullscreen,
                        "Fullscreen",
                    );
                });
                ui.end_row();

                ui.label("Resolution (r_mode)");
                ui.add_enabled_ui(!is_borderless, |ui| {
                    egui::ComboBox::from_id_salt("settings_r_mode")
                        .selected_text(if is_borderless {
                            mode_label(-2)
                        } else {
                            mode_label(display.mode)
                        })
                        .width(220.0)
                        .show_ui(ui, |ui| {
                            for mode in -2..=20 {
                                ui.selectable_value(&mut display.mode, mode, mode_label(mode));
                            }
                        });
                })
                .response
                .on_disabled_hover_text(borderless_tip);
                ui.end_row();

                if !is_borderless && display.mode == -1 {
                    ui.label("Custom size");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut display.custom_width).range(320..=7680));
                        ui.label("x");
                        ui.add(egui::DragValue::new(&mut display.custom_height).range(240..=4320));
                    });
                    ui.end_row();
                }

                ui.label("Monitor");
                let current = monitors
                    .get(display.monitor)
                    .cloned()
                    .unwrap_or_else(|| format!("{}", display.monitor));
                egui::ComboBox::from_id_salt("settings_monitor")
                    .selected_text(current)
                    .width(220.0)
                    .show_ui(ui, |ui| {
                        for (i, name) in monitors.iter().enumerate() {
                            ui.selectable_value(&mut display.monitor, i, name);
                        }
                    });
                ui.end_row();

                ui.label("Center window (r_centerWindow)");
                ui.add_enabled_ui(display.window_mode == DisplayWindowMode::Windowed, |ui| {
                    ui.checkbox(&mut display.center, "");
                })
                .response
                .on_disabled_hover_text("Only applies in Windowed mode.");
                ui.end_row();

                ui.label("Render scale (r_scale)");
                ui.add(egui::Slider::new(&mut display.scale, 0.2..=4.0))
                    .on_hover_text("Scales display/render resolution factor (HiDPI / scaling).");
                ui.end_row();
            });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let changed = *display != DisplayDraft::from_cvars(cvars);
            ui.add_enabled_ui(changed, |ui| {
                if et_primary_button(ui, "APPLY", egui::vec2(92.0, 24.0)).clicked() {
                    let previous = snapshot_video_cvars(cvars);
                    display.write_cvars(cvars);
                    if let Some(video) = video.as_deref_mut() {
                        video.begin_change(cvars, previous, now);
                    }
                }
            });
            if et_button(ui, "VID_RESTART", egui::vec2(110.0, 24.0)).clicked()
                && let Some(video) = video
            {
                video.request_vid_restart(cvars);
            }
            if et_cancel_button(ui, "RESET", egui::vec2(82.0, 24.0)).clicked() {
                *display = DisplayDraft::from_cvars(cvars);
            }
        });
        ui.label(
            egui::RichText::new(format!(
                "Changes revert after {} s unless you keep them.",
                video::CONFIRM_SECONDS
            ))
            .size(11.5)
            .color(egui_colors::TEXT_MUTED),
        );
    });

    ui.add_space(6.0);

    et_subwindow(ui, "INTERFACE SCALING (LIVE)", |ui| {
        egui::Grid::new("settings_ui_scale_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                let raw_scale = cvars.get_f32("ui_scale").unwrap_or(0.0);
                let mut auto = !(raw_scale.is_finite() && raw_scale > 0.0);
                let current_zoom = ui.ctx().zoom_factor();

                ui.label("Menu / UI Scale (ui_scale)");
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(&mut auto, "Auto")
                        .on_hover_text(
                            "Automatically scales menus for 1440p, ultrawide, and 4K displays.",
                        )
                        .changed()
                    {
                        if auto {
                            let _ = cvars.set_f32("ui_scale", 0.0);
                        } else {
                            let snapped = ((current_zoom * 20.0).round() / 20.0)
                                .clamp(crate::ui::UI_SCALE_MIN, crate::ui::UI_SCALE_MAX);
                            let _ = cvars.set("ui_scale", &format!("{snapped:.2}"));
                        }
                    }
                    let mut manual = if auto { current_zoom } else { raw_scale }
                        .clamp(crate::ui::UI_SCALE_MIN, crate::ui::UI_SCALE_MAX);
                    let slider = ui.add(
                        egui::Slider::new(
                            &mut manual,
                            crate::ui::UI_SCALE_MIN..=crate::ui::UI_SCALE_MAX,
                        )
                        .step_by(0.05)
                        .fixed_decimals(2)
                        .suffix("x"),
                    );
                    if slider.changed() {
                        let _ = cvars.set("ui_scale", &format!("{manual:.2}"));
                    }
                    let pct = (current_zoom * 100.0).round() as i32;
                    let note = if auto {
                        format!("{pct}% (Auto)")
                    } else {
                        format!("{pct}%")
                    };
                    ui.label(
                        egui::RichText::new(note)
                            .monospace()
                            .size(11.0)
                            .color(egui_colors::TEXT_MUTED),
                    );
                });
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, "FRAME PACING", |ui| {
        egui::Grid::new("settings_pacing_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Vertical sync (r_swapInterval)");
                cvar_checkbox(ui, cvars, "r_swapInterval", "Enabled");
                ui.end_row();
                ui.label("Render FPS cap (r_maxfps)");
                ui.horizontal(|ui| {
                    cvar_choice(
                        ui,
                        cvars,
                        "r_maxfps",
                        &[
                            ("60", 60),
                            ("120", 120),
                            ("144", 144),
                            ("240", 240),
                            ("360", 360),
                            ("Unlimited", 0),
                        ],
                    );
                    cvar_slider_i32(ui, cvars, "r_maxfps", 0..=1000);
                });
                ui.end_row();
                ui.label("Physics / Tick rate (com_maxfps)");
                ui.horizontal(|ui| {
                    cvar_choice(
                        ui,
                        cvars,
                        "com_maxfps",
                        &[
                            ("43", 43),
                            ("76", 76),
                            ("125", 125),
                            ("250", 250),
                            ("333", 333),
                            ("Unlimited", 0),
                        ],
                    );
                    cvar_slider_i32(ui, cvars, "com_maxfps", 0..=1000);
                });
                ui.end_row();
            });
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(
                "Decoupled: rendering interpolates smoothly up to Render FPS while physics and server usercmds stay locked to com_maxfps.",
            )
            .size(11.0)
            .color(egui_colors::TEXT_MUTED),
        );
    });

    ui.add_space(6.0);

    et_subwindow(ui, "GAMMA CALIBRATION", |ui| {
        egui::Grid::new("settings_gamma_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Gamma (r_gamma)");
                cvar_slider_f32(ui, cvars, "r_gamma", 0.5..=3.0);
                ui.end_row();
                ui.label("Intensity (r_intensity)");
                cvar_slider_f32(ui, cvars, "r_intensity", 1.0..=1.5);
                ui.end_row();
            });
        let gamma = cvars.get_f32("r_gamma").unwrap_or(1.0).clamp(0.5, 3.0);
        ui.label(
            egui::RichText::new(
                "Raise gamma until the left square is barely visible and the right one is not washed out.",
            )
            .size(11.5)
            .color(egui_colors::TEXT_MUTED),
        );
        let (rect, _) = ui.allocate_exact_size(egui::vec2(300.0, 60.0), egui::Sense::hover());
        let shade = |v: f32| {
            let g = (v.powf(1.0 / gamma) * 255.0).round().clamp(0.0, 255.0) as u8;
            egui::Color32::from_gray(g)
        };
        ui.painter().rect_filled(rect, 0.0, egui::Color32::BLACK);
        let w = rect.width() / 2.0;
        for (i, (outer, inner)) in [(0.0, 0.02), (1.0, 0.92)].into_iter().enumerate() {
            let r = egui::Rect::from_min_size(
                rect.min + egui::vec2(w * i as f32, 0.0),
                egui::vec2(w, rect.height()),
            );
            ui.painter().rect_filled(r, 0.0, shade(outer));
            ui.painter().rect_filled(r.shrink(18.0), 0.0, shade(inner));
        }
    });
}

pub(super) fn render_network_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "CONNECTION PRESETS", |ui| {
        ui.horizontal_wrapped(|ui| {
            for (i, (label, ..)) in NETWORK_PRESETS.iter().enumerate() {
                if et_button(ui, label, egui::vec2(106.0, 22.0)).clicked() {
                    apply_network_preset(cvars, i);
                }
            }
        });
    });
    ui.add_space(6.0);
    et_subwindow(ui, "NETWORK TUNING", |ui| {
        egui::Grid::new("settings_net_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Rate (bytes/s)");
                cvar_slider_i32(ui, cvars, "rate", 4000..=90000);
                ui.end_row();
                ui.label("Snapshots (snaps)");
                cvar_slider_i32(ui, cvars, "snaps", 10..=40);
                ui.end_row();
                ui.label("Max packets (cl_maxpackets)");
                cvar_slider_i32(ui, cvars, "cl_maxpackets", 15..=125);
                ui.end_row();
                ui.label("Time nudge (cl_timeNudge)");
                cvar_slider_i32(ui, cvars, "cl_timeNudge", -50..=50);
                ui.end_row();
                ui.label("Packet duplication (cl_packetdup)");
                cvar_choice(
                    ui,
                    cvars,
                    "cl_packetdup",
                    &[("No", 0), ("x1", 1), ("x2", 2)],
                );
                ui.end_row();
            });
    });
}

pub(super) fn render_downloads_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "SERVER AUTODOWNLOADS", |ui| {
        cvar_checkbox(
            ui,
            cvars,
            "cl_allowDownload",
            "Download missing server files (cl_allowDownload)",
        );
        cvar_checkbox(
            ui,
            cvars,
            "cl_wwwDownload",
            "Use HTTP downloads when offered (cl_wwwDownload)",
        );
        cvar_checkbox(
            ui,
            cvars,
            "cl_mirrorFallback",
            "Fall back to community mirrors (cl_mirrorFallback)",
        );
    });
    ui.add_space(6.0);
    crate::ui::update::render_options_update_section(ui, cvars);
}

pub(super) fn render_screenshots_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "SCREENSHOTS & DEMOS", |ui| {
        egui::Grid::new("settings_shot_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Format (r_screenshotFormat)");
                cvar_choice(
                    ui,
                    cvars,
                    "r_screenshotFormat",
                    &[
                        ("TGA (lossless)", 0),
                        ("JPEG (lossy)", 1),
                        ("PNG (lossless)", 2),
                    ],
                );
                ui.end_row();
                ui.label("JPEG quality");
                cvar_slider_i32(ui, cvars, "r_screenshotJpegQuality", 1..=100);
                ui.end_row();
                ui.label("Automatic screenshot at round end");
                let mut flags = cvars.get_i32("cg_autoAction").unwrap_or(0);
                let mut on = flags & 2 != 0;
                if ui.checkbox(&mut on, "cg_autoAction & 2").changed() {
                    flags = if on { flags | 2 } else { flags & !2 };
                    let _ = cvars.set_i32("cg_autoAction", flags);
                }
                ui.end_row();
                ui.label("Per-map folders (cg_autoFolders)");
                cvar_checkbox(ui, cvars, "cg_autoFolders", "Enabled");
                ui.end_row();
            });
    });
}

pub(super) fn render_console_tab(ui: &mut egui::Ui, cvars: &mut CvarRegistry) {
    et_subwindow(ui, "DROP-DOWN CONSOLE", |ui| {
        egui::Grid::new("settings_console_grid")
            .num_columns(2)
            .spacing([20.0, 8.0])
            .show(ui, |ui| {
                ui.label("Text scale (con_scale)");
                cvar_slider_f32(ui, cvars, "con_scale", 0.5..=3.0);
                ui.end_row();
                ui.label("Height (con_defaultHeight)");
                cvar_slider_f32(ui, cvars, "con_defaultHeight", 0.1..=1.0);
                ui.end_row();
                ui.label("Open speed (con_openspeed)");
                cvar_slider_f32(ui, cvars, "con_openspeed", 1.0..=10.0);
                ui.end_row();
                ui.label("Draw notify lines (con_drawnotify)");
                cvar_checkbox(ui, cvars, "con_drawnotify", "Enabled");
                ui.end_row();
                ui.label("Notify time (con_notifytime)");
                cvar_slider_f32(ui, cvars, "con_notifytime", 0.0..=15.0);
                ui.end_row();
                ui.label("Notify lines (con_numNotifies)");
                cvar_slider_i32(ui, cvars, "con_numNotifies", 0..=10);
                ui.end_row();
                ui.label("Clear input on close (con_autoclear)");
                cvar_checkbox(ui, cvars, "con_autoclear", "Enabled");
                ui.end_row();
                ui.label("Unknown commands chat (con_autochat)");
                cvar_checkbox(ui, cvars, "con_autochat", "Enabled");
                ui.end_row();
            });
    });
}
