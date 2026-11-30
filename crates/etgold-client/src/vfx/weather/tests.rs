use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageFilterMode, ImageSampler};
use bevy::pbr::FogFalloff;
use bevy::render::render_resource::TextureFormat;
use bevy_hanabi::ExprWriter;
use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspDrawVert, BspEntity, BspFace, BspFog, BspHeader, BspModel,
    BspShader, BspVisData, FaceType, LUMP_COUNT, LightGrid, LumpDirEntry,
};
use etgold_physics::contents::{CONTENTS_SOLID, SURF_SKY};

use super::ceiling::WEATHER_CEILING_TEX_SIZE;
use super::*;
use crate::vfx::et_pos_to_bevy;

fn minimal_bsp_with_roof_and_courtyard() -> BspMap {
    // Worldspawn bounds: ET X in [0..256], Y in [0..256], Z in [0..256].
    // In Bevy Y-up: X in [0..256], Z in [-256..0], Y in [0..256].
    // Ground covers full [0..256, 0..256] at ET Z = 0 (Bevy Y = 0).
    // Bunker roof covers ET X in [0..128], Y in [0..128] at ET Z = 160 (Bevy Y = 160).
    // Sky brush sits at ET Z = 256 (must be ignored by SkyCeilingMap!).
    let mut draw_verts = Vec::new();
    let mut push_quad = |x0: f32, y0: f32, x1: f32, y1: f32, z: f32| -> i32 {
        let start = draw_verts.len() as i32;
        let corners = [
            glam::Vec3::new(x0, y0, z),
            glam::Vec3::new(x1, y0, z),
            glam::Vec3::new(x1, y1, z),
            glam::Vec3::new(x0, y1, z),
        ];
        for pos in corners {
            draw_verts.push(BspDrawVert {
                position: pos,
                uv0: glam::Vec2::ZERO,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::Z,
                color: [255; 4],
            });
        }
        start
    };

    let ground_v = push_quad(0.0, 0.0, 256.0, 256.0, 0.0);
    let roof_v = push_quad(0.0, 0.0, 128.0, 128.0, 160.0);
    let sky_v = push_quad(0.0, 0.0, 256.0, 256.0, 256.0);

    let quad_indices = [0_i32, 1, 2, 0, 2, 3];
    let mut draw_indexes = Vec::new();
    draw_indexes.extend_from_slice(&quad_indices);
    draw_indexes.extend_from_slice(&quad_indices);
    draw_indexes.extend_from_slice(&quad_indices);

    let make_face = |shader_num: i32, first_vert: i32, first_index: i32| BspFace {
        shader_num,
        fog_num: -1,
        face_type: FaceType::Planar,
        first_vert,
        num_verts: 4,
        first_index,
        num_indexes: 6,
        lightmap_num: -1,
        lightmap_x: 0,
        lightmap_y: 0,
        lightmap_width: 0,
        lightmap_height: 0,
        lightmap_origin: glam::Vec3::ZERO,
        lightmap_vecs: [glam::Vec3::X, glam::Vec3::Y, glam::Vec3::Z],
        patch_width: 0,
        patch_height: 0,
    };

    let mut ws = BspEntity::default();
    ws.properties
        .insert("classname".to_owned(), "worldspawn".to_owned());
    ws.properties
        .insert("atmosphere".to_owned(), "T=RAIN,B=5 10,C=0.5".to_owned());
    ws.properties
        .insert("fogparms".to_owned(), "( 0.5 0.6 0.7 ) 2400".to_owned());

    BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: vec![ws],
        shaders: vec![
            BspShader {
                name: "textures/bunker/concrete".to_owned(),
                surface_flags: 0,
                content_flags: CONTENTS_SOLID as i32,
            },
            BspShader {
                name: "textures/skies/sd_oasis".to_owned(),
                surface_flags: SURF_SKY as i32,
                content_flags: 0,
            },
        ],
        planes: Vec::new(),
        nodes: Vec::new(),
        leaves: Vec::new(),
        leaf_faces: Vec::new(),
        leaf_brushes: Vec::new(),
        models: vec![BspModel {
            mins: glam::Vec3::new(0.0, 0.0, 0.0),
            maxs: glam::Vec3::new(256.0, 256.0, 256.0),
            first_face: 0,
            num_faces: 3,
            first_brush: 0,
            num_brushes: 0,
        }],
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts,
        draw_indexes,
        fogs: vec![BspFog {
            shader: "textures/skies/sd_siwafog".to_owned(),
            brush_num: 0,
            visible_side: -1,
        }],
        faces: vec![
            make_face(0, ground_v, 0),
            make_face(0, roof_v, 6),
            make_face(1, sky_v, 12),
        ],
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    }
}

#[test]
fn sky_ceiling_map_clips_indoor_bunker_and_allows_outdoor_courtyard() {
    let bsp = minimal_bsp_with_roof_and_courtyard();
    let map = SkyCeilingMap::from_bsp(&bsp, 16.0);

    // Under bunker roof: ET (64, 64, 48) -> Bevy (64, 48, -64). Roof is at Y = 160.
    let inside_bunker = et_pos_to_bevy(glam::Vec3::new(64.0, 64.0, 48.0));
    assert!(map.is_sheltered(inside_bunker));
    assert!(map.should_clip_particle(inside_bunker));

    // Above bunker roof: ET (64, 64, 200) -> Bevy (64, 200, -64). Open to sky!
    let above_bunker = et_pos_to_bevy(glam::Vec3::new(64.0, 64.0, 200.0));
    assert!(!map.is_sheltered(above_bunker));
    assert!(!map.should_clip_particle(above_bunker));

    // Outdoor courtyard: ET (200, 200, 48) -> Bevy (200, 48, -200). Only ground at Y = 0
    // (sky brush at Y = 256 must NOT shelter the courtyard!).
    let courtyard_air = et_pos_to_bevy(glam::Vec3::new(200.0, 200.0, 48.0));
    assert!(!map.is_sheltered(courtyard_air));
    assert!(!map.should_clip_particle(courtyard_air));

    // Hitting courtyard ground at Y <= 0 clips the raindrop.
    let courtyard_ground = et_pos_to_bevy(glam::Vec3::new(200.0, 200.0, 0.0));
    assert!(map.should_clip_particle(courtyard_ground));
}

#[test]
fn detects_map_weather_from_worldspawn_atmosphere() {
    let bsp = minimal_bsp_with_roof_and_courtyard();
    assert_eq!(detect_map_weather(&bsp), WeatherKind::Rain);
}

#[test]
fn sync_map_fog_never_clobbers_sky_portal_camera() {
    let mut app = App::new();
    app.init_resource::<MapFogSettings>()
        .add_systems(Update, sync_map_fog_to_cameras);

    let portal_fog = DistanceFog {
        color: Color::srgb(0.1, 0.2, 0.9),
        falloff: FogFalloff::Linear {
            start: 100.0,
            end: 900.0,
        },
        ..default()
    };
    let main_cam = app.world_mut().spawn(Camera3d::default()).id();
    let portal_cam = app
        .world_mut()
        .spawn((Camera3d::default(), SkyPortalCamera, portal_fog.clone()))
        .id();

    // Applying underwater/map fog updates main camera only.
    app.world_mut().resource_mut::<MapFogSettings>().fog = Some(DistanceFog {
        color: Color::srgb(0.05, 0.4, 0.35),
        falloff: FogFalloff::Exponential { density: 0.004 },
        ..default()
    });
    app.update();

    let main_fog = app
        .world()
        .get::<DistanceFog>(main_cam)
        .expect("main camera gets map fog");
    assert_eq!(main_fog.color, Color::srgb(0.05, 0.4, 0.35));

    let portal_after = app
        .world()
        .get::<DistanceFog>(portal_cam)
        .expect("sky portal camera keeps its independent fog");
    assert_eq!(portal_after.color, portal_fog.color);

    // Clearing MapFogSettings removes fog from main camera without touching SkyPortalCamera.
    app.world_mut().resource_mut::<MapFogSettings>().fog = None;
    app.update();

    assert!(app.world().get::<DistanceFog>(main_cam).is_none());
    let portal_still = app
        .world()
        .get::<DistanceFog>(portal_cam)
        .expect("sky portal fog must survive MapFogSettings clear");
    assert_eq!(portal_still.color, portal_fog.color);
}

#[test]
fn gpu_weather_emitter_clips_indoors_and_falls_back_when_effects_absent() {
    // 1. Headless fallback without Assets<EffectAsset> must not panic.
    let mut headless = App::new();
    headless
        .insert_resource(WeatherConfig {
            kind: WeatherKind::Rain,
            ..default()
        })
        .init_resource::<VfxQuality>()
        .init_resource::<SkyCeilingMap>()
        .add_systems(Startup, init_weather_assets)
        .add_systems(Update, tick_weather_particles);
    headless.update();
    assert!(headless.world().get_resource::<WeatherAssets>().is_none());

    // 2. With Assets<EffectAsset>, rain spawns a single GPU emitter (zero CPU cuboid meshes).
    let bsp = minimal_bsp_with_roof_and_courtyard();
    let ceiling = SkyCeilingMap::from_bsp(&bsp, 16.0);
    let mut app = App::new();
    app.init_resource::<Assets<EffectAsset>>()
        .insert_resource(WeatherConfig {
            kind: WeatherKind::Rain,
            ..default()
        })
        .init_resource::<VfxQuality>()
        .insert_resource(ceiling.clone())
        .add_systems(Startup, init_weather_assets)
        .add_systems(Update, tick_weather_particles);

    // Place camera outdoors in courtyard.
    let cam = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            GlobalTransform::from(Transform::from_translation(et_pos_to_bevy(
                glam::Vec3::new(200.0, 200.0, 48.0),
            ))),
        ))
        .id();
    app.update();

    let mut emitters = app
        .world_mut()
        .query::<(&WeatherEmitter, &ParticleEffect, &EffectSpawner)>();
    let collected: Vec<_> = emitters.iter(app.world()).collect();
    assert_eq!(collected.len(), 1);
    assert_eq!(collected[0].0.kind, WeatherKind::Rain);
    assert!(collected[0].2.active);

    // Standing indoors next to the open courtyard keeps the emitter active and extends
    // kill_min_y down to courtyard ground level so outdoor rain remains visible through
    // doorways/windows (per-column GPU clipping prevents any drop from rendering under the
    // bunker roof).
    let indoor_clip = compute_weather_clip_volume(
        et_pos_to_bevy(glam::Vec3::new(64.0, 64.0, 48.0)),
        &WeatherConfig {
            kind: WeatherKind::Rain,
            ..default()
        },
        &ceiling,
    );
    assert!(
        indoor_clip.active,
        "rain outside must remain visible from an indoor doorway/bunker edge"
    );
    let kill_min_y = indoor_clip.kill_center.y - indoor_clip.kill_half_size.y;
    assert!(
        kill_min_y <= 0.0,
        "kill volume must reach outdoor ground level (got {kill_min_y})"
    );

    // Standing deep inside a huge sheltered interior with no nearby sky pauses emission.
    let deep_bunker =
        SkyCeilingMap::from_grid(-2048.0, -2048.0, 64.0, 64, 64, vec![200.0; 64 * 64]);
    let deep_clip = compute_weather_clip_volume(
        Vec3::new(0.0, 48.0, 0.0),
        &WeatherConfig {
            kind: WeatherKind::Rain,
            spawn_radius: 420.0,
            ..default()
        },
        &deep_bunker,
    );
    assert!(
        !deep_clip.active,
        "deep indoor areas with no nearby sky pause rain"
    );

    // GPU ceiling texture & shader code sanity checks.
    let (tex, bounds) = build_weather_ceiling_texture(&ceiling);
    assert_eq!(tex.texture_descriptor.format, TextureFormat::Rg16Float);
    assert_eq!(tex.asset_usage, RenderAssetUsages::RENDER_WORLD);
    assert_eq!(
        tex.data.as_ref().map(Vec::len),
        Some((WEATHER_CEILING_TEX_SIZE * WEATHER_CEILING_TEX_SIZE * 4) as usize)
    );
    assert!(matches!(
        tex.sampler,
        ImageSampler::Descriptor(ref desc)
            if desc.mag_filter == ImageFilterMode::Nearest
                && desc.min_filter == ImageFilterMode::Nearest
    ));
    assert!(bounds.z > 0.0 && bounds.w > 0.0);
    let clip_wgsl = WeatherCeilingClipModifier {
        slot: 0,
        ceiling_bounds: ExprWriter::new().lit(Vec4::ZERO).expr(),
        margin: 18.0,
    }
    .update_code("properties[properties_array_index].ceiling_bounds");
    assert!(clip_wgsl.contains("textureLoad(material_texture_0"));
    assert!(clip_wgsl.contains("wc_sample.r + 18.00"));
    assert!(clip_wgsl.contains("is_alive = false;"));
    let rain_frag = RainStreakRenderModifier::fragment_code();
    assert!(rain_frag.contains("rain_length"));
    assert!(!rain_frag.contains("smoothstep(1.0, 0.84"));
    assert!(!rain_frag.contains("pow("));

    // Switching to WeatherKind::None despawns the GPU emitter cleanly.
    app.world_mut()
        .entity_mut(cam)
        .insert(GlobalTransform::from(Transform::from_translation(
            et_pos_to_bevy(glam::Vec3::new(64.0, 64.0, 48.0)),
        )));
    app.world_mut().resource_mut::<WeatherConfig>().kind = WeatherKind::None;
    app.update();
    let mut emitters_after = app.world_mut().query::<&WeatherEmitter>();
    assert_eq!(emitters_after.iter(app.world()).count(), 0);
}

#[test]
fn occluded_world_pauses_weather_emitter_until_visible() {
    let bsp = minimal_bsp_with_roof_and_courtyard();
    let mut app = App::new();
    app.init_resource::<Assets<EffectAsset>>()
        .insert_resource(WeatherConfig {
            kind: WeatherKind::Rain,
            ..default()
        })
        .init_resource::<VfxQuality>()
        .insert_resource(SkyCeilingMap::from_bsp(&bsp, 16.0))
        .insert_resource(WorldViewOcclusion::with_occluded(true))
        .add_systems(Startup, init_weather_assets)
        .add_systems(Update, tick_weather_particles);
    app.world_mut().spawn((
        Camera3d::default(),
        GlobalTransform::from(Transform::from_translation(et_pos_to_bevy(
            glam::Vec3::new(200.0, 200.0, 48.0),
        ))),
    ));
    let spawners = |app: &mut App| -> Vec<(bool, Vec3)> {
        let mut q = app
            .world_mut()
            .query_filtered::<(&EffectSpawner, &Transform), With<WeatherEmitter>>();
        q.iter(app.world())
            .map(|(s, tf)| (s.active, tf.translation))
            .collect()
    };

    // Behind an opaque menu no GPU emitter is created.
    app.update();
    assert!(spawners(&mut app).is_empty());

    // Visible: one active emitter.
    app.insert_resource(WorldViewOcclusion::with_occluded(false));
    app.update();
    let visible = spawners(&mut app);
    assert_eq!(visible.len(), 1);
    assert!(visible[0].0);

    // Occluded again (cinematic): emission pauses in place.
    app.insert_resource(WorldViewOcclusion::with_occluded(true));
    app.update();
    let paused = spawners(&mut app);
    assert_eq!(paused.len(), 1);
    assert!(!paused[0].0);
    assert_eq!(paused[0].1, visible[0].1);

    // And resumes once the view is visible.
    app.insert_resource(WorldViewOcclusion::with_occluded(false));
    app.update();
    assert!(spawners(&mut app)[0].0);
}

#[test]
fn weather_emitter_snaps_to_sky_grid_cells() {
    let ceiling = SkyCeilingMap::from_grid(0.0, 0.0, 32.0, 8, 8, vec![f32::NEG_INFINITY; 64]);
    let config = WeatherConfig {
        kind: WeatherKind::Rain,
        ..default()
    };
    let a = compute_weather_clip_volume(Vec3::new(40.0, 10.0, 40.0), &config, &ceiling);
    let b = compute_weather_clip_volume(Vec3::new(62.0, 20.0, 35.0), &config, &ceiling);
    assert_eq!(a, b, "moving inside one sky cell must not move the emitter");
    assert_eq!((a.emitter_pos.x, a.emitter_pos.z), (48.0, 48.0));
    assert_eq!((a.kill_center.x, a.kill_center.z), (48.0, 48.0));

    let c = compute_weather_clip_volume(Vec3::new(70.0, 10.0, 40.0), &config, &ceiling);
    assert_eq!(c.emitter_pos.x, 80.0, "crossing a cell boundary re-centers");
}

#[derive(Resource, Default)]
struct EmitterMoves(usize);

fn count_emitter_moves(
    q: Query<(), (Changed<Transform>, With<WeatherEmitter>)>,
    mut moves: ResMut<EmitterMoves>,
) {
    moves.0 = q.iter().count();
}

#[test]
fn weather_emitter_follows_active_camera_and_stays_unchanged_within_cell() {
    let mut app = App::new();
    app.init_resource::<Assets<EffectAsset>>()
        .init_resource::<EmitterMoves>()
        .insert_resource(WeatherConfig {
            kind: WeatherKind::Rain,
            ..default()
        })
        .init_resource::<VfxQuality>()
        .insert_resource(SkyCeilingMap::from_grid(
            0.0,
            0.0,
            32.0,
            8,
            8,
            vec![f32::NEG_INFINITY; 64],
        ))
        .add_systems(Startup, init_weather_assets)
        .add_systems(
            Update,
            (tick_weather_particles, count_emitter_moves).chain(),
        );
    // A parked inactive camera far away must not drive the emitter.
    app.world_mut().spawn((
        Camera3d::default(),
        Camera {
            is_active: false,
            ..default()
        },
        GlobalTransform::from(Transform::from_xyz(5000.0, 0.0, 5000.0)),
    ));
    let cam = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            GlobalTransform::from(Transform::from_xyz(40.0, 10.0, 40.0)),
        ))
        .id();
    app.update();
    app.update();

    let mut emitters = app
        .world_mut()
        .query_filtered::<&Transform, With<WeatherEmitter>>();
    let tf = emitters.single(app.world()).expect("one emitter");
    assert_eq!((tf.translation.x, tf.translation.z), (48.0, 48.0));

    // Walking within the same cell must not touch the emitter Transform (no GPU upload).
    let move_cam = |app: &mut App, x: f32, z: f32| {
        app.world_mut()
            .entity_mut(cam)
            .insert(GlobalTransform::from(Transform::from_xyz(x, 12.0, z)));
        app.update();
        app.world().resource::<EmitterMoves>().0
    };
    assert_eq!(move_cam(&mut app, 60.0, 34.0), 0);
    assert_eq!(move_cam(&mut app, 33.0, 63.0), 0);
    // Crossing into the next cell re-centers the emitter once.
    assert_eq!(move_cam(&mut app, 70.0, 40.0), 1);
    let tf = emitters.single(app.world()).expect("one emitter");
    assert_eq!(tf.translation.x, 80.0);
}

#[test]
fn rain_and_snow_effects_generate_valid_hanabi_shaders() {
    let rain_asset = build_rain_effect();
    assert_eq!(rain_asset.capacity(), RAIN_EFFECT_CAPACITY);
    let rain = bevy_hanabi::EffectShaderSources::generate(&rain_asset, None, 0)
        .expect("rain shaders must generate cleanly");
    assert!(
        rain.init_shader_source
            .contains("textureLoad(material_texture_0"),
        "rain init shader must clip column spawn against SkyCeilingMap"
    );
    assert!(
        rain.init_shader_source.contains("spawn_column_height"),
        "rain init shader must span full spawn_column_height"
    );
    assert!(
        rain.init_shader_source.contains("streak_scale"),
        "rain init shader must modulate per-drop streak size by streak_scale"
    );
    assert!(
        rain.update_shader_source
            .contains("textureLoad(material_texture_0"),
        "rain update shader must sample SkyCeilingMap material_texture_0"
    );
    assert!(
        rain.update_shader_source
            .contains("properties[properties_array_index].ceiling_bounds"),
        "rain update shader must read ceiling_bounds property"
    );
    assert!(
        rain.update_shader_source.contains("is_alive = false;"),
        "rain update shader must reap ceiling-clipped drops"
    );
    assert!(
        !rain.render_shader_source.contains("properties_array_index"),
        "vfx_render.wesl does not define properties_array_index"
    );
    assert!(rain.render_shader_source.contains("rain_dist"));
    assert!(rain.render_shader_source.contains("rain_across"));
    assert!(rain.render_shader_source.contains("rain_speed_scale"));
    assert!(
        rain.layout_flags
            .contains(bevy_hanabi::LayoutFlags::NEEDS_UV)
    );

    let snow_asset = build_snow_effect();
    assert!(
        snow_asset.capacity() >= 4096,
        "snow particle buffer capacity must be >= 4096 for Railgun D=2400 (got {})",
        snow_asset.capacity()
    );
    let snow = bevy_hanabi::EffectShaderSources::generate(&snow_asset, None, 0)
        .expect("snow shaders must generate cleanly");
    assert!(
        snow.init_shader_source
            .contains("textureLoad(material_texture_0"),
        "snow init shader must clip full-column spawn against SkyCeilingMap"
    );
    assert!(
        snow.init_shader_source.contains("spawn_column_height"),
        "snow init shader must distribute across full sky-to-ground column"
    );
    assert!(
        snow.init_shader_source.contains("particle.size"),
        "snow init shader must randomize per-flake Attribute::SIZE"
    );
    assert!(
        snow.update_shader_source
            .contains("textureLoad(material_texture_0")
    );
    assert!(!snow.render_shader_source.contains("properties_array_index"));
    assert!(
        snow.render_shader_source.contains("snow_core"),
        "snow must render with crisp bright-core SnowFlakeRenderModifier"
    );
    assert!(
        snow.render_shader_source.contains("snow_dist_scale"),
        "snow vertex shader must apply mild distance size compensation"
    );
    assert!(
        !snow.render_shader_source.contains("SoftPuffModifier"),
        "snow must not use diffuse SoftPuffModifier::SOFT"
    );
    assert!(
        snow.layout_flags
            .contains(bevy_hanabi::LayoutFlags::NEEDS_UV)
    );

    let splash_asset = build_rain_splash_effect();
    let splash = bevy_hanabi::EffectShaderSources::generate(&splash_asset, None, 0)
        .expect("rain splash shaders must generate cleanly");
    assert!(
        splash
            .layout_flags
            .contains(bevy_hanabi::LayoutFlags::NEEDS_UV)
    );
    let splash_src = &splash.render_shader_source;
    assert!(!splash_src.contains("properties_array_index"));
}

#[test]
fn radar_rain_streaks_and_weight_scaling_match_stock_envelope() {
    let cfg = WeatherConfig::default();
    assert!(
        cfg.spawn_radius >= 850.0,
        "rain spawn_radius must cover multi-depth layers (got {})",
        cfg.spawn_radius
    );
    const {
        assert!(RAIN_STREAK_LENGTH_RANGE.0 >= 90.0 && RAIN_STREAK_LENGTH_RANGE.1 <= 160.0);
        assert!(RAIN_STREAK_WIDTH_RANGE.0 >= 0.18 && RAIN_STREAK_WIDTH_RANGE.1 <= 0.28);
    }

    let calm_scale = rain_streak_scale(1.0, Vec3::new(14.0, 0.0, -45.0));
    let gust_scale = rain_streak_scale(2.0, Vec3::new(40.0, 0.0, -90.0));
    assert!(
        gust_scale.x > calm_scale.x,
        "higher W= gust weight & wind must lengthen streaks"
    );
    assert!(
        gust_scale.y > calm_scale.y,
        "higher W= gust weight must slightly thicken streaks"
    );
    let calm_min_len = RAIN_STREAK_LENGTH_RANGE.0 * calm_scale.x;
    let gust_max_len = RAIN_STREAK_LENGTH_RANGE.1 * gust_scale.x;
    assert!((90.0..=115.0).contains(&calm_min_len));
    assert!((140.0..=180.0).contains(&gust_max_len));
    let gust_max_w = RAIN_STREAK_WIDTH_RANGE.1 * gust_scale.y;
    assert!(
        gust_max_w <= 0.28,
        "streak width stays razor-fine: {gust_max_w}"
    );

    let vert = RainStreakRenderModifier::vertex_code();
    assert!(vert.contains("smoothstep(56.0, 160.0"));
    assert!(vert.contains("smoothstep(560.0, 960.0"));
    let frag = RainStreakRenderModifier::fragment_code();
    assert!(frag.contains("vec3<f32>(0.02, 0.025, 0.03)"));
    assert!(!frag.contains("vec3<f32>(0.07, 0.09, 0.11)"));
}

#[test]
fn railgun_snow_capacity_column_fill_and_prefill_burst() {
    // 1. Capacity exceeds Railgun D=2400 steady-state demand (~2,880 active flakes).
    let railgun_rate = weather_spawn_rate(WeatherKind::Snow, VfxQuality::Ultra, 1.2);
    let steady_demand = railgun_rate * 5.5;
    assert!(
        (build_snow_effect().capacity() as f32) > steady_demand,
        "snow capacity must exceed Railgun steady-state demand ({steady_demand})"
    );
    const {
        assert!(SNOW_FLAKE_SIZE_RANGE.0 >= 2.5 && SNOW_FLAKE_SIZE_RANGE.1 >= 5.0);
    }

    // 2. Vertical column spans sky to ground and clips under bunker roofs.
    let bsp = minimal_bsp_with_roof_and_courtyard();
    let ceiling = SkyCeilingMap::from_bsp(&bsp, 16.0);
    let snow_cfg = WeatherConfig {
        kind: WeatherKind::Snow,
        intensity: 1.2,
        ..default()
    };
    let clip = compute_weather_clip_volume(
        et_pos_to_bevy(glam::Vec3::new(200.0, 200.0, 48.0)),
        &snow_cfg,
        &ceiling,
    );
    assert!(
        clip.spawn_column_height() >= 450.0,
        "snow column must span full sky-to-ground height (got {})",
        clip.spawn_column_height()
    );
    let init_wgsl = WeatherColumnInitModifier {
        slot: 0,
        ceiling_bounds: ExprWriter::new().lit(Vec4::ZERO).expr(),
        column_height: ExprWriter::new().lit(480.0_f32).expr(),
        margin: 2.0,
    }
    .init_code(
        "properties[properties_array_index].ceiling_bounds",
        "properties[properties_array_index].spawn_column_height",
    );
    assert!(init_wgsl.contains("textureLoad(material_texture_0"));
    assert!(init_wgsl.contains("wci_sample.r + 2.00"));
    assert!(init_wgsl.contains("frand() * wci_span"));

    // 3. SnowFlakeRenderModifier uses crisp bright core and valid ascending smoothsteps.
    let snow_frag = SnowFlakeRenderModifier::fragment_code();
    assert!(snow_frag.contains("snow_core"));
    assert!(!snow_frag.contains("pow("));
    let snow_vert = SnowFlakeRenderModifier::vertex_code();
    assert!(snow_vert.contains("snow_dist_scale"));
    assert!(snow_vert.contains("smoothstep(24.0, 68.0"));

    // 4. Fresh snow emitter triggers a short pre-fill burst and settles to steady rate.
    let mut app = App::new();
    app.init_resource::<Assets<EffectAsset>>()
        .insert_resource(snow_cfg)
        .init_resource::<VfxQuality>()
        .insert_resource(ceiling)
        .add_systems(Startup, init_weather_assets)
        .add_systems(Update, tick_weather_particles);
    app.world_mut().spawn((
        Camera3d::default(),
        GlobalTransform::from(Transform::from_translation(et_pos_to_bevy(
            glam::Vec3::new(200.0, 200.0, 48.0),
        ))),
    ));
    app.update();

    let prefill_rate = (railgun_rate * 4.0).min(2800.0);
    {
        let mut q = app
            .world_mut()
            .query_filtered::<&EffectSpawner, With<WeatherEmitter>>();
        let spawner = q.single(app.world()).expect("snow emitter");
        assert!(spawner.active);
        assert_eq!(spawner.settings, SpawnerSettings::rate(prefill_rate.into()));
    }

    let settle_frames = (SNOW_PREFILL_DURATION_SEC * 60.0).ceil() as usize + 2;
    for _ in 0..settle_frames {
        app.update();
    }
    {
        let mut q = app
            .world_mut()
            .query_filtered::<&EffectSpawner, With<WeatherEmitter>>();
        let spawner = q.single(app.world()).expect("snow emitter");
        assert_eq!(spawner.settings, SpawnerSettings::rate(railgun_rate.into()));
    }
}

#[test]
fn atmosphere_parser_reads_every_cg_effectparse_key() {
    let p = AtmosphereParams::parse(
        "T=RAIN,B=5 10,C=0.5 2,G=0.5 2,BV=30 100,GV=20 80,W=1 2,D=1000 1200,H=512",
    )
    .expect("rain");
    assert_eq!(p.kind, WeatherKind::Rain);
    assert_eq!(p.base_secs, (5.0, 10.0));
    assert_eq!(p.change_secs, (0.5, 2.0));
    assert_eq!(p.gust_secs, (0.5, 2.0));
    assert_eq!(p.base_vec, glam::Vec2::new(30.0, 100.0));
    assert_eq!(p.gust_vec, glam::Vec2::new(20.0, 80.0));
    assert_eq!((p.base_weight, p.gust_weight), (1.0, 2.0));
    assert_eq!((p.base_drops, p.gust_drops), (1000.0, 1200.0));
    assert_eq!(p.height_offset, 512);
    // Single values fill both slots; defaults apply to missing keys.
    let s = AtmosphereParams::parse("T=SNOW,C=0.5,D=2000").expect("snow");
    assert_eq!(s.kind, WeatherKind::Snow);
    assert_eq!(s.change_secs, (0.5, 0.5));
    assert_eq!(s.gust_vec, glam::Vec2::new(100.0, 100.0));
    // The type must come first (`"Atmospheric effect must start with a type."`).
    assert!(AtmosphereParams::parse("B=5 10,T=RAIN").is_none());
    assert!(AtmosphereParams::parse("T=HAIL").is_none());
}

#[test]
fn gust_cycle_moves_from_base_to_gust_wind_and_back() {
    let mut state = AtmosphereState {
        params: AtmosphereParams::parse("T=RAIN,B=2,C=1,G=3,BV=0 0,GV=200 0,W=1 2,D=500 1500"),
        rng: 7,
        ..AtmosphereState::default()
    };
    state.schedule_gust(0.0);
    let (calm, calm_drops, calm_weight) = state.current_with_weight(1.0).unwrap();
    assert_eq!(calm, glam::Vec2::ZERO);
    assert_eq!(calm_drops, 500.0);
    assert_eq!(calm_weight, 1.0);
    let (ramp, _, ramp_weight) = state.current_with_weight(2.5).unwrap();
    assert!(
        ramp.x > 0.0 && ramp.x < 200.0,
        "ramping into the gust: {ramp:?}"
    );
    assert!(
        ramp_weight > 1.0 && ramp_weight < 2.0,
        "ramping drop weight: {ramp_weight}"
    );
    let (gust, gust_drops, gust_weight) = state.current_with_weight(4.5).unwrap();
    assert_eq!(gust, glam::Vec2::new(200.0, 0.0));
    assert_eq!(gust_drops, 1500.0);
    assert_eq!(gust_weight, 2.0);
    // After the cycle ends a new one is scheduled from calm.
    let _ = state.current(7.5);
    let (again, _) = state.current(7.6).unwrap();
    assert_eq!(again, glam::Vec2::ZERO);
}

#[test]
fn rain_splashes_follow_rain_intensity_only() {
    assert_eq!(
        rain_splash_rate(WeatherKind::Snow, VfxQuality::Ultra, 1.0),
        0.0
    );
    assert_eq!(
        rain_splash_rate(WeatherKind::Rain, VfxQuality::Enhanced, 0.0),
        0.0
    );
    assert!(
        rain_splash_rate(WeatherKind::Rain, VfxQuality::Enhanced, 1.0)
            > rain_splash_rate(WeatherKind::Rain, VfxQuality::Classic, 1.0)
    );
}

#[test]
fn atmospheric_effects_cvar_disables_and_scales_precipitation() {
    assert_eq!(atmospheric_effects_scale(0.0), 0.0);
    assert_eq!(atmospheric_effects_scale(-1.0), 0.0);
    assert!((atmospheric_effects_scale(0.5) - 0.5).abs() < 1e-6);
    assert_eq!(atmospheric_effects_scale(2.0), 1.0);
}
