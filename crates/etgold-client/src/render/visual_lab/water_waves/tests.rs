use bevy::asset::{AssetPlugin, RenderAssetUsages};
use bevy::mesh::{
    Indices, MeshVertexBufferLayouts, PrimitiveTopology, VertexAttributeValues, VertexFormat,
};
use bevy::prelude::*;
use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspDrawVert, BspFace, BspHeader, BspLeaf,
    BspMap, BspModel, BspNode, BspPlane, BspShader, BspVisData, FaceType, LUMP_COUNT, LightGrid,
    LumpDirEntry,
};
use etgold_physics::{CONTENTS_SOLID, CONTENTS_WATER, ClipMap, MASK_WATER};

use super::eval::*;
use super::subdivide::*;
use super::system::*;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::material::Q3_ENHANCED_SHADER_SOURCE;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::visual_lab::VisualLabConfig;

fn make_quad(
    size: f32,
    normal: [f32; 3],
) -> (
    Vec<[f32; 3]>,
    Vec<[f32; 3]>,
    Vec<[f32; 2]>,
    Vec<[f32; 2]>,
    Vec<[f32; 4]>,
    Vec<[f32; 4]>,
    Vec<u32>,
) {
    let positions = if normal[1].abs() > 0.5 {
        vec![
            [0.0, 0.0, 0.0],
            [size, 0.0, 0.0],
            [size, 0.0, size],
            [0.0, 0.0, size],
        ]
    } else {
        vec![
            [0.0, 0.0, 0.0],
            [size, 0.0, 0.0],
            [size, size, 0.0],
            [0.0, size, 0.0],
        ]
    };
    let normals = vec![normal; 4];
    let uv0s = vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let uv1s = uv0s.clone();
    let colors = vec![[1.0, 1.0, 1.0, 1.0]; 4];
    let tangents = vec![[0.0; 4]; 4];
    let indices = vec![0, 2, 1, 0, 3, 2];
    (positions, normals, uv0s, uv1s, colors, tangents, indices)
}

#[test]
fn water_subdivision_enforces_vertex_budget_and_skips_waterfalls() {
    // Horizontal 512x512 ocean quad subdivides cleanly at tier 1 & tier 2 with finite attrs.
    let (mut p, mut n, mut uv0, mut uv1, mut c, mut t, mut idx) = make_quad(512.0, [0.0, 1.0, 0.0]);
    let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
    let added = subdivide_horizontal_water_mesh(
        &mut WaterSubdivGeometry {
            positions: &mut p,
            normals: &mut n,
            uv0s: &mut uv0,
            uv1s: &mut uv1,
            colors: &mut c,
            tangents: &mut t,
            indices: &mut idx,
        },
        1,
        &mut budget,
    );
    assert!(added > 0, "horizontal quad should subdivide at tier 1");
    assert_eq!(budget, MAX_ADAPTIVE_WATER_VERTICES - added);
    assert_eq!(p.len(), 4 + added);
    assert_eq!(n.len(), p.len());
    assert_eq!(uv0.len(), p.len());
    assert!(p.iter().all(|v| Vec3::from_array(*v).is_finite()));
    assert!(n.iter().all(|v| Vec3::from_array(*v).is_finite()));

    // Vertical waterfall quad is skipped untouched.
    let (mut wp, mut wn, mut wuv0, mut wuv1, mut wc, mut wt, mut widx) =
        make_quad(512.0, [0.0, 0.0, 1.0]);
    let mut wf_budget = MAX_ADAPTIVE_WATER_VERTICES;
    let wf_added = subdivide_horizontal_water_mesh(
        &mut WaterSubdivGeometry {
            positions: &mut wp,
            normals: &mut wn,
            uv0s: &mut wuv0,
            uv1s: &mut wuv1,
            colors: &mut wc,
            tangents: &mut wt,
            indices: &mut widx,
        },
        2,
        &mut wf_budget,
    );
    assert_eq!(wf_added, 0, "vertical waterfall must never be subdivided");
    assert_eq!(wp.len(), 4);
    assert!(VisualLabWaterWaves::from_geometry(&wp, &wn, &widx).is_none());

    // Strict budget cap: many huge ocean quads can never exceed MAX_ADAPTIVE_WATER_VERTICES.
    let mut cap_budget = 256usize;
    let mut total_added = 0usize;
    for _ in 0..40 {
        let (mut gp, mut gn, mut gu0, mut gu1, mut gc, mut gt, mut gidx) =
            make_quad(1024.0, [0.0, 1.0, 0.0]);
        total_added += subdivide_horizontal_water_mesh(
            &mut WaterSubdivGeometry {
                positions: &mut gp,
                normals: &mut gn,
                uv0s: &mut gu0,
                uv1s: &mut gu1,
                colors: &mut gc,
                tangents: &mut gt,
                indices: &mut gidx,
            },
            2,
            &mut cap_budget,
        );
    }
    assert!(
        total_added <= 256,
        "added {total_added} exceeded budget 256"
    );
}

#[test]
fn edge_and_small_pool_damping_pin_boundaries_and_attenuate_basins() {
    // Large subdivided ocean quad: boundary vertices pinned (0.0), interior vertices > 0.5.
    let (mut p, mut n, mut uv0, mut uv1, mut c, mut t, mut idx) = make_quad(512.0, [0.0, 1.0, 0.0]);
    let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
    subdivide_horizontal_water_mesh(
        &mut WaterSubdivGeometry {
            positions: &mut p,
            normals: &mut n,
            uv0s: &mut uv0,
            uv1s: &mut uv1,
            colors: &mut c,
            tangents: &mut t,
            indices: &mut idx,
        },
        2,
        &mut budget,
    );
    let ocean = VisualLabWaterWaves::from_geometry(&p, &n, &idx).expect("ocean waves");
    let max_ocean_damp = ocean.edge_damping.iter().copied().fold(0.0_f32, f32::max);
    assert!(
        max_ocean_damp > 0.9,
        "ocean center should have full wave amplitude"
    );
    for (pos, &damp) in ocean.rest_positions.iter().zip(&ocean.edge_damping) {
        let on_border = pos[0] <= 0.1 || pos[0] >= 511.9 || pos[2] <= 0.1 || pos[2] >= 511.9;
        if on_border {
            assert_eq!(damp, 0.0, "boundary vertex at {pos:?} must be pinned");
        }
    }

    // Small indoor basin (64x64): strongly attenuated even at center.
    let (mut sp, mut sn, mut suv0, mut suv1, mut sc, mut st, mut sidx) =
        make_quad(64.0, [0.0, 1.0, 0.0]);
    let mut sbudget = MAX_ADAPTIVE_WATER_VERTICES;
    subdivide_horizontal_water_mesh(
        &mut WaterSubdivGeometry {
            positions: &mut sp,
            normals: &mut sn,
            uv0s: &mut suv0,
            uv1s: &mut suv1,
            colors: &mut sc,
            tangents: &mut st,
            indices: &mut sidx,
        },
        2,
        &mut sbudget,
    );
    let pool = VisualLabWaterWaves::from_geometry(&sp, &sn, &sidx).expect("small pool");
    let max_pool_damp = pool.edge_damping.iter().copied().fold(0.0_f32, f32::max);
    assert!(
        max_pool_damp < 0.05,
        "small indoor basin should be strongly attenuated, got {max_pool_damp}"
    );
}

#[test]
fn water_waves_animate_live_and_restore_bit_for_bit_on_classic_or_water_quality_zero() {
    let (mut p, mut n, mut uv0, mut uv1, mut c, mut t, mut idx) = make_quad(512.0, [0.0, 1.0, 0.0]);
    let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
    subdivide_horizontal_water_mesh(
        &mut WaterSubdivGeometry {
            positions: &mut p,
            normals: &mut n,
            uv0s: &mut uv0,
            uv1s: &mut uv1,
            colors: &mut c,
            tangents: &mut t,
            indices: &mut idx,
        },
        1,
        &mut budget,
    );
    let waves = VisualLabWaterWaves::from_geometry(&p, &n, &idx).expect("waves");
    let rest_pos = waves.rest_positions.clone();
    let rest_nrm = waves.rest_normals.clone();

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, p)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, n);
    mesh.insert_indices(Indices::U32(idx));

    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Mesh>()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<LoadedMapAssets>()
        .init_resource::<VisualLabConfig>()
        .add_systems(Update, update_water_waves_system);

    let mesh_handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
    app.world_mut().spawn((waves, Mesh3d(mesh_handle.clone())));

    // Enable water waves and advance time.
    {
        let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
        cfg.enabled = true;
        cfg.water_waves = true;
    }
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_millis(500));
    app.update();

    let displaced_pos = match app
        .world()
        .resource::<Assets<Mesh>>()
        .get(&mesh_handle)
        .unwrap()
        .attribute(Mesh::ATTRIBUTE_POSITION)
        .unwrap()
    {
        VertexAttributeValues::Float32x3(v) => v.clone(),
        _ => panic!("expected Float32x3"),
    };
    assert_ne!(
        displaced_pos, rest_pos,
        "interior water vertices must displace"
    );
    assert!(
        displaced_pos
            .iter()
            .all(|v| Vec3::from_array(*v).is_finite()),
        "all displaced water positions must be finite"
    );

    // Classic preset restores exact rest positions & normals bit-for-bit.
    app.world_mut()
        .insert_resource(RenderSettings::with_preset(VisualPreset::Classic));
    app.update();
    let mesh_ref = app
        .world()
        .resource::<Assets<Mesh>>()
        .get(&mesh_handle)
        .unwrap();
    let restored_pos = match mesh_ref.attribute(Mesh::ATTRIBUTE_POSITION).unwrap() {
        VertexAttributeValues::Float32x3(v) => v,
        _ => panic!("expected Float32x3"),
    };
    let restored_nrm = match mesh_ref.attribute(Mesh::ATTRIBUTE_NORMAL).unwrap() {
        VertexAttributeValues::Float32x3(v) => v,
        _ => panic!("expected Float32x3"),
    };
    assert_eq!(restored_pos, &rest_pos);
    assert_eq!(restored_nrm, &rest_nrm);

    // Re-enable Enhanced, then verify `r_waterQuality 0` also restores bit-for-bit.
    app.world_mut()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold));
    app.update();
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .overrides
        .water_quality = Some(0);
    app.update();
    let mesh_ref = app
        .world()
        .resource::<Assets<Mesh>>()
        .get(&mesh_handle)
        .unwrap();
    let restored_pos_wq0 = match mesh_ref.attribute(Mesh::ATTRIBUTE_POSITION).unwrap() {
        VertexAttributeValues::Float32x3(v) => v,
        _ => panic!("expected Float32x3"),
    };
    assert_eq!(restored_pos_wq0, &rest_pos);
}

#[test]
fn synthetic_ibsp_water_subdivision_leaves_clipmap_invariant() {
    // Synthetic IBSP with a water brush volume [0..512, 0..512, -128..0].
    let planes = vec![
        BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        },
        BspPlane {
            normal: glam::Vec3::X,
            dist: 512.0,
        },
        BspPlane {
            normal: -glam::Vec3::X,
            dist: 0.0,
        },
        BspPlane {
            normal: glam::Vec3::Y,
            dist: 512.0,
        },
        BspPlane {
            normal: -glam::Vec3::Y,
            dist: 0.0,
        },
        BspPlane {
            normal: glam::Vec3::Z,
            dist: 0.0,
        },
        BspPlane {
            normal: -glam::Vec3::Z,
            dist: 128.0,
        },
    ];
    let brush_sides: Vec<BspBrushSide> = (1..=6)
        .map(|plane_num| BspBrushSide {
            plane_num,
            shader_num: 0,
        })
        .collect();
    let bsp = BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders: vec![BspShader {
            name: "textures/liquids/ocean".to_owned(),
            surface_flags: 0,
            content_flags: (CONTENTS_WATER | CONTENTS_SOLID) as i32,
        }],
        planes,
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-1024, -1024, -1024],
            maxs: [1024, 1024, 1024],
        }],
        leaves: vec![
            BspLeaf {
                cluster: 0,
                area: 0,
                mins: [0, -1024, -1024],
                maxs: [1024, 1024, 1024],
                first_leaf_face: 0,
                num_leaf_faces: 1,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
            BspLeaf {
                cluster: 1,
                area: 0,
                mins: [-1024, -1024, -1024],
                maxs: [0, 1024, 1024],
                first_leaf_face: 0,
                num_leaf_faces: 1,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
        ],
        leaf_faces: vec![0],
        leaf_brushes: vec![0],
        models: vec![BspModel {
            mins: glam::Vec3::splat(-1024.0),
            maxs: glam::Vec3::splat(1024.0),
            first_face: 0,
            num_faces: 1,
            first_brush: 0,
            num_brushes: 1,
        }],
        brushes: vec![BspBrush {
            first_side: 0,
            num_sides: 6,
            shader_num: 0,
        }],
        brush_sides,
        draw_verts: vec![
            BspDrawVert {
                position: glam::Vec3::new(0.0, 0.0, 0.0),
                uv0: glam::Vec2::ZERO,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::Z,
                color: [255; 4],
            },
            BspDrawVert {
                position: glam::Vec3::new(512.0, 0.0, 0.0),
                uv0: glam::Vec2::X,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::Z,
                color: [255; 4],
            },
            BspDrawVert {
                position: glam::Vec3::new(512.0, 512.0, 0.0),
                uv0: glam::Vec2::ONE,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::Z,
                color: [255; 4],
            },
            BspDrawVert {
                position: glam::Vec3::new(0.0, 512.0, 0.0),
                uv0: glam::Vec2::Y,
                uv1: glam::Vec2::ZERO,
                normal: glam::Vec3::Z,
                color: [255; 4],
            },
        ],
        draw_indexes: vec![0, 1, 2, 0, 2, 3],
        fogs: Vec::new(),
        faces: vec![BspFace {
            shader_num: 0,
            fog_num: -1,
            face_type: FaceType::Planar,
            first_vert: 0,
            num_verts: 4,
            first_index: 0,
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
        }],
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    };

    let clip_before = ClipMap::from_bsp(&bsp);
    let trace_before = clip_before.box_trace(
        glam::Vec3::new(256.0, 256.0, 64.0),
        glam::Vec3::new(256.0, 256.0, -64.0),
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        MASK_WATER,
    );

    // Perform visual-only subdivision on extracted Bevy vertices (never mutates `bsp`).
    let mut p: Vec<[f32; 3]> = bsp
        .draw_verts
        .iter()
        .map(|v| crate::render::coords::et_to_bevy_pos(v.position).to_array())
        .collect();
    let mut n: Vec<[f32; 3]> = bsp
        .draw_verts
        .iter()
        .map(|v| crate::render::coords::et_to_bevy_normal(v.normal).to_array())
        .collect();
    let mut uv0 = vec![[0.0; 2]; 4];
    let mut uv1 = vec![[0.0; 2]; 4];
    let mut colors = vec![[1.0; 4]; 4];
    let mut tangents = vec![[0.0; 4]; 4];
    let mut idx = vec![0u32, 1, 2, 0, 2, 3];
    let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
    let added = subdivide_horizontal_water_mesh(
        &mut WaterSubdivGeometry {
            positions: &mut p,
            normals: &mut n,
            uv0s: &mut uv0,
            uv1s: &mut uv1,
            colors: &mut colors,
            tangents: &mut tangents,
            indices: &mut idx,
        },
        2,
        &mut budget,
    );
    assert!(added > 0);

    let clip_after = ClipMap::from_bsp(&bsp);
    let trace_after = clip_after.box_trace(
        glam::Vec3::new(256.0, 256.0, 64.0),
        glam::Vec3::new(256.0, 256.0, -64.0),
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        MASK_WATER,
    );
    assert_eq!(trace_before, trace_after);
    assert_eq!(clip_before.brush_count(), clip_after.brush_count());
}

#[test]
fn fully_pinned_water_returns_none_and_paused_or_culled_water_emits_no_uploads() {
    use bevy::ecs::message::MessageReader;

    #[derive(Resource, Default)]
    struct WaterMeshModifiedCount(usize);

    fn count_mesh_mods(
        mut events: MessageReader<AssetEvent<Mesh>>,
        mut count: ResMut<WaterMeshModifiedCount>,
    ) {
        count.0 += events
            .read()
            .filter(|e| matches!(e, AssetEvent::Modified { .. }))
            .count();
    }

    // Unsubdivided 4-vertex horizontal quad: all vertices lie on boundary edges (100% pinned).
    let (up, un, _, _, _, _, uidx) = make_quad(512.0, [0.0, 1.0, 0.0]);
    assert!(
        VisualLabWaterWaves::from_geometry(&up, &un, &uidx).is_none(),
        "100%-pinned unsubdivided water quad must return None"
    );

    // Tiny 32x32 indoor trough (pool_scale == 0.0 even when subdivided): must return None.
    let (mut tp, mut tn, mut tu0, mut tu1, mut tc, mut tt, mut tidx) =
        make_quad(32.0, [0.0, 1.0, 0.0]);
    let mut tbudget = MAX_ADAPTIVE_WATER_VERTICES;
    subdivide_horizontal_water_mesh(
        &mut WaterSubdivGeometry {
            positions: &mut tp,
            normals: &mut tn,
            uv0s: &mut tu0,
            uv1s: &mut tu1,
            colors: &mut tc,
            tangents: &mut tt,
            indices: &mut tidx,
        },
        2,
        &mut tbudget,
    );
    assert!(
        VisualLabWaterWaves::from_geometry(&tp, &tn, &tidx).is_none(),
        "zero-amplitude tiny indoor trough must return None"
    );

    // Subdivided ocean quad: off-screen or paused frames must not emit AssetEvent::Modified.
    let (mut p, mut n, mut uv0, mut uv1, mut c, mut t, mut idx) = make_quad(512.0, [0.0, 1.0, 0.0]);
    let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
    subdivide_horizontal_water_mesh(
        &mut WaterSubdivGeometry {
            positions: &mut p,
            normals: &mut n,
            uv0s: &mut uv0,
            uv1s: &mut uv1,
            colors: &mut c,
            tangents: &mut t,
            indices: &mut idx,
        },
        1,
        &mut budget,
    );
    let waves = VisualLabWaterWaves::from_geometry(&p, &n, &idx).expect("ocean waves");
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, p)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, n);
    mesh.insert_indices(Indices::U32(idx));

    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Mesh>()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<LoadedMapAssets>()
        .insert_resource(VisualLabConfig {
            enabled: true,
            water_waves: true,
            ..Default::default()
        })
        .init_resource::<WaterMeshModifiedCount>()
        .add_systems(Update, update_water_waves_system)
        .add_systems(Last, count_mesh_mods);

    let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
    let ent = app
        .world_mut()
        .spawn((waves, Mesh3d(handle), ViewVisibility::HIDDEN))
        .id();

    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_millis(500));
    app.update();
    assert_eq!(
        app.world().resource::<WaterMeshModifiedCount>().0,
        0,
        "culled water must not trigger GPU mesh uploads"
    );

    // Make visible: uploads once, then stays silent while paused (dt == 0).
    app.world_mut().entity_mut(ent).remove::<ViewVisibility>();
    app.update();
    assert_eq!(app.world().resource::<WaterMeshModifiedCount>().0, 1);

    app.world_mut().resource_mut::<WaterMeshModifiedCount>().0 = 0;
    for _ in 0..4 {
        app.update();
    }
    assert_eq!(
        app.world().resource::<WaterMeshModifiedCount>().0,
        0,
        "paused water must not re-upload every frame"
    );
}

#[test]
fn smooth_animations_lifts_near_water_throttle_while_preserving_far_and_paused_budgets() {
    use bevy::ecs::message::MessageReader;

    #[derive(Resource, Default)]
    struct SmoothWaterModCount(usize);

    fn count_mods(
        mut events: MessageReader<AssetEvent<Mesh>>,
        mut count: ResMut<SmoothWaterModCount>,
    ) {
        count.0 += events
            .read()
            .filter(|e| matches!(e, AssetEvent::Modified { .. }))
            .count();
    }

    // Update interval helper checks: near field lifts 60 Hz cap when smooth_animations = true,
    // far field always preserves 30 Hz budget.
    let near_d2 = 256.0_f32 * 256.0;
    let far_d2 = 1500.0_f32 * 1500.0;
    assert_eq!(water_wave_update_interval(near_d2, true), 0.0);
    assert!(
        (water_wave_update_interval(near_d2, false) - f64::from(WATER_WAVES_NEAR_UPDATE_INTERVAL))
            .abs()
            < 1e-6
    );
    assert!(
        (water_wave_update_interval(far_d2, true) - f64::from(WATER_WAVES_FAR_UPDATE_INTERVAL))
            .abs()
            < 1e-6
    );

    let (mut p, mut n, mut uv0, mut uv1, mut c, mut t, mut idx) = make_quad(512.0, [0.0, 1.0, 0.0]);
    let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
    subdivide_horizontal_water_mesh(
        &mut WaterSubdivGeometry {
            positions: &mut p,
            normals: &mut n,
            uv0s: &mut uv0,
            uv1s: &mut uv1,
            colors: &mut c,
            tangents: &mut t,
            indices: &mut idx,
        },
        1,
        &mut budget,
    );
    let waves = VisualLabWaterWaves::from_geometry(&p, &n, &idx).expect("waves");
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, p)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, n);
    mesh.insert_indices(Indices::U32(idx));

    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(
            std::time::Duration::ZERO,
        ))
        .init_asset::<Mesh>()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<LoadedMapAssets>()
        .insert_resource(VisualLabConfig {
            enabled: true,
            water_waves: true,
            smooth_animations: false,
            ..Default::default()
        })
        .init_resource::<SmoothWaterModCount>()
        .add_systems(Update, update_water_waves_system)
        .add_systems(Last, count_mods);

    let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
    app.world_mut().spawn((waves, Mesh3d(handle)));

    // Initial upload at t = 0.5 s.
    *app.world_mut()
        .resource_mut::<bevy::time::TimeUpdateStrategy>() =
        bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::from_millis(500));
    app.update();
    assert_eq!(app.world().resource::<SmoothWaterModCount>().0, 1);

    // With `smooth_animations = false`, 3 frames at 240 Hz (~4 ms each = 12 ms < 16.67 ms)
    // stay throttled at 60 Hz (0 extra uploads).
    app.world_mut().resource_mut::<SmoothWaterModCount>().0 = 0;
    *app.world_mut()
        .resource_mut::<bevy::time::TimeUpdateStrategy>() =
        bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::from_millis(4));
    for _ in 0..3 {
        app.update();
    }
    assert_eq!(app.world().resource::<SmoothWaterModCount>().0, 0);

    // Enabling `smooth_animations = true` lifts the 60 Hz near-field throttle so every 240 Hz
    // frame updates smoothly.
    app.world_mut()
        .resource_mut::<VisualLabConfig>()
        .smooth_animations = true;
    for _ in 0..3 {
        app.update();
    }
    assert_eq!(app.world().resource::<SmoothWaterModCount>().0, 3);

    // Paused frames (dt == 0) still emit zero uploads even with `smooth_animations = true`.
    app.world_mut().resource_mut::<SmoothWaterModCount>().0 = 0;
    *app.world_mut()
        .resource_mut::<bevy::time::TimeUpdateStrategy>() =
        bevy::time::TimeUpdateStrategy::ManualDuration(std::time::Duration::ZERO);
    for _ in 0..3 {
        app.update();
    }
    assert_eq!(app.world().resource::<SmoothWaterModCount>().0, 0);

    // Long-uptime `f64` precision check: wave displacement still advances smoothly at 360 Hz
    // after 100,000 seconds without f32 drift.
    let (d0, _) = evaluate_water_wave(128.0, 128.0, 100_000.0, 1.0, Vec3::Y);
    let (d1, _) = evaluate_water_wave(128.0, 128.0, 100_000.0 + (1.0 / 360.0), 1.0, Vec3::Y);
    assert!(d0.is_finite() && d1.is_finite());
    assert!((d1 - d0).length() > 1e-4, "360 Hz step must remain smooth");
}

#[test]
fn water_waves_gpu_shader_composes_and_extracts_damping_attribute() {
    let composed = water_waves_shader_source(Q3_ENHANCED_SHADER_SOURCE)
        .expect("water waves vertex shader must splice Q3 material structs");
    assert!(composed.contains("struct Q3EnhancedUniform {"));
    assert!(composed.contains("fn q3_water_wave_eval("));
    assert!(composed.contains("Q3_EXP_WATER_WAVES"));
    assert!(composed.contains("@location(8) wave_damping: f32"));

    let mut layouts = MeshVertexBufferLayouts::default();
    let plain = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32; 3]; 3]);
    let plain_layout = plain.get_mesh_vertex_buffer_layout(&mut layouts);
    assert!(water_waves_vertex_attribute(&plain_layout).is_none());

    let with_damping = plain.with_inserted_attribute(ATTRIBUTE_WATER_WAVE_DAMPING, vec![0.5; 3]);
    let damp_layout = with_damping.get_mesh_vertex_buffer_layout(&mut layouts);
    let attr = water_waves_vertex_attribute(&damp_layout).expect("damping vertex attribute entry");
    assert_eq!(attr.shader_location, WATER_WAVE_DAMPING_SHADER_LOCATION);
    assert_eq!(attr.format, VertexFormat::Float32);
}

#[test]
fn water_waves_gpu_reference_preserves_edge_damping_bounds_and_cpu_parity() {
    // Pinned shoreline (`damping == 0.0`) has zero displacement and exact rest normal.
    let (pin_disp, pin_nrm) = evaluate_water_wave_gpu_reference(128.0, 256.0, 12.5, 0.0, Vec3::Y);
    assert_eq!(pin_disp, Vec3::ZERO);
    assert_eq!(pin_nrm, Vec3::Y);

    // Open ocean displacement matches CPU Gerstner math closely and stays within padded bounds.
    let (cpu_disp, cpu_nrm) = evaluate_water_wave(128.0, -64.0, 1.25, 1.0, Vec3::Y);
    let (gpu_disp, gpu_nrm) = evaluate_water_wave_gpu_reference(128.0, -64.0, 1.25, 1.0, Vec3::Y);
    assert!(
        (cpu_disp - gpu_disp).length() < 0.02,
        "CPU/GPU displacement parity drifted: cpu={cpu_disp:?}, gpu={gpu_disp:?}"
    );
    assert!(
        cpu_nrm.dot(gpu_nrm) > 0.9999,
        "CPU/GPU normal parity drifted: cpu={cpu_nrm:?}, gpu={gpu_nrm:?}"
    );
    assert!(gpu_disp.abs().max_element() < WATER_WAVES_MAX_OFFSET);

    // Seamless across Bevy's 3600-second `globals.time` clock wrap.
    let (d_start, n_start) = evaluate_water_wave_gpu_reference(64.0, 96.0, 0.0, 0.8, Vec3::Y);
    let (d_wrap, n_wrap) = evaluate_water_wave_gpu_reference(64.0, 96.0, 3600.0, 0.8, Vec3::Y);
    assert!((d_start - d_wrap).length() < 1e-4);
    assert!(n_start.dot(n_wrap) > 0.99999);
}

#[test]
fn gpu_damping_attribute_skips_cpu_mesh_uploads_in_update_system() {
    use bevy::ecs::message::MessageReader;

    #[derive(Resource, Default)]
    struct GpuWaterMeshModCount(usize);

    fn count_mods(
        mut events: MessageReader<AssetEvent<Mesh>>,
        mut count: ResMut<GpuWaterMeshModCount>,
    ) {
        count.0 += events
            .read()
            .filter(|e| matches!(e, AssetEvent::Modified { .. }))
            .count();
    }

    let mut p = vec![
        [0.0_f32, 0.0, 0.0],
        [512.0, 0.0, 0.0],
        [512.0, 0.0, 512.0],
        [0.0, 0.0, 512.0],
    ];
    let mut n = vec![[0.0_f32, 1.0, 0.0]; 4];
    let mut uv0 = vec![[0.0_f32, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
    let mut uv1 = uv0.clone();
    let mut c = vec![[1.0_f32; 4]; 4];
    let mut t = vec![[0.0_f32; 4]; 4];
    let mut idx = vec![0u32, 2, 1, 0, 3, 2];
    let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
    subdivide_horizontal_water_mesh(
        &mut WaterSubdivGeometry {
            positions: &mut p,
            normals: &mut n,
            uv0s: &mut uv0,
            uv1s: &mut uv1,
            colors: &mut c,
            tangents: &mut t,
            indices: &mut idx,
        },
        1,
        &mut budget,
    );
    let waves = VisualLabWaterWaves::from_geometry(&p, &n, &idx).expect("ocean waves");
    let rest_pos = waves.rest_positions.clone();
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, p)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, n);
    mesh.insert_indices(Indices::U32(idx));
    assert!(waves.insert_gpu_damping_attribute(&mut mesh));

    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Mesh>()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<LoadedMapAssets>()
        .insert_resource(VisualLabConfig {
            enabled: true,
            water_waves: true,
            smooth_animations: true,
            ..Default::default()
        })
        .init_resource::<GpuWaterMeshModCount>()
        .add_systems(Update, update_water_waves_system)
        .add_systems(Last, count_mods);

    let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
    app.world_mut().spawn((waves, Mesh3d(handle.clone())));

    for _ in 0..4 {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_millis(100));
        app.update();
    }
    assert_eq!(
        app.world().resource::<GpuWaterMeshModCount>().0,
        0,
        "GPU-attributed water mesh must never trigger CPU Mesh re-uploads"
    );
    let VertexAttributeValues::Float32x3(cur_pos) = app
        .world()
        .resource::<Assets<Mesh>>()
        .get(&handle)
        .unwrap()
        .attribute(Mesh::ATTRIBUTE_POSITION)
        .unwrap()
    else {
        panic!("expected Float32x3");
    };
    assert_eq!(cur_pos, &rest_pos);
}
