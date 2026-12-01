use std::sync::Arc;

use bevy::camera::visibility::RenderLayers;
use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_shader::DeformVertexes;

use crate::render::coords::et_to_bevy_pos;
use crate::render::image_quality::RenderCvarState;
use crate::render::presets::RenderSettings;
use super::deforms::*;
use super::inline_models::*;
use super::pvs::*;
use super::*;
use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspHeader, BspLeaf, BspNode, BspPlane, BspVisData, LUMP_COUNT,
    LightGrid, LumpDirEntry,
};

/// Two leaves split at `x = 0`: `+X` = cluster 0 / area 0, `-X` = cluster 1 / area 1 (no
/// vis data, so every cluster sees every other one).
fn two_area_bsp() -> BspMap {
    let leaf = |cluster: i32, area: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
        cluster,
        area,
        mins,
        maxs,
        first_leaf_face: 0,
        num_leaf_faces: 0,
        first_leaf_brush: 0,
        num_leaf_brushes: 0,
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
        planes: vec![BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        }],
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-128, -128, -128],
            maxs: [128, 128, 128],
        }],
        leaves: vec![
            leaf(0, 0, [0, -128, -128], [128, 128, 128]),
            leaf(1, 1, [-128, -128, -128], [0, 128, 128]),
        ],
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
        light_grid: LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
            bounds: [0, 0, 0],
            cells: Vec::new(),
        },
        vis_data: BspVisData::default(),
    }
}

fn entity(pairs: &[(&str, &str)]) -> etgold_bsp::BspEntity {
    let text = pairs
        .iter()
        .map(|(k, v)| format!("\"{k}\" \"{v}\"\n"))
        .collect::<String>();
    etgold_bsp::parse_entities(&format!("{{\n{text}}}\n"))
        .expect("entity")
        .remove(0)
}

#[test]
fn inline_brush_rotation_is_identity_at_zero_angles_and_turns_model_forward() {
    let zero = inline_brush_rotation(glam::Vec3::ZERO);
    for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
        assert!(
            (zero * axis - axis).length() < 1e-5,
            "identity at (0, 0, 0)"
        );
    }
    // Yaw 90: ET +X (Bevy +X) turns to ET +Y (Bevy -Z).
    let q = inline_brush_rotation(glam::Vec3::new(0.0, 90.0, 0.0));
    assert!((q * Vec3::X - Vec3::NEG_Z).length() < 1e-5);
    // Same convention as the live brush pose (`bridge::world::model_rotation`).
    let a = glam::Vec3::new(10.0, 33.0, -5.0);
    assert!(
        inline_brush_rotation(a).abs_diff_eq(crate::bridge::world::model_rotation(a), 1e-5)
    );
}

#[test]
fn movedir_brushes_keep_identity_while_scripted_movers_use_their_angles() {
    for class in [
        "func_door",
        "func_button",
        "func_plat",
        "func_door_rotating",
    ] {
        let ent = entity(&[("classname", class), ("model", "*3"), ("angle", "90")]);
        assert!(
            initial_inline_brush_rotation(&ent).abs_diff_eq(Quat::IDENTITY, 1e-6),
            "{class} angle is a movement direction / swing, not a mesh rotation"
        );
    }
    let mover = entity(&[
        ("classname", "script_mover"),
        ("model", "*4"),
        ("angle", "90"),
    ]);
    let q = initial_inline_brush_rotation(&mover);
    assert!((q * Vec3::X - Vec3::NEG_Z).length() < 1e-5);

    // Static PVS bounds use the corrected (identity) placement.
    let t = Transform::from_translation(et_to_bevy_pos(glam::Vec3::new(100.0, 0.0, 0.0)));
    let (lo, hi) = placed_bounds_et(glam::Vec3::splat(-8.0), glam::Vec3::splat(8.0), &t);
    assert!((lo - glam::Vec3::new(91.0, -9.0, -9.0)).length() < 1e-4);
    assert!((hi - glam::Vec3::new(109.0, 9.0, 9.0)).length() < 1e-4);
}

#[test]
fn area_mask_bits_follow_r_mark_leaves() {
    let mask = AreaMask(vec![0b0000_0010, 0b1000_0000]);
    assert!(!mask.is_closed(0));
    assert!(mask.is_closed(1));
    assert!(mask.is_closed(15));
    assert!(!mask.is_closed(16), "areas past the mask stay open");
    assert!(!mask.is_closed(-1));

    let bsp = two_area_bsp();
    let areas = ClusterAreas::from_bsp(&bsp);
    let behind_door = PvsCluster::single(1);
    assert!(behind_door.is_visible_through_areas(&bsp, 0, &areas, &AreaMask::default()));
    assert!(!behind_door.is_visible_through_areas(&bsp, 0, &areas, &AreaMask(vec![0b10])));
    assert!(PvsCluster::single(0).is_visible_through_areas(
        &bsp,
        0,
        &areas,
        &AreaMask(vec![0b10])
    ));
    // Outside the clustered world (`viewCluster == -1`) ET draws everything.
    assert!(behind_door.is_visible_through_areas(&bsp, -1, &areas, &AreaMask(vec![0b10])));
}

#[test]
fn closed_area_portal_culls_geometry_and_reopening_shows_it_immediately() {
    let mut app = App::new();
    app.insert_resource(LoadedMapAssets {
        bsp: Some(Arc::new(two_area_bsp())),
        ..default()
    })
    .insert_resource(RenderSettings::default())
    .init_resource::<AreaMask>()
    .add_systems(Update, pvs_visibility_system);
    // Camera in area 0 (+X), batch behind the door in area 1.
    app.world_mut().spawn((
        Camera3d::default(),
        GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(64.0, 0.0, 0.0))),
    ));
    let batch = app
        .world_mut()
        .spawn((
            PvsCluster::single(1),
            Visibility::Inherited,
            all_scene_layers(),
        ))
        .id();
    let near = app
        .world_mut()
        .spawn((PvsCluster::single(0), Visibility::Inherited))
        .id();
    app.update();
    assert_eq!(
        app.world().get::<Visibility>(batch),
        Some(&Visibility::Inherited)
    );

    app.world_mut().resource_mut::<AreaMask>().0 = vec![0b10];
    app.update();
    assert_eq!(
        app.world().get::<Visibility>(batch),
        Some(&Visibility::Hidden)
    );
    assert_eq!(
        app.world().get::<Visibility>(near),
        Some(&Visibility::Inherited)
    );
    assert_eq!(
        app.world().get::<RenderLayers>(batch),
        Some(&RenderLayers::none())
    );

    app.world_mut().resource_mut::<AreaMask>().0 = vec![0];
    app.update();
    assert_eq!(
        app.world().get::<Visibility>(batch),
        Some(&Visibility::Inherited)
    );
}

#[test]
fn r_drawfoliage_toggles_foliage_batches_live() {
    let mut app = App::new();
    app.init_resource::<RenderCvarState>()
        .add_systems(Update, apply_draw_foliage_system);
    let mesh = Handle::<Mesh>::default();
    let batch = app
        .world_mut()
        .spawn((FoliageBatch { mesh: mesh.clone() }, Mesh3d(mesh)))
        .id();
    app.update();
    assert!(app.world().get::<Mesh3d>(batch).is_some());
    app.world_mut()
        .resource_mut::<RenderCvarState>()
        .draw_foliage = 0.0;
    app.update();
    assert!(app.world().get::<Mesh3d>(batch).is_none());
    app.world_mut()
        .resource_mut::<RenderCvarState>()
        .draw_foliage = 1.0;
    app.update();
    assert!(app.world().get::<Mesh3d>(batch).is_some());
}

#[test]
fn deform_clock_is_frame_rate_independent_and_drift_free() {
    let surface = Q3DeformedSurface {
        deforms: vec![DeformVertexes::Wave {
            div: 100.0,
            wave: etgold_shader::WaveForm {
                func: etgold_shader::WaveFunc::Sin,
                base: 0.0,
                amplitude: 4.0,
                phase: 0.25,
                freq: 0.5,
            },
        }],
        et_positions: vec![glam::Vec3::new(0.0, 0.0, 0.0)],
        et_normals: vec![glam::Vec3::Z],
        uvs: vec![glam::Vec2::ZERO],
        quads: Vec::new(),
    };

    // Accumulating 1.0 s at 60 / 240 / 360 FPS yields identical deform displacement.
    let eval_after_1s = |fps: u32| -> [f32; 3] {
        let mut t = 0.0_f64;
        let dt = 1.0 / f64::from(fps);
        for _ in 0..fps {
            t += dt;
        }
        surface.evaluate(deform_clock_secs(t), None).0[0]
    };
    let p60 = Vec3::from_array(eval_after_1s(60));
    let p240 = Vec3::from_array(eval_after_1s(240));
    let p360 = Vec3::from_array(eval_after_1s(360));
    assert!((p60 - p240).length() < 1e-4, "{p60:?} vs {p240:?}");
    assert!((p60 - p360).length() < 1e-4, "{p60:?} vs {p360:?}");

    // After 100 hours (360_000 s), `deform_clock_secs` wraps cleanly and preserves
    // sub-millisecond phase resolution instead of stalling on f32 ULP quantization.
    let t_long = 360_000.0_f64 + 0.125;
    let t_next = t_long + (1.0 / 360.0);
    let c0 = deform_clock_secs(t_long);
    let c1 = deform_clock_secs(t_next);
    assert!((c1 - c0 - (1.0 / 360.0)).abs() < 1e-5, "{c0} -> {c1}");

    // Non-finite and negative clocks degrade safely to finite rest evaluation.
    assert_eq!(deform_clock_secs(f64::NAN), 0.0);
    assert_eq!(deform_clock_secs(f64::INFINITY), 0.0);
    assert_eq!(deform_clock_secs(-10.0), 0.0);
    let nan_pos = surface.evaluate(f32::NAN, None).0[0];
    assert!(Vec3::from_array(nan_pos).is_finite());
}
