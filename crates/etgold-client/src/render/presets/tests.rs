use bevy::anti_alias::fxaa::Fxaa;
use bevy::camera::Hdr;
use bevy::light::{CascadeShadowConfig, DirectionalLightShadowMap};
use bevy::pbr::ScreenSpaceAmbientOcclusion;
use bevy::post_process::bloom::{Bloom, BloomCompositeMode};
use bevy::window::PrimaryWindow;

use super::*;
use crate::render::image_quality::RenderCvarState;
use crate::render::lighting::{MapPointLight, MapSunLight};
use crate::ui::{CvarStore, UiOverlays};

#[test]
fn default_preset_is_et_gold() {
    let settings = RenderSettings::default();
    assert_eq!(settings.preset, VisualPreset::EtGold);
    assert!(settings.pvs_culling_enabled);
    assert!(settings.lightmap_overbright > 1.0);
}

#[test]
fn et_gold_preset_defaults_keep_shadows_water_and_lean_post_stack() {
    let et_gold = VisualPreset::EtGold.profile();
    assert!(et_gold.hdr_enabled);
    assert!(et_gold.ssao_quality.is_none());
    assert_eq!(et_gold.msaa, Msaa::Off);
    assert!(et_gold.fxaa_enabled);
    assert!(et_gold.bloom_intensity.is_none());
    assert!(et_gold.directional_shadows);
    assert_eq!(et_gold.shadow_map_size, 2048);
    assert_eq!(et_gold.cascade_count, 3);
    assert_eq!(et_gold.shadow_max_distance, ULTRA_SHADOW_MAX_DISTANCE);
    assert!((ULTRA_SHADOW_MAX_DISTANCE - 3072.0).abs() < 1e-3);
    let cfg = sun_cascade_config(&et_gold);
    assert_eq!(cfg.bounds.len(), 3);
    assert!((cfg.bounds[2] - ULTRA_SHADOW_MAX_DISTANCE).abs() < 1e-3);
    assert_eq!(et_gold.water_quality, 1.0);
    assert_eq!(et_gold.max_point_lights, 16);
}

#[test]
fn classic_preset_uses_sdr_no_postprocess_and_no_dynamic_shadows() {
    let classic = VisualPreset::Classic.profile();
    assert!(!classic.hdr_enabled);
    assert!(classic.bloom_intensity.is_none());
    assert!(classic.ssao_quality.is_none());
    assert_eq!(classic.tonemapping, Tonemapping::None);
    assert_eq!(classic.deband_dither, DebandDither::Disabled);
    assert!(!classic.directional_shadows);
    assert_eq!(classic.water_quality, 0.0);
    assert_eq!(classic.max_point_lights, 0);
    // Classic baked light is exactly one ET unit against Bevy's default camera exposure.
    let unit = classic.lightmap_exposure * bevy::camera::Exposure::default().exposure();
    assert!((unit - 1.0).abs() < 1e-3, "classic ET unit light = {unit}");
    assert!(!classic.procedural_normals);
}

#[test]
fn preset_cycling_wraps_cleanly() {
    let mut settings = RenderSettings::with_preset(VisualPreset::Classic);
    assert_eq!(settings.preset.next(), VisualPreset::EtGold);
    settings.set_preset(VisualPreset::EtGold);
    assert_eq!(settings.preset.next(), VisualPreset::Classic);
}

#[test]
fn f1_f2_f3_do_not_mutate_render_settings_preset() {
    for initial in [VisualPreset::Classic, VisualPreset::EtGold] {
        let mut app = App::new();
        app.init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<UiOverlays>()
            .insert_resource(RenderSettings::with_preset(initial))
            .add_systems(Update, preset_hotkey_system);

        for key in [KeyCode::F1, KeyCode::F2, KeyCode::F3] {
            {
                let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
                keys.clear();
                keys.press(key);
            }
            app.update();
            assert_eq!(
                app.world().resource::<RenderSettings>().preset,
                initial,
                "pressing {key:?} must never mutate VisualPreset"
            );
        }
    }
}

#[test]
fn ctrl_shift_f9_cycles_preset_only_outside_ui_capture() {
    let mut app = App::new();
    app.init_resource::<ButtonInput<KeyCode>>()
        .init_resource::<UiOverlays>()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .add_systems(Update, preset_hotkey_system);

    // Plain F9 without Ctrl+Shift does nothing.
    {
        let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
        keys.press(KeyCode::F9);
    }
    app.update();
    assert_eq!(
        app.world().resource::<RenderSettings>().preset,
        VisualPreset::EtGold
    );

    // Blocked while console captures input.
    app.world_mut().resource_mut::<UiOverlays>().show_console = true;
    {
        let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
        keys.clear();
        keys.press(KeyCode::ControlLeft);
        keys.press(KeyCode::ShiftLeft);
        keys.press(KeyCode::F9);
    }
    app.update();
    assert_eq!(
        app.world().resource::<RenderSettings>().preset,
        VisualPreset::EtGold
    );

    // Uncaptured Ctrl+Shift+F9 cycles ET Gold -> Classic.
    app.world_mut().resource_mut::<UiOverlays>().show_console = false;
    {
        let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
        keys.reset_all();
        keys.press(KeyCode::ControlLeft);
        keys.press(KeyCode::ShiftLeft);
        keys.press(KeyCode::F9);
    }
    app.update();
    assert_eq!(
        app.world().resource::<RenderSettings>().preset,
        VisualPreset::Classic
    );
}

#[test]
fn granular_graphics_cvars_update_live_scene_without_clobbering_preset() {
    let mut app = App::new();
    app.init_resource::<CvarStore>()
        .init_resource::<RenderSettings>()
        .init_resource::<GlobalAmbientLight>()
        .init_resource::<DirectionalLightShadowMap>()
        .add_systems(
            Update,
            (
                sync_graphics_cvars_system,
                apply_render_settings_system.after(sync_graphics_cvars_system),
            ),
        );

    let cam = app.world_mut().spawn(Camera3d::default()).id();
    let sun = app
        .world_mut()
        .spawn((
            DirectionalLight::default(),
            MapSunLight {
                base_illuminance: 26_000.0,
            },
            CascadeShadowConfig::default(),
        ))
        .id();
    app.update();

    // 1. r_shadowQuality 0 disables shadows; 3 enables Ultra 2048px 3-cascade shadows over
    //    3072 units.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_i32("r_shadowQuality", 0)
        .unwrap();
    app.update();
    assert!(
        !app.world()
            .get::<DirectionalLight>(sun)
            .unwrap()
            .shadow_maps_enabled
    );
    assert_eq!(
        app.world()
            .get::<CascadeShadowConfig>(sun)
            .unwrap()
            .bounds
            .len(),
        1
    );

    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_i32("r_shadowQuality", 3)
        .unwrap();
    app.update();
    assert!(
        app.world()
            .get::<DirectionalLight>(sun)
            .unwrap()
            .shadow_maps_enabled
    );
    assert_eq!(
        app.world().resource::<DirectionalLightShadowMap>().size,
        2048
    );
    let bounds = &app.world().get::<CascadeShadowConfig>(sun).unwrap().bounds;
    assert_eq!(bounds.len(), 3);
    assert!((bounds[2] - ULTRA_SHADOW_MAX_DISTANCE).abs() < 1e-3);

    // 2. r_ssao 1 attaches SSAO and forces Msaa::Off (with FXAA fallback) for Bevy safety.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_bool("r_ssao", true)
        .unwrap();
    app.update();
    assert!(
        app.world()
            .get::<ScreenSpaceAmbientOcclusion>(cam)
            .is_some()
    );
    assert_eq!(*app.world().get::<Msaa>(cam).unwrap(), Msaa::Off);

    // 3. r_ssao 0 + r_antialiasing msaa4x switches to MSAA 4x without FXAA; fxaa switches
    //    to Fxaa + Msaa::Off; off removes both.
    {
        let mut reg = app.world_mut().resource_mut::<CvarStore>();
        reg.0.set_bool("r_ssao", false).unwrap();
        reg.0.set("r_antialiasing", "msaa4x").unwrap();
    }
    app.update();
    assert!(
        app.world()
            .get::<ScreenSpaceAmbientOcclusion>(cam)
            .is_none()
    );
    assert_eq!(*app.world().get::<Msaa>(cam).unwrap(), Msaa::Sample4);
    assert!(app.world().get::<Fxaa>(cam).is_none());

    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set("r_antialiasing", "fxaa")
        .unwrap();
    app.update();
    assert_eq!(*app.world().get::<Msaa>(cam).unwrap(), Msaa::Off);
    assert!(app.world().get::<Fxaa>(cam).is_some());

    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set("r_antialiasing", "off")
        .unwrap();
    app.update();
    assert_eq!(*app.world().get::<Msaa>(cam).unwrap(), Msaa::Off);
    assert!(app.world().get::<Fxaa>(cam).is_none());

    // 4. r_bloomIntensity drives camera Bloom component (scaled by `BLOOM_INTENSITY_SCALE`).
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_f32("r_bloomIntensity", 0.65)
        .unwrap();
    app.update();
    assert!(
        (app.world().get::<Bloom>(cam).unwrap().intensity - make_bloom(0.65).intensity).abs()
            < 1e-4
    );

    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_f32("r_bloomIntensity", 0.0)
        .unwrap();
    app.update();
    assert!(app.world().get::<Bloom>(cam).is_none());

    // 5. r_waterQuality updates RenderSettings::water_quality() live.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_i32("r_waterQuality", 0)
        .unwrap();
    app.update();
    assert_eq!(
        app.world().resource::<RenderSettings>().water_quality(),
        0.0
    );

    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_i32("r_waterQuality", 2)
        .unwrap();
    app.update();
    assert_eq!(
        app.world().resource::<RenderSettings>().water_quality(),
        1.0
    );

    // Preset remained ET Gold throughout granular tweaks.
    assert_eq!(
        app.world().resource::<RenderSettings>().preset,
        VisualPreset::EtGold
    );
}

fn preset_camera_app(preset: VisualPreset, brightness: BrightnessSettings) -> (App, Entity) {
    let mut app = App::new();
    app.insert_resource(RenderSettings::with_preset(preset))
        .insert_resource(RenderCvarState {
            brightness,
            ..RenderCvarState::default()
        })
        .init_resource::<GlobalAmbientLight>()
        .init_resource::<DirectionalLightShadowMap>()
        .add_systems(
            Update,
            (
                super::super::image_quality::apply_brightness_system,
                apply_render_settings_system
                    .after(super::super::image_quality::apply_brightness_system),
            ),
        );
    let cam = app.world_mut().spawn(Camera3d::default()).id();
    app.update();
    (app, cam)
}

#[test]
fn classic_preset_keeps_sdr_fast_path_with_default_gamma() {
    // `write_preset_graphics_cvars` and the Classic profile agree on no MSAA.
    let classic = VisualPreset::Classic.profile();
    assert_eq!(classic.msaa, Msaa::Off);
    assert!(!classic.fxaa_enabled);
    let mut reg = CvarRegistry::new();
    write_preset_graphics_cvars(&mut reg, VisualPreset::Classic);
    assert_eq!(reg.get_str("r_antialiasing"), Some("off"));
    assert_eq!(reg.get_bool("r_expIbl"), Some(false));
    assert_eq!(reg.get_str("r_expShadowFilter"), Some("inherit"));
    assert_eq!(reg.get_bool("r_expContactShadows"), Some(false));
    assert_eq!(reg.get_bool("r_textureStreaming"), Some(false));
    assert_eq!(reg.get_i32("r_textureVramBudgetMb"), Some(0));

    write_preset_graphics_cvars(&mut reg, VisualPreset::EtGold);
    assert_eq!(reg.get_bool("r_expIbl"), Some(true));
    assert_eq!(reg.get_str("r_expShadowFilter"), Some("gaussian"));
    // Contact shadows are a deprecated experimental opt-in, so ET Gold leaves them off.
    assert_eq!(reg.get_bool("r_expContactShadows"), Some(false));
    assert_eq!(reg.get_bool("r_textureStreaming"), Some(true));
    assert_eq!(reg.get_i32("r_textureVramBudgetMb"), Some(0));

    // Stock r_gamma 1.3 is non-neutral, yet the Classic camera stays SDR with no
    // tonemapping post pass and no MSAA; grading is applied in-shader instead.
    let brightness = BrightnessSettings::default();
    assert!(!brightness.is_neutral_grading());
    let (app, cam) = preset_camera_app(VisualPreset::Classic, brightness);
    let world = app.world();
    assert!(world.get::<Hdr>(cam).is_none());
    assert_eq!(*world.get::<Tonemapping>(cam).unwrap(), Tonemapping::None);
    assert_eq!(*world.get::<Msaa>(cam).unwrap(), Msaa::Off);
    assert!(world.get::<Fxaa>(cam).is_none());
    assert!(world.get::<Bloom>(cam).is_none());
    let grading = world
        .get::<bevy::render::view::ColorGrading>(cam)
        .expect("grading reaches the view uniform");
    assert!((grading.midtones.gamma - 1.3).abs() < 1e-6);
    let settings = world.resource::<RenderSettings>();
    assert!(settings.brightness_graded);
    assert!(settings.sdr_shader_grading());
}

#[test]
fn neutral_gamma_disables_sdr_shader_grading_and_hdr_presets_grade_in_post() {
    let neutral = BrightnessSettings {
        gamma: 1.0,
        ..BrightnessSettings::default()
    };
    let (app, cam) = preset_camera_app(VisualPreset::Classic, neutral);
    let settings = app.world().resource::<RenderSettings>();
    assert!(!settings.brightness_graded);
    assert!(!settings.sdr_shader_grading());
    assert!(app.world().get::<Hdr>(cam).is_none());

    // HDR presets keep grading in Bevy's tonemapping pass, never in-shader.
    let (app, cam) = preset_camera_app(VisualPreset::EtGold, BrightnessSettings::default());
    let world = app.world();
    assert!(world.get::<Hdr>(cam).is_some());
    assert_eq!(
        *world.get::<Tonemapping>(cam).unwrap(),
        Tonemapping::TonyMcMapface
    );
    assert_eq!(*world.get::<Msaa>(cam).unwrap(), Msaa::Off);
    assert!(world.get::<Fxaa>(cam).is_some());
    assert!(!world.resource::<RenderSettings>().sdr_shader_grading());

    // A bloom override turns Classic HDR, which moves grading back to the post pass.
    let mut settings = RenderSettings::with_preset(VisualPreset::Classic);
    settings.overrides.bloom_intensity = Some(0.3);
    assert!(settings.profile().hdr_enabled);
    assert_eq!(settings.profile().tonemapping, Tonemapping::AcesFitted);
    assert!(!settings.sdr_shader_grading());

    // An SSAO override on Classic also enables HDR and promotes tonemapping so grading
    // never silently drops.
    let mut ssao_settings = RenderSettings::with_preset(VisualPreset::Classic);
    ssao_settings.overrides.ssao = Some(true);
    let ssao_profile = ssao_settings.profile();
    assert!(ssao_profile.hdr_enabled);
    assert_eq!(ssao_profile.tonemapping, Tonemapping::AcesFitted);
    assert!(!ssao_settings.sdr_shader_grading());
}

/// Change flags of the camera / settings / light state, sampled after the preset systems.
#[derive(Resource, Default, Debug)]
struct PresetChurn {
    settings_changed: bool,
    tonemapping_changed: bool,
    msaa_changed: bool,
    grading_changed: bool,
    sun_changed: bool,
    point_light_changed: bool,
}

fn record_preset_churn(
    settings: Res<RenderSettings>,
    cams: Query<
        (
            Ref<Tonemapping>,
            Ref<Msaa>,
            Ref<bevy::render::view::ColorGrading>,
        ),
        With<Camera3d>,
    >,
    suns: Query<Ref<DirectionalLight>>,
    points: Query<Ref<Visibility>, With<MapPointLight>>,
    mut churn: ResMut<PresetChurn>,
) {
    let (tonemapping, msaa, grading) = cams.single().expect("one camera");
    *churn = PresetChurn {
        settings_changed: settings.is_changed(),
        tonemapping_changed: tonemapping.is_changed(),
        msaa_changed: msaa.is_changed(),
        grading_changed: grading.is_changed(),
        sun_changed: suns.iter().any(|s| s.is_changed()),
        point_light_changed: points.iter().any(|v| v.is_changed()),
    };
}

#[test]
fn steady_state_and_unrelated_cvars_leave_cameras_and_lights_untouched() {
    // no camera insert / light write unless what they derive from changed.
    let mut app = App::new();
    let mut store = CvarStore::default();
    crate::ui::video::register_video_cvars(&mut store.0);
    app.insert_resource(store)
        .init_resource::<RenderSettings>()
        .init_resource::<RenderCvarState>()
        .init_resource::<GlobalAmbientLight>()
        .init_resource::<DirectionalLightShadowMap>()
        .init_resource::<PresetChurn>()
        .add_systems(
            Update,
            (
                sync_graphics_cvars_system,
                apply_render_settings_system,
                record_preset_churn,
            )
                .chain(),
        );
    app.world_mut().spawn(Camera3d::default());
    app.world_mut().spawn((
        DirectionalLight::default(),
        MapSunLight {
            base_illuminance: 26_000.0,
        },
        CascadeShadowConfig::default(),
    ));
    app.world_mut().spawn((
        MapPointLight {
            budget_rank: 0,
            static_rank: 0,
            is_fire: false,
            base_intensity: 1.0,
            base_color: Color::WHITE,
            flicker_phase: 0.0,
        },
        Visibility::Inherited,
    ));
    app.update();
    app.update();
    let churn = app.world().resource::<PresetChurn>();
    assert!(!churn.settings_changed && !churn.tonemapping_changed && !churn.sun_changed);

    // An unrelated `RenderCvarState` write (`r_fastsky`) re-inserts nothing.
    app.world_mut().resource_mut::<RenderCvarState>().fast_sky = true;
    app.update();
    let churn = app.world().resource::<PresetChurn>();
    assert!(!churn.tonemapping_changed && !churn.msaa_changed && !churn.grading_changed);

    // A brightness change only swaps the grading.
    app.world_mut()
        .resource_mut::<RenderCvarState>()
        .brightness
        .gamma = 1.0;
    app.update();
    let churn = app.world().resource::<PresetChurn>();
    assert!(churn.grading_changed);
    assert!(!churn.tonemapping_changed && !churn.msaa_changed);

    // A preset switch (UI path: `set_preset` + the preset's graphics cvars) applies once;
    // the follow-up cvar mirror resolves to the same profile and flags nothing.
    {
        let world = app.world_mut();
        world
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        write_preset_graphics_cvars(
            &mut world.resource_mut::<CvarStore>().0,
            VisualPreset::Classic,
        );
    }
    app.update();
    let churn = app.world().resource::<PresetChurn>();
    assert!(churn.settings_changed && churn.tonemapping_changed && churn.sun_changed);
    assert!(
        churn.point_light_changed,
        "Classic has no point-light budget"
    );
    app.update();
    let churn = app.world().resource::<PresetChurn>();
    assert!(
        !churn.settings_changed && !churn.tonemapping_changed && !churn.sun_changed,
        "{churn:?}"
    );
    let settings = app.world().resource::<RenderSettings>();
    assert_eq!(settings.overrides.shadow_quality, Some(0));
    assert_eq!(settings.profile(), VisualPreset::Classic.profile());
}

#[test]
fn sync_render_scale_updates_settings_without_overriding_window_dpi() {
    let mut app = App::new();
    let mut store = CvarStore::default();
    crate::ui::video::register_video_cvars(&mut store.0);
    app.insert_resource(store)
        .init_resource::<RenderSettings>()
        .add_systems(Update, sync_render_scale_system);

    let win = app
        .world_mut()
        .spawn((Window::default(), PrimaryWindow))
        .id();
    app.update();
    assert_eq!(app.world().resource::<RenderSettings>().render_scale, 1.0);
    assert_eq!(
        app.world()
            .get::<Window>(win)
            .unwrap()
            .resolution
            .scale_factor_override(),
        None
    );

    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set("r_scale", "0.75")
        .unwrap();
    app.update();
    assert!((app.world().resource::<RenderSettings>().render_scale - 0.75).abs() < 1e-4);
    assert_eq!(
        app.world()
            .get::<Window>(win)
            .unwrap()
            .resolution
            .scale_factor_override(),
        None
    );
}

#[test]
fn make_bloom_targets_hdr_highlights_without_darkening_ldr_scene() {
    let et_gold = VisualPreset::EtGold.profile();
    // Bloom is opt-in on ET Gold (`r_bloomIntensity` defaults to 0); calibrate at the former
    // default opt-in level.
    assert!(et_gold.bloom_intensity.is_none());
    let default_cvar = 0.18;
    let bloom = make_bloom(default_cvar);
    assert!(
        bloom.prefilter.threshold > 1.0,
        "bloom threshold must exceed 1.0 HDR so LDR walls never bloom"
    );
    let knee_start = bloom.prefilter.threshold * (1.0 - bloom.prefilter.threshold_softness);
    assert!(
        knee_start >= 1.0 - 1e-5,
        "bloom soft-knee must start at or above 1.0 linear, got {knee_start}"
    );
    assert!(
        bloom.low_frequency_boost <= 0.35,
        "low_frequency_boost must stay tight to avoid wide lamp haze, got {}",
        bloom.low_frequency_boost
    );
    assert_eq!(
        bloom.composite_mode,
        BloomCompositeMode::Additive,
        "prefiltered bloom must composite additively so non-blooming pixels never darken"
    );
    assert!(
        (0.08..=0.12).contains(&bloom.intensity),
        "r_bloomIntensity 0.18 should calibrate to ~0.10, got {}",
        bloom.intensity
    );
    assert_eq!(make_bloom(f32::NAN).intensity, 0.0);
    assert_eq!(et_gold.tonemapping, Tonemapping::TonyMcMapface);
    assert_eq!(
        VisualPreset::Classic.profile().tonemapping,
        Tonemapping::None
    );
}
