//! Options page for Visual Lab controls and map diagnostics.

use bevy_egui::egui;
use etgold_cvar::CvarRegistry;

use crate::render::VisualPreset;
use crate::render::visual_lab::{
    FeatureStatus, VisualLabAaMode, VisualLabConfig, VisualLabDiagnostics, VisualLabMoodPreset,
    VisualLabShadowFilter, reset_all_visual_lab_cvars, toggle_map_disabled_in_cvars,
};
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_subwindow, et_subwindow_with_header,
};

fn feature_status_color(status: FeatureStatus) -> egui::Color32 {
    match status {
        FeatureStatus::Active => egui::Color32::from_rgb(120, 200, 110),
        FeatureStatus::Bypassed => egui_colors::ACCENT_GOLD,
        FeatureStatus::Idle => egui_colors::TEXT_MUTED,
        FeatureStatus::PendingReload => egui::Color32::from_rgb(110, 170, 230),
    }
}

pub(super) fn render_visual_lab_tab(
    ui: &mut egui::Ui,
    cvars: &mut CvarRegistry,
    diag: &VisualLabDiagnostics,
    active_preset: VisualPreset,
) {
    let mut cfg = VisualLabConfig::from_registry(cvars);
    let mut reset_clicked = false;
    let map_name_opt = (!diag.map_name.is_empty()).then_some(diag.map_name.as_str());
    let map_opted_out = cfg.is_map_disabled(map_name_opt);

    et_subwindow_with_header(
        ui,
        "VISUAL LAB — EXPERIMENTAL ENHANCEMENTS & GRADUATED TUNING",
        |ui| {
            if et_cancel_button(ui, "RESET DEFAULTS", egui::vec2(126.0, 16.0)).clicked() {
                reset_clicked = true;
            }
        },
        |ui| {
            ui.label(
                egui::RichText::new(
                    "Core calibrated enhancements are active by default in ET Gold (configure in System -> Graphics). Experimental opt-in features stay Off by default behind r_expEnabled. Everything is 100% copyright-safe and strictly bypassed under Classic.",
                )
                .size(11.0)
                .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(4.0);

            let exp_count = cfg.experimental_feature_count();
            let grad_count = cfg.graduated_feature_count();
            ui.horizontal_wrapped(|ui| {
                if ui
                    .checkbox(
                        &mut cfg.enabled,
                        egui::RichText::new(format!(
                            "Enable Experimental Master Switch (r_expEnabled) — {exp_count} experimental, {grad_count} ET Gold active",
                        ))
                        .strong(),
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expEnabled", cfg.enabled);
                }

                if let Some(map_name) = map_name_opt {
                    let btn_label = if map_opted_out {
                        format!("RE-ENABLE FOR '{map_name}'")
                    } else {
                        format!("DISABLE FOR '{map_name}'")
                    };
                    if et_button(ui, &btn_label, egui::vec2(170.0, 20.0)).clicked() {
                        let _ = toggle_map_disabled_in_cvars(cvars, map_name);
                        cfg = VisualLabConfig::from_registry(cvars);
                    }
                }
            });

            if active_preset == VisualPreset::Classic {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(
                        "Classic preset is active — all Visual Lab effects are bypassed for stock parity.",
                    )
                    .size(11.0)
                    .color(egui_colors::ACCENT_GOLD),
                );
            } else if map_opted_out {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(format!(
                        "Current map '{}' is listed in r_expDisabledMaps — Visual Lab effects are paused on this map.",
                        diag.map_name
                    ))
                    .size(11.0)
                    .color(egui_colors::ACCENT_GOLD),
                );
            }
        },
    );

    if reset_clicked {
        reset_all_visual_lab_cvars(cvars);
        cfg = VisualLabConfig::from_registry(cvars);
    }

    ui.add_space(6.0);

    et_subwindow(ui, "CUSTOM-MAP LIVE DIAGNOSTICS", |ui| {
        egui::Grid::new("settings_vlab_diag_grid")
            .num_columns(2)
            .spacing([18.0, 4.0])
            .show(ui, |ui| {
                ui.label("Loaded Map / Perf");
                let map_lbl = if diag.map_name.is_empty() {
                    "(No map loaded)".to_owned()
                } else {
                    diag.map_name.clone()
                };
                ui.label(
                    egui::RichText::new(format!(
                        "{map_lbl}  |  {:.0} FPS ({:.2} ms)",
                        diag.smoothed_fps, diag.frame_time_ms
                    ))
                    .color(egui_colors::ACCENT_GOLD),
                );
                ui.end_row();

                ui.label("Visual Lab Frame-Time Delta");
                ui.label(
                    egui::RichText::new(diag.frame_delta.summary(diag.effective_active)).size(11.0),
                );
                ui.end_row();

                ui.label("Detected Map Traits");
                ui.label(
                    egui::RichText::new(format!(
                        "Sky: {} | Sun: {} | Fog: {} | Lightgrid: {} | Weather: {:?}",
                        if diag.has_sky_portal {
                            "3D Portal"
                        } else if diag.has_farbox {
                            "Farbox"
                        } else if diag.has_sky_shader {
                            "Cloud/Shader"
                        } else {
                            "None"
                        },
                        if diag.has_sun { "q3map_sun" } else { "None" },
                        if diag.has_fog { "Yes" } else { "No" },
                        if diag.has_lightgrid { "Yes" } else { "Empty" },
                        diag.weather_kind,
                    ))
                    .size(11.0),
                );
                ui.end_row();

                ui.label("IBL / Patches / Sidecars");
                ui.label(
                    egui::RichText::new(format!(
                        "IBL: {} | Patches: {} (subdiv {}) | Sidecars hit: {}",
                        diag.ibl_mode.label(),
                        diag.patch_count,
                        diag.patch_subdivisions_used,
                        diag.sidecar_hits,
                    ))
                    .size(11.0),
                );
                ui.end_row();
            });

        ui.add_space(4.0);
        if diag.feature_notes.is_empty() {
            ui.label(
                egui::RichText::new("No experimental features enabled.")
                    .size(11.0)
                    .color(egui_colors::TEXT_MUTED),
            );
        } else {
            egui::Grid::new("settings_vlab_feature_notes_grid")
                .num_columns(3)
                .spacing([12.0, 2.0])
                .show(ui, |ui| {
                    for note in &diag.feature_notes {
                        ui.label(egui::RichText::new(note.label).size(11.0));
                        ui.label(
                            egui::RichText::new(note.status.label())
                                .size(11.0)
                                .strong()
                                .color(feature_status_color(note.status)),
                        );
                        ui.label(
                            egui::RichText::new(&note.note)
                                .size(11.0)
                                .color(egui_colors::TEXT_MUTED),
                        )
                        .on_hover_text(note.cvar);
                        ui.end_row();
                    }
                });
        }
    });

    ui.add_space(6.0);

    et_subwindow(ui, "LIGHTING & REFLECTIONS", |ui| {
        egui::Grid::new("settings_vlab_lighting_grid")
            .num_columns(2)
            .spacing([20.0, 6.0])
            .show(ui, |ui| {
                ui.label("Sky-Derived IBL Reflections (r_expIbl)");
                if ui
                    .checkbox(&mut cfg.ibl, "Runtime cubemap for metals, glass & water")
                    .changed()
                {
                    let _ = cvars.set_bool("r_expIbl", cfg.ibl);
                }
                ui.end_row();

                ui.label("IBL Intensity (r_expIblIntensity)");
                if ui
                    .add(egui::Slider::new(&mut cfg.ibl_intensity, 0.0..=2.0))
                    .changed()
                {
                    let _ = cvars.set("r_expIblIntensity", &format!("{:.2}", cfg.ibl_intensity));
                }
                ui.end_row();

                ui.label("Directional BSP Lightgrid (r_expDirLightgrid)");
                if ui
                    .checkbox(
                        &mut cfg.dir_lightgrid,
                        "Directional shading for players & viewmodels",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expDirLightgrid", cfg.dir_lightgrid);
                }
                ui.end_row();

                ui.label("Volumetric Sun Shafts (r_expVolumetricFog)");
                if ui
                    .checkbox(
                        &mut cfg.volumetric_fog,
                        "Shadowed god rays (auto-skips indoor/no-sun maps)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expVolumetricFog", cfg.volumetric_fog);
                }
                ui.end_row();

                ui.label("Volumetric Intensity (r_expVolumetricIntensity)");
                if ui
                    .add(egui::Slider::new(&mut cfg.volumetric_intensity, 0.0..=2.0))
                    .changed()
                {
                    let _ = cvars.set(
                        "r_expVolumetricIntensity",
                        &format!("{:.2}", cfg.volumetric_intensity),
                    );
                }
                ui.end_row();

                ui.label("Flame / Torch Flicker (r_expLightFlicker)");
                if ui
                    .checkbox(
                        &mut cfg.light_flicker,
                        "Organic flicker on fire & torch lights",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expLightFlicker", cfg.light_flicker);
                }
                ui.end_row();

                ui.label("Budgeted Local Shadows (r_expDynamicShadows)");
                if ui
                    .checkbox(
                        &mut cfg.dynamic_shadows,
                        "Point-light shadows on closest <=2 fire/combat lights",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expDynamicShadows", cfg.dynamic_shadows);
                }
                ui.end_row();

                ui.label("Local Volumetric Lights (r_expVolumetricLocalLights)");
                if ui
                    .checkbox(
                        &mut cfg.volumetric_local_lights,
                        "Volumetric haze on <=2 PVS-budgeted fire/combat lights (works indoors)",
                    )
                    .changed()
                {
                    let _ =
                        cvars.set_bool("r_expVolumetricLocalLights", cfg.volumetric_local_lights);
                }
                ui.end_row();

                ui.label("Night Lighting Realism (r_expNightLighting)");
                if ui
                    .add(egui::Slider::new(&mut cfg.night_lighting, 0.0..=1.0))
                    .on_hover_text(
                        "Night maps only (ET Gold): HDR lamp & window glow with bloom, in-air lamp \
                         haze, cool scotopic night vision, damp-ground lamp glints and gentle eye \
                         adaptation. 0 = off.",
                    )
                    .changed()
                {
                    let _ = cvars.set("r_expNightLighting", &format!("{:.2}", cfg.night_lighting));
                }
                ui.end_row();

                ui.label("Night Lamp Shadows (r_expLampShadows)");
                if ui
                    .checkbox(
                        &mut cfg.lamp_shadows,
                        "Model shadows from the <=2 nearest street lamps (night maps)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expLampShadows", cfg.lamp_shadows);
                }
                ui.end_row();

                ui.label("Alpha-Cutout Sun Shadows (r_expAlphaShadows)");
                if ui
                    .checkbox(
                        &mut cfg.alpha_shadows,
                        "Dappled sun shadows from fences, grates & foliage",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expAlphaShadows", cfg.alpha_shadows);
                }
                ui.end_row();

                ui.label("Shadow Filtering Mode (r_expShadowFilter)");
                let mut sf = cfg.shadow_filter;
                egui::ComboBox::from_id_salt("settings_vlab_shadow_filter_combo")
                    .selected_text(sf.label())
                    .show_ui(ui, |ui| {
                        for mode in VisualLabShadowFilter::ALL {
                            if ui.selectable_value(&mut sf, mode, mode.label()).changed() {
                                let _ = cvars.set("r_expShadowFilter", sf.cvar_value());
                            }
                        }
                    });
                ui.end_row();

                ui.label("Tinted Glass Projections (r_expTintedGlassShadows)");
                if ui
                    .checkbox(
                        &mut cfg.tinted_glass_shadows,
                        "Colored sunlight pools projected through stained glass",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expTintedGlassShadows", cfg.tinted_glass_shadows);
                }
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, "SURFACES & WEATHER", |ui| {
        egui::Grid::new("settings_vlab_surfaces_grid")
            .num_columns(2)
            .spacing([20.0, 6.0])
            .show(ui, |ui| {
                ui.label("Procedural Micro-Detail (r_expMicroDetail)");
                if ui
                    .checkbox(
                        &mut cfg.micro_detail,
                        "Close-up grain (skips decals, signs & >=1024px HD)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expMicroDetail", cfg.micro_detail);
                }
                ui.end_row();

                ui.label("Micro-Detail Strength (r_expMicroDetailStrength)");
                if ui
                    .add(egui::Slider::new(&mut cfg.micro_detail_strength, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set(
                        "r_expMicroDetailStrength",
                        &format!("{:.2}", cfg.micro_detail_strength),
                    );
                }
                ui.end_row();

                ui.label("Weather Wetness & Puddles (r_expWeatherSurfaces)");
                if ui
                    .checkbox(
                        &mut cfg.weather_surfaces,
                        "SkyCeilingMap rain sheen & ripples on rain maps",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expWeatherSurfaces", cfg.weather_surfaces);
                }
                ui.end_row();

                ui.label("Foliage Sway & Backlight (r_expFoliage)");
                if ui
                    .checkbox(
                        &mut cfg.foliage,
                        "Wind sway on nearby plants & banners, sun backlight on leaves",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expFoliage", cfg.foliage);
                }
                ui.end_row();

                ui.label("Ambient Biome Particles (r_expAmbientParticles)");
                if ui
                    .checkbox(
                        &mut cfg.ambient_particles,
                        "Snow spindrift, sunlit dust motes, low mist wisps & fire embers",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expAmbientParticles", cfg.ambient_particles);
                }
                ui.end_row();

                ui.label("Thermal Shimmer (r_expThermalShimmer)");
                if ui
                    .checkbox(
                        &mut cfg.thermal_shimmer,
                        "Depth-aware heat haze above fires/blasts & sunlit desert horizons",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expThermalShimmer", cfg.thermal_shimmer);
                }
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, "WATER & SKY", |ui| {
        egui::Grid::new("settings_vlab_water_grid")
            .num_columns(2)
            .spacing([20.0, 6.0])
            .show(ui, |ui| {
                ui.label("Realistic Water Splashes (r_expWaterSplashes)");
                if ui
                    .checkbox(
                        &mut cfg.water_splashes,
                        "Specular ripples, lacy churning foam & 3D liquid splash crowns",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expWaterSplashes", cfg.water_splashes);
                }
                ui.end_row();
                ui.label("Depth-Aware Water (r_expWaterDepth)");
                if ui
                    .checkbox(
                        &mut cfg.water_depth,
                        "Shoreline foam & Beer-Lambert depth absorption",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expWaterDepth", cfg.water_depth);
                }
                ui.end_row();

                ui.label("Water Mesh Subdivision (r_expWaterTessellation)");
                let mut wsub = i32::from(cfg.water_tessellation);
                if ui
                    .add(
                        egui::Slider::new(&mut wsub, 0..=2)
                            .text("0=Stock, 1=Medium, 2=High (map reload)"),
                    )
                    .changed()
                {
                    let _ = cvars.set_i32("r_expWaterTessellation", wsub);
                }
                ui.end_row();

                ui.label("Vertex Water Surface Waves (r_expWaterWaves)");
                if ui
                    .checkbox(
                        &mut cfg.water_waves,
                        "Animated Gerstner waves & ripples (edge-damped, visual-only)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expWaterWaves", cfg.water_waves);
                }
                ui.end_row();

                ui.label("Underwater FX & Ripple (r_expUnderwaterFx)");
                if ui
                    .checkbox(
                        &mut cfg.underwater_fx,
                        "Submerged lens ripple, sun shafts & bubbles (caustics disabled)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expUnderwaterFx", cfg.underwater_fx);
                }
                ui.end_row();

                ui.label("Screen-Space Reflections (r_expSsr)");
                if ui
                    .checkbox(&mut cfg.ssr, "SSR on water, ice, wet ground & smooth metal")
                    .changed()
                {
                    let _ = cvars.set_bool("r_expSsr", cfg.ssr);
                }
                ui.end_row();

                ui.label("Sky-to-Fog Horizon & Sun Halo (r_expSkyAtmosphere)");
                if ui
                    .checkbox(
                        &mut cfg.sky_atmosphere,
                        "Smooth horizon haze & q3map_sun glow (skips portals)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expSkyAtmosphere", cfg.sky_atmosphere);
                }
                ui.end_row();

                ui.label("Atmosphere / Mood Override (r_expMoodPreset)");
                let mut mood = cfg.mood_preset;
                egui::ComboBox::from_id_salt("settings_vlab_mood_combo")
                    .selected_text(mood.label())
                    .show_ui(ui, |ui| {
                        for preset in VisualLabMoodPreset::ALL {
                            if ui
                                .selectable_value(&mut mood, preset, preset.label())
                                .changed()
                            {
                                let _ = cvars.set("r_expMoodPreset", mood.cvar_value());
                            }
                        }
                    });
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, "POST-PROCESSING & TIMING", |ui| {
        egui::Grid::new("settings_vlab_post_grid")
            .num_columns(2)
            .spacing([20.0, 6.0])
            .show(ui, |ui| {
                ui.label("Camera & Object Motion Blur (r_expMotionBlur)");
                if ui
                    .add(egui::Slider::new(&mut cfg.motion_blur, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("r_expMotionBlur", &format!("{:.2}", cfg.motion_blur));
                }
                ui.end_row();

                ui.label("Per-Object Motion Vectors (r_expMotionVectors)")
                    .on_hover_text("Enables MotionVectorPrepass & teleport/cut resets for cleaner TAA and velocity-aware motion blur.");
                if ui
                    .checkbox(
                        &mut cfg.motion_vectors,
                        "True per-object velocity for TAA & motion blur (cut-safe)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expMotionVectors", cfg.motion_vectors);
                }
                ui.end_row();

                ui.label("VRR Smart Frame Pacing (r_expVrr)")
                    .on_hover_text("Automatically caps render FPS at refresh_hz - 3 when r_maxfps is 0 on >60 Hz displays with low-latency swapchain pacing.");
                if ui
                    .checkbox(
                        &mut cfg.vrr,
                        "G-Sync / FreeSync low-latency cap (refresh_hz - 3 when r_maxfps 0)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expVrr", cfg.vrr);
                }
                ui.end_row();

                ui.label("Smooth Sub-Frame Animations (r_expSmoothAnimations)")
                    .on_hover_text("Continuous sub-frame viewmodel, near-field character, shader, and frame-rate-independent VFX timing (gameplay/physics unchanged).");
                if ui
                    .checkbox(
                        &mut cfg.smooth_animations,
                        "Continuous sub-frame animations & high-Hz VFX/viewmodel timing",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expSmoothAnimations", cfg.smooth_animations);
                }
                ui.end_row();

                ui.label("CRT Monitor Shader (r_expCrt)")
                    .on_hover_text("Curved CRT glass bezel, soft analogue phosphor beam, bloom halo, Gaussian scanlines, and RGB aperture grille.");
                if ui
                    .checkbox(
                        &mut cfg.crt,
                        "CRT phosphor beam, scanlines, aperture grille & curved glass",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expCrt", cfg.crt);
                }
                ui.end_row();

                ui.label("CRT Glass Curvature (r_expCrtCurvature)");
                if ui
                    .add(egui::Slider::new(&mut cfg.crt_curvature, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("r_expCrtCurvature", &format!("{:.2}", cfg.crt_curvature));
                }
                ui.end_row();

                ui.label("CRT Scanlines (r_expCrtScanlines)");
                if ui
                    .add(egui::Slider::new(&mut cfg.crt_scanlines, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("r_expCrtScanlines", &format!("{:.2}", cfg.crt_scanlines));
                }
                ui.end_row();
            });
    });

    ui.add_space(6.0);

    et_subwindow(ui, "VFX & COSMETIC PBR PACKS", |ui| {
        egui::Grid::new("settings_vlab_vfx_grid")
            .num_columns(2)
            .spacing([20.0, 6.0])
            .show(ui, |ui| {
                ui.label("Soft Depth Particles (r_expSoftParticles)");
                if ui
                    .checkbox(
                        &mut cfg.soft_particles,
                        "Soft depth-feathered explosions & smoke (fairness-safe)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expSoftParticles", cfg.soft_particles);
                }
                ui.end_row();

                ui.label("Lit Smoke & Explosion Particles (r_expParticleLighting)");
                if ui
                    .checkbox(
                        &mut cfg.particle_lighting,
                        "Lightgrid + sun + combat lights on smoke & dust (fairness-safe)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expParticleLighting", cfg.particle_lighting);
                }
                ui.end_row();

                ui.label("3D Brass Casings & Debris (r_expCombatDebris)");
                if ui
                    .checkbox(
                        &mut cfg.combat_debris,
                        "Cylinder brass shells & surface-matched impact debris",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expCombatDebris", cfg.combat_debris);
                }
                ui.end_row();

                ui.label("Local PBR Sidecar Packs (r_expPbrSidecars)");
                if ui
                    .checkbox(
                        &mut cfg.pbr_sidecars,
                        "Load *_n/*_r/*_m/*_h from etgold_pbr/ (map reload)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expPbrSidecars", cfg.pbr_sidecars);
                }
                ui.end_row();

                ui.label("Hardware Ray Tracing Spike (r_expRayTracing)");
                if ui
                    .checkbox(
                        &mut cfg.ray_tracing,
                        "Experimental Solari/BVH capability probe (auto-bypasses per ADR)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expRayTracing", cfg.ray_tracing);
                }
                ui.end_row();
            });

        ui.add_space(4.0);
        ui.label(
            egui::RichText::new(format!(
                "Sidecar folder (outside sv_pure 1): {}  — cosmetic normal/roughness/metallic/height only (original/CC0 packs).",
                if diag.sidecar_dir.is_empty() {
                    "<homepath>/etgold_pbr"
                } else {
                    diag.sidecar_dir.as_str()
                }
            ))
            .size(10.5)
            .color(egui_colors::TEXT_MUTED),
        );
    });

    ui.add_space(6.0);

    et_subwindow(ui, "DEPRECATED", |ui| {
        ui.label(
            egui::RichText::new(
                "High CPU/GPU/VRAM cost features with low visual payoff — disabled by default in ET Gold. Requires r_expEnabled 1 (except standard r_ssao / r_bloomIntensity).",
            )
            .size(11.0)
            .color(egui_colors::TEXT_MUTED),
        );
        ui.add_space(4.0);
        egui::Grid::new("settings_vlab_deprecated_grid")
            .num_columns(2)
            .spacing([20.0, 6.0])
            .show(ui, |ui| {
                ui.label("Screen-Space Ambient Occlusion (r_ssao)");
                let mut ssao = cvars.get_bool("r_ssao").unwrap_or(false);
                if ui
                    .checkbox(
                        &mut ssao,
                        "Forces normal-mapped geometry prepass + 3 compute passes (disables MSAA)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_ssao", ssao);
                }
                ui.end_row();

                ui.label("HDR Bloom (r_bloomIntensity)");
                let mut bloom = cvars
                    .get_f32("r_bloomIntensity")
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0);
                if ui
                    .add(egui::Slider::new(&mut bloom, 0.0..=1.0).text("16 mip passes/frame"))
                    .changed()
                {
                    let _ = cvars.set("r_bloomIntensity", &format!("{bloom:.2}"));
                }
                ui.end_row();

                ui.label("Screen-Space Contact Shadows (r_expContactShadows)");
                if ui
                    .checkbox(
                        &mut cfg.contact_shadows,
                        "Full-screen 8-step depth raymarch (18u reach, forces DepthPrepass)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expContactShadows", cfg.contact_shadows);
                }
                ui.end_row();

                ui.label("Parallax Occlusion Mapping (r_expPom)");
                if ui
                    .checkbox(
                        &mut cfg.pom,
                        "Up to 7 height fetches/px on static walls (luminance-derived)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expPom", cfg.pom);
                }
                ui.end_row();

                ui.label("BSP Deluxemaps (r_expDeluxemaps)");
                if ui
                    .checkbox(
                        &mut cfg.deluxemaps,
                        "Load-time raytraced directional lightmaps (map reload)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expDeluxemaps", cfg.deluxemaps);
                }
                ui.end_row();

                ui.label("Interior Point-Light Diffuse Spill (r_expInteriorLights)");
                if ui
                    .checkbox(
                        &mut cfg.interior_lights,
                        "Shadowless static point-light diffuse on lightmapped walls (bleeds through walls)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expInteriorLights", cfg.interior_lights);
                }
                ui.end_row();

                ui.label("Material Realism Noise (r_expMaterialRealism)");
                if ui
                    .checkbox(
                        &mut cfg.material_realism,
                        "All-distance procedural stone/snow noise & contrast boost",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expMaterialRealism", cfg.material_realism);
                }
                ui.end_row();

                ui.label("Curved Patch Tessellation (r_expPatchSubdivisions)");
                let mut subdiv = i32::from(cfg.patch_subdivisions);
                if ui
                    .add(
                        egui::Slider::new(&mut subdiv, 0..=2)
                            .text("0=Stock, 1=1.5x, 2=2x (2–4x tris across 5 passes; map reload)"),
                    )
                    .changed()
                {
                    let _ = cvars.set_i32("r_expPatchSubdivisions", subdiv);
                }
                ui.end_row();

                ui.label("Experimental Anti-Aliasing (r_expAaMode)");
                let mut aa = cfg.aa_mode;
                egui::ComboBox::from_id_salt("settings_vlab_aa_combo")
                    .selected_text(aa.label())
                    .show_ui(ui, |ui| {
                        for mode in [
                            VisualLabAaMode::Inherit,
                            VisualLabAaMode::Smaa,
                            VisualLabAaMode::Taa,
                        ] {
                            if ui.selectable_value(&mut aa, mode, mode.label()).changed() {
                                let _ = cvars.set("r_expAaMode", aa.cvar_value());
                            }
                        }
                    });
                ui.end_row();

                ui.label("CAS Sharpening (r_expSharpen)");
                if ui
                    .add(egui::Slider::new(&mut cfg.sharpen, 0.0..=1.0))
                    .changed()
                {
                    let _ = cvars.set("r_expSharpen", &format!("{:.2}", cfg.sharpen));
                }
                ui.end_row();

                ui.label("Texture Mip Bias (r_expMipBias)")
                    .on_hover_text("Negative values increase texture bandwidth and shimmer without TAA.");
                if ui
                    .add(egui::Slider::new(&mut cfg.mip_bias, -1.5..=0.5))
                    .changed()
                {
                    let _ = cvars.set("r_expMipBias", &format!("{:.2}", cfg.mip_bias));
                }
                ui.end_row();

                ui.label("Multi-Scale Height Pre-Bake (r_expMultiScaleNormals)");
                if ui
                    .checkbox(
                        &mut cfg.multi_scale_normals,
                        "Legacy eager height-map pre-bake on map load (map reload)",
                    )
                    .changed()
                {
                    let _ = cvars.set_bool("r_expMultiScaleNormals", cfg.multi_scale_normals);
                }
                ui.end_row();
            });
    });
}
