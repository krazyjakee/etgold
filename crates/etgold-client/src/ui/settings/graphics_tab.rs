//! SYSTEM > Graphics and Display pages.

use super::*;

const fn anti_aliasing_label(mode: RenderAntiAliasing) -> &'static str {
    match mode {
        RenderAntiAliasing::Off => "Off",
        RenderAntiAliasing::Fxaa => "FXAA",
        RenderAntiAliasing::Msaa4x => "MSAA 4x",
    }
}

pub(super) fn render_graphics_tab(
    ui: &mut egui::Ui,
    draft: &mut SettingsDraft,
    cvars: &mut CvarRegistry,
    preset_writer: &mut MessageWriter<GraphicsPresetChangedEvent>,
    hardware_profile: Option<&HardwareProfileState>,
    mut render_settings: Option<&mut ResMut<'_, RenderSettings>>,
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

    let mut auto_detect_clicked = false;
    et_subwindow_with_header(
        ui,
        "HARDWARE PROFILE",
        |ui| {
            let probed = hardware_profile.is_some_and(|hp| hp.snapshot.gpu.probed);
            let resp = ui
                .add_enabled_ui(probed, |ui| {
                    et_primary_button(ui, "AUTO-DETECT RECOMMENDED", egui::vec2(188.0, 16.0))
                })
                .inner
                .on_disabled_hover_text("GPU hardware probe is unavailable in this session.");
            if resp.clicked() {
                auto_detect_clicked = true;
            }
        },
        |ui| {
            if let Some(hp) = hardware_profile
                && hp.snapshot.gpu.probed
            {
                let rec = &hp.recommendation;
                let adapter = hp.snapshot.gpu.adapter_summary();
                let device_kind = hp.snapshot.gpu.device_type.label();
                let display = &hp.snapshot.display;
                let mut host_parts = vec![format!("{} threads", hp.snapshot.host.cpu_threads)];
                if let Some(ram_mib) = hp.snapshot.host.system_memory_mib {
                    let ram_gib = (ram_mib as f64 / 1024.0).round() as u64;
                    host_parts.push(format!("{ram_gib} GiB RAM"));
                }
                let display_text = format!(
                    "{}x{} ({:.2}x scale) · {}",
                    display.physical_width,
                    display.physical_height,
                    display.scale_factor,
                    host_parts.join(", "),
                );
                egui::Grid::new("settings_hardware_profile_grid")
                    .num_columns(2)
                    .spacing([16.0, 4.0])
                    .show(ui, |ui| {
                        ui.label(
                            egui::RichText::new("Detected Adapter")
                                .size(11.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                        ui.label(
                            egui::RichText::new(format!("{adapter} [{device_kind}]"))
                                .monospace()
                                .size(11.5),
                        );
                        ui.end_row();

                        ui.label(
                            egui::RichText::new("Display & Host")
                                .size(11.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                        ui.label(egui::RichText::new(display_text).monospace().size(11.5));
                        ui.end_row();

                        ui.label(
                            egui::RichText::new("Recommendation")
                                .size(11.5)
                                .color(egui_colors::TEXT_MUTED),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "{} Tier — {}",
                                rec.tier.label(),
                                rec.summary
                            ))
                            .strong()
                            .size(11.5)
                            .color(egui_colors::ACCENT_GOLD),
                        );
                        ui.end_row();
                    });
                ui.add_space(2.0);
                ui.label(
                    egui::RichText::new(&rec.reason)
                        .size(11.0)
                        .color(egui_colors::TEXT_MUTED),
                );
            } else {
                ui.label(
                    egui::RichText::new(
                        "Hardware profile pending or unavailable (headless session).",
                    )
                    .size(11.5)
                    .color(egui_colors::TEXT_MUTED),
                );
            }
        },
    );
    if auto_detect_clicked && let Some(hp) = hardware_profile {
        let applied = draft.apply_hardware_recommendation(&hp.recommendation, cvars);
        if let Some(rs) = render_settings.as_deref_mut() {
            apply_recommendation_to_render_settings(&hp.recommendation, rs);
        }
        if matches!(applied, GraphicsPreset::EtGold | GraphicsPreset::Classic) {
            preset_writer.write(GraphicsPresetChangedEvent(applied));
        }
    }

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
                        .selected_text(anti_aliasing_label(aa))
                        .show_ui(ui, |ui| {
                            for mode in [
                                RenderAntiAliasing::Off,
                                RenderAntiAliasing::Fxaa,
                                RenderAntiAliasing::Msaa4x,
                            ] {
                                if ui
                                    .selectable_value(&mut aa, mode, anti_aliasing_label(mode))
                                    .changed()
                                {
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

    ui.add_space(6.0);

    let classic_active = render_settings
        .as_deref()
        .map_or(draft.preset == GraphicsPreset::Classic, |rs| {
            rs.preset == VisualPreset::Classic
        });
    et_subwindow(ui, "ET GOLD ENHANCEMENTS", |ui| {
        if classic_active {
            ui.label(
                egui::RichText::new(
                    "Classic preset keeps pure SDR stock parity — switch to ET Gold to customize enhancements.",
                )
                .size(11.0)
                .color(egui_colors::ACCENT_GOLD),
            );
            ui.add_space(4.0);
        }
        ui.add_enabled_ui(!classic_active, |ui| {
            egui::Grid::new("settings_gfx_graduated_grid")
                .num_columns(2)
                .spacing([20.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Sky IBL Reflections")
                        .on_hover_text("HDR sky cubemap & interior bounce (r_expIbl)");
                    let mut ibl = draft.graduated.ibl;
                    if ui
                        .checkbox(&mut ibl, "HDR sky reflections & interior bounce")
                        .changed()
                    {
                        draft.set_graduated_ibl(ibl, cvars);
                    }
                    ui.end_row();

                    ui.label("Directional Model Lighting")
                        .on_hover_text("Directional BSP lightgrid shading (r_expDirLightgrid)");
                    let mut dir_lg = draft.graduated.dir_lightgrid;
                    if ui
                        .checkbox(&mut dir_lg, "BSP lightgrid shading on characters & props")
                        .changed()
                    {
                        draft.set_graduated_dir_lightgrid(dir_lg, cvars);
                    }
                    ui.end_row();

                    ui.label("Surface Micro-Detail")
                        .on_hover_text("Close-range triplanar micro-detail (r_expMicroDetail)");
                    let mut micro = draft.graduated.micro_detail;
                    if ui
                        .checkbox(&mut micro, "Close-range triplanar micro-detail")
                        .changed()
                    {
                        draft.set_graduated_micro_detail(micro, cvars);
                    }
                    ui.end_row();

                    ui.label("Rain Wetness & Puddles").on_hover_text(
                        "SkyCeilingMap rain sheen & ripples on rain maps (r_expWeatherSurfaces)",
                    );
                    let mut weather = draft.graduated.weather_surfaces;
                    if ui
                        .checkbox(&mut weather, "Rain wetness & ripples on rain maps")
                        .changed()
                    {
                        draft.set_graduated_weather_surfaces(weather, cvars);
                    }
                    ui.end_row();

                    ui.label("Foliage Sway").on_hover_text(
                        "Wind sway & sun backlight on plants and banners (r_expFoliage)",
                    );
                    let mut foliage = draft.graduated.foliage;
                    if ui
                        .checkbox(&mut foliage, "Wind sway on plants & banners")
                        .changed()
                    {
                        draft.set_graduated_foliage(foliage, cvars);
                    }
                    ui.end_row();

                    ui.label("Alpha-Cutout Sun Shadows").on_hover_text(
                        "Alpha-cutout foliage & fence sun shadows (r_expAlphaShadows)",
                    );
                    let mut alpha = draft.graduated.alpha_shadows;
                    if ui
                        .checkbox(&mut alpha, "Alpha-cutout foliage & fence sun shadows")
                        .changed()
                    {
                        draft.set_graduated_alpha_shadows(alpha, cvars);
                    }
                    ui.end_row();

                    ui.label("Shadow Filtering")
                        .on_hover_text("Directional shadow softness filter (r_expShadowFilter)");
                    let mut sf = draft.graduated.shadow_filter;
                    egui::ComboBox::from_id_salt("settings_gfx_shadow_filter_combo")
                        .selected_text(sf.label())
                        .show_ui(ui, |ui| {
                            for mode in VisualLabShadowFilter::ALL {
                                if ui.selectable_value(&mut sf, mode, mode.label()).changed() {
                                    draft.set_graduated_shadow_filter(sf, cvars);
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("Cosmetic PBR Sidecars").on_hover_text(
                        "Auto-load installed *_n/*_r/*_m/*_h/*_ao/*_orm packs outside sv_pure \
                         (r_expPbrSidecars, map reload)",
                    );
                    let mut sidecars = draft.graduated.pbr_sidecars;
                    if ui
                        .checkbox(&mut sidecars, "Auto-load installed PBR sidecars (reload)")
                        .changed()
                    {
                        draft.set_graduated_pbr_sidecars(sidecars, cvars);
                    }
                    ui.end_row();

                    ui.label("HD Texture Streaming").on_hover_text(
                        "Stream distant HD textures at lower mips within a VRAM budget \
                         (r_textureStreaming, r_textureVramBudgetMb)",
                    );
                    let auto_mb = hardware_profile.map_or(1024, |hp| {
                        hp.recommendation.tier.auto_texture_vram_budget_mb()
                    });
                    let budget_label = |mb: u32| -> String {
                        if mb == 0 {
                            format!("Auto ({auto_mb} MiB)")
                        } else {
                            format!("{mb} MiB")
                        }
                    };
                    ui.horizontal_wrapped(|ui| {
                        let mut streaming = draft.texture_streaming;
                        if ui
                            .checkbox(&mut streaming, "Distance mip streaming")
                            .changed()
                        {
                            draft.set_texture_streaming(streaming, cvars);
                        }
                        ui.add_enabled_ui(draft.texture_streaming, |ui| {
                            let mut budget = draft.texture_vram_budget_mb;
                            egui::ComboBox::from_id_salt("settings_gfx_vram_budget_combo")
                                .selected_text(budget_label(budget))
                                .show_ui(ui, |ui| {
                                    for &opt in TEXTURE_VRAM_BUDGET_OPTIONS_MB {
                                        if ui
                                            .selectable_value(&mut budget, opt, budget_label(opt))
                                            .changed()
                                        {
                                            draft.set_texture_vram_budget_mb(budget, cvars);
                                        }
                                    }
                                });
                        });
                    });
                    ui.end_row();
                });
        });
    });

    if open_visual_lab {
        switch_tab(draft, SettingsTab::VisualLab, cvars);
    }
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
