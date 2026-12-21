use std::sync::Arc;

use bevy::asset::AssetPlugin;
use etgold_shader::ShaderLibrary;
use etgold_vfs::{Vfs, VfsConfig};

use super::*;
use crate::render::bsp_loader::build_shader_material;
use crate::render::material::{
    Q3_EXP_DIR_LIGHTGRID, Q3EnhancedExtension, Q3MaterialAnimations, compute_exp_meta_flags,
};
use crate::render::sky::SkyPortalState;
use crate::render::visual_lab::{VisualLabDiagnostics, refresh_visual_lab_map_assets_system};

/// Headless Bevy app running the real Visual Lab map-asset refresh and material sync systems
/// in their production order.
fn headless_app() -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Image>()
        .init_asset::<Q3EnhancedMaterial>()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<LoadedMapAssets>()
        .init_resource::<GlobalFogState>()
        .init_resource::<SkyPortalState>()
        .insert_resource(VisualLabConfig::all_off())
        .init_resource::<VisualLabDiagnostics>()
        .init_resource::<VisualLabRuntimeAssets>()
        .add_systems(
            Update,
            (
                refresh_visual_lab_map_assets_system,
                sync_visual_lab_materials_system.after(refresh_visual_lab_map_assets_system),
            ),
        );
    app
}

fn add(app: &mut App, mat: Q3EnhancedMaterial) -> Handle<Q3EnhancedMaterial> {
    app.world_mut()
        .resource_mut::<Assets<Q3EnhancedMaterial>>()
        .add(mat)
}

fn get(app: &App, h: &Handle<Q3EnhancedMaterial>) -> Q3EnhancedMaterial {
    app.world()
        .resource::<Assets<Q3EnhancedMaterial>>()
        .get(h)
        .expect("material")
        .clone()
}

fn exp_bits(app: &App, h: &Handle<Q3EnhancedMaterial>) -> u32 {
    get(app, h).extension.params.exp_info.x
}

fn config(app: &mut App, f: impl FnOnce(&mut VisualLabConfig)) {
    f(&mut app.world_mut().resource_mut::<VisualLabConfig>());
}

fn material_with_meta(meta: u32, flags: u32) -> Q3EnhancedMaterial {
    let mut mat = Q3EnhancedMaterial {
        base: StandardMaterial::default(),
        extension: Q3EnhancedExtension::default(),
    };
    mat.extension.params.exp_info.z = meta;
    mat.extension.params.flags = flags;
    mat
}

fn temp_vfs(label: &str, files: &[(&str, Vec<u8>)]) -> Arc<Vfs> {
    let root = std::env::temp_dir().join(format!(
        "etgold_vl_materials_{label}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("etmain")).expect("etmain dir");
    for (path, bytes) in files {
        let full = root.join("etmain").join(path);
        std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        std::fs::write(&full, bytes).expect("write fixture");
    }
    Arc::new(Vfs::mount(VfsConfig::new(&root, "", "etmain")).expect("mount temp VFS"))
}

/// 32x32 brick-like PNG (bright bricks, dark mortar lines).
fn brick_png() -> Vec<u8> {
    let img = image::RgbaImage::from_fn(32, 32, |x, y| {
        let mortar = y % 8 == 0 || (x + if (y / 8) % 2 == 0 { 0 } else { 8 }) % 16 == 0;
        let v = if mortar {
            40
        } else {
            180 + ((x * 7 + y * 3) % 30) as u8
        };
        image::Rgba([v, v.saturating_sub(20), v.saturating_sub(40), 255])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .expect("encode png");
    out.into_inner()
}

#[test]
fn water_sky_reflect_albedo_keeps_classic_level_and_probe_hue() {
    let lum = |c: Vec3| c.dot(Vec3::new(0.2126, 0.7152, 0.0722));
    let classic = lum(CLASSIC_WATER_SKY_REFLECT);
    // Battery's dark slate farbox probe (sRGB 77,80,91): bluish, near classic brightness
    // instead of a reflection as dark as the water itself.
    let slate = Vec3::new(0.074, 0.080, 0.104);
    let r = water_sky_reflect_albedo(slate);
    assert!(r.z > r.y && r.y > r.x, "{r:?}");
    assert!(lum(r) > classic * 0.75 && lum(r) <= classic + 1e-4, "{r:?}");
    // Bright day sky: full classic level; warm sky stays warm.
    let warm = water_sky_reflect_albedo(Vec3::new(0.45, 0.32, 0.2));
    assert!(
        (lum(warm) - classic).abs() < 0.08 && warm.x > warm.z,
        "{warm:?}"
    );
    // Night sky: dimmed to the floor but never black; black / negative probes are safe.
    let night = water_sky_reflect_albedo(Vec3::new(0.002, 0.003, 0.008));
    let floor = classic * WATER_SKY_REFLECT_MIN_BRIGHTNESS;
    assert!((lum(night) - floor).abs() < 0.05, "{night:?}");
    for probe in [Vec3::ZERO, Vec3::splat(-1.0), Vec3::new(5.0, 0.0, 0.0)] {
        let c = water_sky_reflect_albedo(probe);
        assert!(c.is_finite() && c.cmpge(Vec3::ZERO).all() && c.cmple(Vec3::ONE).all());
    }
}

#[test]
fn ibl_local_weight_darkens_interiors_and_keeps_sunlit_and_unknown_surfaces() {
    // No baked light information (unlit / plain dynamic): the full probe.
    assert_eq!(ibl_local_weight(None), 1.0);
    // Pitch-black and dark-bunker lightmaps reflect (almost) none of the daytime sky.
    assert_eq!(ibl_local_weight(Some(Vec3::ZERO)), 0.0);
    assert!(ibl_local_weight(Some(Vec3::splat(0.03))) < 0.02);
    // A dim interior keeps a little; sunlit outdoor ground gets all of it.
    let dim = ibl_local_weight(Some(Vec3::splat(0.12)));
    assert!(dim > 0.1 && dim < 0.5, "dim = {dim}");
    assert_eq!(ibl_local_weight(Some(Vec3::splat(0.8))), 1.0);
    // Monotonic, bounded and NaN-free over the whole range (overbright lightmaps included).
    let mut prev = 0.0;
    for i in 0..=400 {
        let w = ibl_local_weight(Some(Vec3::splat(i as f32 / 100.0)));
        assert!(w.is_finite() && (0.0..=1.0).contains(&w));
        assert!(w >= prev - 1e-6);
        prev = w;
    }
    // Negative (corrupt) input clamps to dark instead of producing NaN.
    assert_eq!(ibl_local_weight(Some(Vec3::splat(-1.0))), 0.0);
}

#[test]
fn ibl_intensity_reaches_shader_params_and_metal_boost_restores_live() {
    let mut app = headless_app();
    let mut metal = material_with_meta(Q3_META_BAKED_METAL, 0);
    metal.base.metallic = 0.24;
    metal.extension.params.exp_lg_directed.w = 0.8;
    let metal = add(&mut app, metal);
    app.update();
    assert_eq!(exp_bits(&app, &metal), 0);

    config(&mut app, |c| {
        c.enabled = true;
        c.ibl = true;
        c.ibl_intensity = 1.6;
    });
    app.update();
    let m = get(&app, &metal);
    assert_ne!(m.extension.params.exp_info.x & Q3_EXP_IBL, 0);
    // `exp_params.w` is the IBL intensity the shader scales water reflections with.
    assert!((m.extension.params.exp_params.w - 1.6).abs() < 1e-6);
    assert!((m.base.metallic - 0.8 * 0.85).abs() < 1e-5);

    // Live intensity change, then IBL off restores the exact pre-boost metalness.
    config(&mut app, |c| c.ibl_intensity = 0.4);
    app.update();
    assert!((get(&app, &metal).extension.params.exp_params.w - 0.4).abs() < 1e-6);
    config(&mut app, |c| c.ibl = false);
    app.update();
    let m = get(&app, &metal);
    assert_eq!(m.extension.params.exp_info.x & Q3_EXP_IBL, 0);
    assert!((m.base.metallic - 0.24).abs() < 1e-6);
}

#[test]
fn micro_detail_toggles_live_only_on_eligible_materials() {
    let mut app = headless_app();
    let stone = add(&mut app, material_with_meta(Q3_META_ALLOW_MICRO_DETAIL, 0));
    let sign = add(&mut app, material_with_meta(0, 0));
    // A lightgrid-owned bit survives every toggle.
    let mut model = material_with_meta(Q3_META_ALLOW_MICRO_DETAIL, 0);
    model.extension.params.exp_info.x = Q3_EXP_DIR_LIGHTGRID;
    let model = add(&mut app, model);
    app.update();

    config(&mut app, |c| {
        c.enabled = true;
        c.micro_detail = true;
        c.micro_detail_strength = 0.7;
    });
    app.update();
    assert_ne!(exp_bits(&app, &stone) & Q3_EXP_MICRO_DETAIL, 0);
    assert_eq!(
        exp_bits(&app, &sign),
        0,
        "excluded decal / sign stays clean"
    );
    assert_eq!(
        exp_bits(&app, &model),
        Q3_EXP_DIR_LIGHTGRID | Q3_EXP_MICRO_DETAIL
    );
    assert!((get(&app, &stone).extension.params.exp_params.x - 0.7).abs() < 1e-6);

    // Strength slider applies live.
    config(&mut app, |c| c.micro_detail_strength = 0.2);
    app.update();
    assert!((get(&app, &stone).extension.params.exp_params.x - 0.2).abs() < 1e-6);

    // Feature off clears its bit while preserving foreign bits; graduated micro-detail stays
    // active when `r_expEnabled` is toggled off under `EtGold`.
    config(&mut app, |c| c.micro_detail = false);
    app.update();
    assert_eq!(exp_bits(&app, &stone), 0);
    assert_eq!(exp_bits(&app, &model), Q3_EXP_DIR_LIGHTGRID);
    config(&mut app, |c| c.micro_detail = true);
    app.update();
    assert_ne!(exp_bits(&app, &stone) & Q3_EXP_MICRO_DETAIL, 0);
    config(&mut app, |c| c.enabled = false);
    app.update();
    assert_ne!(exp_bits(&app, &stone) & Q3_EXP_MICRO_DETAIL, 0);
    assert_eq!(
        exp_bits(&app, &model),
        Q3_EXP_DIR_LIGHTGRID | Q3_EXP_MICRO_DETAIL
    );

    // Classic preset bypasses it even with every cvar on.
    config(&mut app, |c| c.enabled = true);
    app.world_mut()
        .insert_resource(RenderSettings::with_preset(VisualPreset::Classic));
    app.update();
    assert_eq!(exp_bits(&app, &stone), 0);
    assert_eq!(exp_bits(&app, &model), Q3_EXP_DIR_LIGHTGRID);
}

#[test]
fn water_depth_and_underwater_fx_respect_water_quality_zero() {
    let mut app = headless_app();
    let water = add(&mut app, material_with_meta(0, Q3_FLAG_IS_WATER));
    let floor = add(&mut app, material_with_meta(0, 0));
    config(&mut app, |c| {
        c.enabled = true;
        c.water_depth = true;
        c.underwater_fx = true;
    });
    app.update();
    assert_ne!(exp_bits(&app, &water) & Q3_EXP_WATER_DEPTH, 0);
    assert_ne!(exp_bits(&app, &floor) & Q3_EXP_UNDERWATER_CAUSTICS, 0);
    assert_eq!(exp_bits(&app, &floor) & Q3_EXP_WATER_DEPTH, 0);

    // `r_waterQuality 0` (Classic water): neither depth water nor caustics.
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .overrides
        .water_quality = Some(0);
    app.update();
    assert_eq!(exp_bits(&app, &water), 0);
    assert_eq!(exp_bits(&app, &floor), 0);

    // Back to reflective water: restored live.
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .overrides
        .water_quality = Some(1);
    app.update();
    assert_ne!(exp_bits(&app, &water) & Q3_EXP_WATER_DEPTH, 0);
    assert_ne!(exp_bits(&app, &floor) & Q3_EXP_UNDERWATER_CAUSTICS, 0);
}

#[test]
fn underwater_state_transition_drives_caustics_uniform() {
    let mut app = headless_app();
    let floor = add(&mut app, material_with_meta(0, 0));
    config(&mut app, |c| {
        c.enabled = true;
        c.underwater_fx = true;
    });
    app.update();
    assert_ne!(exp_bits(&app, &floor) & Q3_EXP_UNDERWATER_CAUSTICS, 0);
    // Camera submersion is carried by `Q3_GLOBAL_SCENE_TEXTURE_HANDLE` (`uw_medium`), so
    // diving/surfacing leaves `exp_sky_tint.w == 0.0` and triggers zero per-material churn.
    assert_eq!(get(&app, &floor).extension.params.exp_sky_tint.w, 0.0);
    app.world_mut().resource_mut::<GlobalFogState>().underwater = true;
    app.update();
    assert_eq!(get(&app, &floor).extension.params.exp_sky_tint.w, 0.0);
    app.world_mut().resource_mut::<GlobalFogState>().underwater = false;
    app.update();
    assert_eq!(get(&app, &floor).extension.params.exp_sky_tint.w, 0.0);
}

#[test]
fn pom_never_runs_on_neutral_height_and_generates_heights_lazily_on_toggle() {
    let vfs = temp_vfs("pom_lazy", &[("textures/test/stone_wall.png", brick_png())]);
    let def = ShaderLibrary::default_for_texture("textures/test/stone_wall");
    assert_ne!(
        compute_exp_meta_flags(&def, true, Some((32, 32))) & Q3_META_ALLOW_POM,
        0,
        "lightmapped stone wall is POM-eligible"
    );

    let mut app = headless_app();
    app.insert_resource(MapVfsResource {
        vfs: Arc::clone(&vfs),
        shaders: Arc::new(ShaderLibrary::default()),
    })
    .init_resource::<TextureCache>()
    .init_resource::<Q3MaterialAnimations>();

    // Built with POM off (as on a normal map load): no height map is generated.
    let wall = app
        .world_mut()
        .resource_scope(|world, mut cache: Mut<TextureCache>| {
            world.resource_scope(|world, mut images: Mut<Assets<Image>>| {
                world.resource_scope(|world, mut mats: Mut<Assets<Q3EnhancedMaterial>>| {
                    let settings = world.resource::<RenderSettings>().clone();
                    let mut anims = Q3MaterialAnimations::default();
                    build_shader_material(
                        &def,
                        true,
                        &vfs,
                        &settings,
                        &mut cache,
                        &mut images,
                        &mut mats,
                        &mut anims,
                    )
                })
            })
        });
    assert!(get(&app, &wall).extension.height_texture.is_none());
    assert_eq!(
        app.world().resource::<TextureCache>().pending_pom_heights(),
        1
    );

    // Visual Lab on without POM: still no heights (zero cost until POM is wanted).
    config(&mut app, |c| c.enabled = true);
    app.update();
    assert!(get(&app, &wall).extension.height_texture.is_none());
    assert_eq!(
        app.world().resource::<TextureCache>().pending_pom_heights(),
        1
    );

    // A POM-eligible material carrying only the neutral 1x1 fallback never gets the POM bit
    // (POM over a constant height is a uniform, view-dependent UV shift).
    let neutral = app
        .world()
        .resource::<VisualLabRuntimeAssets>()
        .neutral_fallback
        .clone()
        .expect("neutral fallback");
    let mut neutral_only = get(&app, &wall);
    neutral_only.extension.height_texture = Some(neutral);
    let neutral_only = add(&mut app, neutral_only);

    // POM on: the height map is generated lazily and the POM bit set, no reload needed.
    config(&mut app, |c| c.pom = true);
    app.update();
    let m = get(&app, &wall);
    assert!(m.extension.height_texture.is_some());
    assert_ne!(m.extension.params.exp_info.x & Q3_EXP_POM, 0);
    assert!(m.extension.params.exp_params.y > 0.0);
    assert_eq!(
        app.world().resource::<TextureCache>().pending_pom_heights(),
        0
    );
    assert!(app.world().resource::<TextureCache>().pom_heights());
    assert_eq!(exp_bits(&app, &neutral_only) & Q3_EXP_POM, 0);

    // POM off: bit cleared live, the generated height map is kept for the next toggle.
    config(&mut app, |c| c.pom = false);
    app.update();
    let m = get(&app, &wall);
    assert_eq!(m.extension.params.exp_info.x & Q3_EXP_POM, 0);
    assert!(m.extension.height_texture.is_some());
    config(&mut app, |c| c.pom = true);
    app.update();
    assert_ne!(exp_bits(&app, &wall) & Q3_EXP_POM, 0);
}

#[test]
fn skinned_bodies_share_world_haze_and_clear_it_on_preset_change() {
    let mut app = headless_app();
    app.init_resource::<MdmBonePaletteAtlas>()
        .insert_resource(VisualLabConfig::default());
    let wall = add(&mut app, material_with_meta(0, 0));
    let head = add(&mut app, material_with_meta(Q3_META_CHARACTER, 0));
    {
        let mut runtime = app.world_mut().resource_mut::<VisualLabRuntimeAssets>();
        runtime.has_sun = true;
        runtime.sun_intensity = 150.0;
    }
    app.update();

    let params = get(&app, &wall).extension.params;
    assert_ne!(params.exp_info.x & Q3_EXP_AERIAL_PERSPECTIVE, 0);
    assert_eq!(params.exp_info.x & Q3_EXP_CHARACTER_LIGHTING, 0);
    assert_ne!(exp_bits(&app, &head) & Q3_EXP_CHARACTER_LIGHTING, 0);
    let sky = params
        .exp_sky_tint
        .truncate()
        .extend(params.base_tc_offset.w);
    assert!(sky.w > 0.0);
    let atlas = app.world().resource::<MdmBonePaletteAtlas>();
    assert_eq!(atlas.read_texel(0, 388), sky);
    let sun = atlas.read_texel(0, 389);
    assert_eq!(sun.truncate(), params.exp_sun_dir.truncate());
    assert_eq!(sun.w, 1.0);

    // The directional-light filter can be disabled independently of atmospheric haze.
    config(&mut app, |c| c.dir_lightgrid = false);
    app.update();
    assert_eq!(exp_bits(&app, &head) & Q3_EXP_CHARACTER_LIGHTING, 0);
    let atlas = app.world().resource::<MdmBonePaletteAtlas>();
    assert_eq!(atlas.read_texel(0, 388), sky);
    assert_eq!(atlas.read_texel(0, 389).w, 0.0);

    app.insert_resource(RenderSettings::with_preset(VisualPreset::Classic));
    app.update();
    assert_eq!(exp_bits(&app, &wall) & Q3_EXP_AERIAL_PERSPECTIVE, 0);
    let atlas = app.world().resource::<MdmBonePaletteAtlas>();
    assert_eq!(atlas.read_texel(0, 388), Vec4::ZERO);
    assert_eq!(atlas.read_texel(0, 389), Vec4::ZERO);
}

#[test]
fn water_waves_flag_toggles_only_on_water_and_respects_water_quality_and_classic() {
    let mut app = headless_app();
    let water = add(&mut app, material_with_meta(0, Q3_FLAG_IS_WATER));
    let floor = add(&mut app, material_with_meta(0, 0));
    config(&mut app, |c| {
        c.enabled = true;
        c.water_waves = true;
    });
    app.update();
    assert_ne!(exp_bits(&app, &water) & Q3_EXP_WATER_WAVES, 0);
    assert_eq!(exp_bits(&app, &floor) & Q3_EXP_WATER_WAVES, 0);

    // `r_waterQuality 0` clears Q3_EXP_WATER_WAVES cleanly.
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .overrides
        .water_quality = Some(0);
    app.update();
    assert_eq!(exp_bits(&app, &water) & Q3_EXP_WATER_WAVES, 0);

    // Restore water quality, then Classic preset clears it cleanly.
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .overrides
        .water_quality = Some(1);
    app.update();
    assert_ne!(exp_bits(&app, &water) & Q3_EXP_WATER_WAVES, 0);
    app.world_mut()
        .insert_resource(RenderSettings::with_preset(VisualPreset::Classic));
    app.update();
    assert_eq!(exp_bits(&app, &water) & Q3_EXP_WATER_WAVES, 0);
}

#[test]
fn runtime_diagnostic_counter_updates_never_trigger_full_material_rescan() {
    let mut app = headless_app();
    let wall = add(&mut app, material_with_meta(0, 0));
    config(&mut app, |c| {
        c.enabled = true;
        c.ibl = true;
    });
    app.update();
    assert_ne!(exp_bits(&app, &wall) & Q3_EXP_IBL, 0);
    // Drain the `AssetEvent::Added` emitted by `Assets::track_assets` in frame 1's
    // `PostUpdate` before testing steady-state diagnostic counter updates.
    app.update();

    // Clear the bit directly on the existing asset (`AssetEvent::Modified` is not an `Added`
    // event), then mutate live diagnostic counters on `VisualLabRuntimeAssets`: because none
    // of the material-relevant fields changed, `sync_visual_lab_materials_system` must skip
    // a full rescan.
    app.world_mut()
        .resource_mut::<Assets<Q3EnhancedMaterial>>()
        .get_mut(&wall)
        .unwrap()
        .extension
        .params
        .exp_info
        .x = 0;
    {
        let mut rt = app.world_mut().resource_mut::<VisualLabRuntimeAssets>();
        rt.alpha_shadow_batches = 8;
        rt.alpha_shadow_active = 3;
        rt.volumetric_local_lights_active = 2;
        rt.tinted_glass_cookies = 4;
    }
    app.update();
    assert_eq!(
        exp_bits(&app, &wall) & Q3_EXP_IBL,
        0,
        "diagnostic counter updates on VisualLabRuntimeAssets triggered a material rescan"
    );

    // Changing a genuinely material-relevant field (`has_sun`) DOES trigger a rescan.
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .has_sun = true;
    app.update();
    assert_ne!(exp_bits(&app, &wall) & Q3_EXP_IBL, 0);
    assert_eq!(get(&app, &wall).extension.params.exp_sun_dir.w, 1.0);
}

#[test]
fn full_metallic_materials_are_preserved_without_redundant_boost_or_clamp_overflow() {
    let mut app = headless_app();
    let mut bare_steel = material_with_meta(Q3_META_BAKED_METAL, 0);
    bare_steel.base.metallic = 0.85;
    bare_steel.extension.params.exp_lg_directed.w = 0.85;
    let bare_steel = add(&mut app, bare_steel);

    let mut authored_metal = material_with_meta(Q3_META_BAKED_METAL, 0);
    authored_metal.base.metallic = 1.0;
    authored_metal.base.metallic_roughness_texture = Some(Handle::default());
    authored_metal.extension.params.exp_lg_directed.w = 0.9;
    let authored_metal = add(&mut app, authored_metal);

    config(&mut app, |c| {
        c.enabled = true;
        c.ibl = true;
    });
    app.update();
    assert!(
        (get(&app, &bare_steel).base.metallic - 0.85).abs() < 1e-6,
        "full metallic bare steel must not be reduced or inflated"
    );
    assert!(
        (get(&app, &authored_metal).base.metallic - 1.0).abs() < 1e-6,
        "authored metallic map scalar must stay at 1.0"
    );

    config(&mut app, |c| c.ibl = false);
    app.update();
    assert!((get(&app, &bare_steel).base.metallic - 0.85).abs() < 1e-6);
    assert!((get(&app, &authored_metal).base.metallic - 1.0).abs() < 1e-6);
}

#[test]
fn ibl_shelter_factor_suppresses_outdoor_sky_inside_bunkers_even_near_lamps() {
    // Open sky / invalid ceiling keeps full sky reflection.
    assert_eq!(ibl_shelter_factor(256.0, 0.0, 0.0), 1.0);
    // Courtyard ground at ceiling height gets full sky reflection.
    assert_eq!(ibl_shelter_factor(0.0, 1.0, 0.0), 1.0);
    // Surface 8 units under roof lip stays exposed.
    assert_eq!(ibl_shelter_factor(256.0, 1.0, 248.0), 1.0);
    // Deep inside a bunker (120 units below roof): outdoor sky IBL is completely suppressed,
    // even when a bright indoor lamp gives high lightmap luminance.
    assert_eq!(ibl_shelter_factor(256.0, 1.0, 136.0), 0.0);
    assert_eq!(
        ibl_local_weight_with_shelter(Some(Vec3::splat(0.8)), Some((256.0, 1.0)), 136.0),
        0.0
    );
    // Sunlit outdoor steel on the roof gets full sky IBL.
    assert_eq!(
        ibl_local_weight_with_shelter(Some(Vec3::splat(0.8)), Some((256.0, 1.0)), 256.0),
        1.0
    );
    // Mid-transition overhang (30 units below roof) blends smoothly between 0 and 1.
    let mid = ibl_shelter_factor(256.0, 1.0, 226.0);
    assert!(mid > 0.2 && mid < 0.8, "mid = {mid}");
}

#[test]
fn ibl_syncs_interior_probe_and_ceiling_texture_on_dry_maps() {
    let mut app = headless_app();
    let metal = add(&mut app, material_with_meta(Q3_META_BAKED_METAL, 0));
    let ceil_handle = app
        .world_mut()
        .resource_mut::<Assets<Image>>()
        .add(Image::default());
    {
        let mut rt = app.world_mut().resource_mut::<VisualLabRuntimeAssets>();
        rt.ceiling_texture = Some(ceil_handle.clone());
        rt.ceiling_valid = true;
        rt.ceiling_bounds = Vec4::new(-256.0, -256.0, 1.0 / 512.0, 1.0 / 512.0);
        rt.interior_probe_radiance = Vec3::new(0.14, 0.10, 0.06);
    }
    // Dry map (no WeatherConfig / WeatherKind::None): IBL alone still binds ceiling_texture
    // and interior_probe_radiance for shelter masking.
    config(&mut app, |c| {
        c.enabled = true;
        c.ibl = true;
    });
    app.update();
    let m = get(&app, &metal);
    assert_eq!(m.extension.ceiling_texture.as_ref(), Some(&ceil_handle));
    assert_eq!(
        m.extension.params.exp_interior_probe,
        Vec4::new(0.14, 0.10, 0.06, 1.0)
    );
}

#[test]
fn graduated_et_gold_defaults_activate_without_exp_master_switch_and_classic_clears_all() {
    let mut app = headless_app();
    app.insert_resource(VisualLabConfig::default());
    app.insert_resource(WeatherConfig {
        kind: WeatherKind::Rain,
        ..Default::default()
    });
    let ceil_handle = app
        .world_mut()
        .resource_mut::<Assets<Image>>()
        .add(Image::default());
    {
        let mut rt = app.world_mut().resource_mut::<VisualLabRuntimeAssets>();
        rt.ceiling_texture = Some(ceil_handle);
        rt.ceiling_valid = true;
        rt.ceiling_bounds = Vec4::new(-256.0, -256.0, 1.0 / 512.0, 1.0 / 512.0);
    }
    let stone = add(
        &mut app,
        material_with_meta(Q3_META_ALLOW_MICRO_DETAIL | Q3_META_ALLOW_POM, 0),
    );
    let bush = add(
        &mut app,
        material_with_meta(
            Q3_META_ALLOW_FOLIAGE_BACKLIGHT | Q3_META_ALLOW_FOLIAGE_SWAY,
            0,
        ),
    );
    let water = add(&mut app, material_with_meta(0, Q3_FLAG_IS_WATER));

    app.update();
    assert!(!app.world().resource::<VisualLabConfig>().enabled);
    let stone_bits = exp_bits(&app, &stone);
    assert_ne!(stone_bits & Q3_EXP_IBL, 0);
    assert_ne!(stone_bits & Q3_EXP_MICRO_DETAIL, 0);
    assert_ne!(stone_bits & Q3_EXP_WEATHER_RAIN, 0);
    assert_eq!(
        stone_bits & (Q3_EXP_POM | Q3_EXP_UNDERWATER_CAUSTICS),
        0,
        "experimental material flags must stay off by default"
    );
    assert_ne!(exp_bits(&app, &bush) & Q3_EXP_FOLIAGE_BACKLIGHT, 0);
    // Only sway-eligible materials get the sway bit and the sway vector (`exp_wind.xz`)
    // read by the `q3_foliage_sway.wgsl` vertex stage.
    assert_ne!(exp_bits(&app, &bush) & Q3_EXP_FOLIAGE_SWAY, 0);
    let sway = foliage_sway_vector(WeatherConfig::default().wind);
    let bush_wind = get(&app, &bush).extension.params.exp_wind;
    assert_eq!(Vec2::new(bush_wind.x, bush_wind.z), sway);
    assert!(sway.length() > 1.0);
    assert_eq!(exp_bits(&app, &stone) & Q3_EXP_FOLIAGE_SWAY, 0);
    assert_eq!(
        get(&app, &stone).extension.params.exp_wind.xyz(),
        Vec3::ZERO
    );
    assert_eq!(
        exp_bits(&app, &water) & (Q3_EXP_WATER_DEPTH | Q3_EXP_WATER_WAVES),
        0
    );

    // A wind change reaches the sway materials (and only them).
    app.world_mut().resource_mut::<WeatherConfig>().wind = Vec3::new(0.0, 0.0, -40.0);
    app.update();
    let gust = foliage_sway_vector(Vec3::new(0.0, 0.0, -40.0));
    assert_ne!(gust, sway);
    let bush_wind = get(&app, &bush).extension.params.exp_wind;
    assert_eq!(Vec2::new(bush_wind.x, bush_wind.z), gust);
    assert_eq!(
        get(&app, &stone).extension.params.exp_wind.xyz(),
        Vec3::ZERO
    );

    // Classic strictly clears all graduated flags.
    app.world_mut()
        .insert_resource(RenderSettings::with_preset(VisualPreset::Classic));
    app.update();
    assert_eq!(exp_bits(&app, &stone), 0);
    assert_eq!(exp_bits(&app, &bush), 0);
    assert_eq!(exp_bits(&app, &water), 0);
}
