use std::fs::File;
use std::path::Path;

use bevy::asset::AssetPlugin;
use bevy::render::render_resource::TextureViewDimension;
use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspFace, BspHeader, BspModel, BspShader, BspVisData, LUMP_COUNT,
    LightGrid, LightGridCell, LumpDirEntry, parse_entities,
};
use etgold_vfs::{Vfs, VfsConfig};
use image::{ImageFormat, RgbaImage};

use super::*;
use crate::render::material::{
    Q3_EXP_WEATHER_RAIN, Q3_EXP_WEATHER_SNOW, Q3EnhancedExtension, Q3EnhancedMaterial,
};
use crate::render::sky::SkyPortal;
use crate::render::visual_lab::materials::{sky_ceiling_uv, weather_surface_exposed};
use crate::render::visual_lab::sync_visual_lab_materials_system;

const SKY_SCRIPT: &str = "textures/skies/test_farbox\n{\n\tsurfaceparm sky\n\tskyparms env/test_sky - -\n}\n\ntextures/skies/test_clouds\n{\n\tsurfaceparm sky\n\tskyparms - 512 -\n\t{\n\t\tmap textures/skies/clouds\n\t\ttcMod scroll 0.01 0.01\n\t}\n}\n";

fn png(rgba: [u8; 4]) -> Vec<u8> {
    let img = RgbaImage::from_pixel(8, 8, image::Rgba(rgba));
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .expect("encode png");
    out.into_inner()
}

/// Temp VFS with a farbox sky (`env/test_sky_*`, deep blue zenith) and a cloud-only sky.
fn sky_vfs(label: &str) -> MapVfsResource {
    let root =
        std::env::temp_dir().join(format!("etgold_vl_assets_{label}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let etmain = root.join("etmain");
    std::fs::create_dir_all(etmain.join("scripts")).expect("scripts dir");
    std::fs::create_dir_all(etmain.join("env")).expect("env dir");
    std::fs::create_dir_all(etmain.join("textures/skies")).expect("skies dir");
    std::fs::write(etmain.join("scripts/test_sky.shader"), SKY_SCRIPT).expect("script");
    for suffix in ["rt", "bk", "lf", "ft", "dn"] {
        std::fs::write(
            etmain.join(format!("env/test_sky_{suffix}.png")),
            png([150, 170, 200, 255]),
        )
        .expect("face");
    }
    std::fs::write(etmain.join("env/test_sky_up.png"), png([40, 90, 230, 255])).expect("up face");
    std::fs::write(
        etmain.join("textures/skies/clouds.png"),
        png([200, 200, 210, 255]),
    )
    .expect("clouds");
    MapVfsResource::new(Vfs::mount(VfsConfig::new(&root, "", "etmain")).expect("mount"))
}

/// Minimal map: one planar face using `shader` (`SURF_SKY` when `sky`) and a uniform
/// lightgrid of `light` (ambient = directed byte value).
fn map(shader: &str, sky: bool, light: u8) -> BspMap {
    BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: parse_entities("{\n\"classname\" \"worldspawn\"\n}\n").expect("entities"),
        shaders: vec![BspShader {
            name: shader.to_owned(),
            surface_flags: if sky { 0x4 } else { 0 },
            content_flags: 1,
        }],
        planes: Vec::new(),
        nodes: Vec::new(),
        leaves: Vec::new(),
        leaf_faces: Vec::new(),
        leaf_brushes: Vec::new(),
        models: vec![BspModel {
            mins: glam::Vec3::splat(-512.0),
            maxs: glam::Vec3::splat(512.0),
            first_face: 0,
            num_faces: 1,
            first_brush: 0,
            num_brushes: 0,
        }],
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: vec![BspFace {
            shader_num: 0,
            fog_num: -1,
            face_type: FaceType::Planar,
            first_vert: 0,
            num_verts: 0,
            first_index: 0,
            num_indexes: 0,
            lightmap_num: -1,
            lightmap_x: 0,
            lightmap_y: 0,
            lightmap_width: 0,
            lightmap_height: 0,
            lightmap_origin: glam::Vec3::ZERO,
            lightmap_vecs: [glam::Vec3::ZERO; 3],
            patch_width: 0,
            patch_height: 0,
        }],
        lightmaps: Vec::new(),
        light_grid: LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
            bounds: [2, 2, 2],
            cells: vec![
                LightGridCell {
                    ambient: [light; 3],
                    directed: [light; 3],
                    lat_long: [0, 0],
                };
                8
            ],
        },
        vis_data: BspVisData::default(),
    }
}

/// Headless Bevy app running the production Visual Lab refresh + material sync systems.
fn app(vfs: MapVfsResource) -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Image>()
        .init_asset::<Q3EnhancedMaterial>()
        .insert_resource(RenderSettings::with_preset(
            crate::render::presets::VisualPreset::EtGold,
        ))
        .insert_resource(vfs)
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

fn load(app: &mut App, name: &str, bsp: BspMap) {
    let mut loaded = app.world_mut().resource_mut::<LoadedMapAssets>();
    loaded.map_name = Some(name.to_owned());
    loaded.bsp = Some(Arc::new(bsp));
}

fn set_ibl(app: &mut App, on: bool) {
    let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
    cfg.enabled = on;
    cfg.ibl = on;
}

fn runtime(app: &App) -> VisualLabRuntimeAssets {
    app.world().resource::<VisualLabRuntimeAssets>().clone()
}

fn assert_cubemap(app: &App, rt: &VisualLabRuntimeAssets) {
    let h = rt.ibl_cubemap.as_ref().expect("cubemap built");
    let img = app
        .world()
        .resource::<Assets<Image>>()
        .get(h)
        .expect("image");
    assert_eq!(img.texture_descriptor.size.width, IBL_CUBEMAP_FACE_SIZE);
    assert_eq!(img.texture_descriptor.size.height, IBL_CUBEMAP_FACE_SIZE);
    assert_eq!(img.texture_descriptor.size.depth_or_array_layers, 6);
    assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba16Float);
    assert_eq!(
        img.data.as_ref().map(Vec::len),
        Some((IBL_CUBEMAP_FACE_SIZE * IBL_CUBEMAP_FACE_SIZE * 6 * 8) as usize)
    );
    assert_eq!(
        img.texture_view_descriptor
            .as_ref()
            .and_then(|d| d.dimension),
        Some(TextureViewDimension::Cube)
    );
}

#[test]
fn sky_probe_is_built_lazily_only_while_visual_lab_is_active() {
    let mut app = app(sky_vfs("lazy"));
    load(
        &mut app,
        "maps/farbox.bsp",
        map("textures/skies/test_farbox", true, 200),
    );
    app.update();
    // Visual Lab off: no farbox decode / cubemap synthesis on map load (zero cost).
    let rt = runtime(&app);
    assert!(rt.ibl_cubemap.is_none());
    assert_eq!(rt.ibl_mode, IblProbeMode::Off);
    let images_before = app.world().resource::<Assets<Image>>().len();

    // r_expIbl on (live): the probe is synthesized on that frame.
    set_ibl(&mut app, true);
    app.update();
    let rt = runtime(&app);
    assert_eq!(rt.ibl_mode, IblProbeMode::FarboxCubemap);
    assert_cubemap(&app, &rt);
    assert!(app.world().resource::<Assets<Image>>().len() > images_before);
    assert_eq!(
        app.world().resource::<VisualLabDiagnostics>().ibl_mode,
        IblProbeMode::FarboxCubemap
    );

    // Toggling off and on again reuses the probe (no rebuild per toggle).
    let first = rt.ibl_cubemap.clone();
    set_ibl(&mut app, false);
    app.update();
    set_ibl(&mut app, true);
    app.update();
    assert_eq!(runtime(&app).ibl_cubemap, first);

    // A new map with Visual Lab off drops the stale probe instead of rebuilding.
    set_ibl(&mut app, false);
    load(
        &mut app,
        "maps/indoor.bsp",
        map("textures/stone/wall", false, 10),
    );
    app.update();
    let rt = runtime(&app);
    assert!(rt.ibl_cubemap.is_none());
    assert_eq!(rt.ibl_mode, IblProbeMode::Off);
}

#[test]
fn farbox_portal_and_indoor_maps_get_matching_probes() {
    // (a) Standard farbox sky: map-matched cubemap with a blue zenith reflection tint.
    let mut app = app(sky_vfs("probes"));
    set_ibl(&mut app, true);
    load(
        &mut app,
        "maps/farbox.bsp",
        map("textures/skies/test_farbox", true, 200),
    );
    app.update();
    let farbox = runtime(&app);
    assert_eq!(farbox.ibl_mode, IblProbeMode::FarboxCubemap);
    assert_cubemap(&app, &farbox);
    assert!(farbox.sky_reflect_tint.z > farbox.sky_reflect_tint.x);
    let diag = app.world().resource::<VisualLabDiagnostics>().clone();
    assert!(diag.has_farbox && diag.has_sky_shader && !diag.has_sky_portal);

    // (b) Sky-portal map with a cloud-only sky (no farbox): calibrated fallback hemisphere.
    app.world_mut().resource_mut::<SkyPortalState>().map = Some(SkyPortal {
        origin: glam::Vec3::new(0.0, 0.0, 2048.0),
        fov: 90.0,
        fog: None,
    });
    load(
        &mut app,
        "maps/portal.bsp",
        map("textures/skies/test_clouds", true, 200),
    );
    app.update();
    let portal = runtime(&app);
    assert_eq!(portal.ibl_mode, IblProbeMode::FallbackHemisphere);
    assert_cubemap(&app, &portal);
    let diag = app.world().resource::<VisualLabDiagnostics>().clone();
    assert!(diag.has_sky_portal && diag.has_sky_shader && !diag.has_farbox);
    assert_eq!(diag.ibl_mode, IblProbeMode::FallbackHemisphere);

    // (c) Indoor map without any sky shader and a dark lightgrid: dark fallback probe.
    app.world_mut().resource_mut::<SkyPortalState>().map = None;
    load(
        &mut app,
        "maps/bunker.bsp",
        map("textures/stone/wall", false, 12),
    );
    app.update();
    let indoor = runtime(&app);
    assert_eq!(indoor.ibl_mode, IblProbeMode::FallbackHemisphere);
    assert_cubemap(&app, &indoor);
    assert!(
        !app.world()
            .resource::<VisualLabDiagnostics>()
            .has_sky_shader
    );
    assert!(
        indoor.sky_reflect_tint.max_element() < 0.1,
        "indoor probe must stay dark, got {:?}",
        indoor.sky_reflect_tint
    );
    assert!(indoor.sky_reflect_tint.max_element() < portal.sky_reflect_tint.max_element());

    // Live toggle off: diagnostics report no probe.
    set_ibl(&mut app, false);
    load(
        &mut app,
        "maps/bunker2.bsp",
        map("textures/stone/wall", false, 12),
    );
    app.update();
    assert_eq!(
        app.world().resource::<VisualLabDiagnostics>().ibl_mode,
        IblProbeMode::Off
    );
}

/// IEEE half -> f32 (normal and zero values only; enough for the ceiling texels).
fn f16_to_f32(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = i32::from((bits >> 10) & 0x1f);
    let mant = f32::from(bits & 0x3ff);
    if exp == 0 {
        return sign * mant * 2f32.powi(-24);
    }
    sign * (1.0 + mant / 1024.0) * 2f32.powi(exp - 15)
}

/// Nearest texel `(ceiling_y, valid)` of an uploaded `Rg16Float` ceiling texture at Bevy
/// `(x, z)`.
fn texel(img: &Image, bounds: Vec4, x: f32, z: f32) -> (f32, f32) {
    let w = img.texture_descriptor.size.width;
    let h = img.texture_descriptor.size.height;
    let uv = sky_ceiling_uv(bounds, x, z);
    let px = ((uv.x * w as f32) as u32).min(w - 1);
    let pz = ((uv.y * h as f32) as u32).min(h - 1);
    let data = img.data.as_ref().expect("cpu data");
    let off = ((pz * w + px) * 4) as usize;
    let rd = |o: usize| f16_to_f32(u16::from_le_bytes([data[off + o], data[off + o + 1]]));
    (rd(0), rd(2))
}

#[test]
fn sky_ceiling_upload_round_trips_and_classifies_outdoor_vs_sheltered_surfaces() {
    // 4x2 cells of 64 units from (-128, -64): open courtyard (ground 0), bunker (roof 256
    // over a floor at 0), a bridge (deck 96) and an unknown / open-sky column.
    let heights = vec![
        0.0,
        256.0,
        96.0,
        f32::NEG_INFINITY,
        0.0,
        256.0,
        96.0,
        f32::NEG_INFINITY,
    ];
    let ceiling = SkyCeilingMap::from_grid(-128.0, -64.0, 64.0, 4, 2, heights);
    let (img, bounds) = build_weather_ceiling_texture(&ceiling);
    assert_eq!(img.texture_descriptor.format, TextureFormat::Rg16Float);
    assert_eq!(img.asset_usage, RenderAssetUsages::RENDER_WORLD);
    assert!(matches!(
        img.sampler,
        ImageSampler::Descriptor(ref desc)
            if desc.mag_filter == ImageFilterMode::Nearest
                && desc.min_filter == ImageFilterMode::Nearest
    ));
    assert_eq!(bounds, Vec4::new(-128.0, -64.0, 1.0 / 256.0, 1.0 / 128.0));

    let cell_x = |i: f32| -128.0 + 64.0 * i + 32.0;
    let z = -32.0;
    // Courtyard ground is exposed.
    let (cy, valid) = texel(&img, bounds, cell_x(0.0), z);
    assert_eq!((cy, valid), (0.0, 1.0));
    assert!(weather_surface_exposed(cy, valid, 0.0));
    // Bunker: the roof top is exposed, the floor 256 units below it stays dry.
    let (cy, valid) = texel(&img, bounds, cell_x(1.0), z);
    assert_eq!((cy, valid), (256.0, 1.0));
    assert!(weather_surface_exposed(cy, valid, 256.0));
    assert!(!weather_surface_exposed(cy, valid, 0.0));
    // Margin: a surface just below the roof plane still counts as the roof; 13+ units under
    // it (an overhang) stays dry.
    assert!(weather_surface_exposed(cy, valid, 250.0));
    assert!(!weather_surface_exposed(cy, valid, 240.0));
    // Under the bridge stays dry, the deck is wet.
    let (cy, valid) = texel(&img, bounds, cell_x(2.0), z);
    assert!(weather_surface_exposed(cy, valid, 96.0));
    assert!(!weather_surface_exposed(cy, valid, 0.0));
    // Unknown column (no solid surface): treated as open sky.
    let (cy, valid) = texel(&img, bounds, cell_x(3.0), z);
    assert_eq!(valid, 0.0);
    assert!(weather_surface_exposed(cy, valid, -500.0));
    // Outside the grid: clamped to the border texel (never sampled out of range).
    assert_eq!(texel(&img, bounds, -9000.0, z), (0.0, 1.0));

    // An empty / all-unknown ceiling map yields zero bounds (auto-bypass).
    assert_eq!(
        build_weather_ceiling_texture(&SkyCeilingMap::empty()).1,
        Vec4::ZERO
    );
    let unknown = SkyCeilingMap::from_grid(0.0, 0.0, 64.0, 2, 2, vec![f32::NEG_INFINITY; 4]);
    assert_eq!(build_weather_ceiling_texture(&unknown).1, Vec4::ZERO);
}

#[test]
fn weather_surfaces_upload_ceiling_once_and_bypass_without_weather() {
    let mut app = app(sky_vfs("weather"));
    let mut wall = Q3EnhancedMaterial {
        base: StandardMaterial::default(),
        extension: Q3EnhancedExtension::default(),
    };
    wall.extension.params.exp_info.z = 0;
    let wall = app
        .world_mut()
        .resource_mut::<Assets<Q3EnhancedMaterial>>()
        .add(wall);
    let bits = |app: &App| {
        app.world()
            .resource::<Assets<Q3EnhancedMaterial>>()
            .get(&wall)
            .expect("material")
            .extension
            .params
            .exp_info
            .x
    };
    {
        let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
        cfg.enabled = true;
        cfg.weather_surfaces = true;
    }
    load(
        &mut app,
        "maps/radar.bsp",
        map("textures/stone/wall", false, 120),
    );
    app.insert_resource(SkyCeilingMap::from_grid(
        0.0,
        0.0,
        64.0,
        2,
        2,
        vec![0.0, 256.0, 0.0, 256.0],
    ));
    app.insert_resource(WeatherConfig {
        kind: WeatherKind::Rain,
        ..Default::default()
    });
    app.update();
    let rt = runtime(&app);
    assert!(rt.ceiling_valid);
    let ceiling = rt.ceiling_texture.clone().expect("ceiling uploaded");
    assert_eq!(
        rt.ceiling_bounds,
        Vec4::new(0.0, 0.0, 1.0 / 128.0, 1.0 / 128.0)
    );
    assert_ne!(bits(&app) & Q3_EXP_WEATHER_RAIN, 0);
    let mat = app
        .world()
        .resource::<Assets<Q3EnhancedMaterial>>()
        .get(&wall)
        .unwrap()
        .clone();
    assert_eq!(mat.extension.ceiling_texture.as_ref(), Some(&ceiling));
    assert_eq!(mat.extension.params.exp_ceiling_bounds, rt.ceiling_bounds);

    // Uploaded once: further frames keep the same GPU texture.
    app.update();
    app.update();
    assert_eq!(runtime(&app).ceiling_texture, Some(ceiling));

    // Snow switches the flag; WeatherKind::None is a clean bypass.
    app.world_mut().resource_mut::<WeatherConfig>().kind = WeatherKind::Snow;
    app.update();
    assert_eq!(
        bits(&app) & (Q3_EXP_WEATHER_RAIN | Q3_EXP_WEATHER_SNOW),
        Q3_EXP_WEATHER_SNOW
    );
    app.world_mut().resource_mut::<WeatherConfig>().kind = WeatherKind::None;
    app.update();
    assert_eq!(bits(&app) & (Q3_EXP_WEATHER_RAIN | Q3_EXP_WEATHER_SNOW), 0);

    // Rain again, but the ceiling map becomes invalid (empty): auto-bypass.
    app.world_mut().resource_mut::<WeatherConfig>().kind = WeatherKind::Rain;
    app.insert_resource(SkyCeilingMap::empty());
    app.update();
    assert!(!runtime(&app).ceiling_valid);
    assert_eq!(bits(&app) & (Q3_EXP_WEATHER_RAIN | Q3_EXP_WEATHER_SNOW), 0);
}

#[test]
fn sidecar_resolver_rejects_empty_and_corrupt_files_under_decode_limits() {
    let dir = std::env::temp_dir().join(format!("etgold_vl_sidecar_limits_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("textures/stone")).expect("sidecar dir");
    std::fs::write(dir.join("textures/stone/wall_n.png"), []).expect("empty file");
    std::fs::write(dir.join("textures/stone/wall_r.png"), b"not a valid image")
        .expect("corrupt file");
    std::fs::write(
        dir.join("textures/stone/wall_h.png"),
        png([128, 128, 128, 255]),
    )
    .expect("valid png");

    assert!(resolve_cosmetic_sidecar_image(&dir, "textures/stone/wall", "_n").is_none());
    assert!(resolve_cosmetic_sidecar_image(&dir, "textures/stone/wall", "_r").is_none());
    let valid = resolve_cosmetic_sidecar_image(&dir, "textures/stone/wall", "_h")
        .expect("valid sidecar decodes cleanly");
    assert_eq!(valid.dimensions(), (8, 8));

    let _ = std::fs::remove_dir_all(&dir);
}

fn write_test_pk3(path: &Path, entries: &[(&str, &[u8])]) {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create pk3 parent dir");
    }
    let file = File::create(path).expect("create pk3");
    let mut writer = zip::ZipWriter::new(file);
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for &(name, data) in entries {
        writer.start_file(name, opts).expect("start pk3 entry");
        writer.write_all(data).expect("write pk3 entry");
    }
    writer.finish().expect("finish pk3");
}

#[test]
fn sidecar_resolver_supports_ao_and_orm_loose_files() {
    let dir = std::env::temp_dir().join(format!("etgold_vl_sidecar_ao_orm_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("textures/stone")).expect("sidecar dir");
    std::fs::write(
        dir.join("textures/stone/wall_ao.png"),
        png([180, 180, 180, 255]),
    )
    .expect("write ao");
    std::fs::write(
        dir.join("textures/stone/wall_orm.png"),
        png([200, 120, 240, 255]),
    )
    .expect("write orm");

    assert!(ALLOWED_PBR_SIDECAR_SUFFIXES.contains(&"_ao"));
    assert!(ALLOWED_PBR_SIDECAR_SUFFIXES.contains(&"_orm"));

    let ao = resolve_cosmetic_sidecar_image(&dir, "textures/stone/wall", "_ao")
        .expect("_ao sidecar resolves");
    assert_eq!(ao.get_pixel(0, 0).0[0], 180);

    let orm = resolve_cosmetic_sidecar_image(&dir, "textures/stone/wall", "_orm")
        .expect("_orm sidecar resolves");
    assert_eq!(orm.get_pixel(0, 0).0, [200, 120, 240, 255]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cosmetic_pk3_sidecar_packs_respect_precedence_and_preserve_sv_pure() {
    let home = std::env::temp_dir().join(format!("etgold_vl_pbr_pk3_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("etmain")).expect("etmain");

    let pbr_pak = home.join("etgold-packs/etgold-pbr/installed/z_etgold_pbr_v1.pk3");
    let hd_pak = home.join("etgold-packs/etgold-hd/installed/z_etgold_hd_v1.pk3");
    let loose_root = home.join(PBR_SIDECAR_SUBDIR);

    let n_pbr = png([128, 128, 255, 255]);
    let ao_pbr = png([190, 190, 190, 255]);
    let orm_pbr = png([210, 140, 230, 255]);
    let m_hd = png([245, 245, 245, 255]);
    let ao_hd = png([90, 90, 90, 255]);
    let diffuse_illegal = png([255, 0, 0, 255]);

    write_test_pk3(
        &pbr_pak,
        &[
            ("textures/stone/brick_n.png", &n_pbr),
            ("textures/stone/brick_ao.png", &ao_pbr),
            ("textures/stone/brick_orm.png", &orm_pbr),
            // Non-sidecar and traversal entries must be ignored at index time.
            ("textures/stone/brick.png", &diffuse_illegal),
            ("scripts/cheat.shader", b"textures/stone/brick { }"),
            ("../escape_n.png", &n_pbr),
        ],
    );
    write_test_pk3(
        &hd_pak,
        &[
            ("textures/stone/brick_ao.png", &ao_hd),
            ("textures/stone/brick_m.png", &m_hd),
            ("textures/stone/brick.png", &diffuse_illegal),
        ],
    );

    // With etgold-hd disabled (no `enabled` file), only etgold-pbr .pk3 entries load.
    let packs_no_hd =
        CosmeticSidecarPacks::from_sidecar_root(&loose_root).expect("pbr pak indexed");
    assert_eq!(packs_no_hd.entry_count(), 3);
    assert!(packs_no_hd.resolve("textures/stone/brick", "_n").is_some());
    assert_eq!(
        packs_no_hd
            .resolve("textures/stone/brick", "_ao")
            .expect("pbr ao")
            .get_pixel(0, 0)
            .0[0],
        190
    );
    assert_eq!(
        packs_no_hd
            .resolve("textures/stone/brick", "_orm")
            .expect("pbr orm")
            .get_pixel(0, 0)
            .0,
        [210, 140, 230, 255]
    );
    assert!(packs_no_hd.resolve("textures/stone/brick", "_m").is_none());
    // Diffuse / non-cosmetic suffixes are never exposed.
    assert!(packs_no_hd.resolve("textures/stone/brick", "").is_none());
    assert!(packs_no_hd.resolve("../escape", "_n").is_none());

    // Enabling etgold-hd adds its PBR sidecars at lower precedence than etgold-pbr.
    std::fs::write(home.join("etgold-packs/etgold-hd/enabled"), b"").expect("enable hd");
    let packs_with_hd =
        CosmeticSidecarPacks::from_sidecar_root(&loose_root).expect("pbr + hd paks");
    assert_eq!(packs_with_hd.entry_count(), 4);
    // etgold-pbr beats etgold-hd on `_ao`, while `_m` falls through to etgold-hd.
    assert_eq!(
        packs_with_hd
            .resolve("textures/stone/brick", "_ao")
            .expect("pbr ao wins")
            .get_pixel(0, 0)
            .0[0],
        190
    );
    assert_eq!(
        packs_with_hd
            .resolve("textures/stone/brick", "_m")
            .expect("hd m fallback")
            .get_pixel(0, 0)
            .0[0],
        245
    );

    // Loose `<home>/etgold_pbr/` file overrides `.pk3` sidecars for artist iteration.
    std::fs::create_dir_all(loose_root.join("textures/stone")).expect("loose dir");
    std::fs::write(
        loose_root.join("textures/stone/brick_ao.png"),
        png([77, 77, 77, 255]),
    )
    .expect("write loose ao");
    let resolved_ao = resolve_cosmetic_sidecar_with_packs(
        Some(&loose_root),
        Some(&packs_with_hd),
        "textures/stone/brick",
        "_ao",
    )
    .expect("loose ao wins");
    assert_eq!(resolved_ao.get_pixel(0, 0).0[0], 77);

    // `sv_pure 1` VFS mount is strictly untouched by cosmetic PBR `.pk3` packs.
    let mut vfs = Vfs::mount(VfsConfig::new(&home, &home, "etmain")).expect("mount vfs");
    vfs.set_pure_server(0x1234_5678, &[], &[]);
    assert_eq!(vfs.is_pak_path_active(&pbr_pak), None);
    assert_eq!(vfs.is_pak_path_active(&hd_pak), None);
    assert!(vfs.referenced_paks().is_empty());

    let _ = std::fs::remove_dir_all(&home);
}

fn cubemap_peak_linear_rgb(img: &Image) -> Vec3 {
    let data = img.data.as_ref().expect("cubemap bytes");
    let mut peak = Vec3::ZERO;
    for px in data.as_chunks::<8>().0 {
        let r = f16_to_f32(u16::from_le_bytes([px[0], px[1]]));
        let g = f16_to_f32(u16::from_le_bytes([px[2], px[3]]));
        let b = f16_to_f32(u16::from_le_bytes([px[4], px[5]]));
        let a = f16_to_f32(u16::from_le_bytes([px[6], px[7]]));
        assert!(r.is_finite() && g.is_finite() && b.is_finite());
        assert!((a - 1.0).abs() < 1e-3);
        peak = peak.max(Vec3::new(r, g, b));
    }
    peak
}

#[test]
fn hdr_sky_cubemap_is_64x64_rgba16f_with_calibrated_sun_disk_radiance() {
    assert_eq!(IBL_CUBEMAP_FACE_SIZE, 64);

    let face = RgbaImage::from_pixel(16, 16, image::Rgba([90, 120, 175, 255]));
    let faces: [Option<RgbaImage>; 6] = std::array::from_fn(|_| Some(face.clone()));
    let sun_dir = Vec3::new(0.25, 0.85, 0.45).normalize();

    // Blazing desert sun (Oasis, intensity 180): true HDR sun disk >> 1.0 linear.
    let (oasis_cube, _, _) = build_sky_ibl_cubemap_from_farbox_hdr(
        &faces,
        None,
        Some(sun_dir),
        Vec3::new(1.0, 0.94, 0.82),
        hdr_sun_radiance_scale(180.0),
    )
    .expect("oasis cubemap");
    assert_eq!(oasis_cube.texture_descriptor.size.width, 64);
    assert_eq!(oasis_cube.texture_descriptor.size.height, 64);
    assert_eq!(oasis_cube.texture_descriptor.size.depth_or_array_layers, 6);
    assert_eq!(
        oasis_cube.texture_descriptor.format,
        TextureFormat::Rgba16Float
    );
    let oasis_peak = cubemap_peak_linear_rgb(&oasis_cube);
    assert!(
        oasis_peak.x > 6.0 && oasis_peak.x > oasis_peak.z,
        "desert sun disk must exceed HDR 1.0 with warm tint, got {oasis_peak:?}"
    );

    // Stormy night sky (Radar, intensity 10): moody and restrained compared to Oasis.
    let (radar_cube, _) = build_fallback_hemisphere_cubemap_hdr(
        Vec3::new(0.05, 0.06, 0.09),
        Vec3::new(0.07, 0.08, 0.11),
        Vec3::new(0.02, 0.02, 0.03),
        Some(&RgbaImage::from_pixel(
            16,
            16,
            image::Rgba([80, 95, 120, 255]),
        )),
        Some(sun_dir),
        Vec3::new(0.75, 0.82, 1.0),
        hdr_sun_radiance_scale(10.0),
    );
    assert_eq!(
        radar_cube.texture_descriptor.format,
        TextureFormat::Rgba16Float
    );
    assert_eq!(radar_cube.texture_descriptor.size.width, 64);
    let radar_peak = cubemap_peak_linear_rgb(&radar_cube);
    assert!(
        radar_peak.max_element() < oasis_peak.max_element() * 0.25
            && radar_peak.max_element() < 1.8,
        "stormy night Radar HDR probe must stay moody/restrained, got {radar_peak:?}"
    );
}

#[test]
fn interior_probe_radiance_tracks_sheltered_bunker_lightgrid_palette() {
    // 2x1x1 lightgrid: x=0 is a warm tungsten bunker cell under a roof at Y=256; x=1 is a
    // bright blue sunlit outdoor cell at ground Y=0.
    let mut bsp = map("textures/skies/test_farbox", true, 0);
    bsp.light_grid = LightGrid {
        origin: glam::Vec3::new(0.0, 0.0, 0.0),
        cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
        bounds: [4, 1, 1],
        cells: vec![
            LightGridCell {
                ambient: [70, 42, 18],
                directed: [55, 32, 12],
                lat_long: [0, 0],
            },
            LightGridCell {
                ambient: [65, 38, 16],
                directed: [50, 30, 12],
                lat_long: [0, 0],
            },
            LightGridCell {
                ambient: [140, 170, 220],
                directed: [200, 215, 250],
                lat_long: [0, 0],
            },
            LightGridCell {
                ambient: [140, 170, 220],
                directed: [200, 215, 250],
                lat_long: [0, 0],
            },
        ],
    };
    // First two X columns (`x` in `[0, 128)`) have a bunker roof at Y=256; last two are open
    // ground at Y=0.
    let ceiling = SkyCeilingMap::from_grid(-32.0, -32.0, 64.0, 4, 1, vec![256.0, 256.0, 0.0, 0.0]);
    let warm_probe = derive_interior_probe_radiance(&bsp, Some(&ceiling));
    assert!(
        warm_probe.x > warm_probe.z * 1.4,
        "sheltered tungsten bunker cells should yield warm interior probe, got {warm_probe:?}"
    );
    assert!(
        warm_probe.min_element() >= 0.025 && warm_probe.max_element() <= 0.28,
        "interior probe must stay in subtle bounce range, got {warm_probe:?}"
    );

    // Empty lightgrid falls back cleanly to DEFAULT_INTERIOR_PROBE_RADIANCE.
    bsp.light_grid.cells.clear();
    assert_eq!(
        derive_interior_probe_radiance(&bsp, Some(&ceiling)),
        DEFAULT_INTERIOR_PROBE_RADIANCE
    );
}

#[test]
fn egw_world_resolves_worldspawn_sky_and_manifest_sun() {
    let mut app = app(sky_vfs("egw_sun"));
    set_ibl(&mut app, true);
    let manifest = etgold_bsp::EgwManifest {
        version: etgold_bsp::EGW_FORMAT_VERSION,
        scenario: None,
        name: "ironvalley".to_owned(),
        world_mins: [-24_576.0, -24_576.0, -512.0],
        world_maxs: [24_576.0, 24_576.0, 3_584.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string:
            "{\n\"classname\" \"worldspawn\"\n\"sky\" \"textures/skies/test_clouds\"\n}\n"
                .to_owned(),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: etgold_bsp::EgwSunLight {
            direction: [0.765, 0.441, -0.469],
            color: [1.0, 0.95, 0.9],
            intensity: 4.2,
            ambient: [0.46, 0.5, 0.57],
        },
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
    };
    let bsp = BspMap::from_egw_manifest(&manifest);
    let egw = crate::render::egw_world::EgwWorldAssets {
        manifest,
        tiles: Vec::new(),
    };
    {
        let mut loaded = app.world_mut().resource_mut::<LoadedMapAssets>();
        loaded.map_name = Some("ironvalley".to_owned());
        loaded.bsp = Some(Arc::new(bsp));
        loaded.egw = Some(Arc::new(egw));
    }
    app.update();

    let rt = runtime(&app);
    assert!(rt.has_sun, "Iron Valley EGW sun must populate has_sun");
    assert!(
        !rt.sun_is_moon,
        "afternoon sun must not be classified as moon"
    );
    let expected_et = Vec3::new(-0.765, -0.441, 0.469).normalize();
    assert!(
        (rt.sun_dir_et - expected_et).length() < 1e-4,
        "sun_dir_et should point toward the sun (-manifest.sun.direction), got {:?}",
        rt.sun_dir_et
    );
    let expected_bevy = et_to_bevy_normal(expected_et).normalize();
    assert!(
        (rt.sun_dir_bevy - expected_bevy).length() < 1e-4,
        "sun_dir_bevy mismatch: {:?}",
        rt.sun_dir_bevy
    );
    assert!((rt.sun_color_linear - Vec3::new(1.0, 0.95, 0.9)).length() < 1e-4);
    assert!(rt.sun_intensity > 200.0);
    assert_eq!(rt.ibl_mode, IblProbeMode::FallbackHemisphere);
    assert_cubemap(&app, &rt);
    let diag = app.world().resource::<VisualLabDiagnostics>().clone();
    assert!(diag.has_sky_shader && diag.has_sun);

    // Zero-intensity EGW sun disables the sky sun cleanly.
    let (has_sun, _, _, _, _) = resolve_egw_sun_params(
        &etgold_bsp::EgwSunLight {
            intensity: 0.0,
            ..Default::default()
        },
        None,
    );
    assert!(!has_sun);
}
