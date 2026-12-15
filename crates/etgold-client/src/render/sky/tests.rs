use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageSampler, ImageSamplerDescriptor};
use bevy::mesh::Indices;
use bevy::render::render_resource::TextureUsages;
use bevy::window::PrimaryWindow;
use etgold_bsp::BspMap;
use etgold_shader::ShaderLibrary;
use etgold_shader::sky::{skybox_atlas_cell, skybox_face_paths};
use etgold_vfs::Vfs;
use image::RgbaImage;

use super::material::*;
use super::portal::*;
use super::*;

fn lib(script: &str) -> ShaderLibrary {
    let mut lib = ShaderLibrary::default();
    lib.add_script(script);
    lib
}

const GOLDRUSH_SKY: &str = r#"
textures/skies/sd_goldrush
{
	skyparms - 200 -
	surfaceparm sky
	skyparms textures/skies_sd/wurzburg_env/sky 512 -
	skyfogvars ( 0.5 0.5 0.6 ) 0.2
	{
		fog off
		map textures/skies_sd/goldrush_clouds.tga
		tcMod scale 5 5
		tcMod scroll 0.0015 -0.003
		rgbGen identityLighting
	}
	{
		fog off
		map textures/skies/nightsky1.jpg
		tcMod scale 10 10
		blendfunc add
		rgbGen identityLighting
	}
	{
		fog off
		clampmap textures/skies_sd/goldrush_mask.tga
		blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
		tcMod scale 0.956 0.956
		tcMod transform 1 0 0 1 -1 -1
		rgbGen const ( 0.4 0.4 0.4 )
	}
}
"#;

#[test]
fn goldrush_sky_resolves_farbox_clouds_and_fog() {
    let lib = lib(GOLDRUSH_SKY);
    let def = lib.get_or_default("textures/skies/sd_goldrush");
    // The last `skyparms` wins (stock goldrush declares two).
    let parms = def.sky_parms.clone().expect("skyparms");
    assert_eq!(
        parms.farbox.as_deref(),
        Some("textures/skies_sd/wurzburg_env/sky")
    );
    assert_eq!(
        skybox_face_paths(parms.farbox.as_deref().unwrap_or_default())[3],
        "textures/skies_sd/wurzburg_env/sky_ft"
    );

    let u = sky_uniform_for_shader(&def, true);
    assert_eq!(u.params.y, 512.0);
    assert_eq!(u.params.w, 3.0);
    assert_ne!(u.flags & SKY_FLAG_FARBOX, 0);
    assert_ne!(u.flags & SKY_FLAG_FOG, 0);
    assert!((u.fog.w - 0.2).abs() < 1e-6);
    // Stage 0 replaces (GL_ONE, GL_ZERO) and scrolls; stage 1 is additive.
    assert_eq!((u.layers[0].modes.x, u.layers[0].modes.y), (1, 0));
    assert_eq!(u.layers[0].tc_matrix, Vec4::new(5.0, 0.0, 0.0, 5.0));
    assert_eq!(u.layers[0].tc_offset.z, 0.0015);
    assert_eq!(u.layers[0].tc_offset.w, -0.003);
    assert_eq!((u.layers[1].modes.x, u.layers[1].modes.y), (1, 1));
    // Mask stage: scale then transform translation -1.
    assert!((u.layers[2].tc_offset.x + 1.0).abs() < 1e-6);
    assert!((u.layers[2].color.x - 0.4).abs() < 1e-6);
}

#[test]
fn farbox_atlas_packs_faces_in_suffix_order() {
    let face = |v: u8, size: u32| {
        Some(RgbaImage::from_pixel(
            size,
            size,
            image::Rgba([v, v, v, 255]),
        ))
    };
    let faces = [
        face(10, 8),
        face(20, 8),
        face(30, 4),
        None,
        face(50, 8),
        face(60, 8),
    ];
    let atlas = build_skybox_atlas(&faces, FARBOX_FILL).expect("atlas");
    assert_eq!(atlas.dimensions(), (24, 16));
    assert_eq!(atlas.get_pixel(1, 1).0[0], 10); // rt at (0, 0)
    assert_eq!(atlas.get_pixel(9, 1).0[0], 20); // bk at (1, 0)
    assert_eq!(atlas.get_pixel(17, 1).0[0], 30); // lf (upscaled) at (2, 0)
    assert_eq!(atlas.get_pixel(1, 9).0[0], 0); // missing ft stays black
    assert_eq!(atlas.get_pixel(9, 9).0[0], 50); // up
    assert_eq!(atlas.get_pixel(17, 9).0[0], 60); // dn
    assert!(build_skybox_atlas(&Default::default(), FARBOX_FILL).is_none());
}

#[test]
fn inward_cube_faces_wind_towards_the_centre() {
    let mesh = inward_cube_mesh();
    let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
        mesh.attribute(Mesh::ATTRIBUTE_POSITION)
    else {
        panic!("positions");
    };
    let Some(Indices::U32(idx)) = mesh.indices() else {
        panic!("indices");
    };
    assert_eq!(idx.len(), 36);
    for tri in idx.chunks(3) {
        let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| Vec3::from_array(pos[i as usize]));
        let centroid = (a + b + c) / 3.0;
        let n = (b - a).cross(c - a);
        // CCW normal points at the viewer inside the cube (towards the origin).
        assert!(n.dot(-centroid) > 0.0, "triangle {tri:?} faces outwards");
    }
}

#[test]
fn sky_portal_target_is_half_resolution_and_capped() {
    assert_eq!(
        portal_target_size(UVec2::new(1920, 1080)),
        UVec2::new(960, 540)
    );
    assert_eq!(
        portal_target_size(UVec2::new(2560, 1440)),
        UVec2::new(1280, 720)
    );
    // 4K and beyond cap at 1080p while keeping the aspect ratio.
    assert_eq!(
        portal_target_size(UVec2::new(3840, 2160)),
        UVec2::new(1920, 1080)
    );
    assert_eq!(
        portal_target_size(UVec2::new(7680, 4320)),
        UVec2::new(1920, 1080)
    );
    assert_eq!(portal_target_size(UVec2::new(1, 1)), UVec2::new(1, 1));
    assert_eq!(portal_target_size(UVec2::ZERO), UVec2::new(1, 1));
}

#[test]
fn periodic_sky_waves_run_on_the_gpu_and_noise_stays_on_the_cpu() {
    let lib = lib(r#"
textures/skies/waves
{
	surfaceparm sky
	skyparms - 256 -
	{
		map textures/skies/a.tga
		rgbGen wave sin 0.5 0.25 0.1 2
	}
	{
		map textures/skies/b.tga
		blendfunc add
		alphaGen wave sawtooth 0 1 0 0.5
	}
	{
		map textures/skies/c.tga
		blendfunc add
		rgbGen wave noise 0.5 0.5 0 1
	}
}
"#);
    let def = lib.get_or_default("textures/skies/waves");
    let u = sky_uniform_for_shader(&def, false);
    assert_eq!(u.wave_funcs.x, crate::render::material::Q3_WAVE_SIN);
    assert_eq!(u.rgb_waves[0], Vec4::new(0.5, 0.25, 0.1, 2.0));
    assert_eq!(
        u.wave_funcs.y,
        crate::render::material::Q3_WAVE_SAWTOOTH << 4
    );
    assert_eq!(u.alpha_waves[1], Vec4::new(0.0, 1.0, 0.0, 0.5));
    // `noise` has no GPU equivalent and keeps the CPU path.
    assert_eq!(u.wave_funcs.z, 0);
    let stages = sky_cloud_stages(&def);
    let cpu = |stage: &ShaderStage| {
        matches!(stage.rgb_gen, RgbGen::Wave(w) if is_cpu_wave(&w))
            || matches!(stage.alpha_gen, AlphaGen::Wave(w) if is_cpu_wave(&w))
    };
    assert!(!cpu(stages[0]));
    assert!(!cpu(stages[1]));
    assert!(cpu(stages[2]));
}

#[test]
fn sky_follows_the_current_camera_transform_and_grades_sdr_presets() {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<RenderCvarState>()
        .init_resource::<SkyRenderState>()
        .init_resource::<Assets<SkyMaterial>>()
        .insert_resource(super::super::presets::RenderSettings {
            brightness_graded: true,
            ..super::super::presets::RenderSettings::with_preset(
                super::super::presets::VisualPreset::Classic,
            )
        })
        .add_systems(Update, update_sky_system);
    let material = app
        .world_mut()
        .resource_mut::<Assets<SkyMaterial>>()
        .add(SkyMaterial::default());
    // Camera moved this frame: `GlobalTransform` is still last frame's (not propagated).
    app.world_mut().spawn((
        Camera3d::default(),
        Transform::from_xyz(100.0, 20.0, -50.0),
        GlobalTransform::default(),
    ));
    let sky = app
        .world_mut()
        .spawn((
            SkySurface {
                view: SkyView::Main,
                follow_camera: true,
                stages: Vec::new(),
                anim_frames: Vec::new(),
            },
            Transform::default(),
            MeshMaterial3d(material.clone()),
        ))
        .id();
    app.update();
    assert_eq!(
        app.world().get::<Transform>(sky).unwrap().translation,
        Vec3::new(100.0, 20.0, -50.0)
    );
    let flags = app
        .world()
        .resource::<Assets<SkyMaterial>>()
        .get(&material)
        .unwrap()
        .params
        .flags;
    assert_ne!(flags & SKY_FLAG_SDR_GRADING, 0);

    // HDR presets grade in the tonemapping pass instead.
    app.world_mut()
        .resource_mut::<super::super::presets::RenderSettings>()
        .set_preset(super::super::presets::VisualPreset::EtGold);
    app.update();
    let flags = app
        .world()
        .resource::<Assets<SkyMaterial>>()
        .get(&material)
        .unwrap()
        .params
        .flags;
    assert_eq!(flags & SKY_FLAG_SDR_GRADING, 0);
}

#[test]
fn sky_draws_after_opaque_world_geometry() {
    assert!(matches!(
        SkyMaterial::default().alpha_mode(),
        AlphaMode::Mask(_)
    ));
    assert!(!SkyMaterial::enable_prepass());
    assert!(!SkyMaterial::enable_shadows());
}

#[test]
fn sky_portal_configstring_and_entity_parse() {
    // `SP_skyportal`: "%.2f %.2f %.2f %.1f %i %.2f %.2f %.2f %i %i".
    let p = SkyPortal::parse_configstring("2104.00 -1248.00 -8.00 90.0 3 0.50 0.60 0.70 64 2048")
        .expect("portal");
    assert_eq!(p.origin, Vec3::new(2104.0, -1248.0, -8.0));
    assert_eq!(p.fov, 90.0);
    assert_eq!(
        p.fog,
        Some(SkyPortalFog {
            color: Vec3::new(0.5, 0.6, 0.7),
            near: 64.0,
            far: 2048.0
        })
    );
    let no_fog = SkyPortal::parse_configstring("1 2 3 0 0 0 0 0 0 0").expect("portal");
    assert_eq!(no_fog.fov, 90.0);
    assert!(no_fog.fog.is_none());
    assert!(SkyPortal::parse_configstring("").is_none());

    let ents = etgold_bsp::parse_entities(
        "{\n\"origin\" \"2104 -1248 -8\"\n\"classname\" \"props_skyportal\"\n}\n",
    )
    .expect("entities");
    let from_ent = SkyPortal::from_entity(&ents[0]).expect("entity portal");
    assert_eq!(from_ent.origin, Vec3::new(2104.0, -1248.0, -8.0));
    assert!(from_ent.fog.is_none());

    let mut state = SkyPortalState {
        map: Some(from_ent),
        ..default()
    };
    assert_eq!(state.effective(), Some(from_ent));
    state.set_from_configstring("");
    assert_eq!(state.effective(), None);
    state.set_from_configstring("1 2 3 75 0 0 0 0 0 0");
    assert_eq!(state.effective().map(|p| p.fov), Some(75.0));
    state.clear_server();
    assert_eq!(state.effective(), Some(from_ent));
}

/// Main + portal sky surfaces driven by `update_sky_system` with Visual Lab state.
fn atmosphere_app() -> (App, Handle<SkyMaterial>, Handle<SkyMaterial>) {
    use super::super::visual_lab::{VisualLabConfig, VisualLabRuntimeAssets};
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<RenderCvarState>()
        .init_resource::<SkyRenderState>()
        .init_resource::<Assets<SkyMaterial>>()
        .init_resource::<LoadedMapAssets>()
        .init_resource::<super::super::fog::GlobalFogState>()
        .insert_resource(super::super::presets::RenderSettings::with_preset(
            super::super::presets::VisualPreset::EtGold,
        ))
        .insert_resource(VisualLabConfig {
            enabled: true,
            sky_atmosphere: true,
            ..Default::default()
        })
        .insert_resource(VisualLabRuntimeAssets {
            has_sun: true,
            sun_dir_et: Vec3::new(0.3, 0.2, 0.93).normalize(),
            sun_color_linear: Vec3::new(1.0, 0.9, 0.7),
            sky_horizon_tint: Vec3::new(0.05, 0.04, 0.09),
            ..Default::default()
        })
        .add_systems(Update, update_sky_system);
    app.world_mut()
        .spawn((Camera3d::default(), Transform::default()));
    let mut mats = app.world_mut().resource_mut::<Assets<SkyMaterial>>();
    let main = mats.add(SkyMaterial::default());
    let portal = mats.add(SkyMaterial::default());
    for (handle, view) in [
        (main.clone(), SkyView::Main),
        (portal.clone(), SkyView::Portal),
    ] {
        app.world_mut().spawn((
            SkySurface {
                view,
                follow_camera: true,
                stages: Vec::new(),
                anim_frames: Vec::new(),
            },
            Transform::default(),
            MeshMaterial3d(handle),
        ));
    }
    (app, main, portal)
}

fn sky_params(app: &App, h: &Handle<SkyMaterial>) -> SkyUniform {
    app.world()
        .resource::<Assets<SkyMaterial>>()
        .get(h)
        .unwrap()
        .params
}

#[test]
fn norddal_blizzard_follows_displayed_fog_and_clears_with_the_storm() {
    use super::super::fog::GlobalFogState;
    let (mut app, main, _) = atmosphere_app();
    let world = app.world_mut();
    let mut session = crate::bridge::ClientGameSession::default();
    crate::bridge::mission::fixture(&mut session.cgame.state);
    session.cgame.state.apply_configstring(
        922,
        "norddal 305000 0 -1 0 hud 15 45 22016 -9472 waiting 0 0",
    );
    world.insert_resource(session);
    world
        .resource_mut::<Assets<SkyMaterial>>()
        .get_mut(&main)
        .unwrap()
        .params
        .flags = SKY_FLAG_FARBOX;
    world
        .resource_mut::<GlobalFogState>()
        .apply_cs_fogvars("350 2950 1 0.31 0.39 0.49 900");
    let visible = Color::srgb(0.25, 0.3, 0.4);
    world.insert_resource(crate::vfx::MapFogSettings {
        fog: Some(bevy::pbr::DistanceFog {
            color: visible,
            ..default()
        }),
    });
    app.update();
    let sky = sky_params(&app, &main);
    assert_ne!(sky.flags & SKY_FLAG_BLIZZARD, 0);
    let color = visible.to_linear();
    assert_eq!(
        sky.fog.truncate(),
        Vec3::new(color.red, color.green, color.blue)
    );
    app.world_mut()
        .resource_mut::<GlobalFogState>()
        .apply_cs_fogvars("0 0 0 0 0 0 900");
    app.update();
    assert_eq!(sky_params(&app, &main).flags & SKY_FLAG_BLIZZARD, 0);
}

#[test]
fn sky_atmosphere_bypasses_portal_fast_sky_missing_sun_and_classic() {
    use super::super::visual_lab::{VisualLabConfig, VisualLabRuntimeAssets};
    let (mut app, main, portal) = atmosphere_app();
    // Map fog drives the horizon haze colour (never a hardcoded daytime blue).
    app.world_mut()
        .resource_mut::<super::super::fog::GlobalFogState>()
        .map = Some(super::super::fog::FogSpec {
        color: Vec3::new(0.2, 0.1, 0.05),
        mode: super::super::fog::FogMode::Linear {
            start: 0.0,
            end: 4000.0,
        },
    });
    app.update();
    let p = sky_params(&app, &main);
    assert_ne!(p.flags & SKY_FLAG_EXP_ATMOSPHERE, 0);
    assert_eq!(p.flags & SKY_FLAG_MOON, 0);
    assert_eq!(p.exp_sun.w, 1.0);
    assert!((p.exp_sun.truncate() - Vec3::new(0.3, 0.2, 0.93).normalize()).length() < 1e-5);

    // Night maps with a lunar `q3map_sun` / `sunshader` set `SKY_FLAG_MOON`.
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .sun_is_moon = true;
    app.update();
    assert_ne!(sky_params(&app, &main).flags & SKY_FLAG_MOON, 0);
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .sun_is_moon = false;
    app.update();
    assert_eq!(sky_params(&app, &main).flags & SKY_FLAG_MOON, 0);
    let fog_lin = Color::srgb(0.2, 0.1, 0.05).to_linear();
    assert!((p.exp_horizon.x - fog_lin.red).abs() < 1e-6);
    assert!(
        p.exp_horizon.x > p.exp_horizon.z,
        "horizon haze ignored map fog"
    );
    assert!(p.exp_horizon.w > 0.0);
    // The portal scene's own sky never gets the atmosphere pass.
    assert_eq!(sky_params(&app, &portal).flags & SKY_FLAG_EXP_ATMOSPHERE, 0);

    // No `q3map_sun`: horizon blend only, the halo is hidden.
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .has_sun = false;
    app.update();
    let p = sky_params(&app, &main);
    assert_ne!(p.flags & SKY_FLAG_EXP_ATMOSPHERE, 0);
    assert_eq!(p.exp_sun.w, 0.0);

    // No map fog / skyfogvars: haze comes from the map's own farbox horizon tint.
    app.world_mut()
        .resource_mut::<super::super::fog::GlobalFogState>()
        .map = None;
    app.update();
    let p = sky_params(&app, &main);
    assert!((p.exp_horizon.truncate() - Vec3::new(0.05, 0.04, 0.09)).length() < 1e-6);

    // `r_fastsky 1` bypasses.
    app.world_mut().resource_mut::<RenderCvarState>().fast_sky = true;
    app.update();
    let p = sky_params(&app, &main);
    assert_eq!(p.flags & SKY_FLAG_EXP_ATMOSPHERE, 0);
    assert_eq!(p.exp_horizon, Vec4::ZERO);
    assert_eq!(p.exp_sun.w, 0.0);
    app.world_mut().resource_mut::<RenderCvarState>().fast_sky = false;
    app.update();
    assert_ne!(sky_params(&app, &main).flags & SKY_FLAG_EXP_ATMOSPHERE, 0);

    // Active 3D sky portal (`CS_SKYBOXORG`) bypasses.
    let portal_cam = app.world_mut().spawn_empty().id();
    {
        let mut state = app.world_mut().resource_mut::<SkyRenderState>();
        state.portal_camera = Some(portal_cam);
        state.portal_target = Some(Handle::default());
    }
    app.update();
    let p = sky_params(&app, &main);
    assert_ne!(p.flags & SKY_FLAG_PORTAL, 0);
    assert_eq!(p.flags & SKY_FLAG_EXP_ATMOSPHERE, 0);
    assert_eq!(p.exp_horizon, Vec4::ZERO);
    {
        let mut state = app.world_mut().resource_mut::<SkyRenderState>();
        state.portal_camera = None;
        state.portal_target = None;
    }
    app.update();
    assert_ne!(sky_params(&app, &main).flags & SKY_FLAG_EXP_ATMOSPHERE, 0);

    // Live toggle off, then Classic with it on: both fully off.
    app.world_mut()
        .resource_mut::<VisualLabConfig>()
        .sky_atmosphere = false;
    app.update();
    assert_eq!(sky_params(&app, &main).flags & SKY_FLAG_EXP_ATMOSPHERE, 0);
    app.world_mut()
        .resource_mut::<VisualLabConfig>()
        .sky_atmosphere = true;
    app.world_mut()
        .resource_mut::<super::super::presets::RenderSettings>()
        .set_preset(super::super::presets::VisualPreset::Classic);
    app.update();
    let p = sky_params(&app, &main);
    assert_eq!(p.flags & SKY_FLAG_EXP_ATMOSPHERE, 0);
    assert_eq!(p.exp_horizon, Vec4::ZERO);
}

#[test]
fn anim_map_sky_frames_advance_at_their_frequency() {
    assert_eq!(anim_map_frame(0.0, 2.0, 3), 0);
    assert_eq!(anim_map_frame(0.49, 2.0, 3), 0);
    assert_eq!(anim_map_frame(0.5, 2.0, 3), 1);
    assert_eq!(anim_map_frame(1.0, 2.0, 3), 2);
    assert_eq!(anim_map_frame(1.5, 2.0, 3), 0);
    assert_eq!(anim_map_frame(5.0, 2.0, 0), 0);
    assert_eq!(anim_map_frame(-1.0, 2.0, 3), 0);
}

#[test]
fn nearbox_atlas_keeps_missing_faces_transparent() {
    let face = RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 128]));
    let faces = [Some(face), None, None, None, None, None];
    let near = build_skybox_atlas(&faces, NEARBOX_FILL).expect("atlas");
    let far = build_skybox_atlas(&faces, FARBOX_FILL).expect("atlas");
    let (col, row) = skybox_atlas_cell(1);
    let (x, y) = (col * 4 + 1, row * 4 + 1);
    assert_eq!(near.get_pixel(x, y).0[3], 0);
    assert_eq!(far.get_pixel(x, y).0[3], 255);
    let (col0, row0) = skybox_atlas_cell(0);
    assert_eq!(
        near.get_pixel(col0 * 4 + 1, row0 * 4 + 1).0,
        [255, 0, 0, 128]
    );
}

#[test]
fn skyfogvars_respects_nofog_with_per_stage_fog_on() {
    let fogged = lib(GOLDRUSH_SKY);
    let def = fogged.get("textures/skies/sd_goldrush").expect("sky");
    // Without `nofog`, ET fogs every sky stage even when they say `fog off`.
    assert_ne!(sky_uniform_for_shader(def, true).flags & SKY_FLAG_FOG, 0);

    let nofog = lib(
        "textures/skies/nofog_sky\n{\n\tnofog\n\tskyfogvars ( 0.5 0.5 0.6 ) 0.2\n\t{\n\t\tfog off\n\t\tmap textures/skies/a.tga\n\t}\n}\n",
    );
    let def = nofog.get("textures/skies/nofog_sky").expect("sky");
    assert!(def.no_fog);
    assert_eq!(sky_uniform_for_shader(def, true).flags & SKY_FLAG_FOG, 0);

    let fog_on = lib(
        "textures/skies/fog_on_sky\n{\n\tnofog\n\tskyfogvars ( 0.5 0.5 0.6 ) 0.2\n\t{\n\t\tfog on\n\t\tmap textures/skies/a.tga\n\t}\n}\n",
    );
    let def = fog_on.get("textures/skies/fog_on_sky").expect("sky");
    assert_ne!(sky_uniform_for_shader(def, true).flags & SKY_FLAG_FOG, 0);
}

const DUAL_SKY: &str = r#"
textures/skies/world_sky
{
	surfaceparm sky
	surfaceparm noimpact
	skyparms - 256 -
	{
		map textures/skies/world_clouds.tga
	}
}
textures/skies/room_sky
{
	surfaceparm sky
	skyparms textures/skies/room_env/sky - -
}
"#;

/// Worldspawn: three `world_sky` quads, one `room_sky` quad and one wall quad; inline model
/// `*1`: another `room_sky` quad.
fn dual_sky_map() -> BspMap {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspDrawVert, BspFace, BspHeader, BspModel, BspShader, BspVisData,
        FaceType, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    let shader = |name: &str, flags: i32| BspShader {
        name: name.to_owned(),
        surface_flags: flags,
        content_flags: 1,
    };
    let mut draw_verts = Vec::new();
    let mut faces = Vec::new();
    for (i, shader_num) in [0, 0, 0, 1, 2, 1].into_iter().enumerate() {
        let z = 512.0 + 64.0 * i as f32;
        let first_vert = draw_verts.len() as i32;
        for (x, y) in [(-64.0, -64.0), (64.0, -64.0), (64.0, 64.0), (-64.0, 64.0)] {
            draw_verts.push(BspDrawVert {
                position: glam::Vec3::new(x, y, z),
                uv0: glam::Vec2::ZERO,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::NEG_Z,
                color: [255; 4],
            });
        }
        faces.push(BspFace {
            shader_num,
            fog_num: -1,
            face_type: FaceType::Planar,
            first_vert,
            num_verts: 4,
            first_index: 0,
            num_indexes: 6,
            lightmap_num: -1,
            lightmap_x: 0,
            lightmap_y: 0,
            lightmap_width: 0,
            lightmap_height: 0,
            lightmap_origin: glam::Vec3::ZERO,
            lightmap_vecs: [glam::Vec3::ZERO; 3],
            patch_width: 0,
            patch_height: 0,
        });
    }
    let model = |first_face: i32, num_faces: i32| BspModel {
        mins: glam::Vec3::splat(-1024.0),
        maxs: glam::Vec3::splat(1024.0),
        first_face,
        num_faces,
        first_brush: 0,
        num_brushes: 0,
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
        shaders: vec![
            shader("textures/skies/world_sky", 0x4),
            shader("textures/skies/room_sky", 0x4),
            shader("textures/test/wall", 0),
        ],
        planes: Vec::new(),
        nodes: Vec::new(),
        leaves: Vec::new(),
        leaf_faces: Vec::new(),
        leaf_brushes: Vec::new(),
        models: vec![model(0, 5), model(5, 1)],
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts,
        draw_indexes: vec![0, 1, 2, 0, 2, 3],
        fogs: Vec::new(),
        faces,
        lightmaps: Vec::new(),
        light_grid: LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::splat(64.0),
            bounds: [0, 0, 0],
            cells: Vec::new(),
        },
        vis_data: BspVisData::default(),
    }
}

#[test]
fn secondary_sky_shaders_keep_their_own_worldspawn_faces() {
    let bsp = dual_sky_map();
    let shaders = lib(DUAL_SKY);
    let primary = select_sky_shader(&bsp, &shaders).expect("primary sky");
    assert_eq!(primary.name, "textures/skies/world_sky");
    let secondary = secondary_sky_faces(&bsp, &shaders, &primary.name);
    assert_eq!(secondary.len(), 1);
    assert_eq!(secondary[0].0.name, "textures/skies/room_sky");
    // Worldspawn face 3 only: the inline model's sky face (5) is not world geometry.
    assert_eq!(secondary[0].1, vec![3]);
    // The other way round, the world sky keeps its three faces; walls never become skies.
    let other = secondary_sky_faces(&bsp, &shaders, "TEXTURES/SKIES/ROOM_SKY");
    assert_eq!(other.len(), 1);
    assert_eq!(other[0].1, vec![0, 1, 2]);

    let mesh = sky_faces_mesh(&bsp, &secondary[0].1).expect("face mesh");
    assert_eq!(mesh.count_vertices(), 4);
    assert_eq!(mesh.indices().map(Indices::len), Some(6));
    let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
        mesh.attribute(Mesh::ATTRIBUTE_POSITION)
    else {
        panic!("positions");
    };
    // ET Z-up 704 (face 3) is Bevy Y-up 704.
    assert!(pos.iter().all(|p| (p[1] - 704.0).abs() < 1e-3));
    assert!(sky_faces_mesh(&bsp, &[]).is_none());
}

#[test]
fn dual_sky_map_spawns_face_skies_for_every_view() {
    let root = std::env::temp_dir().join(format!("etgold_dual_sky_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("etmain")).expect("etmain dir");
    let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain")).expect("mount");
    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<SkyMaterial>>()
        .init_resource::<TextureCache>()
        .init_resource::<SkyRenderState>()
        .init_resource::<SkyPortalState>()
        .insert_resource(MapVfsResource {
            vfs: Arc::new(vfs),
            shaders: Arc::new(lib(DUAL_SKY)),
        })
        .insert_resource(LoadedMapAssets {
            bsp: Some(Arc::new(dual_sky_map())),
            ..Default::default()
        })
        .add_systems(Update, spawn_map_sky_system);
    app.update();
    let _ = std::fs::remove_dir_all(&root);

    let world = app.world_mut();
    let mut q = world.query::<(
        &SkySurface,
        &RenderLayers,
        &Transform,
        &MeshMaterial3d<SkyMaterial>,
        Has<NoFrustumCulling>,
    )>();
    let skies: Vec<_> = q
        .iter(world)
        .map(|(s, l, t, m, nfc)| (s.view, s.follow_camera, l.clone(), *t, m.0.clone(), nfc))
        .collect();
    assert_eq!(skies.len(), 6, "3 cubes + room_sky faces for 3 views");
    let materials = world.resource::<Assets<SkyMaterial>>();
    let flags = |h: &Handle<SkyMaterial>| materials.get(h).expect("material").params.flags;
    for view in [SkyView::Main, SkyView::Portal, SkyView::Multiview] {
        let layer = match view {
            SkyView::Main => SKY_MAIN_LAYER,
            SkyView::Portal => SKY_PORTAL_LAYER,
            SkyView::Multiview => SKY_MULTIVIEW_LAYER,
        };
        let of_view: Vec<_> = skies.iter().filter(|s| s.0 == view).collect();
        assert_eq!(of_view.len(), 2, "{view:?}: cube + faces");
        for (_, follow, layers, transform, handle, no_cull) in of_view {
            assert_eq!(*layers, RenderLayers::layer(layer));
            let f = flags(handle);
            if *no_cull {
                // The world-sky cube: camera-following, except the view-centred PIP cube.
                assert_eq!(f & SKY_FLAG_RADIAL, 0);
                assert_eq!(*follow, view != SkyView::Multiview);
                assert_eq!(f & SKY_FLAG_VIEW_CENTRED != 0, view == SkyView::Multiview);
            } else {
                // `room_sky` faces: world-placed, radially pushed out, own farbox flag.
                assert!(!*follow);
                assert_eq!(*transform, Transform::IDENTITY);
                assert_ne!(f & SKY_FLAG_RADIAL, 0);
                assert_eq!(f & SKY_FLAG_VIEW_CENTRED, 0);
            }
        }
    }
}

#[test]
fn main_view_skies_idle_outside_the_sky_pvs_and_face_skies_stay_in_place() {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<RenderCvarState>()
        .init_resource::<SkyRenderState>()
        .init_resource::<Assets<SkyMaterial>>()
        .add_systems(
            Update,
            (update_sky_system, sync_sky_visibility_and_portal_system).chain(),
        );
    app.world_mut()
        .spawn((Camera3d::default(), Transform::from_xyz(10.0, 20.0, 30.0)));
    let portal_cam = app
        .world_mut()
        .spawn((Camera3d::default(), SkyPortalCamera))
        .id();
    app.world_mut()
        .resource_mut::<SkyRenderState>()
        .portal_camera = Some(portal_cam);
    let spawn = |app: &mut App, view: SkyView, follow_camera: bool| {
        let material = app
            .world_mut()
            .resource_mut::<Assets<SkyMaterial>>()
            .add(SkyMaterial::default());
        app.world_mut()
            .spawn((
                SkySurface {
                    view,
                    follow_camera,
                    stages: Vec::new(),
                    anim_frames: Vec::new(),
                },
                Transform::default(),
                Visibility::Inherited,
                MeshMaterial3d(material),
            ))
            .id()
    };
    let cube = spawn(&mut app, SkyView::Main, true);
    let faces = spawn(&mut app, SkyView::Main, false);
    let pip = spawn(&mut app, SkyView::Multiview, false);
    app.update();
    assert_eq!(
        app.world().get::<Transform>(cube).unwrap().translation,
        Vec3::new(10.0, 20.0, 30.0)
    );
    assert_eq!(
        app.world().get::<Transform>(faces).unwrap().translation,
        Vec3::ZERO
    );
    assert_eq!(
        app.world().get::<Transform>(pip).unwrap().translation,
        Vec3::ZERO
    );
    assert!(app.world().get::<Camera>(portal_cam).unwrap().is_active);

    app.world_mut()
        .resource_mut::<SkyRenderState>()
        .sky_pvs_culled = true;
    app.update();
    let vis = |app: &App, e: Entity| *app.world().get::<Visibility>(e).unwrap();
    assert_eq!(vis(&app, cube), Visibility::Hidden);
    assert_eq!(vis(&app, faces), Visibility::Hidden);
    assert!(!app.world().get::<Camera>(portal_cam).unwrap().is_active);
    // PIPs have their own PVS: the main view's culling never hides their sky.
    assert_eq!(vis(&app, pip), Visibility::Inherited);
    app.world_mut()
        .resource_mut::<SkyRenderState>()
        .sky_pvs_culled = false;
    app.update();
    assert_eq!(vis(&app, cube), Visibility::Inherited);
    assert!(app.world().get::<Camera>(portal_cam).unwrap().is_active);
}

#[test]
fn sky_portal_target_uses_render_world_uninit_canonical_sampler_and_debounces_resize() {
    use std::time::Duration;

    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<RenderCvarState>()
        .init_resource::<SkyRenderState>()
        .init_resource::<Assets<Image>>()
        .insert_resource(SkyPortalState {
            map: Some(SkyPortal {
                origin: Vec3::new(0.0, 0.0, 64.0),
                fov: 90.0,
                fog: None,
            }),
            server: None,
        })
        .add_systems(Update, update_sky_portal_camera_system);

    app.world_mut()
        .resource_mut::<SkyRenderState>()
        .main_material = Some(Handle::default());
    app.world_mut().spawn((
        Camera3d::default(),
        Transform::IDENTITY,
        Projection::default(),
    ));
    let win = app
        .world_mut()
        .spawn((
            Window {
                resolution: bevy::window::WindowResolution::new(1280, 720),
                ..default()
            },
            PrimaryWindow,
        ))
        .id();

    app.update();
    let state = app.world().resource::<SkyRenderState>();
    let initial_target = state.portal_target.clone().expect("portal target");
    let initial_cam = state.portal_camera.expect("portal camera");
    assert_eq!(state.portal_target_size, UVec2::new(640, 360));
    let img = app
        .world()
        .resource::<Assets<Image>>()
        .get(&initial_target)
        .expect("image");
    assert_eq!(img.asset_usage, RenderAssetUsages::RENDER_WORLD);
    assert_eq!(
        img.texture_descriptor.usage,
        TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT
    );
    assert!(matches!(
        img.sampler,
        ImageSampler::Descriptor(ImageSamplerDescriptor { label: None, .. })
    ));

    // Drag-resizing within the debounce window keeps the existing target & camera.
    app.world_mut()
        .get_mut::<Window>(win)
        .unwrap()
        .resolution
        .set_physical_resolution(1600, 900);
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_millis(50));
    app.update();
    assert_eq!(
        app.world().resource::<SkyRenderState>().portal_camera,
        Some(initial_cam)
    );
    assert_eq!(
        app.world().resource::<SkyRenderState>().portal_target_size,
        UVec2::new(640, 360)
    );

    // Once the resize settles past SKY_PORTAL_RESIZE_DEBOUNCE_SECS, the target recreates.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_millis(200));
    app.update();
    let state = app.world().resource::<SkyRenderState>();
    assert_eq!(state.portal_target_size, UVec2::new(800, 450));
    assert_ne!(state.portal_camera, Some(initial_cam));
}

#[test]
fn sky_portal_from_entity_rejects_non_finite_origin_and_sanitizes_fields() {
    let ents = etgold_bsp::parse_entities(
        r#"{
"classname" "props_skyportal"
"origin" "NaN 10 20"
}
{
"classname" "props_skyportal"
"origin" "10 20 30"
"fov" "NaN"
"fogcolor" "NaN 0.5 0.5"
"fognear" "inf"
"fogfar" "NaN"
}
"#,
    )
    .expect("entities");
    assert!(SkyPortal::from_entity(&ents[0]).is_none());
    let p = SkyPortal::from_entity(&ents[1]).expect("valid origin");
    assert_eq!(p.fov, 90.0);
    assert!(p.fog.is_none());
}

#[test]
fn sky_vertex_placement_constants_match_the_shader() {
    for line in [
        format!("const SKY_FACE_RADIUS: f32 = {SKY_FACE_RADIUS:.1};"),
        format!("const SKY_VIEW_RADIUS: f32 = {SKY_VIEW_RADIUS:.1};"),
        format!(
            "const SKY_FLAG_RADIAL: u32 = 1u << {}u;",
            SKY_FLAG_RADIAL.trailing_zeros()
        ),
        format!(
            "const SKY_FLAG_VIEW_CENTRED: u32 = 1u << {}u;",
            SKY_FLAG_VIEW_CENTRED.trailing_zeros()
        ),
        format!(
            "const SKY_FLAG_CLEAR_FOG: u32 = 1u << {}u;",
            SKY_FLAG_CLEAR_FOG.trailing_zeros()
        ),
    ] {
        assert!(Q3_SKY_SHADER_SOURCE.contains(&line), "missing `{line}`");
    }
    assert!(Q3_SKY_SHADER_SOURCE.contains("@vertex"));
}

#[test]
fn stageless_boxless_sky_uses_global_fog_clear_color() {
    // Stock `railgun`: `skyparms - 200 -`, no stages, no `skyfogvars`, global `_fog` (0.6).
    let shaders = lib(r#"
textures/mp_railgun/sky
{
    skyparms - 200 -
    surfaceparm sky
}
"#);
    let def = shaders.get("textures/mp_railgun/sky").expect("sky");
    let empty_params = sky_uniform_for_shader(def, false);
    assert_eq!(empty_params.flags & (SKY_FLAG_FARBOX | SKY_FLAG_FOG), 0);
    assert_eq!(empty_params.params.w, 0.0);

    let mut app = App::new();
    app.insert_resource(Time::<()>::default())
        .init_resource::<RenderCvarState>()
        .init_resource::<SkyRenderState>()
        .init_resource::<Assets<SkyMaterial>>()
        .init_resource::<super::super::fog::GlobalFogState>()
        .add_systems(Update, update_sky_system);

    let fog_srgb = Color::srgb(0.6, 0.6, 0.6);
    let fog_lin = fog_srgb.to_linear();
    app.world_mut()
        .resource_mut::<super::super::fog::GlobalFogState>()
        .map = super::super::fog::FogSpec::from_fog_parms(&etgold_shader::FogParms {
        color: Vec3::splat(0.6),
        depth_for_opaque: 2560.0,
    });

    let empty_mat = app
        .world_mut()
        .resource_mut::<Assets<SkyMaterial>>()
        .add(SkyMaterial {
            params: empty_params,
            ..default()
        });
    let farbox_mat = app
        .world_mut()
        .resource_mut::<Assets<SkyMaterial>>()
        .add(SkyMaterial {
            params: sky_uniform_for_shader(def, true),
            ..default()
        });
    app.world_mut().spawn((
        SkySurface {
            view: SkyView::Main,
            follow_camera: false,
            stages: Vec::new(),
            anim_frames: Vec::new(),
        },
        Transform::IDENTITY,
        MeshMaterial3d(empty_mat.clone()),
    ));
    app.world_mut().spawn((
        SkySurface {
            view: SkyView::Main,
            follow_camera: false,
            stages: Vec::new(),
            anim_frames: Vec::new(),
        },
        Transform::IDENTITY,
        MeshMaterial3d(farbox_mat.clone()),
    ));

    app.update();
    let mats = app.world().resource::<Assets<SkyMaterial>>();
    let empty = &mats.get(&empty_mat).expect("empty sky").params;
    assert_ne!(empty.flags & SKY_FLAG_CLEAR_FOG, 0);
    assert!((empty.fog.x - fog_lin.red).abs() < 1e-5);
    assert!((empty.fog.y - fog_lin.green).abs() < 1e-5);
    assert!((empty.fog.z - fog_lin.blue).abs() < 1e-5);

    // A sky with a farbox keeps drawing its farbox instead of filling with clear fog.
    let farbox = &mats.get(&farbox_mat).expect("farbox sky").params;
    assert_eq!(farbox.flags & SKY_FLAG_CLEAR_FOG, 0);

    // `r_fastsky 1` also fills with the active global fog colour when `skyfogvars` is absent.
    app.world_mut().resource_mut::<RenderCvarState>().fast_sky = true;
    app.update();
    let empty_fast = &app
        .world()
        .resource::<Assets<SkyMaterial>>()
        .get(&empty_mat)
        .expect("empty fast sky")
        .params;
    assert_ne!(empty_fast.flags & SKY_FLAG_FAST, 0);
    assert_eq!(empty_fast.flags & SKY_FLAG_CLEAR_FOG, 0);
    assert!((empty_fast.fog.x - fog_lin.red).abs() < 1e-5);
}

mod egw_sky_extent_tests {
    use etgold_bsp::{EGW_FORMAT_VERSION, EgwManifest, EgwSunLight};

    use super::super::*;
    use crate::render::coords::et_to_bevy_pos;
    use crate::render::egw_world::EgwWorldAssets;
    use crate::render::freecam::{DEFAULT_CAMERA_FAR, world_camera_far};

    fn iron_valley_loaded_map() -> LoadedMapAssets {
        let egw = Arc::new(EgwWorldAssets {
            manifest: EgwManifest {
                version: EGW_FORMAT_VERSION,
                scenario: None,
                name: "ironvalley".to_owned(),
                world_mins: [-24_576.0, -24_576.0, -1_024.0],
                world_maxs: [24_576.0, 24_576.0, 4_096.0],
                navmesh_path: None,
                grass_mask_path: None,
                entity_string: String::new(),
                territory_links: Vec::new(),
                interior_lightmaps: Vec::new(),
                sun: EgwSunLight::default(),
                probe_volume: None,
                command_map: None,
                tiles: Vec::new(),
                instances: Vec::new(),
                collision_brushes: Vec::new(),
                inline_models: Vec::new(),
                portal_areas: Vec::new(),
                bsp_prefabs: Vec::new(),
                territories: Vec::new(),
                materials: Vec::new(),
                grass_layers: Vec::new(),
            },
            tiles: Vec::new(),
        });
        LoadedMapAssets {
            map_name: Some("ironvalley".to_owned()),
            egw: Some(egw),
            ..default()
        }
    }

    #[test]
    fn sky_cube_half_extent_preserves_bsp_and_clears_iron_valley_overview() {
        // Classic IBSP maps keep the original 24,000-unit half extent.
        let bsp_loaded = LoadedMapAssets::default();
        assert_eq!(
            sky_cube_half_extent(Some(&bsp_loaded), Some(DEFAULT_CAMERA_FAR)),
            SKY_CUBE_HALF_EXTENT
        );

        // Iron Valley 49k map viewed from overview camera (-24000, -20000, 6000) -> (0, 0, 0).
        let loaded = iron_valley_loaded_map();
        let mins = glam::Vec3::new(-24_576.0, -24_576.0, -1_024.0);
        let maxs = glam::Vec3::new(24_576.0, 24_576.0, 4_096.0);
        let far = world_camera_far(mins, maxs);
        let half_extent = sky_cube_half_extent(Some(&loaded), Some(far));

        let overview_cam = glam::Vec3::new(-24_000.0, -20_000.0, 6_000.0);
        let farthest_corner = glam::Vec3::new(24_576.0, 24_576.0, -1_024.0);
        let dist_to_far_corner = (farthest_corner - overview_cam).length();
        assert!(
            half_extent > dist_to_far_corner,
            "sky cube half extent {half_extent} <= far corner distance {dist_to_far_corner}"
        );
        assert!(
            half_extent > far,
            "sky cube half extent {half_extent} must stay behind camera far plane {far}"
        );
    }

    #[test]
    fn update_sky_system_centers_and_scales_cube_for_iron_valley_overview_camera() {
        let mut app = App::new();
        let loaded = iron_valley_loaded_map();
        let far = world_camera_far(
            glam::Vec3::new(-24_576.0, -24_576.0, -1_024.0),
            glam::Vec3::new(24_576.0, 24_576.0, 4_096.0),
        );
        app.init_resource::<Time>()
            .init_resource::<RenderCvarState>()
            .init_resource::<SkyRenderState>()
            .init_resource::<Assets<SkyMaterial>>()
            .insert_resource(loaded)
            .add_systems(Update, update_sky_system);

        let cam_pos = et_to_bevy_pos(glam::Vec3::new(-24_000.0, -20_000.0, 6_000.0));
        app.world_mut().spawn((
            Camera3d::default(),
            Transform::from_translation(cam_pos),
            Projection::Perspective(PerspectiveProjection { far, ..default() }),
        ));

        let mat = app
            .world_mut()
            .resource_mut::<Assets<SkyMaterial>>()
            .add(SkyMaterial::default());
        let sky_ent = app
            .world_mut()
            .spawn((
                SkySurface {
                    view: SkyView::Main,
                    follow_camera: true,
                    stages: Vec::new(),
                    anim_frames: Vec::new(),
                },
                Transform::from_scale(Vec3::splat(SKY_CUBE_HALF_EXTENT)),
                MeshMaterial3d(mat),
            ))
            .id();

        app.update();

        let tf = app
            .world()
            .get::<Transform>(sky_ent)
            .expect("sky transform");
        assert_eq!(tf.translation, cam_pos);
        assert!(
            tf.scale.x >= EGW_SKY_CUBE_HALF_EXTENT,
            "main sky cube scale {:?} must expand past Iron Valley overview bounds",
            tf.scale
        );
    }
}
