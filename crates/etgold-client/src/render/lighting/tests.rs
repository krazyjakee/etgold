use bevy::render::render_resource::TextureFormat;
use etgold_bsp::{BspLightmap, LIGHTMAP_BYTES, LIGHTMAP_HEIGHT, LIGHTMAP_WIDTH};
use etgold_vfs::Vfs;

use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::material::{ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations};
use crate::render::models::ModelMaterial;
use crate::render::visual_lab::VisualLabConfig;

use super::lightgrid::*;
use super::lightmaps::*;
use super::*;

#[test]
fn viewmodel_lighting_diffuse_matches_et_lit_and_shadowed_extremes() {
    use glam::Vec3 as G;
    // Sunlit outdoor cell (oasis-like bytes): overbright x4 saturates the lit side.
    let (amb, dir) = et_lighting_diffuse_linear(G::splat(0.2), G::splat(0.32), 4.0);
    assert!(
        (amb.x + dir.x - 1.0).abs() < 1e-4,
        "lit side = min(1, ambient + directed)"
    );
    // Ambient: (0.2 * 4) * 0.5 + 32/255 gamma.
    let expect = Color::srgb(0.4 + 32.0 / 255.0, 0.0, 0.0).to_linear().red;
    assert!((amb.x - expect).abs() < 1e-3);
    // Pitch-black cell keeps the RF_MINLIGHT floor and gets no directed light.
    let (amb, dir) = et_lighting_diffuse_linear(G::ZERO, G::ZERO, 4.0);
    assert!(amb.x > 0.0 && dir == Vec3::ZERO);
    // Hue is preserved when the overbright shift overflows.
    let (_, dir) = et_lighting_diffuse_linear(G::ZERO, G::new(0.5, 0.25, 0.0), 4.0);
    assert!(dir.x > dir.y && dir.z < 1e-6);
}

#[test]
fn f32_to_f16_bits_encodes_key_values_accurately() {
    assert_eq!(f32_to_f16_bits(0.0), 0x0000);
    assert_eq!(f32_to_f16_bits(1.0), 0x3C00);
    assert_eq!(f32_to_f16_bits(2.0), 0x4000);
    assert_eq!(f32_to_f16_bits(0.5), 0x3800);
    assert_eq!(f32_to_f16_bits(-1.0), 0xBC00);
    // Clamps overflow cleanly instead of emitting +Inf.
    assert_eq!(f32_to_f16_bits(100_000.0), 0x7BFF);
}

#[test]
fn lightmap_hdr_conversion_preserves_monotonicity_and_overbright() {
    let black = lightmap_texel_to_linear_hdr([0, 0, 0], DEFAULT_LIGHTMAP_OVERBRIGHT);
    let mid = lightmap_texel_to_linear_hdr([128, 128, 128], DEFAULT_LIGHTMAP_OVERBRIGHT);
    let white = lightmap_texel_to_linear_hdr([255, 255, 255], DEFAULT_LIGHTMAP_OVERBRIGHT);

    assert_eq!(black, [0.0, 0.0, 0.0]);
    // x4 in gamma space: 128 overflows and normalises to full white, like ET.
    assert!((mid[0] - 1.0).abs() < 1e-5);
    assert!((white[0] - 1.0).abs() < 1e-5);
    // A dark texel (16) becomes 64/255 in gamma space before linearisation.
    let dark = lightmap_texel_to_linear_hdr([16, 16, 16], DEFAULT_LIGHTMAP_OVERBRIGHT);
    assert!((dark[0] - (64.0_f32 / 255.0).powf(2.2)).abs() < 1e-5);
    // Overflow normalises by colour instead of saturating each channel.
    let warm = lightmap_texel_to_linear_hdr([128, 64, 32], DEFAULT_LIGHTMAP_OVERBRIGHT);
    assert!((warm[0] - 1.0).abs() < 1e-5);
    assert!((warm[1] - (127.5_f32 / 255.0).powf(2.2)).abs() < 1e-3);
    assert!(warm[2] < warm[1]);
}

#[test]
fn lightmap_atlas_packs_slabs_into_shared_pages() {
    let slab = |v: u8| vec![v; LIGHTMAP_WIDTH * LIGHTMAP_HEIGHT * F16_BYTES_PER_PIXEL];
    let slabs: Vec<Vec<u8>> = (0..18).map(|i| slab(i as u8)).collect();
    let (pages, tiles) = pack_lightmap_atlas(&slabs);
    assert_eq!(pages.len(), 1);
    let (w, h, pixels) = &pages[0];
    assert_eq!((*w, *h), (2048, 256));
    assert_eq!(tiles.len(), 18);
    // Tile 17 sits in row 1, column 1.
    let t = tiles[17];
    assert_eq!(t.page, 0);
    assert_eq!(t.uv_rect.min, Vec2::new(128.0 / 2048.0, 0.5));
    assert_eq!(t.uv_rect.max, Vec2::new(256.0 / 2048.0, 1.0));
    let texel = ((128 + 5) * 2048 + 128 + 7) * F16_BYTES_PER_PIXEL;
    assert_eq!(pixels[texel], 17);
    // Remapping keeps texel centres on the same texel (identical bilinear weights), while
    // clamping edge / out-of-range UVs to the half-texel inset so neighbours never bleed (#364).
    let uv = Vec2::new(7.5 / 128.0, 5.5 / 128.0);
    let page_uv = t.remap(uv);
    assert!((page_uv.x * 2048.0 - (128.0 + 7.5)).abs() < 1e-3);
    assert!((page_uv.y * 256.0 - (128.0 + 5.5)).abs() < 1e-3);
    let clamped_lo = t.remap(Vec2::new(-0.25, 0.0));
    let clamped_hi = t.remap(Vec2::new(1.5, 1.0));
    assert!((clamped_lo.x * 2048.0 - (128.0 + 0.5)).abs() < 1e-3);
    assert!((clamped_lo.y * 256.0 - (128.0 + 0.5)).abs() < 1e-3);
    assert!((clamped_hi.x * 2048.0 - (256.0 - 0.5)).abs() < 1e-3);
    assert!((clamped_hi.y * 256.0 - (256.0 - 0.5)).abs() < 1e-3);
    assert!(t.remap(Vec2::new(f32::NAN, f32::INFINITY)).is_finite());

    // More than one page worth of slabs spills into a second page.
    let many: Vec<Vec<u8>> = (0..LIGHTMAP_ATLAS_TILES_PER_PAGE + 1)
        .map(|_| slab(1))
        .collect();
    let (pages, tiles) = pack_lightmap_atlas(&many);
    assert_eq!(pages.len(), 2);
    assert_eq!((pages[0].0, pages[0].1), (2048, 2048));
    assert_eq!((pages[1].0, pages[1].1), (128, 128));
    assert_eq!(tiles.last().map(|t| t.page), Some(1));
}

#[test]
fn external_lightmap_atlas_packs_mixed_sizes_and_spills_pages() {
    let make = |w: u32, h: u32, tag: u8| -> (u32, u32, Vec<u8>) {
        (
            w,
            h,
            vec![tag; (w as usize) * (h as usize) * F16_BYTES_PER_PIXEL],
        )
    };
    // Mix of 256×256 and 512×512 (like `battery`) packs into a single <= 2048² page.
    let inputs = vec![
        make(256, 256, 10),
        make(512, 512, 20),
        make(256, 256, 30),
        make(256, 256, 40),
    ];
    let (pages, tiles) = pack_rgba_lightmap_atlas(&inputs);
    assert_eq!(pages.len(), 1);
    assert_eq!(tiles.len(), 4);
    let (pw, ph, ref pixels) = pages[0];
    assert!(pw <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM && ph <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
    for (idx, tag) in [10u8, 20, 30, 40].into_iter().enumerate() {
        let tile = tiles[idx];
        assert_eq!(tile.page, 0);
        let center = tile.remap(Vec2::splat(0.5));
        let px = ((center.x * pw as f32) as u32).min(pw - 1);
        let py = ((center.y * ph as f32) as u32).min(ph - 1);
        let off = (py * pw + px) as usize * F16_BYTES_PER_PIXEL;
        assert_eq!(pixels[off], tag, "tile {idx} pixel tag mismatch");
    }

    // Five 1024×1024 lightmaps overflow a 2048×2048 page into two pages.
    let big: Vec<_> = (0..5).map(|i| make(1024, 1024, i as u8 + 1)).collect();
    let (pages, tiles) = pack_rgba_lightmap_atlas(&big);
    assert_eq!(pages.len(), 2);
    assert_eq!(tiles.iter().filter(|t| t.page == 0).count(), 4);
    assert_eq!(tiles.iter().filter(|t| t.page == 1).count(), 1);

    // Untrusted bogus/oversized dimensions never OOM and stay capped (#360).
    let bogus = vec![(u32::MAX, u32::MAX, Vec::new())];
    let (pages, tiles) = pack_rgba_lightmap_atlas(&bogus);
    assert_eq!(pages.len(), 1);
    assert!(pages[0].0 <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
    assert!(pages[0].1 <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
    assert_eq!(tiles.len(), 1);
}

#[test]
fn external_lightmap_total_pixel_budget_stops_after_sixteen_full_pages() {
    let dim = MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM;
    let mut used = 0u64;
    for _ in 0..16 {
        used = add_external_lightmap_pixels(used, dim, dim).expect("within budget");
    }
    assert_eq!(used, MAX_EXTERNAL_LIGHTMAP_TOTAL_PIXELS);
    assert_eq!(add_external_lightmap_pixels(used, 1, 1), None);
    assert_eq!(add_external_lightmap_pixels(u64::MAX, 1, 1), None);
}

#[test]
fn non_finite_entity_lights_and_sun_directions_are_sanitized() {
    let mut bsp = two_cell_lightgrid_bsp();
    bsp.entities = etgold_bsp::parse_entities(
        r#"{
"classname" "light"
"origin" "NaN 0 0"
"light" "300"
}
{
"classname" "light"
"origin" "10 20 30"
"light" "inf"
}
{
"classname" "light"
"origin" "10 20 30"
"light" "300"
"_color" "NaN inf 0.5"
}
"#,
    )
    .expect("entities");
    let lights = extract_static_point_lights(&bsp, 8);
    assert_eq!(lights.len(), 2);
    assert!(lights.iter().all(|l| l.origin_et.is_finite()
        && l.radius_et.is_finite()
        && l.priority.is_finite()
        && l.color_rgb.iter().all(|c| c.is_finite())));

    let tf = sun_transform_from_zup_dir(glam::Vec3::new(f32::NAN, f32::INFINITY, 0.0));
    assert!(tf.translation.is_finite() && tf.rotation.is_finite());
}

#[test]
fn sun_transform_points_incoming_rays_from_sun_toward_origin() {
    // Sun directly overhead (+Z in ET -> +Y in Bevy) shines straight down (-Y in Bevy).
    let t = sun_transform_from_zup_dir(glam::Vec3::Z);
    let light_ray_dir = t.forward().as_vec3();
    assert!((light_ray_dir - Vec3::NEG_Y).length() < 1e-4);

    // Sun in East (+X in ET -> +X in Bevy) shines West (-X in Bevy).
    let t_east = sun_transform_from_zup_dir(glam::Vec3::X);
    let ray_east = t_east.forward().as_vec3();
    assert!((ray_east - Vec3::NEG_X).length() < 1e-4);
}

#[test]
fn lightgrid_sampling_distinguishes_bright_outdoor_and_dim_indoor_cells() {
    let bsp = two_cell_lightgrid_bsp();

    let indoor = lightgrid_et_tint(&bsp, glam::Vec3::new(0.0, 0.0, 0.0));
    let outdoor = lightgrid_et_tint(&bsp, glam::Vec3::new(64.0, 0.0, 0.0));
    let indoor_s = indoor.to_srgba();
    let outdoor_s = outdoor.to_srgba();
    assert!(indoor_s.red >= LIGHTGRID_MIN_FLOOR - 1e-4);
    assert!(outdoor_s.red > indoor_s.red + 0.4);
    assert_ne!(
        quantize_lightgrid_color(indoor),
        quantize_lightgrid_color(outdoor)
    );

    let tinted = multiply_srgb_colors(Color::srgba(0.5, 1.0, 0.5, 0.8), outdoor);
    assert!((tinted.to_srgba().alpha - 0.8).abs() < 1e-4);

    // Verify the ECS system points LightgridLit entities at a tinted shared variant.
    let mut app = lightgrid_app(bsp);
    let mat_handle = app
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .add(StandardMaterial::default());
    let entity = app
        .world_mut()
        .spawn((
            GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(0.0, 0.0, 0.0))),
            LightgridLit::default(),
            MeshMaterial3d(mat_handle.clone()),
        ))
        .id();
    app.update();

    let current = app
        .world()
        .get::<MeshMaterial3d<StandardMaterial>>(entity)
        .expect("material")
        .0
        .clone();
    assert_ne!(current, mat_handle, "the template itself is never tinted");
    let mats = app.world().resource::<Assets<StandardMaterial>>();
    let mat = mats.get(&current).expect("variant");
    assert!((mat.base_color.to_srgba().red - indoor_s.red).abs() < 2.0 / 31.0);
    assert_eq!(mats.get(&mat_handle).unwrap().base_color, Color::WHITE);
}

/// Two-cell lightgrid: dark at ET `x = 0`, bright at ET `x = 64`.
fn two_cell_lightgrid_bsp() -> BspMap {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspHeader, BspVisData, LUMP_COUNT, LightGrid, LightGridCell,
        LumpDirEntry,
    };

    // 2x1x1 lightgrid: x=0 is dark indoor (ambient 40, directed 20), x=1 is sunlit outdoor.
    let grid = LightGrid {
        origin: glam::Vec3::ZERO,
        cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
        bounds: [2, 1, 1],
        cells: vec![
            LightGridCell {
                ambient: [40, 35, 30],
                directed: [20, 20, 20],
                lat_long: [0, 0],
            },
            LightGridCell {
                ambient: [200, 190, 175],
                directed: [240, 230, 200],
                lat_long: [0, 0],
            },
        ],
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
        shaders: Vec::new(),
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
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: grid,
        vis_data: BspVisData::default(),
    }
}

fn lightgrid_app(bsp: BspMap) -> App {
    let mut app = App::new();
    app.init_resource::<LoadedMapAssets>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Q3EnhancedMaterial>>()
        .init_resource::<ModelMaterialCache>()
        .init_resource::<Q3MaterialAnimations>()
        .add_systems(Update, update_dynamic_lightgrid_system);
    app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(std::sync::Arc::new(bsp));
    app
}

#[test]
fn lightgrid_roots_share_cached_variants_and_swap_child_handles_in_place() {
    let mut app = lightgrid_app(two_cell_lightgrid_bsp());
    let template = app
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .add(StandardMaterial::default());
    let model = ModelMaterial::Standard(template.clone());
    let spawn_model = |app: &mut App, et_x: f32| {
        let pos = et_to_bevy_pos(glam::Vec3::new(et_x, 0.0, 0.0));
        let root = app
            .world_mut()
            .spawn((
                Transform::default(),
                GlobalTransform::from_translation(pos),
                LightgridLit::default(),
            ))
            .id();
        let child = app
            .world_mut()
            .spawn((
                MeshMaterial3d(template.clone()),
                LightgridTemplate(model.clone()),
                ChildOf(root),
            ))
            .id();
        (root, child)
    };
    let handle = |app: &App, e: Entity| {
        app.world()
            .get::<MeshMaterial3d<StandardMaterial>>(e)
            .unwrap()
            .0
            .clone()
    };
    let (_, a) = spawn_model(&mut app, 0.0);
    let (_, b) = spawn_model(&mut app, 0.0);
    let (far_root, c) = spawn_model(&mut app, 64.0);
    app.update();

    // Same lightgrid bucket -> identical (batchable) variant handles; other bucket differs.
    assert_eq!(handle(&app, a), handle(&app, b));
    assert_ne!(handle(&app, a), handle(&app, c));
    assert_ne!(handle(&app, a), template);
    assert_eq!(
        app.world().resource::<ModelMaterialCache>().variant_count(),
        2
    );
    let mats_before = app.world().resource::<Assets<StandardMaterial>>().len();

    // Moving into the dark bucket swaps the child's handle to the shared variant; no new
    // material asset is created and the template stays untouched.
    let moved = GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::ZERO));
    app.world_mut().entity_mut(far_root).insert(moved);
    app.update();
    assert_eq!(handle(&app, c), handle(&app, a));
    assert_eq!(
        app.world().resource::<Assets<StandardMaterial>>().len(),
        mats_before
    );
    assert_eq!(
        app.world()
            .resource::<Assets<StandardMaterial>>()
            .get(&template)
            .unwrap()
            .base_color,
        Color::WHITE
    );

    // A part attached later under an already-lit root picks up the root's variant.
    let late = app
        .world_mut()
        .spawn((
            MeshMaterial3d(template.clone()),
            LightgridTemplate(model.clone()),
            ChildOf(far_root),
        ))
        .id();
    app.update();
    assert_eq!(handle(&app, late), handle(&app, a));
}

/// Lightgrid of `bounds` cells (`cell` units) whose cells come from `cell_at(x, y, z)`.
fn lightgrid_bsp(
    cell: glam::Vec3,
    bounds: [usize; 3],
    cell_at: impl Fn(usize, usize, usize) -> etgold_bsp::LightGridCell,
) -> BspMap {
    let mut bsp = two_cell_lightgrid_bsp();
    let mut cells = Vec::with_capacity(bounds[0] * bounds[1] * bounds[2]);
    for z in 0..bounds[2] {
        for y in 0..bounds[1] {
            for x in 0..bounds[0] {
                cells.push(cell_at(x, y, z));
            }
        }
    }
    bsp.light_grid = etgold_bsp::LightGrid {
        origin: glam::Vec3::ZERO,
        cell_size: cell,
        bounds,
        cells,
    };
    bsp
}

fn assert_finite_sample((amb, dir_col, dir): (Vec3, Vec3, Vec3)) {
    assert!(amb.is_finite() && dir_col.is_finite() && dir.is_finite());
    assert!(
        (dir.length() - 1.0).abs() < 1e-4,
        "unit direction, got {dir:?}"
    );
    let floor = Color::srgb(LIGHTGRID_MIN_FLOOR, 0.0, 0.0).to_linear().red;
    assert!(
        amb.min_element() >= floor - 1e-5,
        "ambient floor, got {amb:?}"
    );
}

#[test]
fn coarse_lightgrid_interpolates_smoothly_without_pops_or_nans() {
    // 2x1x1 grid of 512-unit cells (a coarse custom-map lightgrid): dark bunker cell next to
    // a sunlit one, with different light directions.
    let bsp = lightgrid_bsp(
        glam::Vec3::new(512.0, 512.0, 512.0),
        [2, 1, 1],
        |x, _, _| {
            if x == 0 {
                etgold_bsp::LightGridCell {
                    ambient: [14, 12, 11],
                    directed: [6, 6, 6],
                    lat_long: [0, 0],
                }
            } else {
                etgold_bsp::LightGridCell {
                    ambient: [55, 52, 48],
                    directed: [75, 70, 62],
                    lat_long: [40, 64],
                }
            }
        },
    );
    let mut prev: Option<(Vec3, Vec3, Vec3)> = None;
    let mut max_step = 0.0_f32;
    for i in 0..=64 {
        let et = glam::Vec3::new(i as f32 * 8.0, 0.0, 0.0);
        let sample = sample_lightgrid_directional_et(&bsp, et).expect("lightgrid");
        assert_finite_sample(sample);
        if let Some((amb, dir_col, dir)) = prev {
            let step = (sample.0 - amb)
                .abs()
                .max_element()
                .max((sample.1 - dir_col).abs().max_element());
            max_step = max_step.max(step);
            // Moving 8 units never swings the light direction abruptly.
            assert!(sample.2.dot(dir) > 0.9, "direction pop at x = {}", et.x);
            // Brightness never decreases walking from the bunker into the sun.
            assert!(sample.0.x >= amb.x - 1e-5);
        }
        prev = Some(sample);
    }
    // 8-unit steps across a 512-unit cell: no lighting pop larger than a few percent.
    assert!(max_step < 0.06, "largest per-step change {max_step}");
    // The flat-tint fallback also stays continuous (bucketed, so at most one 5-bit step).
    let mut prev_q: Option<[u8; 3]> = None;
    for i in 0..=64 {
        let q = quantize_lightgrid_color(lightgrid_et_tint(
            &bsp,
            glam::Vec3::new(i as f32 * 8.0, 0.0, 0.0),
        ));
        if let Some(p) = prev_q {
            for c in 0..3 {
                assert!(q[c].abs_diff(p[c]) <= 1, "flat tint pop {p:?} -> {q:?}");
            }
        }
        prev_q = Some(q);
    }
}

#[test]
fn dark_interior_lightgrid_keeps_readable_floor_and_safe_direction() {
    // Pitch-black interior (night / `-nolight` compiles): zero ambient, zero directed.
    let bsp = lightgrid_bsp(glam::Vec3::new(64.0, 64.0, 128.0), [3, 3, 2], |_, _, _| {
        etgold_bsp::LightGridCell {
            ambient: [0, 0, 0],
            directed: [0, 0, 0],
            lat_long: [0, 0],
        }
    });
    for p in [
        glam::Vec3::ZERO,
        glam::Vec3::new(70.0, 90.0, 40.0),
        glam::Vec3::new(-500.0, 9000.0, -64.0), // outside the grid: clamped
    ] {
        let (amb, dir_col, dir) =
            sample_lightgrid_directional_et(&bsp, p).expect("lightgrid present");
        assert_finite_sample((amb, dir_col, dir));
        assert_eq!(dir_col, Vec3::ZERO, "no directed light indoors");
        // Flat path keeps the same silhouette floor.
        let tint = lightgrid_et_tint(&bsp, p).to_srgba();
        assert!(tint.red >= LIGHTGRID_MIN_FLOOR - 1e-5);
        // Viewmodel calibration keeps ET's RF_MINLIGHT floor.
        let (vm_amb, vm_dir, _) =
            sample_viewmodel_lightgrid_et(&bsp, p, DEFAULT_LIGHTMAP_OVERBRIGHT).expect("vm");
        assert!(vm_amb.min_element() > 0.0 && vm_dir == Vec3::ZERO);
    }
    // A dim (not black) interior stays clearly darker than a sunlit cell, above the floor.
    let dim = lightgrid_bsp(glam::Vec3::new(64.0, 64.0, 128.0), [1, 1, 1], |_, _, _| {
        etgold_bsp::LightGridCell {
            ambient: [24, 22, 20],
            directed: [8, 8, 7],
            lat_long: [128, 200],
        }
    });
    let (amb, _, _) = sample_lightgrid_directional_et(&dim, glam::Vec3::ZERO).unwrap();
    let sun =
        sample_lightgrid_directional_et(&two_cell_lightgrid_bsp(), glam::Vec3::X * 64.0).unwrap();
    assert!(amb.x < sun.0.x);
    assert_finite_sample((amb, Vec3::ZERO, Vec3::Y));

    // Verify calibrated sun + ambient against Bevy's default camera exposure matches
    // lightmapped world brightness (~1.0–1.5x) in both sun and shadow (#317).
    let exposure = bevy::camera::Exposure::default().exposure();
    let enhanced = super::super::presets::VisualPreset::EtGold.profile();
    let sun_diffuse = (1_650.0 * enhanced.sun_illuminance_scale / std::f32::consts::PI) * exposure;
    let ambient_fill = enhanced.ambient_brightness * exposure;
    let total = sun_diffuse + ambient_fill;
    assert!(
        ambient_fill >= 0.85,
        "shaded dynamic models must not double-darken below lightmaps, got {ambient_fill}"
    );
    assert!(
        (1.2..=1.8).contains(&total),
        "calibrated outdoor sun+ambient factor should match world lightmaps, got {total}"
    );
}

#[test]
fn directional_lightgrid_is_active_by_default_on_lit_q3_models() {
    use crate::render::material::Q3_EXP_DIR_LIGHTGRID;
    let mut app = lightgrid_app(two_cell_lightgrid_bsp());
    app.insert_resource(RenderSettings::with_preset(
        super::super::presets::VisualPreset::EtGold,
    ))
    .init_resource::<VisualLabConfig>();
    let template = app
        .world_mut()
        .resource_mut::<Assets<Q3EnhancedMaterial>>()
        .add(Q3EnhancedMaterial::default());
    let entity = app
        .world_mut()
        .spawn((
            GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(64.0, 0.0, 0.0))),
            LightgridLit::default(),
            MeshMaterial3d(template.clone()),
        ))
        .id();
    let params = |app: &App| {
        let h = &app
            .world()
            .get::<MeshMaterial3d<Q3EnhancedMaterial>>(entity)
            .expect("material")
            .0;
        app.world()
            .resource::<Assets<Q3EnhancedMaterial>>()
            .get(h)
            .expect("variant")
            .extension
            .params
    };

    // Unified directional lightgrid irradiance is active by default (even with Visual Lab off)
    // across both Enhanced and Classic whenever the map provides a lightgrid lump.
    app.update();
    let p = params(&app);
    assert_ne!(p.exp_info.x & Q3_EXP_DIR_LIGHTGRID, 0);
    assert_eq!(p.exp_lg_ambient.w, 1.0);
    assert!(p.exp_lg_dir.truncate().is_finite());
    assert!((p.exp_lg_dir.truncate().length() - 1.0).abs() < 0.02);

    app.insert_resource(RenderSettings::with_preset(
        super::super::presets::VisualPreset::Classic,
    ));
    app.update();
    assert_ne!(params(&app).exp_info.x & Q3_EXP_DIR_LIGHTGRID, 0);

    // The shared template itself is never modified.
    let t = app
        .world()
        .resource::<Assets<Q3EnhancedMaterial>>()
        .get(&template)
        .unwrap()
        .extension
        .params;
    assert_eq!(t.exp_info.x, 0);
}

#[test]
fn lightmap_hdr_unclamped_preserves_midtones_hue_and_overbright_headroom() {
    let scale = DEFAULT_LIGHTMAP_OVERBRIGHT;
    assert_eq!(
        lightmap_texel_to_linear_hdr_unclamped([0, 0, 0], scale),
        [0.0, 0.0, 0.0]
    );
    // Below overflow (max * 4 <= 255): bit-identical to SDR helper.
    assert_eq!(
        lightmap_texel_to_linear_hdr_unclamped([16, 32, 48], scale),
        lightmap_texel_to_linear_hdr([16, 32, 48], scale)
    );
    // Above overflow: monotonic HDR headroom > 1.0 bounded by LIGHTMAP_HDR_MAX_PEAK.
    let mid_bright = lightmap_texel_to_linear_hdr_unclamped([128, 128, 128], scale);
    let peak = lightmap_texel_to_linear_hdr_unclamped([255, 255, 255], scale);
    assert!(mid_bright[0] > 1.0 && mid_bright[0] < peak[0]);
    assert!(peak[0] > 1.3 && peak[0] <= LIGHTMAP_HDR_MAX_PEAK);

    // Hue-preserving: dividing out `max > 1.0` (as Classic does in-shader) recovers the exact
    // SDR hue-normalized texel.
    let warm_hdr = lightmap_texel_to_linear_hdr_unclamped([180, 90, 45], scale);
    let warm_sdr = lightmap_texel_to_linear_hdr([180, 90, 45], scale);
    assert!(warm_hdr[0] > 1.0);
    for c in 0..3 {
        assert!((warm_hdr[c] / warm_hdr[0] - warm_sdr[c]).abs() < 1e-5);
    }

    // Non-finite / negative scales degrade safely without NaNs.
    let nan_safe = lightmap_texel_to_linear_hdr_unclamped([128, 64, 32], f32::NAN);
    assert!(nan_safe.iter().all(|v| v.is_finite()) && nan_safe[0] > 1.0);
    assert_eq!(
        lightmap_texel_to_linear_hdr_unclamped([255, 255, 255], -2.0),
        [0.0, 0.0, 0.0]
    );
}

#[test]
fn build_map_lightmaps_emits_rgba16_float_hdr_atlas_with_overbright_headroom() {
    let mut bsp = two_cell_lightgrid_bsp();
    bsp.lightmaps.push(BspLightmap {
        data: vec![180; LIGHTMAP_BYTES],
    });
    let vfs = Vfs::mount(etgold_vfs::VfsConfig::default()).expect("empty vfs");
    let mut images = Assets::<Image>::default();
    let lm = build_map_lightmaps(
        &bsp,
        &vfs,
        "maps/fueldump.bsp",
        &mut images,
        DEFAULT_LIGHTMAP_OVERBRIGHT,
    );
    assert_eq!(lm.pages.len(), 1);
    assert_eq!(lm.tiles.len(), 1);
    let img = images.get(&lm.pages[0]).expect("hdr atlas page");
    assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba16Float);
    let data = img.data.as_ref().expect("atlas bytes");
    assert_eq!(
        data.len(),
        LIGHTMAP_WIDTH * LIGHTMAP_HEIGHT * F16_BYTES_PER_PIXEL
    );
    let r_bits = u16::from_le_bytes([data[0], data[1]]);
    let a_bits = u16::from_le_bytes([data[6], data[7]]);
    let expected =
        lightmap_texel_to_linear_hdr_unclamped([180, 180, 180], DEFAULT_LIGHTMAP_OVERBRIGHT);
    assert_eq!(r_bits, f32_to_f16_bits(expected[0]));
    assert!(
        r_bits > f32_to_f16_bits(1.0),
        "overbright snow lightmap texel must exceed 1.0 linear HDR"
    );
    assert_eq!(a_bits, f32_to_f16_bits(1.0));
}

#[test]
fn sun_base_illuminance_spans_stock_maps_monotonically() {
    let dark = sun_base_illuminance_from_intensity(0.0);
    let radar = sun_base_illuminance_from_intensity(10.0);
    let goldrush = sun_base_illuminance_from_intensity(60.0);
    let railgun = sun_base_illuminance_from_intensity(90.0);
    let fueldump = sun_base_illuminance_from_intensity(120.0);
    let battery = sun_base_illuminance_from_intensity(140.0);
    let reference = sun_base_illuminance_from_intensity(150.0);
    let oasis = sun_base_illuminance_from_intensity(180.0);
    let bright_custom = sun_base_illuminance_from_intensity(250.0);
    let capped = sun_base_illuminance_from_intensity(600.0);

    assert!(dark > 0.0 && dark < radar);
    assert!(radar < goldrush && goldrush < railgun && railgun < fueldump);
    assert!(fueldump < battery && battery < reference && reference < oasis);
    assert!(oasis < bright_custom && bright_custom < capped);
    assert!((reference - 1_650.0).abs() < 1e-3);
    assert!(
        radar < 400.0,
        "stormy night radar should stay dim, got {radar}"
    );
    assert!(
        goldrush < 900.0,
        "moonlit goldrush should stay cool/dim, got {goldrush}"
    );
    assert!(
        oasis > 1_800.0,
        "desert oasis sun should be strong, got {oasis}"
    );
    assert!((sun_base_illuminance_from_intensity(f32::NAN) - 1_650.0).abs() < 1e-3);
    assert_eq!(sun_base_illuminance_from_intensity(-40.0), dark);
}

#[test]
fn spawn_map_lighting_disables_lightmapped_diffuse_on_static_point_lights() {
    let mut bsp = two_cell_lightgrid_bsp();
    bsp.shaders.push(etgold_bsp::BspShader {
        name: "textures/skies/goldrush_sky".to_owned(),
        surface_flags: 0,
        content_flags: 0,
    });
    bsp.entities = etgold_bsp::parse_entities(
        r#"{
"classname" "light"
"origin" "16 32 64"
"light" "250"
}
{
"classname" "corona"
"origin" "80 32 64"
"scale" "2"
"_color" "1 0.8 0.5"
}
"#,
    )
    .expect("entities");

    let mut shaders = ShaderLibrary::new();
    shaders.add_script(
        r"
        textures/skies/goldrush_sky
        {
            surfaceparm sky
            q3map_sun 0.78 0.84 1.0 60 120 45
        }
        ",
    );

    let mut app = App::new();
    let settings = RenderSettings::default();
    let mut ambient = GlobalAmbientLight::default();
    let mut shadow_map = DirectionalLightShadowMap::default();
    {
        let mut commands = app.world_mut().commands();
        spawn_map_lighting(
            &mut commands,
            &bsp,
            &shaders,
            &settings,
            &mut ambient,
            &mut shadow_map,
        );
    }
    app.world_mut().flush();

    let world = app.world_mut();
    let mut point_q = world.query::<(&MapPointLight, &PointLight)>();
    let points: Vec<_> = point_q.iter(world).collect();
    assert_eq!(points.len(), 2);
    for (_, light) in points {
        assert!(
            !light.affects_lightmapped_mesh_diffuse,
            "static BSP MapPointLights must not double-light baked walls (#4)"
        );
    }

    let mut sun_q = world.query::<(&MapSunLight, &DirectionalLight)>();
    let (sun_meta, dir_light) = sun_q.single(world).expect("map sun");
    assert!(!dir_light.affects_lightmapped_mesh_diffuse);
    assert!((sun_meta.base_illuminance - sun_base_illuminance_from_intensity(60.0)).abs() < 1e-3);
}

#[test]
fn lightgrid_irradiance_volume_computes_spatial_hull_gradient_and_skips_solid_walls() {
    // 3x3x3 grid: dark at ET x=0/y=0/z=0, bright along +X, +Y, +Z.
    // Keep byte values in the realistic unsaturated Q3Map2 lightgrid range (under 64 so
    // `DEFAULT_LIGHTMAP_OVERBRIGHT = 4.0` does not clamp every cell to 1.0).
    // Recall ET Z-up -> Bevy Y-up mapping: (+X, +Y, +Z)_et -> (+X, +Z, -Y)_bevy.
    let bsp = lightgrid_bsp(glam::Vec3::new(64.0, 64.0, 64.0), [3, 3, 3], |x, y, z| {
        let base = 10 + (x as u8) * 12 + (y as u8) * 8 + (z as u8) * 10;
        let dir = base / 2;
        etgold_bsp::LightGridCell {
            ambient: [base, base, base],
            directed: [dir, dir, dir],
            lat_long: [48, 32],
        }
    });
    let center_et = glam::Vec3::new(64.0, 64.0, 64.0);
    let vol = sample_lightgrid_volume_et_combined(&bsp, center_et)
        .1
        .expect("volume sample");
    assert!(vol.gradient_bevy.is_finite());
    assert!(
        vol.gradient_bevy.x > 0.001,
        "increasing light along +X_et must yield positive Bevy +X gradient: {:?}",
        vol.gradient_bevy
    );
    assert!(
        vol.gradient_bevy.y > 0.001,
        "increasing light along +Z_et must yield positive Bevy +Y gradient: {:?}",
        vol.gradient_bevy
    );
    assert!(
        vol.gradient_bevy.z < -0.001,
        "increasing light along +Y_et must yield negative Bevy -Z gradient: {:?}",
        vol.gradient_bevy
    );

    // Adjacent solid/unlit zero voxel (-X_et = 0) must be skipped instead of pulling a
    // uniformly lit hall next to a wall toward pitch black.
    let wall_bsp = lightgrid_bsp(glam::Vec3::new(64.0, 64.0, 64.0), [3, 1, 1], |x, _, _| {
        if x == 0 {
            etgold_bsp::LightGridCell {
                ambient: [0, 0, 0],
                directed: [0, 0, 0],
                lat_long: [0, 0],
            }
        } else {
            etgold_bsp::LightGridCell {
                ambient: [80, 78, 72],
                directed: [60, 56, 50],
                lat_long: [0, 0],
            }
        }
    });
    let near_wall = sample_lightgrid_volume_et_combined(&wall_bsp, glam::Vec3::new(64.0, 0.0, 0.0))
        .1
        .expect("near wall");
    assert!(
        near_wall.gradient_bevy.x.abs() < 0.002,
        "solid wall voxel must not induce a false dark gradient across uniform room: {:?}",
        near_wall.gradient_bevy
    );

    // End-to-end ECS check: a dynamic model standing on a shadow boundary gets directional
    // lightgrid shading from a single centre probe (no per-frame hull probes / gradient keys),
    // so `exp_lg_grad` stays zero.
    let mut app = lightgrid_app(bsp);
    let template = app
        .world_mut()
        .resource_mut::<Assets<Q3EnhancedMaterial>>()
        .add(Q3EnhancedMaterial::default());
    let entity = app
        .world_mut()
        .spawn((
            GlobalTransform::from_translation(et_to_bevy_pos(center_et)),
            LightgridLit::default(),
            MeshMaterial3d(template),
        ))
        .id();
    app.update();
    let mat_h = &app
        .world()
        .get::<MeshMaterial3d<Q3EnhancedMaterial>>(entity)
        .expect("variant")
        .0;
    let params = app
        .world()
        .resource::<Assets<Q3EnhancedMaterial>>()
        .get(mat_h)
        .expect("material")
        .extension
        .params;
    assert_ne!(
        params.exp_info.x & crate::render::material::Q3_EXP_DIR_LIGHTGRID,
        0
    );
    assert_eq!(params.exp_lg_grad, Vec4::ZERO);
}

#[test]
fn low_sun_hybrid_scale_softens_grazing_suns_and_preserves_high_angle_maps() {
    // High-angle sun maps (Oasis ~35°, Fuel Dump ~40°) stay at full hybrid strength.
    assert!((low_sun_hybrid_scale(35.0_f32.to_radians().sin()) - 1.0).abs() < 1e-5);
    assert!((low_sun_hybrid_scale(40.0_f32.to_radians().sin()) - 1.0).abs() < 1e-5);
    // Battery's 8° coastal sun softens cleanly so CSM shadows blend into baked penumbras.
    let battery = low_sun_hybrid_scale(8.0_f32.to_radians().sin());
    assert!(
        (0.50..0.75).contains(&battery),
        "expected gentle grazing attenuation at 8°, got {battery}"
    );
    // Degenerate / unrotated test transforms stay at 1.0.
    assert_eq!(low_sun_hybrid_scale(0.0), 1.0);
    assert_eq!(low_sun_hybrid_scale(f32::NAN), 1.0);
}

#[test]
fn surfacelight_fixtures_spawn_clustered_bunker_lights_without_duplicating_entities() {
    let mut bsp = two_cell_lightgrid_bsp();
    bsp.shaders.push(etgold_bsp::BspShader {
        name: "models/mapobjects/light/pendant10k".to_owned(),
        surface_flags: 0,
        content_flags: 0,
    });
    // Two nearby lamp faces belonging to the same bunker pendant fixture.
    let v = |x: f32, y: f32, z: f32| etgold_bsp::BspDrawVert {
        position: glam::Vec3::new(x, y, z),
        uv0: glam::Vec2::ZERO,
        uv1: glam::Vec2::ZERO,
        normal: glam::Vec3::NEG_Z,
        color: [255; 4],
    };
    bsp.draw_verts = vec![
        v(100.0, 100.0, 128.0),
        v(116.0, 100.0, 128.0),
        v(116.0, 116.0, 128.0),
        v(104.0, 104.0, 124.0),
        v(120.0, 104.0, 124.0),
        v(120.0, 120.0, 124.0),
    ];
    let face = |first_vert: i32| etgold_bsp::BspFace {
        shader_num: 0,
        fog_num: -1,
        face_type: etgold_bsp::FaceType::Planar,
        first_vert,
        num_verts: 3,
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
    };
    bsp.faces = vec![face(0), face(3)];

    let mut shaders = ShaderLibrary::new();
    shaders.add_script(
        r#"
        models/mapobjects/light/pendant10k
        {
            q3map_surfacelight 10000
            { map models/mapobjects/light/pendant_sd.jpg }
        }
        "#,
    );

    let extracted = extract_static_point_lights_with_fixtures(&bsp, &shaders, 16);
    assert_eq!(
        extracted.len(),
        1,
        "two nearby faces on one pendant fixture should merge into one point light"
    );
    assert!(
        extracted[0].origin_et.z < 128.0,
        "offset downward along normal"
    );
}
