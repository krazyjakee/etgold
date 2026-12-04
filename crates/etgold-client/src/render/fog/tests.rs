use etgold_physics::{CONTENTS_LAVA, CONTENTS_SLIME, CONTENTS_WATER};

use super::*;

#[test]
fn fog_vars_select_linear_or_exponential() {
    let linear = FogSpec::from_fog_vars(&FogVars {
        color: Vec3::splat(0.5),
        value: 3000.0,
    })
    .expect("linear fog");
    assert_eq!(
        linear.mode,
        FogMode::Linear {
            start: 0.0,
            end: 3000.0
        }
    );
    let exp = FogSpec::from_fog_vars(&FogVars {
        color: Vec3::splat(0.5),
        value: 0.2,
    })
    .expect("exp fog");
    assert_eq!(exp.mode, FogMode::Exponential { density: 0.2 });
    // Oasis `siwa_water` `waterfogvars (0.11 0.13 0.15) 0.2` is sanitized to usable density
    // while preserving normal per-unit exponential densities (<= 0.02).
    assert!(matches!(
        sanitize_underwater_fog(exp).mode,
        FogMode::Exponential { density } if (density - 0.005).abs() < 1e-6
    ));
    let normal_exp = FogSpec::from_fog_vars(&FogVars {
        color: Vec3::splat(0.2),
        value: 0.004,
    })
    .expect("normal exp fog");
    assert_eq!(sanitize_underwater_fog(normal_exp), normal_exp);
    assert!(
        FogSpec::from_fog_vars(&FogVars {
            color: Vec3::ONE,
            value: 0.0
        })
        .is_none()
    );
    let parms = FogSpec::from_fog_parms(&FogParms {
        color: Vec3::new(0.09, 0.098, 0.125),
        depth_for_opaque: 3192.0,
    })
    .expect("global fog");
    assert!(
        matches!(parms.to_distance_fog().falloff, FogFalloff::Linear { end, .. } if end == 3192.0)
    );
}

#[test]
fn extinction_coefficient_matches_the_rendered_falloff() {
    let exp = FogSpec::from_gl(0.0, 5.0, Vec3::ONE, 0.002).unwrap();
    assert!((exp.extinction_coefficient() - 0.002).abs() < 1e-9);
    // Linear fog opaque at `end` ~= exponential at 95% there; denser fog -> larger `k`.
    let near = FogSpec::from_gl(0.0, 1000.0, Vec3::ONE, 1.1).unwrap();
    let far = FogSpec::from_gl(0.0, 8000.0, Vec3::ONE, 1.1).unwrap();
    let k = near.extinction_coefficient();
    assert!(((-k * 1000.0).exp() - 0.05).abs() < 1e-4);
    assert!(k > far.extinction_coefficient());
}

#[test]
fn configstrings_override_and_restore_map_fog() {
    let map = FogSpec::from_fog_parms(&FogParms {
        color: Vec3::ONE,
        depth_for_opaque: 20480.0,
    });
    let water = FogSpec::from_gl(0.0, 300.0, Vec3::splat(0.1), 1.1);
    let mut state = GlobalFogState::default();
    state.set_map_sources(map, water);
    assert_eq!(state.effective(), map);

    // `target_fog`: near 0, far 1500, density 1 (+0.1 -> linear), grey, 1000 ms.
    state.apply_cs_fogvars("0 1500 1 0.5 0.5 0.5 1000");
    assert_eq!(
        state.effective().map(|f| f.mode),
        Some(FogMode::Linear {
            start: 0.0,
            end: 1500.0
        })
    );
    // far == 0 returns to the map fog.
    state.apply_cs_fogvars("0 0 0 0 0 0 1000");
    assert_eq!(state.effective(), map);

    state.apply_cs_globalfogvars("0 500 0.2 0.3 0.4 4096");
    assert_eq!(
        state.effective().map(|f| f.color),
        Some(Vec3::new(0.2, 0.3, 0.4))
    );
    state.apply_cs_globalfogvars("1 500");
    assert_eq!(state.effective(), map);

    // Underwater fog wins while submerged.
    state.underwater = true;
    assert_eq!(state.effective(), water);
    state.underwater = false;
    state.apply_cs_fogvars("0 900 1 1 1 1 0");
    state.clear_server();
    assert_eq!(state.effective(), map);
}

#[test]
fn fog_transitions_lerp_like_modes_and_snap_dissimilar_ones() {
    let a = FogSpec::from_gl(0.0, 1000.0, Vec3::ZERO, 1.1).unwrap();
    let b = FogSpec::from_gl(100.0, 3000.0, Vec3::ONE, 1.1).unwrap();
    let mid = b.lerp_from(&a, 0.5);
    assert_eq!(
        mid.mode,
        FogMode::Linear {
            start: 50.0,
            end: 2000.0
        }
    );
    assert!((mid.color - Vec3::splat(0.5)).length() < 1e-6);
    let exp = FogSpec::from_gl(0.0, 5.0, Vec3::ONE, 0.2).unwrap();
    assert_eq!(exp.lerp_from(&a, 0.25), exp);

    // `CS_FOGVARS` time 1000 ms: halfway after 0.5 s, done after 1 s.
    let mut sync = FogSyncState::default();
    assert_eq!(
        transitioned_scene_fog(&mut sync, Some(a), None, 0.0),
        Some(a)
    );
    let shown = transitioned_scene_fog(&mut sync, Some(b), Some(1000), 10.0);
    assert_eq!(shown, Some(a));
    let shown = transitioned_scene_fog(&mut sync, Some(b), None, 10.5).unwrap();
    assert_eq!(shown.mode, mid.mode);
    assert_eq!(
        transitioned_scene_fog(&mut sync, Some(b), None, 11.0),
        Some(b)
    );
    // Time 0 switches immediately.
    assert_eq!(
        transitioned_scene_fog(&mut sync, Some(a), Some(0), 12.0),
        Some(a)
    );
}

#[test]
fn configstrings_request_their_transition_time() {
    let mut state = GlobalFogState::default();
    state.apply_cs_fogvars("0 1500 1 0.5 0.5 0.5 2500");
    assert_eq!(state.pending_transition_ms, Some(2500));
    state.apply_cs_globalfogvars("0 750 0.2 0.3 0.4 4096");
    assert_eq!(state.pending_transition_ms, Some(750));
    state.apply_cs_globalfogvars("1 300");
    assert_eq!(state.pending_transition_ms, Some(300));
}

#[test]
fn localized_fog_volume_fogs_the_view_while_inside() {
    let parms = FogParms {
        color: Vec3::new(0.1, 0.2, 0.3),
        depth_for_opaque: 256.0,
    };
    let vol = FogVolume {
        mins: glam::Vec3::new(-64.0, -64.0, -128.0),
        maxs: glam::Vec3::new(64.0, 64.0, 0.0),
        spec: FogSpec::from_fog_parms(&parms).unwrap(),
        parms,
        surface: Some(glam::Vec4::new(0.0, 0.0, 1.0, 0.0)),
    };
    assert!(vol.contains(glam::Vec3::new(0.0, 0.0, -10.0)));
    assert!(!vol.contains(glam::Vec3::new(0.0, 0.0, 10.0)));
    let map = FogSpec::from_gl(0.0, 8000.0, Vec3::ONE, 1.1);
    let mut state = GlobalFogState::default();
    state.set_map_sources(map, None);
    state.volumes = vec![vol];
    state.inside_volume = Some(vol.spec);
    assert_eq!(state.effective(), Some(vol.spec));
    state.inside_volume = None;
    assert_eq!(state.effective(), map);
}

#[test]
fn slime_and_lava_count_as_underwater() {
    assert!(is_submerged(CONTENTS_WATER));
    assert!(is_submerged(CONTENTS_SLIME));
    assert!(is_submerged(CONTENTS_LAVA | 1));
    assert!(!is_submerged(1));
    assert_eq!(submersion_medium(CONTENTS_WATER), SubmersionMedium::Water);
    assert_eq!(submersion_medium(CONTENTS_SLIME), SubmersionMedium::Slime);
    assert_eq!(
        submersion_medium(CONTENTS_LAVA | CONTENTS_WATER),
        SubmersionMedium::Lava
    );
    assert_eq!(submersion_medium(0), SubmersionMedium::None);
}

#[test]
fn enhanced_synthesizes_fallback_underwater_fog_when_map_has_no_waterfogvars() {
    use super::super::presets::{RenderSettings, VisualPreset};

    let mut app = App::new();
    app.init_resource::<Time>()
        .insert_resource(GlobalFogState {
            underwater: true,
            submersion_medium: SubmersionMedium::Water,
            ..Default::default()
        })
        .insert_resource(MapFogSettings { fog: None })
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .add_systems(Update, sync_global_fog_system);

    app.update();
    assert!(app.world().resource::<MapFogSettings>().fog.is_some());

    // Classic (`r_waterQuality 0`) keeps stock ET behaviour (no synthetic water fog).
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .set_preset(VisualPreset::Classic);
    app.update();
    assert!(app.world().resource::<MapFogSettings>().fog.is_none());
}

#[test]
fn mood_override_modulates_non_underwater_fog_and_restores_exact_baseline() {
    use super::super::presets::{RenderSettings, VisualPreset};
    use super::super::visual_lab::{VisualLabConfig, VisualLabMoodPreset};

    let map = FogSpec::from_gl(0.0, 4000.0, Vec3::new(0.4, 0.45, 0.5), 1.1).unwrap();
    let water = FogSpec::from_gl(0.0, 300.0, Vec3::new(0.05, 0.2, 0.25), 1.1).unwrap();

    let mut app = App::new();
    app.init_resource::<Time>()
        .insert_resource(GlobalFogState {
            map: Some(map),
            water: Some(water),
            ..Default::default()
        })
        .insert_resource(MapFogSettings { fog: None })
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .insert_resource(VisualLabConfig {
            enabled: true,
            mood_preset: VisualLabMoodPreset::GoldenHour,
            ..Default::default()
        })
        .add_systems(Update, sync_global_fog_system);

    // Non-underwater map fog gets modulated by GoldenHour.
    app.update();
    let golden_col = app
        .world()
        .resource::<MapFogSettings>()
        .fog
        .as_ref()
        .unwrap()
        .color;
    assert_ne!(golden_col, map.to_distance_fog().color);

    // Underwater fog stays completely untouched by mood grading.
    app.world_mut().resource_mut::<GlobalFogState>().underwater = true;
    app.update();
    assert_eq!(
        app.world()
            .resource::<MapFogSettings>()
            .fog
            .as_ref()
            .unwrap()
            .color,
        water.to_distance_fog().color
    );

    // Surface + Classic restores exact baseline map fog colour.
    app.world_mut().resource_mut::<GlobalFogState>().underwater = false;
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .set_preset(VisualPreset::Classic);
    app.update();
    assert_eq!(
        app.world()
            .resource::<MapFogSettings>()
            .fog
            .as_ref()
            .unwrap()
            .color,
        map.to_distance_fog().color
    );
}

#[test]
fn non_finite_fog_inputs_are_rejected_or_sanitized() {
    assert!(FogSpec::from_gl(f32::NAN, 1000.0, Vec3::ONE, 1.1).is_none());
    assert!(FogSpec::from_gl(0.0, f32::INFINITY, Vec3::ONE, 1.1).is_none());
    assert!(FogSpec::from_gl(0.0, 1000.0, Vec3::new(f32::NAN, 0.5, 0.5), 1.1).is_none());
    assert!(FogSpec::from_gl(0.0, 1000.0, Vec3::ONE, f32::NAN).is_none());

    let dirty = FogSpec {
        color: Vec3::new(f32::NAN, f32::INFINITY, -1.0),
        mode: FogMode::Linear {
            start: f32::NAN,
            end: f32::INFINITY,
        },
    };
    let dist = dirty.to_distance_fog();
    let srgba = dist.color.to_srgba();
    assert!(srgba.red.is_finite() && srgba.green.is_finite() && srgba.blue.is_finite());
    assert!(matches!(
        dist.falloff,
        FogFalloff::Linear { start, end } if start.is_finite() && end.is_finite() && end > start
    ));

    let mut state = GlobalFogState::default();
    state.apply_cs_fogvars("NaN inf 1 NaN 0.5 0.5 NaN");
    assert!(state.server.is_none());
    assert_eq!(state.pending_transition_ms, Some(0));

    state.apply_cs_globalfogvars("0 inf NaN inf 0.5 NaN");
    let spec = state.global_override.expect("sanitized global fog");
    assert!(spec.color.is_finite());
    assert!(matches!(
        spec.mode,
        FogMode::Linear { start, end } if start.is_finite() && end.is_finite() && end >= 1.0
    ));
}

fn minimal_bsp_for_fog(shader_names: &[&str], fogs: Vec<etgold_bsp::BspFog>) -> BspMap {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspHeader, BspShader, BspVisData, LUMP_COUNT, LightGrid,
        LumpDirEntry,
    };
    BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders: shader_names
            .iter()
            .map(|name| BspShader {
                name: (*name).to_owned(),
                surface_flags: 0,
                content_flags: 0,
            })
            .collect(),
        planes: Vec::new(),
        nodes: Vec::new(),
        leaves: Vec::new(),
        leaf_faces: Vec::new(),
        leaf_brushes: Vec::new(),
        models: Vec::new(),
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs,
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    }
}

#[test]
fn oasis_worldspawn_global_fog_takes_precedence_over_sky_fogvars() {
    let mut lib = ShaderLibrary::new();
    lib.add_script(
        r"
        textures/siwa_skyboxes_sd/sd_siwa
        {
            skyfogvars ( 0.77 0.64 0.46 ) .01
            fogvars ( 0.77 0.64 0.46 ) .0001
            waterfogvars ( 0.12 0.25 0.28 ) 400
        }
        textures/skies/sd_siwafog
        {
            surfaceparm fog
            fogparms ( 0.77 0.64 0.46 ) 20480
        }
        ",
    );
    let bsp = minimal_bsp_for_fog(
        &[
            "textures/siwa_skyboxes_sd/sd_siwa",
            "textures/skies/sd_siwafog",
        ],
        vec![etgold_bsp::BspFog {
            shader: "textures/skies/sd_siwafog".to_owned(),
            brush_num: -1,
            visible_side: -1,
        }],
    );
    let (map, water) = map_fog_sources(&bsp, &lib);
    let map = map.expect("worldspawn global fog");
    assert_eq!(
        map.mode,
        FogMode::Linear {
            start: 0.0,
            end: 20480.0
        },
        "Oasis must pick worldspawn _fog (sd_siwafog 20480) over sky fogvars (.0001)"
    );
    assert!((map.color - Vec3::new(0.77, 0.64, 0.46)).length() < 1e-5);
    assert_eq!(
        water.expect("waterfogvars").mode,
        FogMode::Linear {
            start: 0.0,
            end: 400.0
        }
    );

    // At 2000u mid-ground, sd_siwafog (20480) is much lighter than exp .0001.
    let exp_fog = FogSpec::from_fog_vars(&FogVars {
        color: Vec3::new(0.77, 0.64, 0.46),
        value: 0.0001,
    })
    .unwrap();
    assert!(global_fog_alpha(&map, 2000.0) < 0.08);
    assert!(global_fog_alpha(&exp_fog, 2000.0) > 0.16);
}

#[test]
fn fogvars_still_resolves_when_no_worldspawn_global_fog_exists() {
    let mut lib = ShaderLibrary::new();
    lib.add_script(
        r"
        textures/custom/sky
        {
            fogvars ( 0.5 0.55 0.6 ) .00025
        }
        textures/custom/pit_fog
        {
            surfaceparm fog
            fogparms ( 0.1 0.1 0.1 ) 512
        }
        ",
    );
    // Only a localized brush fog (`brush_num >= 0`), no global `_fog` (`brush_num < 0`).
    let bsp = minimal_bsp_for_fog(
        &["textures/custom/sky", "textures/custom/pit_fog"],
        vec![etgold_bsp::BspFog {
            shader: "textures/custom/pit_fog".to_owned(),
            brush_num: 3,
            visible_side: 0,
        }],
    );
    let (map, water) = map_fog_sources(&bsp, &lib);
    assert_eq!(
        map.expect("fogvars fallback").mode,
        FogMode::Exponential { density: 0.00025 }
    );
    assert!(water.is_none());
}

#[test]
fn display_space_forward_z_fog_preserves_shadow_contrast_and_matches_et_table() {
    // Railgun global fog: `fogparms ( 0.6 0.6 0.6 ) 2560`.
    let railgun = FogSpec::from_fog_parms(&FogParms {
        color: Vec3::splat(0.6),
        depth_for_opaque: 2560.0,
    })
    .unwrap();

    // Near dark crane pixel (`sRGB = 52/255`), viewed at forward_z = 384 (40 deg off-axis
    // radial distance would be ~501u).
    let dark_srgb = Vec3::splat(52.0 / 255.0);
    let dark_lin = srgb_decode_vec3(dark_srgb);
    let fog_lin = srgb_decode_vec3(Vec3::splat(0.6));

    let et_lin = blend_global_fog_display_space(dark_lin, &railgun, 384.0);
    let et_srgb = srgb_encode_vec3(et_lin).x * 255.0;

    // Compare against Bevy's old linear-HDR radial blend at the same 40-deg off-axis point.
    let radial_f = (384.0_f32 / 40.0_f32.to_radians().cos()) / 2560.0;
    let old_linear_srgb = srgb_encode_vec3(dark_lin.lerp(fog_lin, radial_f)).x * 255.0;
    assert!(
        et_srgb < 68.0 && old_linear_srgb > 84.0,
        "display-space forward-Z ({et_srgb:.1}) must stay dark vs linear radial ({old_linear_srgb:.1})"
    );

    // Within `depth_for_opaque / 32` (`80`u on Railgun), `R_CreateFogImage` texel 0 is 0.0.
    assert_eq!(global_fog_alpha(&railgun, 0.0), 0.0);
    assert_eq!(global_fog_alpha(&railgun, 64.0), 0.0);
    assert!((global_fog_alpha(&railgun, 2560.0) - 1.0).abs() < 1e-6);

    // HDR values > 1.0 round-trip cleanly when fog alpha is 0.
    let hdr = Vec3::new(2.5, 1.8, 0.9);
    assert!((srgb_decode_vec3(srgb_encode_vec3(hdr)) - hdr).length() < 1e-4);
    assert_eq!(blend_global_fog_display_space(hdr, &railgun, 0.0), hdr);

    // Non-zero `start` (`CS_FOGVARS` linear) uses GL_LINEAR clamp.
    let cs_lin = FogSpec::from_gl(500.0, 1500.0, Vec3::splat(0.5), 1.1).unwrap();
    assert_eq!(global_fog_alpha(&cs_lin, 500.0), 0.0);
    assert!((global_fog_alpha(&cs_lin, 1000.0) - 0.5).abs() < 1e-6);
    assert_eq!(global_fog_alpha(&cs_lin, 1500.0), 1.0);

    // Exponential `fogvars` uses `1 - exp(-density * forward_z)`.
    let exp = FogSpec::from_gl(0.0, 5.0, Vec3::splat(0.5), 0.001).unwrap();
    assert!((global_fog_alpha(&exp, 1000.0) - (1.0 - (-1.0_f32).exp())).abs() < 1e-6);

    // Additive fog attenuates toward black in display space using the same forward-Z curve.
    let beam_lin = srgb_decode_vec3(Vec3::splat(0.8));
    let att_mid = attenuate_additive_fog_display_space(beam_lin, &railgun, 1280.0);
    let att_far = attenuate_additive_fog_display_space(beam_lin, &railgun, 2560.0);
    assert!(att_mid.x > 0.0 && att_mid.x < beam_lin.x);
    assert_eq!(att_far, Vec3::ZERO);

    // Over the fogged backdrop the glow keeps more of its gamma-space contrast than a plain
    // linear add of the attenuated colour (Battery's distant lighthouse beam), but never
    // exceeds ET's gamma-space add over that backdrop.
    let alpha_mid = global_fog_alpha(&railgun, 1280.0);
    let plain = srgb_decode_vec3(Vec3::splat(0.8) * (1.0 - alpha_mid));
    assert!(att_mid.x > plain.x);
    let behind = railgun.color * alpha_mid;
    let et_add =
        srgb_decode_vec3(behind + Vec3::splat(0.8) * (1.0 - alpha_mid)) - srgb_decode_vec3(behind);
    assert!((att_mid - et_add).length() < 1e-5);
}

mod server_fog_floor_tests {
    use super::super::*;

    #[test]
    fn server_fog_dist_clamps_linear_and_exponential_fog_and_synthesizes_when_absent() {
        let limits = ServerViewLimits {
            min_view_dist: Some(8000.0),
            fog_dist: Some(10_000.0),
        };

        // Farther linear map fog is clamped down to sv_fogDist.
        let wide_linear = FogSpec::from_gl(1000.0, 24_000.0, Vec3::splat(0.5), 1.1).unwrap();
        let clamped = enforce_server_fog_limit(Some(wide_linear), limits).unwrap();
        assert_eq!(
            clamped.mode,
            FogMode::Linear {
                start: 1000.0,
                end: 10_000.0,
            }
        );

        // Tighter map fog is preserved untouched.
        let dense_linear = FogSpec::from_gl(0.0, 4000.0, Vec3::splat(0.3), 1.1).unwrap();
        assert_eq!(
            enforce_server_fog_limit(Some(dense_linear), limits),
            Some(dense_linear)
        );

        // Thinner exponential fog is tightened so 95% opacity hits at sv_fogDist.
        let thin_exp = FogSpec::from_gl(0.0, 5.0, Vec3::splat(0.6), 0.0001).unwrap();
        let tightened = enforce_server_fog_limit(Some(thin_exp), limits).unwrap();
        let expected_density = 20.0_f32.ln() / 10_000.0;
        assert!(matches!(
            tightened.mode,
            FogMode::Exponential { density } if (density - expected_density).abs() < 1e-6
        ));

        // Fogless map still gets a server-enforced horizon fog opaque at sv_fogDist.
        let synth = enforce_server_fog_limit(None, limits).unwrap();
        assert_eq!(synth.color, SERVER_ENFORCED_FOG_DEFAULT_COLOR);
        assert_eq!(
            synth.mode,
            FogMode::Linear {
                start: 2500.0,
                end: 10_000.0,
            }
        );
    }

    #[test]
    fn global_fog_state_applies_and_syncs_systeminfo_fog_floor() {
        let mut state = GlobalFogState {
            map: FogSpec::from_gl(0.0, 25_000.0, Vec3::splat(0.7), 1.1),
            ..Default::default()
        };
        state.apply_cs_systeminfo(r"\sv_minViewDist\6000\sv_fogDist\9000");
        assert_eq!(state.server_view_limits.min_view_dist, Some(6000.0));
        assert_eq!(state.server_view_limits.fog_dist, Some(9000.0));
        assert_eq!(
            state.effective().map(|f| f.mode),
            Some(FogMode::Linear {
                start: 0.0,
                end: 9000.0,
            })
        );

        let mut app = App::new();
        app.init_resource::<Time>()
            .insert_resource(state)
            .insert_resource(MapFogSettings { fog: None })
            .add_systems(Update, sync_global_fog_system);
        app.update();

        let pushed = app
            .world()
            .resource::<MapFogSettings>()
            .fog
            .as_ref()
            .expect("clamped fog pushed");
        assert!(matches!(
            pushed.falloff,
            FogFalloff::Linear { end, .. } if (end - 9000.0).abs() < 1e-3
        ));

        app.world_mut()
            .resource_mut::<GlobalFogState>()
            .clear_server();
        assert!(
            app.world()
                .resource::<GlobalFogState>()
                .server_view_limits
                .is_empty()
        );
    }

    #[test]
    fn cached_server_view_limits_reuses_parsed_value_until_systeminfo_changes() {
        let mut cache = CachedServerViewLimits::default();
        let sysinfo_a = r"\sv_pure\1\sv_minViewDist\5000\sv_fogDist\8000";
        let sysinfo_b = r"\sv_pure\1\sv_minViewDist\5000\sv_fogDist\12000";

        let first = cache.resolve(sysinfo_a);
        assert_eq!(first.min_view_dist, Some(5000.0));
        assert_eq!(first.fog_dist, Some(8000.0));
        assert_eq!(cache.parse_count, 1);

        // Unchanged CS_SYSTEMINFO hits cache without re-parsing.
        let second = cache.resolve(sysinfo_a);
        assert_eq!(second, first);
        assert_eq!(cache.parse_count, 1);

        // Changed CS_SYSTEMINFO invalidates cache and parses updated limits.
        let updated = cache.resolve(sysinfo_b);
        assert_eq!(updated.fog_dist, Some(12_000.0));
        assert_eq!(cache.parse_count, 2);

        // Disconnecting clears cached state so reconnect parses cleanly.
        assert!(cache.clear());
        assert!(!cache.clear());
        let after_clear = cache.resolve(sysinfo_b);
        assert_eq!(after_clear, updated);
        assert_eq!(cache.parse_count, 3);
    }
}
