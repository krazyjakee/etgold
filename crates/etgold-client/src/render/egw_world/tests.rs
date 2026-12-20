use std::collections::HashSet;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::Indices;
use etgold_bsp::{
    EgwHeightfieldCutoutMask, EgwHeightfieldTile, EgwHeightfieldTileData, EgwInstance, EgwLodEntry,
    EgwManifest, EgwMaterialRef, EgwSkybox3d, EgwSunLight,
};
use etgold_net::systeminfo::ServerViewLimits;

use super::streaming::EgwServerViewLimitsCache;
use super::terrain_mesh::{brush_mesh, empty_placeholder_mesh};
use super::*;
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::lighting::MapSunLight;
use crate::render::presets::{RenderSettings, VisualPreset};

fn triangles(mesh: &Mesh) -> Vec<[Vec3; 3]> {
    let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
        mesh.attribute(Mesh::ATTRIBUTE_POSITION)
    else {
        panic!("positions");
    };
    match mesh.indices() {
        Some(Indices::U32(idx)) => idx
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| [t[0], t[1], t[2]].map(|i| Vec3::from_array(pos[i as usize])))
            .collect(),
        Some(Indices::U16(idx)) => idx
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| [t[0], t[1], t[2]].map(|i| Vec3::from_array(pos[usize::from(i)])))
            .collect(),
        None => panic!("mesh indices"),
    }
}

#[test]
fn terrain_tiles_face_up_so_the_ground_is_not_back_face_culled() {
    let tile = EgwHeightfieldTile {
        origin_xy: [0.0, 0.0],
        tile_size: 1024.0,
        resolution: 9,
        min_z: 0.0,
        max_z: 256.0,
        height_path: "maps/test/tile_0.ehf".to_owned(),
        splat_path: None,
        surface_flags: 0,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: 9,
        height: 9,
        min_z: 0.0,
        max_z: 256.0,
        samples: vec![u16::MAX / 2; 81],
    };
    let mesh = build_terrain_tile_mesh(&tile, &data, 0, 0.0);
    let tris = triangles(&mesh);
    assert_eq!(tris.len(), 8 * 8 * 2);
    for [a, b, c] in tris {
        // Counter-clockwise front faces point up (+Y in Bevy).
        assert!((b - a).cross(c - a).y > 0.0);
    }
}

#[test]
fn cover_brush_hulls_are_closed_with_outward_faces() {
    let mins = [-64.0, -32.0, 0.0];
    let maxs = [64.0, 32.0, 48.0];
    let brush = etgold_bsp::EgwCollisionBrush {
        mins,
        maxs,
        contents: 1,
        planes: Vec::new(),
    };
    let mesh = brush_mesh(&brush).expect("box hull");
    let tris = triangles(&mesh);
    assert_eq!(tris.len(), 12);
    let center = et_to_bevy_pos(Vec3::new(0.0, 0.0, 24.0));
    for [a, b, c] in tris {
        let normal = (b - a).cross(c - a);
        let face_center = (a + b + c) / 3.0;
        assert!(normal.dot(face_center - center) > 0.0, "face points inward");
    }

    // Brushes far from the world origin (e.g. Iron Valley bastions / blast walls) must keep
    // every face (#83): closed, outward, and spanning their whole bounds.
    let assert_closed_hull = |brush: &etgold_bsp::EgwCollisionBrush, faces: usize| {
        let mesh = brush_mesh(brush).expect("off-origin hull");
        let tris = triangles(&mesh);
        let lo = Vec3::from_array(brush.mins);
        let hi = Vec3::from_array(brush.maxs);
        let center = et_to_bevy_pos((lo + hi) * 0.5);
        let mut area_sum = Vec3::ZERO;
        let mut total_area = 0.0;
        let mut face_normals: Vec<Vec3> = Vec::new();
        for [a, b, c] in &tris {
            let normal = (*b - *a).cross(*c - *a);
            let face_center = (*a + *b + *c) / 3.0;
            assert!(normal.dot(face_center - center) > 0.0, "face points inward");
            area_sum += normal;
            total_area += normal.length();
            let unit = normal.normalize();
            if !face_normals.iter().any(|n| n.dot(unit) > 0.999) {
                face_normals.push(unit);
            }
        }
        assert_eq!(
            face_normals.len(),
            faces,
            "every brush plane keeps its face"
        );
        assert!(area_sum.length() < total_area * 1e-4, "hull is not closed");
        let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions");
        };
        let (mut mesh_lo, mut mesh_hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for p in pos {
            let et = bevy_to_et_pos(Vec3::from_array(*p));
            mesh_lo = mesh_lo.min(et);
            mesh_hi = mesh_hi.max(et);
        }
        assert!(
            (mesh_lo - lo).abs().max_element() < 0.5,
            "{mesh_lo} vs {lo}"
        );
        assert!(
            (mesh_hi - hi).abs().max_element() < 0.5,
            "{mesh_hi} vs {hi}"
        );
    };
    for (x, y) in [(1400.0, 2600.0), (-5050.0, -1650.0), (9600.0, 2800.0)] {
        assert_closed_hull(
            &etgold_bsp::EgwCollisionBrush {
                mins: [x - 96.0, y - 24.0, 0.0],
                maxs: [x + 96.0, y + 24.0, 160.0],
                contents: 1,
                planes: Vec::new(),
            },
            6,
        );
    }
    // Explicit planes (with a 45-degree chamfer along the top +X edge) far off-origin.
    let (x0, y0) = (-9600.0_f32, 2800.0_f32);
    let lo = Vec3::new(x0 - 128.0, y0 - 64.0, 0.0);
    let hi = Vec3::new(x0 + 128.0, y0 + 64.0, 96.0);
    let chamfer_n = Vec3::new(1.0, 0.0, 1.0).normalize();
    let chamfer_p = Vec3::new(hi.x, y0, hi.z - 32.0);
    let plane = |n: Vec3, d: f32| etgold_bsp::EgwBrushPlane {
        normal: n.to_array(),
        dist: d,
        surface_flags: 0,
    };
    let chamfered = etgold_bsp::EgwCollisionBrush {
        mins: lo.to_array(),
        maxs: hi.to_array(),
        contents: 1,
        planes: vec![
            plane(Vec3::X, hi.x),
            plane(Vec3::NEG_X, -lo.x),
            plane(Vec3::Y, hi.y),
            plane(Vec3::NEG_Y, -lo.y),
            plane(Vec3::Z, hi.z),
            plane(Vec3::NEG_Z, -lo.z),
            plane(chamfer_n, chamfer_n.dot(chamfer_p)),
        ],
    };
    assert_closed_hull(&chamfered, 7);

    // A yaw-rotated cover wall with the world compiler's axial bevel planes (they only touch
    // the hull along its vertical corner edges): bevels add no stray faces.
    let yaw = 11.8_f32.to_radians();
    let (fwd, side) = (
        Vec3::new(yaw.cos(), -yaw.sin(), 0.0),
        Vec3::new(yaw.sin(), yaw.cos(), 0.0),
    );
    let (half_len, half_thick, z0, z1) = (700.0, 200.0, 65.0, 105.0);
    let c = Vec3::new(4800.0, -9000.0, 0.0);
    let corners: Vec<Vec3> = [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)]
        .iter()
        .map(|&(a, b)| c + fwd * (half_len * a) + side * (half_thick * b))
        .collect();
    let (mut blo, mut bhi) = (
        Vec3::new(f32::MAX, f32::MAX, z0),
        Vec3::new(f32::MIN, f32::MIN, z1),
    );
    for p in &corners {
        blo = blo.min(p.with_z(z0));
        bhi = bhi.max(p.with_z(z1));
    }
    let mut wall_planes = vec![
        plane(fwd, fwd.dot(c) + half_len),
        plane(-fwd, -fwd.dot(c) + half_len),
        plane(side, side.dot(c) + half_thick),
        plane(-side, -side.dot(c) + half_thick),
        plane(Vec3::Z, z1),
        plane(Vec3::NEG_Z, -z0),
    ];
    wall_planes.extend([
        plane(Vec3::X, bhi.x),
        plane(Vec3::NEG_X, -blo.x),
        plane(Vec3::Y, bhi.y),
        plane(Vec3::NEG_Y, -blo.y),
    ]);
    let wall = etgold_bsp::EgwCollisionBrush {
        mins: blo.to_array(),
        maxs: bhi.to_array(),
        contents: 1,
        planes: wall_planes,
    };
    assert_closed_hull(&wall, 6);
    // Duplicate coplanar planes draw once.
    let mut doubled = chamfered.clone();
    doubled.planes.push(plane(Vec3::Z, hi.z));
    assert_closed_hull(&doubled, 7);
    assert_eq!(
        triangles(&brush_mesh(&doubled).expect("hull")).len(),
        triangles(&brush_mesh(&chamfered).expect("hull")).len()
    );
}

#[test]
fn nodraw_brush_faces_are_not_drawn() {
    let nodraw = etgold_physics::SURF_NODRAW;
    let lo = Vec3::new(9000.0, 9000.0, 0.0);
    let hi = Vec3::new(9064.0, 9064.0, 64.0);
    let axial = |flags: [u32; 6]| etgold_bsp::EgwCollisionBrush {
        mins: lo.to_array(),
        maxs: hi.to_array(),
        contents: etgold_physics::CONTENTS_SOLID,
        planes: [
            (Vec3::X, hi.x),
            (Vec3::NEG_X, -lo.x),
            (Vec3::Y, hi.y),
            (Vec3::NEG_Y, -lo.y),
            (Vec3::Z, hi.z),
            (Vec3::NEG_Z, -lo.z),
        ]
        .iter()
        .zip(flags)
        .map(|(&(n, dist), surface_flags)| etgold_bsp::EgwBrushPlane {
            normal: n.to_array(),
            dist,
            surface_flags,
        })
        .collect(),
    };
    // Prop `col_*` collision: every face SURF_NODRAW -> nothing to draw.
    assert!(brush_mesh(&axial([nodraw; 6])).is_none());
    // Mixed: the NODRAW top still clips the sides but is not drawn.
    let mesh = brush_mesh(&axial([0, 0, 0, 0, nodraw, 0])).expect("sides");
    let tris = triangles(&mesh);
    assert_eq!(tris.len(), 10);
    for [a, b, c] in tris {
        let normal = (b - a).cross(c - a).normalize();
        assert!(normal.y < 0.99, "no top face");
        for p in [a, b, c] {
            assert!(
                bevy_to_et_pos(p).z <= hi.z + 0.01,
                "sides end at the NODRAW top"
            );
        }
    }
}

#[test]
fn cdlod_level_scales_monotonically_and_builds_skirted_yup_mesh() {
    let budget = EgwRenderBudget::default();
    assert_eq!(select_cdlod_level(500.0, &budget), 0);
    assert_eq!(select_cdlod_level(4096.0, &budget), 1);
    assert_eq!(select_cdlod_level(9000.0, &budget), 2);
    assert_eq!(select_cdlod_level(100_000.0, &budget), MAX_CDLOD_LEVEL);

    let tile = EgwHeightfieldTile {
        origin_xy: [0.0, 0.0],
        tile_size: 1024.0,
        resolution: 9,
        min_z: 0.0,
        max_z: 256.0,
        height_path: "maps/test/tile_0.ehf".to_owned(),
        splat_path: None,
        surface_flags: 0,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: 9,
        height: 9,
        min_z: 0.0,
        max_z: 256.0,
        samples: vec![u16::MAX / 2; 81],
    };
    let mesh_lod0 = build_terrain_tile_mesh(&tile, &data, 0, DEFAULT_TERRAIN_SKIRT_DEPTH);
    let mesh_lod1 = build_terrain_tile_mesh(&tile, &data, 1, DEFAULT_TERRAIN_SKIRT_DEPTH);
    assert!(mesh_lod0.count_vertices() > mesh_lod1.count_vertices());
    // Verify Z-up height ~128 mapped cleanly to Bevy +Y ~128.
    let pos_attr = mesh_lod0
        .attribute(Mesh::ATTRIBUTE_POSITION)
        .expect("positions");
    let bevy::mesh::VertexAttributeValues::Float32x3(verts) = pos_attr else {
        panic!("expected Float32x3 positions");
    };
    assert!((verts[0][1] - 128.0).abs() < 1.0);
}

#[test]
fn instance_lod_hlod_portal_culling_and_fairness_occluder_rule() {
    let budget = EgwRenderBudget {
        cosmetic_cull_distance: 8000.0,
        min_occluder_distance: 16_000.0,
        hlod_switch_distance: 4000.0,
        impostor_switch_distance: 6000.0,
        ..Default::default()
    };

    let instances = vec![
        // Cosmetic prop far away (10,000 units) -> culled on Low budget.
        EgwInstance {
            model_path: "models/crate.glb".to_owned(),
            origin: [10_000.0, 0.0, 0.0],
            angles_deg: [0.0; 3],
            scale: 1.0,
            hlod_cluster: None,
            gameplay_occluder: false,
            portal_area: -1,
            lod_models: Vec::new(),
        },
        // Gameplay occluder at 10,000 units -> MUST still render due to fairness rule!
        EgwInstance {
            model_path: "models/hedge_wall.glb".to_owned(),
            origin: [10_000.0, 0.0, 0.0],
            angles_deg: [0.0; 3],
            scale: 1.0,
            hlod_cluster: None,
            gameplay_occluder: true,
            portal_area: -1,
            lod_models: Vec::new(),
        },
        // Building at 5,000 units with HLOD cluster 7 -> promotes to HLOD cluster 7.
        EgwInstance {
            model_path: "models/house.glb".to_owned(),
            origin: [5_000.0, 0.0, 0.0],
            angles_deg: [0.0; 3],
            scale: 1.0,
            hlod_cluster: Some(7),
            gameplay_occluder: true,
            portal_area: 1,
            lod_models: vec![EgwLodEntry {
                max_distance: 2000.0,
                model_path: "models/house_lod1.glb".to_owned(),
            }],
        },
        // Indoor prop in invisible portal area 2 -> culled by CPU portal fallback.
        EgwInstance {
            model_path: "models/table.glb".to_owned(),
            origin: [200.0, 0.0, 0.0],
            angles_deg: [0.0; 3],
            scale: 1.0,
            hlod_cluster: None,
            gameplay_occluder: false,
            portal_area: 2,
            lod_models: Vec::new(),
        },
    ];

    let visible_areas = HashSet::from([1]);
    let batches =
        cull_and_batch_instances(&instances, Vec3::ZERO, None, Some(&visible_areas), &budget);
    assert_eq!(batches.culled_count, 2);
    assert!(batches.mesh_batches.contains_key("models/hedge_wall.glb"));
    assert!(batches.hlod_clusters.contains(&7));
}

fn test_manifest(tiles: Vec<EgwHeightfieldTile>, instances: Vec<EgwInstance>) -> EgwManifest {
    EgwManifest {
        version: etgold_bsp::EGW_FORMAT_VERSION,
        scenario: None,
        name: "test_world".to_owned(),
        world_mins: [-32_768.0, -32_768.0, -512.0],
        world_maxs: [32_768.0, 32_768.0, 4_096.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: String::new(),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: etgold_bsp::EgwSunLight::default(),
        probe_volume: None,
        command_map: None,
        tiles,
        instances,
        collision_brushes: Vec::new(),
        inline_models: Vec::new(),
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: Vec::new(),
        grass_layers: Vec::new(),
    }
}

#[test]
fn egw_render_budget_tiers_and_server_view_limits_fairness() {
    let low = EgwRenderBudget::for_tier(HardwareTier::Low);
    let high = EgwRenderBudget::for_tier(HardwareTier::High);
    assert_eq!(low.min_occluder_distance, high.min_occluder_distance);
    assert!(low.max_resident_tiles < high.max_resident_tiles);
    assert!(low.min_cdlod_level > high.min_cdlod_level);
    assert!(low.impostor_switch_distance < high.impostor_switch_distance);

    // Server view floor raises occluder visibility on every tier; sv_fogDist caps cosmetic
    // draw distance.
    let limits = ServerViewLimits {
        min_view_dist: Some(20_000.0),
        fog_dist: Some(12_000.0),
    };
    let low_enforced = low.with_server_view_limits(limits);
    let high_enforced = high.with_server_view_limits(limits);
    assert_eq!(low_enforced.min_occluder_distance, 20_000.0);
    assert_eq!(high_enforced.min_occluder_distance, 20_000.0);
    assert!(low_enforced.cosmetic_cull_distance <= 12_000.0);
    assert!(high_enforced.cosmetic_cull_distance <= 12_000.0);
}

#[test]
fn runtime_tile_streaming_rebuilds_cdlod_and_evicts_beyond_budget() {
    let make_tile = |ox: f32, idx: usize| {
        let tile = EgwHeightfieldTile {
            origin_xy: [ox, 0.0],
            tile_size: 1024.0,
            resolution: 9,
            min_z: 0.0,
            max_z: 256.0,
            height_path: format!("maps/test/tile_{idx}.ehf"),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
            layer_surface_flags: Vec::new(),
        };
        let data = Arc::new(EgwHeightfieldTileData {
            width: 9,
            height: 9,
            min_z: 0.0,
            max_z: 256.0,
            samples: vec![u16::MAX / 2; 81],
        });
        (tile, data)
    };

    let tiles_with_data = vec![
        make_tile(0.0, 0),
        make_tile(5120.0, 1),
        make_tile(12_288.0, 2),
    ];
    let manifest = test_manifest(
        tiles_with_data.iter().map(|(t, _)| t.clone()).collect(),
        Vec::new(),
    );
    let tree = terrain_quadtree::TerrainTileQuadtree::build(
        0,
        &tiles_with_data[0].0,
        &tiles_with_data[0].1,
        1,
    );
    let egw_assets = std::sync::Arc::new(EgwWorldAssets {
        manifest: manifest.clone(),
        tiles: tiles_with_data,
    });

    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .insert_resource(crate::render::LoadedMapAssets {
            egw: Some(egw_assets),
            ..Default::default()
        })
        .insert_resource(EgwWorldRenderState {
            manifest: Some(manifest),
            budget: EgwRenderBudget {
                max_resident_tiles: 2,
                min_cdlod_level: 0,
                cdlod_base_distance: 2048.0,
                ..Default::default()
            },
            ..Default::default()
        })
        .add_systems(Update, update_egw_world_streaming_system);

    let cam = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::new(
                512.0, 512.0, 128.0,
            )))),
        ))
        .id();

    let mut tile_entities = Vec::new();
    for idx in 0..3 {
        let placeholder = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(empty_placeholder_mesh());
        let ent = app
            .world_mut()
            .spawn((
                Mesh3d(placeholder),
                Visibility::Inherited,
                EgwTerrainTileEntity {
                    tile_index: idx,
                    current_lod: u32::MAX,
                },
            ))
            .id();
        tile_entities.push(ent);
    }

    // Track a one-level GPU patch tree alongside the CPU tiles to exercise split and eviction.
    let mut patches = Vec::new();
    for node in &tree.nodes {
        let entity = app
            .world_mut()
            .spawn((
                terrain_quadtree::EgwTerrainPatchEntity {
                    tile_index: 0,
                    node_index: node.node_index,
                },
                Visibility::Hidden,
            ))
            .id();
        patches.push((entity, false));
    }
    let root = patches[0].0;
    let leaf = patches[1].0;
    app.world_mut()
        .resource_mut::<EgwWorldRenderState>()
        .terrain_quadtrees
        .push(SpawnedTerrainTile { tree, patches });

    // Camera near tile 0: tile 0 at LOD 0, tile 1 at coarser LOD 1, tile 2 evicted & hidden.
    app.update();
    drain_streaming_rebuilds(&mut app);
    assert_eq!(
        app.world().get::<Visibility>(root),
        Some(&Visibility::Hidden)
    );
    assert_eq!(
        app.world().get::<Visibility>(leaf),
        Some(&Visibility::Inherited)
    );
    let t0 = app
        .world()
        .get::<EgwTerrainTileEntity>(tile_entities[0])
        .unwrap();
    let t1 = app
        .world()
        .get::<EgwTerrainTileEntity>(tile_entities[1])
        .unwrap();
    let t2 = app
        .world()
        .get::<EgwTerrainTileEntity>(tile_entities[2])
        .unwrap();
    assert_eq!(t0.current_lod, 0);
    assert!(t1.current_lod >= 1 && t1.current_lod <= MAX_CDLOD_LEVEL);
    assert_eq!(t2.current_lod, u32::MAX);
    assert_eq!(
        *app.world().get::<Visibility>(tile_entities[0]).unwrap(),
        Visibility::Inherited
    );
    assert_eq!(
        *app.world().get::<Visibility>(tile_entities[2]).unwrap(),
        Visibility::Hidden
    );

    // Move camera over tile 2: tile 2 streams back at LOD 0, tile 0 evicts & hides.
    *app.world_mut().get_mut::<GlobalTransform>(cam).unwrap() = GlobalTransform::from(
        Transform::from_translation(et_to_bevy_pos(Vec3::new(12_800.0, 512.0, 128.0))),
    );
    app.update();
    drain_streaming_rebuilds(&mut app);
    assert_eq!(
        app.world().get::<Visibility>(leaf),
        Some(&Visibility::Hidden)
    );
    assert_eq!(
        app.world()
            .get::<EgwTerrainTileEntity>(tile_entities[2])
            .unwrap()
            .current_lod,
        0
    );
    assert_eq!(
        *app.world().get::<Visibility>(tile_entities[2]).unwrap(),
        Visibility::Inherited
    );
    assert_eq!(
        app.world()
            .get::<EgwTerrainTileEntity>(tile_entities[0])
            .unwrap()
            .current_lod,
        u32::MAX
    );
    assert_eq!(
        *app.world().get::<Visibility>(tile_entities[0]).unwrap(),
        Visibility::Hidden
    );
}

#[test]
fn runtime_instance_lod_hlod_impostor_and_frustum_culling_system() {
    let instances = vec![
        // 0: Near prop with LOD1 at <= 1500 -> switches to LOD1 mesh child.
        EgwInstance {
            model_path: "models/crate.glb".to_owned(),
            origin: [1000.0, 0.0, 0.0],
            angles_deg: [0.0; 3],
            scale: 1.0,
            hlod_cluster: None,
            gameplay_occluder: false,
            portal_area: -1,
            lod_models: vec![EgwLodEntry {
                max_distance: 1500.0,
                model_path: "models/crate_lod1.glb".to_owned(),
            }],
        },
        // 1: Distant building in HLOD cluster 4 -> hides instance, shows HLOD cluster 4 proxy.
        EgwInstance {
            model_path: "models/barn.glb".to_owned(),
            origin: [5000.0, 0.0, 0.0],
            angles_deg: [0.0; 3],
            scale: 1.0,
            hlod_cluster: Some(4),
            gameplay_occluder: true,
            portal_area: -1,
            lod_models: Vec::new(),
        },
        // 2: Far cosmetic tree beyond impostor_switch_distance -> swaps to impostor billboard.
        EgwInstance {
            model_path: "models/pine.glb".to_owned(),
            origin: [7000.0, 0.0, 0.0],
            angles_deg: [0.0; 3],
            scale: 1.0,
            hlod_cluster: None,
            gameplay_occluder: false,
            portal_area: -1,
            lod_models: Vec::new(),
        },
        // 3: Far gameplay occluder beyond cosmetic_cull_distance -> MUST remain visible!
        EgwInstance {
            model_path: "models/hedge.glb".to_owned(),
            origin: [11_000.0, 0.0, 0.0],
            angles_deg: [0.0; 3],
            scale: 1.0,
            hlod_cluster: None,
            gameplay_occluder: true,
            portal_area: -1,
            lod_models: Vec::new(),
        },
    ];

    let manifest = test_manifest(Vec::new(), instances);
    let mut app = App::new();
    app.insert_resource(EgwWorldRenderState {
        manifest: Some(manifest),
        budget: EgwRenderBudget {
            hlod_switch_distance: 4000.0,
            impostor_switch_distance: 6000.0,
            cosmetic_cull_distance: 9000.0,
            min_occluder_distance: 16_000.0,
            ..Default::default()
        },
        ..Default::default()
    })
    .add_systems(Update, update_egw_world_instance_lod_system);

    app.world_mut().spawn((
        Camera3d::default(),
        GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::ZERO))),
    ));

    let hlod_proxy = app
        .world_mut()
        .spawn((Visibility::Hidden, EgwHlodClusterEntity { cluster_id: 4 }))
        .id();

    let crate_lod0 = app
        .world_mut()
        .spawn((Visibility::Inherited, EgwLodMeshPart))
        .id();
    let crate_lod1 = app
        .world_mut()
        .spawn((Visibility::Hidden, EgwLodMeshPart))
        .id();
    let crate_imp = app
        .world_mut()
        .spawn((Visibility::Hidden, Transform::IDENTITY, EgwImpostorQuad))
        .id();
    let crate_root = app
        .world_mut()
        .spawn((
            Visibility::Inherited,
            GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::new(
                1000.0, 0.0, 0.0,
            )))),
            EgwInstanceEntity::new(0, vec![crate_lod0, crate_lod1], Some(crate_imp)),
        ))
        .id();

    let barn_root = app
        .world_mut()
        .spawn((
            Visibility::Inherited,
            GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::new(
                5000.0, 0.0, 0.0,
            )))),
            EgwInstanceEntity::new(1, Vec::new(), None),
        ))
        .id();

    let pine_lod0 = app
        .world_mut()
        .spawn((Visibility::Inherited, EgwLodMeshPart))
        .id();
    let pine_imp = app
        .world_mut()
        .spawn((Visibility::Hidden, Transform::IDENTITY, EgwImpostorQuad))
        .id();
    let pine_root = app
        .world_mut()
        .spawn((
            Visibility::Inherited,
            GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::new(
                7000.0, 0.0, 0.0,
            )))),
            EgwInstanceEntity::new(2, vec![pine_lod0], Some(pine_imp)),
        ))
        .id();

    let hedge_lod0 = app
        .world_mut()
        .spawn((Visibility::Hidden, EgwLodMeshPart))
        .id();
    let hedge_root = app
        .world_mut()
        .spawn((
            Visibility::Hidden,
            GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::new(
                11_000.0, 0.0, 0.0,
            )))),
            EgwInstanceEntity::new(3, vec![hedge_lod0], None),
        ))
        .id();

    app.update();

    // 0: LOD1 child active, LOD0 + impostor hidden.
    assert_eq!(
        *app.world().get::<Visibility>(crate_root).unwrap(),
        Visibility::Inherited
    );
    assert_eq!(
        *app.world().get::<Visibility>(crate_lod0).unwrap(),
        Visibility::Hidden
    );
    assert_eq!(
        *app.world().get::<Visibility>(crate_lod1).unwrap(),
        Visibility::Inherited
    );
    assert_eq!(
        *app.world().get::<Visibility>(crate_imp).unwrap(),
        Visibility::Hidden
    );

    // 1: Barn promoted to HLOD cluster 4 -> barn hidden, HLOD proxy visible.
    assert_eq!(
        *app.world().get::<Visibility>(barn_root).unwrap(),
        Visibility::Hidden
    );
    assert_eq!(
        *app.world().get::<Visibility>(hlod_proxy).unwrap(),
        Visibility::Inherited
    );

    // 2: Pine swapped to impostor quad -> LOD0 hidden, impostor visible & camera-oriented.
    assert_eq!(
        *app.world().get::<Visibility>(pine_root).unwrap(),
        Visibility::Inherited
    );
    assert_eq!(
        *app.world().get::<Visibility>(pine_lod0).unwrap(),
        Visibility::Hidden
    );
    assert_eq!(
        *app.world().get::<Visibility>(pine_imp).unwrap(),
        Visibility::Inherited
    );
    assert_ne!(
        app.world().get::<Transform>(pine_imp).unwrap().rotation,
        Quat::IDENTITY
    );

    // 3: Gameplay occluder at 11,000 units remains visible despite cosmetic_cull_distance
    // of 9,000.
    assert_eq!(
        *app.world().get::<Visibility>(hedge_root).unwrap(),
        Visibility::Inherited
    );
    assert_eq!(
        *app.world().get::<Visibility>(hedge_lod0).unwrap(),
        Visibility::Inherited
    );
}

fn write_png_file(path: &std::path::Path, rgba: &image::RgbaImage) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    let mut cursor = std::io::Cursor::new(Vec::new());
    rgba.write_to(&mut cursor, image::ImageFormat::Png)
        .expect("encode png");
    std::fs::write(path, cursor.into_inner()).expect("write png");
}

fn build_synthetic_prefab_bsp_bytes() -> Vec<u8> {
    use etgold_bsp::{BSP_MAGIC, BSP_VERSION, LUMP_COUNT, LumpKind};

    let mut lumps: [Vec<u8>; LUMP_COUNT] = std::array::from_fn(|_| Vec::new());

    // Shaders (72 bytes): 1 solid shader.
    let mut sh = vec![0u8; 72];
    let name = b"textures/prefab/wall";
    sh[..name.len()].copy_from_slice(name);
    sh[68..72].copy_from_slice(&(etgold_physics::CONTENTS_SOLID as i32).to_le_bytes());
    lumps[LumpKind::Shaders as usize] = sh;

    // Models (40 bytes): 1 world model covering [-32,-32,0]..[32,32,64], 1 face, 0 brushes.
    let mut mdl = Vec::with_capacity(40);
    for v in [-32.0f32, -32.0, 0.0, 32.0, 32.0, 64.0] {
        mdl.extend_from_slice(&v.to_le_bytes());
    }
    for i in [0i32, 1, 0, 0] {
        mdl.extend_from_slice(&i.to_le_bytes());
    }
    lumps[LumpKind::Models as usize] = mdl;

    // DrawVerts (4 verts * 44 bytes): quad at z = 64 facing +Z.
    let mut verts = Vec::with_capacity(4 * 44);
    let pts = [
        ([-32.0f32, -32.0, 64.0], [0.0f32, 0.0]),
        ([32.0, -32.0, 64.0], [1.0, 0.0]),
        ([32.0, 32.0, 64.0], [1.0, 1.0]),
        ([-32.0, 32.0, 64.0], [0.0, 1.0]),
    ];
    for (p, uv) in pts {
        for f in p {
            verts.extend_from_slice(&f.to_le_bytes());
        }
        for f in uv {
            verts.extend_from_slice(&f.to_le_bytes());
        }
        for f in [0.0f32, 0.0] {
            verts.extend_from_slice(&f.to_le_bytes());
        }
        for f in [0.0f32, 0.0, 1.0] {
            verts.extend_from_slice(&f.to_le_bytes());
        }
        verts.extend_from_slice(&[255u8, 255, 255, 255]);
    }
    lumps[LumpKind::DrawVerts as usize] = verts;

    // DrawIndexes (6 * 4 bytes): 2 triangles.
    let mut idx = Vec::with_capacity(24);
    for i in [0i32, 1, 2, 0, 2, 3] {
        idx.extend_from_slice(&i.to_le_bytes());
    }
    lumps[LumpKind::DrawIndexes as usize] = idx;

    // Faces (104 bytes): Planar face (face_type = 1) using verts 0..4 and idx 0..6.
    let mut face = vec![0u8; 104];
    face[0..4].copy_from_slice(&0i32.to_le_bytes()); // shader_num
    face[4..8].copy_from_slice(&(-1i32).to_le_bytes()); // fog_num
    face[8..12].copy_from_slice(&1i32.to_le_bytes()); // FaceType::Planar
    face[12..16].copy_from_slice(&0i32.to_le_bytes()); // first_vert
    face[16..20].copy_from_slice(&4i32.to_le_bytes()); // num_verts
    face[20..24].copy_from_slice(&0i32.to_le_bytes()); // first_index
    face[24..28].copy_from_slice(&6i32.to_le_bytes()); // num_indexes
    face[28..32].copy_from_slice(&(-1i32).to_le_bytes()); // lightmap_num
    lumps[LumpKind::Faces as usize] = face;

    let mut out = Vec::new();
    out.extend_from_slice(&BSP_MAGIC);
    out.extend_from_slice(&BSP_VERSION.to_le_bytes());
    let dir_start = out.len();
    out.resize(dir_start + LUMP_COUNT * 8, 0);
    for kind in LumpKind::ALL {
        let payload = &lumps[kind as usize];
        let offset = out.len() as i32;
        let length = payload.len() as i32;
        let entry = dir_start + (kind as usize) * 8;
        out[entry..entry + 4].copy_from_slice(&offset.to_le_bytes());
        out[entry + 4..entry + 8].copy_from_slice(&length.to_le_bytes());
        out.extend_from_slice(payload);
    }
    out
}

fn temp_vfs_dir(tag: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!(
        "etgold_egw_render_{tag}_{}_{}",
        std::process::id(),
        nanos
    ))
}

#[test]
fn spawn_egw_world_applies_manifest_sun_light_and_tier_budget() {
    let mut manifest = test_manifest(Vec::new(), Vec::new());
    manifest.sun = EgwSunLight {
        direction: [0.0, 0.0, -1.0],
        color: [0.8, 0.6, 0.4],
        intensity: 2.5,
        ambient: [0.1, 0.2, 0.3],
    };
    let egw_assets = std::sync::Arc::new(EgwWorldAssets {
        manifest,
        tiles: Vec::new(),
    });

    let settings = RenderSettings::with_preset(VisualPreset::Classic);
    let expected_budget = settings.native_tier_settings(HardwareTier::Low).egw;
    let default_hp = HardwareProfileState::default();
    let low_hp = HardwareProfileState {
        recommendation: crate::hardware_profile::HardwareRecommendation {
            tier: HardwareTier::Low,
            ..default_hp.recommendation
        },
        ..default_hp
    };

    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
        .init_resource::<EgwWorldRenderState>()
        .init_resource::<ClearColor>()
        .init_resource::<GlobalAmbientLight>()
        .insert_resource(settings)
        .insert_resource(low_hp)
        .insert_resource(crate::render::LoadedMapAssets {
            egw: Some(egw_assets),
            ..Default::default()
        })
        .add_systems(Update, spawn_egw_world_system);
    app.update();

    let state = app.world().resource::<EgwWorldRenderState>();
    assert_eq!(state.budget, expected_budget);
    for mut gate in [state.streaming_gate, state.instance_lod_gate] {
        assert!(gate.should_update(Vec3::ZERO, Vec3::X));
        assert!(!gate.should_update(Vec3::ZERO, Vec3::NEG_X));
        assert!(gate.should_update(Vec3::X * 128.0, Vec3::NEG_X));
    }

    let mut sun_q = app
        .world_mut()
        .query::<(&DirectionalLight, &Transform, &MapSunLight)>();
    let (dl, tf, meta) = sun_q
        .iter(app.world())
        .next()
        .expect("directional sun spawned");
    assert!((meta.base_illuminance - 4_000.0).abs() < 1e-3);
    let lin = dl.color.to_linear();
    assert!((lin.red - 0.8).abs() < 1e-4);
    assert!((lin.green - 0.6).abs() < 1e-4);
    assert!((lin.blue - 0.4).abs() < 1e-4);
    // Incoming [0, 0, -1] (straight down in Z-up) points -Y in Bevy Y-up.
    assert!(tf.forward().y < -0.99);
}

#[test]
fn spawn_egw_world_stretches_sun_shadows_and_applies_lod_distance_scale() {
    let egw_assets = std::sync::Arc::new(EgwWorldAssets {
        manifest: test_manifest(Vec::new(), Vec::new()),
        tiles: Vec::new(),
    });
    let settings = RenderSettings {
        lod_distance_scale: 2.0,
        ..RenderSettings::default()
    };
    let default_hp = HardwareProfileState::default();
    let high_hp = HardwareProfileState {
        recommendation: crate::hardware_profile::HardwareRecommendation {
            tier: HardwareTier::High,
            ..default_hp.recommendation
        },
        ..default_hp
    };

    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
        .init_resource::<EgwWorldRenderState>()
        .init_resource::<ClearColor>()
        .init_resource::<GlobalAmbientLight>()
        .insert_resource(settings)
        .insert_resource(high_hp)
        .insert_resource(crate::render::LoadedMapAssets {
            egw: Some(egw_assets),
            ..Default::default()
        })
        .add_systems(Update, spawn_egw_world_system);
    app.update();

    // `r_lodDistanceScale 2` doubles the switch distances, never the fairness-bound occluder
    // distance or the cosmetic cull distance.
    let high = EgwRenderBudget::for_tier(HardwareTier::High);
    let state = app.world().resource::<EgwWorldRenderState>();
    assert_eq!(
        state.budget.impostor_switch_distance,
        high.impostor_switch_distance * 2.0
    );
    assert_eq!(
        state.budget.hlod_switch_distance,
        high.hlod_switch_distance * 2.0
    );
    assert_eq!(state.budget.lod_distance_scale, 2.0);
    assert_eq!(
        state.budget.min_occluder_distance,
        high.min_occluder_distance
    );
    assert_eq!(
        state.budget.cosmetic_cull_distance,
        high.cosmetic_cull_distance
    );

    // ET Gold (Ultra shadows) on a large world: 4 cascades out to 10 240 units, with the same
    // close-up first cascade as stock maps.
    let mut sun_q = app
        .world_mut()
        .query::<(&DirectionalLight, &bevy::light::CascadeShadowConfig)>();
    let (dl, cascades) = sun_q
        .iter(app.world())
        .next()
        .expect("directional sun spawned");
    assert!(dl.shadow_maps_enabled);
    assert_eq!(
        cascades.bounds.len(),
        crate::render::presets::LARGE_WORLD_SHADOW_CASCADES
    );
    assert!((cascades.bounds[0] - 384.0).abs() < 1e-3);
    let far = cascades.bounds.last().copied().unwrap_or_default();
    assert!(
        (far - crate::render::presets::LARGE_WORLD_ULTRA_SHADOW_MAX_DISTANCE).abs() < 1.0,
        "{far}"
    );
}

#[test]
fn spawn_egw_world_loads_terrain_splat_and_materials_with_fallback() {
    let root = temp_vfs_dir("terrain_splat");
    let etmain = root.join("etmain");
    write_png_file(
        &etmain.join("maps/test/tile_0_splat.png"),
        &image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255])),
    );
    write_png_file(
        &etmain.join("textures/test/dirt.png"),
        &image::RgbaImage::from_pixel(16, 16, image::Rgba([140, 100, 60, 255])),
    );
    write_png_file(
        &etmain.join("textures/test/dirt_n.png"),
        &image::RgbaImage::from_pixel(16, 16, image::Rgba([128, 128, 255, 255])),
    );
    let vfs = std::sync::Arc::new(
        etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
            .expect("mount vfs"),
    );

    let tile0 = EgwHeightfieldTile {
        origin_xy: [0.0, 0.0],
        tile_size: 1024.0,
        resolution: 5,
        min_z: 0.0,
        max_z: 128.0,
        height_path: "maps/test/tile_0.ehf".to_owned(),
        splat_path: Some("maps/test/tile_0_splat.png".to_owned()),
        surface_flags: 0,
        material_layers: vec!["terrain/dirt".to_owned()],
        layer_surface_flags: Vec::new(),
    };
    let tile1 = EgwHeightfieldTile {
        origin_xy: [1024.0, 0.0],
        tile_size: 1024.0,
        resolution: 5,
        min_z: 0.0,
        max_z: 128.0,
        height_path: "maps/test/tile_1.ehf".to_owned(),
        splat_path: None,
        surface_flags: 0,
        material_layers: vec!["terrain/missing".to_owned()],
        layer_surface_flags: Vec::new(),
    };
    let data = Arc::new(EgwHeightfieldTileData {
        width: 5,
        height: 5,
        min_z: 0.0,
        max_z: 128.0,
        samples: vec![0; 25],
    });
    let mut manifest = test_manifest(vec![tile0.clone(), tile1.clone()], Vec::new());
    manifest.materials = vec![EgwMaterialRef {
        name: "terrain/dirt".to_owned(),
        ktx2_path: None,
        fallback_path: "textures/test/dirt.png".to_owned(),
        normal_ktx2_path: None,
        normal_fallback_path: Some("textures/test/dirt_n.png".to_owned()),
        orm_ktx2_path: None,
        orm_fallback_path: None,
        surface_flags: 0,
        uv_world_size: None,
    }];
    let egw_assets = std::sync::Arc::new(EgwWorldAssets {
        manifest,
        tiles: vec![(tile0, Arc::clone(&data)), (tile1, data)],
    });

    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
        .init_resource::<EgwWorldRenderState>()
        .init_resource::<ClearColor>()
        .insert_resource(crate::render::MapVfsResource {
            vfs,
            shaders: std::sync::Arc::new(etgold_shader::ShaderLibrary::default()),
        })
        .insert_resource(crate::render::LoadedMapAssets {
            egw: Some(egw_assets),
            ..Default::default()
        })
        .add_systems(Update, spawn_egw_world_system);
    app.update();

    let mut tile_q = app.world_mut().query::<(
        &EgwTerrainTileEntity,
        &Mesh3d,
        &MeshMaterial3d<StandardMaterial>,
    )>();
    let mats = app.world().resource::<Assets<StandardMaterial>>();
    let meshes = app.world().resource::<Assets<Mesh>>();
    let mut seen = [false; 2];
    for (te, m3d, mm) in tile_q.iter(app.world()) {
        let mat = mats.get(&mm.0).expect("tile material");
        let mesh = meshes.get(&m3d.0).expect("tile mesh");
        assert!(mat.base_color_texture.is_some());
        if te.tile_index == 0 {
            seen[0] = true;
            assert!(
                mat.normal_map_texture.is_some(),
                "tile 0 must bind normal map from manifest.materials"
            );
            assert!(
                mesh.attribute(Mesh::ATTRIBUTE_TANGENT).is_some(),
                "tile 0 with normal map must carry tangents"
            );
        } else if te.tile_index == 1 {
            seen[1] = true;
            assert!(
                mat.normal_map_texture.is_none(),
                "tile 1 missing material falls back to procedural detail"
            );
        }
    }
    assert_eq!(seen, [true, true]);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn spawn_egw_world_attaches_bsp_prefabs_and_skips_missing_gracefully() {
    let root = temp_vfs_dir("bsp_prefabs");
    let etmain = root.join("etmain");
    std::fs::create_dir_all(etmain.join("maps/prefabs")).expect("create prefabs dir");
    std::fs::write(
        etmain.join("maps/prefabs/bunker.bsp"),
        build_synthetic_prefab_bsp_bytes(),
    )
    .expect("write prefab bsp");

    let mut manifest = test_manifest(Vec::new(), Vec::new());
    manifest.bsp_prefabs = vec![
        etgold_bsp::EgwBspPrefab {
            bsp_path: "maps/prefabs/bunker.bsp".to_owned(),
            origin: [1024.0, -512.0, 64.0],
            angles_deg: [0.0, 90.0, 0.0],
            portal_area: 2,
        },
        etgold_bsp::EgwBspPrefab {
            bsp_path: "maps/prefabs/missing.bsp".to_owned(),
            origin: [0.0, 0.0, 0.0],
            angles_deg: [0.0, 0.0, 0.0],
            portal_area: -1,
        },
    ];
    std::fs::write(
        etmain.join("maps/prefab_map.egw"),
        manifest.to_manifest_string().expect("serialize egw"),
    )
    .expect("write egw");
    let vfs = std::sync::Arc::new(
        etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
            .expect("mount vfs"),
    );

    let (egw_assets, world) = load_egw_world(&vfs, "prefab_map").expect("load_egw_world");
    assert_eq!(world.bsp_prefab_count(), 1);

    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
        .init_resource::<EgwWorldRenderState>()
        .init_resource::<ClearColor>()
        .insert_resource(crate::render::MapVfsResource {
            vfs,
            shaders: std::sync::Arc::new(etgold_shader::ShaderLibrary::default()),
        })
        .insert_resource(crate::render::LoadedMapAssets {
            egw: Some(std::sync::Arc::new(egw_assets)),
            ..Default::default()
        })
        .add_systems(Update, spawn_egw_world_system);
    app.update();

    let mut prefab_q = app
        .world_mut()
        .query::<(&EgwBspPrefabEntity, &Transform, &Children)>();
    let spawned: Vec<_> = prefab_q.iter(app.world()).collect();
    assert_eq!(
        spawned.len(),
        1,
        "missing prefab skipped, valid prefab spawned"
    );
    let (prefab_comp, tf, children) = spawned[0];
    assert_eq!(prefab_comp.prefab_index, 0);
    assert_eq!(prefab_comp.portal_area, 2);
    assert!(!children.is_empty());
    assert!((tf.translation - et_to_bevy_pos(Vec3::new(1024.0, -512.0, 64.0))).length() < 1e-3);
    let expected_rot =
        crate::render::vehicles::et_model_angles_to_bevy_quat(Vec3::new(0.0, 90.0, 0.0));
    assert!(tf.rotation.angle_between(expected_rot) < 1e-4);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn egw_world_wires_per_layer_surface_flags_and_terrain_pbr_maps() {
    use etgold_physics::{CollisionWorld, MASK_SOLID, SURF_GRASS, SURF_GRAVEL, SURF_SNOW};

    let root = temp_vfs_dir("terrain_pbr_surf");
    let etmain = root.join("etmain");
    std::fs::create_dir_all(etmain.join("maps/pbr_map")).expect("create map dir");

    let mut splat = image::RgbaImage::new(4, 4);
    for y in 0..4 {
        for x in 0..4 {
            let px = if x < 2 {
                image::Rgba([255, 0, 0, 0])
            } else {
                image::Rgba([0, 255, 0, 0])
            };
            splat.put_pixel(x, y, px);
        }
    }
    write_png_file(&etmain.join("maps/pbr_map/tile_0_splat.png"), &splat);
    write_png_file(
        &etmain.join("textures/pbr/grass.png"),
        &image::RgbaImage::from_pixel(4, 4, image::Rgba([80, 140, 60, 255])),
    );
    write_png_file(
        &etmain.join("textures/pbr/grass_n.png"),
        &image::RgbaImage::from_pixel(4, 4, image::Rgba([140, 128, 250, 255])),
    );
    write_png_file(
        &etmain.join("textures/pbr/grass_orm.png"),
        &image::RgbaImage::from_pixel(4, 4, image::Rgba([210, 190, 0, 255])),
    );
    write_png_file(
        &etmain.join("textures/pbr/snow.png"),
        &image::RgbaImage::from_pixel(4, 4, image::Rgba([235, 240, 248, 255])),
    );
    write_png_file(
        &etmain.join("textures/pbr/snow_r.png"),
        &image::RgbaImage::from_pixel(4, 4, image::Rgba([120, 120, 120, 255])),
    );

    let tile = EgwHeightfieldTile {
        origin_xy: [0.0, 0.0],
        tile_size: 1024.0,
        resolution: 9,
        min_z: 0.0,
        max_z: 128.0,
        height_path: "maps/pbr_map/tile_0.ehf".to_owned(),
        splat_path: Some("maps/pbr_map/tile_0_splat.png".to_owned()),
        surface_flags: SURF_GRAVEL,
        material_layers: vec!["grass".to_owned(), "snow".to_owned()],
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: 9,
        height: 9,
        min_z: 0.0,
        max_z: 128.0,
        samples: vec![0; 81],
    };
    std::fs::write(etmain.join(&tile.height_path), data.encode_ehf()).expect("write ehf");

    let mut manifest = test_manifest(vec![tile], Vec::new());
    manifest.materials = vec![
        EgwMaterialRef {
            name: "grass".to_owned(),
            ktx2_path: None,
            fallback_path: "textures/pbr/grass.png".to_owned(),
            normal_ktx2_path: None,
            normal_fallback_path: None,
            orm_ktx2_path: None,
            orm_fallback_path: None,
            surface_flags: SURF_GRASS,
            uv_world_size: None,
        },
        EgwMaterialRef {
            name: "snow".to_owned(),
            ktx2_path: None,
            fallback_path: "textures/pbr/snow.png".to_owned(),
            normal_ktx2_path: None,
            normal_fallback_path: None,
            orm_ktx2_path: None,
            orm_fallback_path: None,
            surface_flags: SURF_SNOW,
            uv_world_size: None,
        },
    ];
    std::fs::write(
        etmain.join("maps/pbr_map.egw"),
        manifest.to_manifest_string().expect("serialize egw"),
    )
    .expect("write egw");

    let vfs = std::sync::Arc::new(
        etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
            .expect("mount vfs"),
    );

    // 1. `load_egw_world` wires splat weights into `EgwCollisionWorld` for per-layer SURF_*.
    let (egw_assets, world) = load_egw_world(&vfs, "pbr_map").expect("load_egw_world");
    let grass_hit = world.box_trace(
        Vec3::new(256.0, 512.0, 64.0),
        Vec3::new(256.0, 512.0, -32.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    let snow_hit = world.box_trace(
        Vec3::new(768.0, 512.0, 64.0),
        Vec3::new(768.0, 512.0, -32.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    assert_eq!(grass_hit.surface_flags, SURF_GRASS);
    assert_eq!(snow_hit.surface_flags, SURF_SNOW);

    // 2. On High tier, GPU splat material discovers `_n`, `_orm`, and `_r` sidecars and sets
    //    per-layer PBR bits (layer 0 normal + layer 0/1 ORM => 0b0011_0001).
    let egw_assets = std::sync::Arc::new(egw_assets);
    let spawn_for_tier = |tier: HardwareTier| -> terrain_material::EgwTerrainMaterial {
        let default_hp = HardwareProfileState::default();
        let hp = HardwareProfileState {
            recommendation: crate::hardware_profile::HardwareRecommendation {
                tier,
                ..default_hp.recommendation
            },
            ..default_hp
        };
        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<Assets<terrain_material::EgwTerrainMaterial>>()
            .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
            .init_resource::<EgwWorldRenderState>()
            .init_resource::<ClearColor>()
            .insert_resource(hp)
            .insert_resource(crate::render::MapVfsResource {
                vfs: std::sync::Arc::clone(&vfs),
                shaders: std::sync::Arc::new(etgold_shader::ShaderLibrary::default()),
            })
            .insert_resource(crate::render::LoadedMapAssets {
                egw: Some(std::sync::Arc::clone(&egw_assets)),
                ..Default::default()
            })
            .add_systems(Update, spawn_egw_world_system);
        app.update();
        let mats = app
            .world()
            .resource::<Assets<terrain_material::EgwTerrainMaterial>>();
        let (_, mat) = mats.iter().next().expect("terrain splat material");
        mat.clone()
    };

    let high_mat = spawn_for_tier(HardwareTier::High);
    assert!(high_mat.base.normal_map_texture.is_none());
    assert_eq!(high_mat.extension.params.info.w as u32, 0b0011_0001);

    // 3. On Low tier, per-layer PBR sampling stays disabled (`info.w == 0`).
    let low_mat = spawn_for_tier(HardwareTier::Low);
    assert!(low_mat.base.normal_map_texture.is_none());
    assert_eq!(low_mat.extension.params.info.w, 0.0);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn egw_systeminfo_view_limits_cache_reuses_parsed_limits_until_changed() {
    let mut cache = EgwServerViewLimitsCache::default();
    let sys_a = r"\sv_pure\1\sv_minViewDist\6000\sv_fogDist\10000";
    let sys_b = r"\sv_pure\1\sv_minViewDist\6000\sv_fogDist\14000";

    let first = cache.resolve(sys_a);
    assert_eq!(first.min_view_dist, Some(6_000.0));
    assert_eq!(first.fog_dist, Some(10_000.0));
    assert_eq!(cache.parse_count, 1);

    // Unchanged raw CS_SYSTEMINFO hits cache without invoking InfoString::parse.
    assert_eq!(cache.resolve(sys_a), first);
    assert_eq!(cache.parse_count, 1);

    // Updated CS_SYSTEMINFO invalidates cache and parses once.
    let second = cache.resolve(sys_b);
    assert_eq!(second.fog_dist, Some(14_000.0));
    assert_eq!(cache.parse_count, 2);

    // Disconnect clears cached limits; reconnect parses cleanly.
    assert!(cache.clear());
    assert!(!cache.clear());
    assert_eq!(cache.resolve(sys_b), second);
    assert_eq!(cache.parse_count, 3);
}

#[test]
fn egw_world_loads_ecm1_cutout_for_collision_and_omits_cutout_mesh_triangles() {
    use etgold_physics::{CollisionWorld, MASK_SOLID};

    let root = temp_vfs_dir("ecm1_cutout");
    let etmain = root.join("etmain");
    std::fs::create_dir_all(etmain.join("maps/bunker_map")).expect("create map dir");

    let tile = EgwHeightfieldTile {
        origin_xy: [0.0, 0.0],
        tile_size: 1024.0,
        resolution: 9,
        min_z: 0.0,
        max_z: 128.0,
        height_path: "maps/bunker_map/tile_0.ehf".to_owned(),
        splat_path: None,
        surface_flags: 0,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: 9,
        height: 9,
        min_z: 0.0,
        max_z: 128.0,
        samples: vec![u16::MAX / 2; 81],
    };
    std::fs::write(etmain.join(&tile.height_path), data.encode_ehf()).expect("write ehf");

    // Punch a 2x2 bunker entrance at cells (3..=4, 3..=4) -> XY in [384..640, 384..640].
    let mut mask = EgwHeightfieldCutoutMask::new(8, 8).expect("8x8 cutout");
    for cy in 3..=4 {
        for cx in 3..=4 {
            mask.set_cell_cutout(cx, cy, true);
        }
    }
    let cutout_path = EgwHeightfieldCutoutMask::vfs_path_for_tile(&tile.height_path);
    std::fs::write(etmain.join(&cutout_path), mask.encode_ecm1()).expect("write ecm1");

    let manifest = test_manifest(vec![tile.clone()], Vec::new());
    std::fs::write(
        etmain.join("maps/bunker_map.egw"),
        manifest.to_manifest_string().expect("serialize egw"),
    )
    .expect("write egw");
    let vfs = std::sync::Arc::new(
        etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
            .expect("mount vfs"),
    );

    // 1. Client `load_egw_world` attaches ECM1 cutout so collision passes through the hole.
    let (egw_assets, world) = load_egw_world(&vfs, "bunker_map").expect("load_egw_world");
    let hole_trace = world.box_trace(
        Vec3::new(512.0, 512.0, 128.0),
        Vec3::new(512.0, 512.0, -64.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    assert!(
        (hole_trace.fraction - 1.0).abs() < 1e-5,
        "trace through ECM1 cutout hole must not hit terrain: fraction={}",
        hole_trace.fraction
    );
    let solid_trace = world.box_trace(
        Vec3::new(128.0, 128.0, 128.0),
        Vec3::new(128.0, 128.0, -64.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    assert!(solid_trace.fraction < 1.0, "solid cell must hit terrain");

    // 2. Terrain meshing omits the 4 punched cells (64 -> 60 quads = 120 triangles).
    let mesh = build_terrain_tile_mesh_with_cutout(&tile, &data, 0, 0.0, &[], Some(&mask));
    let tris = triangles(&mesh);
    assert_eq!(tris.len(), (8 * 8 - 4) * 2);
    for [a, b, c] in tris {
        let centroid = bevy_to_et_pos((a + b + c) / 3.0);
        let in_hole =
            centroid.x > 384.5 && centroid.x < 639.5 && centroid.y > 384.5 && centroid.y < 639.5;
        assert!(!in_hole, "triangle centroid leaked into cutout: {centroid}");
    }

    // Coarsening across the central grid lines used to remove four entire LOD quads.
    // The projected area must exclude exactly the same four cells at every distance.
    for lod in 1..=MAX_CDLOD_LEVEL {
        let mesh = build_terrain_tile_mesh_with_cutout(&tile, &data, lod, 0.0, &[], Some(&mask));
        let mut area = 0.0;
        for [a, b, c] in triangles(&mesh) {
            let lo = a.min(b).min(c);
            let hi = a.max(b).max(c);
            assert!(hi.x <= 384.0 || lo.x >= 640.0 || lo.z >= -384.0 || hi.z <= -640.0);
            area += (b - a).cross(c - a).y * 0.5;
        }
        assert_eq!(area, 1024.0 * 1024.0 - 256.0 * 256.0, "LOD {lod}");
    }

    // 3. `spawn_egw_world_system` caches cutout masks on `EgwWorldRenderState`.
    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
        .init_resource::<EgwWorldRenderState>()
        .init_resource::<ClearColor>()
        .insert_resource(crate::render::MapVfsResource {
            vfs,
            shaders: std::sync::Arc::new(etgold_shader::ShaderLibrary::default()),
        })
        .insert_resource(crate::render::LoadedMapAssets {
            egw: Some(std::sync::Arc::new(egw_assets)),
            map_name: Some("bunker_map".to_owned()),
            ..Default::default()
        })
        .add_systems(Update, spawn_egw_world_system);
    app.update();
    assert!(
        app.world()
            .resource::<EgwWorldRenderState>()
            .tile_cutouts
            .contains_key(&0)
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn spawn_egw_world_wires_skybox_3d_water_and_epv1_probes_with_unload_cleanup() {
    let root = temp_vfs_dir("companions");
    let etmain = root.join("etmain");
    std::fs::create_dir_all(etmain.join("maps/fjord")).expect("create map dir");

    // Write `.egwsky` companion (brush/camera-only vista with parallax & fog).
    let skybox = EgwSkybox3d {
        version: etgold_bsp::EGW_SKYBOX_3D_FORMAT_VERSION,
        model: String::new(),
        scale: 0.0625,
        world_origin: [0.0, 0.0, 0.0],
        portal_origin: [32.0, -16.0, 8.0],
        rotation_deg: [0.0, 15.0, 0.0],
        clip_near: Some(0.5),
        clip_far: Some(8_192.0),
        fog: Some(etgold_bsp::EgwSkybox3dFog {
            color: [0.5, 0.6, 0.72],
            near: 64.0,
            far: 2_048.0,
        }),
    };
    std::fs::write(
        etmain.join(EgwSkybox3d::vfs_path("fjord")),
        skybox.to_toml_string().expect("serialize egwsky"),
    )
    .expect("write egwsky");

    // Write `EPV1` probe grid.
    let probe_grid = etgold_bsp::EgwProbeGrid {
        mins: [-128.0, -128.0, 0.0],
        maxs: [128.0, 128.0, 128.0],
        cell_size: [128.0, 128.0, 128.0],
        dims: [2, 2, 1],
        cells: vec![
            etgold_bsp::EgwProbeCell {
                sky_visibility: 0.1,
                irradiance: [0.4, 0.25, 0.1],
            };
            4
        ],
    };
    let probe_path = etgold_bsp::EgwProbeGrid::vfs_path("fjord");
    std::fs::write(
        etmain.join(&probe_path),
        probe_grid.encode_epv1().expect("encode epv1"),
    )
    .expect("write epv1");

    // Build manifest with one CONTENTS_WATER volume and probe_volume reference.
    let mut manifest = test_manifest(Vec::new(), Vec::new());
    manifest.name = "fjord".to_owned();
    manifest.probe_volume = Some(etgold_bsp::EgwProbeVolume {
        mins: probe_grid.mins,
        maxs: probe_grid.maxs,
        cell_size: probe_grid.cell_size,
        probe_data_path: Some(probe_path),
    });
    manifest
        .collision_brushes
        .push(etgold_bsp::EgwCollisionBrush {
            mins: [-512.0, -512.0, -128.0],
            maxs: [512.0, 512.0, 48.0],
            contents: etgold_physics::CONTENTS_WATER,
            planes: Vec::new(),
        });

    let vfs = std::sync::Arc::new(
        etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
            .expect("mount vfs"),
    );

    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
        .init_resource::<Assets<crate::render::material::Q3EnhancedMaterial>>()
        .init_resource::<EgwWorldRenderState>()
        .init_resource::<crate::render::sky::Skybox3dVistaState>()
        .init_resource::<crate::render::sky::SkyPortalState>()
        .init_resource::<EgwWaterState>()
        .init_resource::<crate::render::fog::GlobalFogState>()
        .init_resource::<EgwProbeGridState>()
        .init_resource::<ClearColor>()
        .insert_resource(crate::render::MapVfsResource {
            vfs,
            shaders: std::sync::Arc::new(etgold_shader::ShaderLibrary::default()),
        })
        .insert_resource(crate::render::LoadedMapAssets {
            egw: Some(std::sync::Arc::new(EgwWorldAssets {
                manifest,
                tiles: Vec::new(),
            })),
            map_name: Some("fjord".to_owned()),
            ..Default::default()
        })
        .add_systems(Update, spawn_egw_world_system);

    app.update();

    // 1. `.egwsky` populated `Skybox3dVistaState`, `SkyPortalState::map`, and portal sun.
    let vista = app
        .world()
        .resource::<crate::render::sky::Skybox3dVistaState>()
        .active
        .as_ref()
        .expect("3D skybox vista loaded");
    assert_eq!(vista.scale, 0.0625);
    assert_eq!(vista.portal_origin, Vec3::new(32.0, -16.0, 8.0));
    assert!(
        app.world()
            .resource::<crate::render::sky::SkyPortalState>()
            .map
            .is_some()
    );
    let mut portal_sun_q = app
        .world_mut()
        .query_filtered::<Entity, With<crate::render::sky::SkyPortalSunLight>>();
    assert_eq!(portal_sun_q.iter(app.world()).count(), 1);

    // 2. Water volume populated `EgwWaterState` and spawned an `EgwWaterSurface`.
    assert_eq!(app.world().resource::<EgwWaterState>().volumes.len(), 1);
    assert!(
        app.world()
            .resource::<crate::render::fog::GlobalFogState>()
            .has_liquid
    );
    let mut water_q = app
        .world_mut()
        .query_filtered::<Entity, With<EgwWaterSurface>>();
    assert_eq!(water_q.iter(app.world()).count(), 1);

    // 3. `EPV1` probe grid loaded into `EgwProbeGridState`.
    let probes = app.world().resource::<EgwProbeGridState>();
    let sample = probes
        .sample_et(Vec3::new(0.0, 0.0, 64.0))
        .expect("loaded probe grid");
    assert!((sample.sky_visibility - 0.1).abs() < 1e-4);

    // 4. Unloading the `.egw` map clears all three companion states cleanly.
    app.world_mut()
        .resource_mut::<crate::render::LoadedMapAssets>()
        .egw = None;
    app.update();
    assert!(
        app.world()
            .resource::<crate::render::sky::Skybox3dVistaState>()
            .active
            .is_none()
    );
    assert!(app.world().resource::<EgwWaterState>().volumes.is_empty());
    assert!(app.world().resource::<EgwProbeGridState>().grid.is_none());

    let _ = std::fs::remove_dir_all(&root);
}

fn drain_streaming_rebuilds(app: &mut App) {
    for _ in 0..400 {
        if app
            .world()
            .resource::<EgwWorldRenderState>()
            .terrain_rebuild_queue
            .pending_count()
            == 0
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
        app.update();
    }
}

fn minimal_triangle_glb_bytes() -> Vec<u8> {
    let mut bin = Vec::with_capacity(44);
    for v in [0.0_f32, 0.0, 0.0, 64.0, 0.0, 0.0, 0.0, 64.0, 0.0] {
        bin.extend_from_slice(&v.to_le_bytes());
    }
    for idx in [0u16, 1, 2] {
        bin.extend_from_slice(&idx.to_le_bytes());
    }
    bin.extend_from_slice(&[0u8; 2]);

    let json_str = concat!(
        r#"{"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],"#,
        r#""nodes":[{"mesh":0}],"#,
        r#""meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}],"#,
        r#""buffers":[{"byteLength":44}],"#,
        r#""bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":36,"target":34962},"#,
        r#"{"buffer":0,"byteOffset":36,"byteLength":6,"target":34963}],"#,
        r#""accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","#,
        r#""min":[0,0,0],"max":[64,64,0]},{"bufferView":1,"componentType":5123,"count":3,"#,
        r#""type":"SCALAR"}]}"#,
    );
    let mut json = json_str.as_bytes().to_vec();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }
    let total_len = (12 + 8 + json.len() + 8 + bin.len()) as u32;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&total_len.to_le_bytes());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json);
    out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin);
    out
}

#[test]
fn spawn_egw_world_caps_initial_tiles_chunks_cover_brushes_and_uses_render_world() {
    let make_tile = |ox: f32, idx: usize| {
        let tile = EgwHeightfieldTile {
            origin_xy: [ox, 0.0],
            tile_size: 1024.0,
            resolution: 5,
            min_z: 0.0,
            max_z: 128.0,
            height_path: format!("maps/cap/tile_{idx}.ehf"),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
            layer_surface_flags: Vec::new(),
        };
        let data = Arc::new(EgwHeightfieldTileData {
            width: 5,
            height: 5,
            min_z: 0.0,
            max_z: 128.0,
            samples: vec![0; 25],
        });
        (tile, data)
    };

    let tiles_with_data = vec![
        make_tile(0.0, 0),
        make_tile(1024.0, 1),
        make_tile(2048.0, 2),
        make_tile(3072.0, 3),
        make_tile(4096.0, 4),
        make_tile(5120.0, 5),
    ];
    let mut manifest = test_manifest(
        tiles_with_data.iter().map(|(t, _)| t.clone()).collect(),
        Vec::new(),
    );
    manifest.world_mins = [0.0, 0.0, 0.0];
    manifest.world_maxs = [1024.0, 1024.0, 128.0];
    // Four solid cover brushes inside the same 2048×2048 chunk must merge into 1 chunk entity.
    for i in 0..4 {
        let x0 = 100.0 + (i as f32) * 160.0;
        manifest
            .collision_brushes
            .push(etgold_bsp::EgwCollisionBrush {
                mins: [x0, 100.0, 0.0],
                maxs: [x0 + 64.0, 164.0, 96.0],
                contents: etgold_physics::CONTENTS_SOLID,
                planes: Vec::new(),
            });
    }

    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
        .init_resource::<ClearColor>()
        .insert_resource(EgwWorldRenderState {
            budget: EgwRenderBudget {
                max_resident_tiles: 2,
                min_cdlod_level: 0,
                ..Default::default()
            },
            ..Default::default()
        })
        .insert_resource(crate::render::LoadedMapAssets {
            egw: Some(Arc::new(EgwWorldAssets {
                manifest,
                tiles: tiles_with_data,
            })),
            ..Default::default()
        })
        .add_systems(Update, spawn_egw_world_system);
    app.update();

    // 1. Initial resident tiles strictly capped at `max_resident_tiles = 2` (4 hidden/evicted).
    let mut tile_q = app.world_mut().query::<(
        &EgwTerrainTileEntity,
        &Visibility,
        &Mesh3d,
        &MeshMaterial3d<StandardMaterial>,
    )>();
    let meshes = app.world().resource::<Assets<Mesh>>();
    let mats = app.world().resource::<Assets<StandardMaterial>>();
    let mut built_count = 0usize;
    let mut deferred_count = 0usize;
    for (te, vis, m3d, mm) in tile_q.iter(app.world()) {
        let mesh = meshes.get(&m3d.0).expect("tile mesh");
        assert_eq!(mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
        let mat = mats.get(&mm.0).expect("terrain material");
        assert!(!mat.double_sided);
        assert_eq!(
            mat.cull_mode,
            Some(bevy::render::render_resource::Face::Back)
        );
        if te.current_lod == u32::MAX {
            assert_eq!(*vis, Visibility::Hidden);
            deferred_count += 1;
        } else {
            assert_eq!(*vis, Visibility::Inherited);
            built_count += 1;
        }
    }
    assert_eq!(built_count, 2);
    assert_eq!(deferred_count, 4);

    // 2. All 4 cover brushes in chunk (0, 0) merged into 1 `RENDER_WORLD` cover chunk entity.
    let mut cover_q = app.world_mut().query::<(&Name, &Mesh3d)>();
    let cover_mesh_handles: Vec<Handle<Mesh>> = cover_q
        .iter(app.world())
        .filter(|(n, _)| n.as_str().starts_with("egw_cover_chunk_"))
        .map(|(_, m)| m.0.clone())
        .collect();
    assert_eq!(cover_mesh_handles.len(), 1);
    let cover_mesh = app
        .world()
        .resource::<Assets<Mesh>>()
        .get(&cover_mesh_handles[0])
        .expect("cover chunk mesh");
    assert_eq!(cover_mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
    assert_eq!(triangles(cover_mesh).len(), 4 * 12);
}

#[test]
fn streaming_system_uses_async_queue_hysteresis_and_stationary_gate() {
    let make_tile = |ox: f32, idx: usize| {
        let tile = EgwHeightfieldTile {
            origin_xy: [ox, 0.0],
            tile_size: 1024.0,
            resolution: 9,
            min_z: 0.0,
            max_z: 128.0,
            height_path: format!("maps/stream/tile_{idx}.ehf"),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
            layer_surface_flags: Vec::new(),
        };
        let data = Arc::new(EgwHeightfieldTileData {
            width: 9,
            height: 9,
            min_z: 0.0,
            max_z: 128.0,
            samples: vec![u16::MAX / 2; 81],
        });
        (tile, data)
    };

    let tiles_with_data = vec![
        make_tile(0.0, 0),
        make_tile(1024.0, 1),
        make_tile(2048.0, 2),
    ];
    let manifest = test_manifest(
        tiles_with_data.iter().map(|(t, _)| t.clone()).collect(),
        Vec::new(),
    );
    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .insert_resource(crate::render::LoadedMapAssets {
            egw: Some(Arc::new(EgwWorldAssets {
                manifest: manifest.clone(),
                tiles: tiles_with_data,
            })),
            ..Default::default()
        })
        .insert_resource(EgwWorldRenderState {
            manifest: Some(manifest),
            budget: EgwRenderBudget {
                max_resident_tiles: 3,
                min_cdlod_level: 0,
                cdlod_base_distance: 2048.0,
                ..Default::default()
            },
            ..Default::default()
        })
        .add_systems(Update, update_egw_world_streaming_system);

    let cam = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::new(
                512.0, 512.0, 128.0,
            )))),
        ))
        .id();
    let mut tile_entities = Vec::new();
    for idx in 0..3 {
        let ph = app
            .world_mut()
            .resource_mut::<Assets<Mesh>>()
            .add(empty_placeholder_mesh());
        let ent = app
            .world_mut()
            .spawn((
                Mesh3d(ph),
                Visibility::Hidden,
                EgwTerrainTileEntity {
                    tile_index: idx,
                    current_lod: u32::MAX,
                },
            ))
            .id();
        tile_entities.push(ent);
    }

    // Frame 1+: enqueues all 3 tiles and commits at most `MAX_TERRAIN_COMMITS_PER_FRAME` (2)
    // per tick even while the camera stays stationary (`CameraStreamingGate` skips rescans
    // while still draining queued async commits cleanly).
    let count_committed = |app: &App| -> usize {
        tile_entities
            .iter()
            .filter(|&&e| {
                app.world()
                    .get::<EgwTerrainTileEntity>(e)
                    .unwrap()
                    .current_lod
                    != u32::MAX
            })
            .count()
    };
    let mut prev_committed = 0usize;
    for _ in 0..400 {
        app.update();
        let now = count_committed(&app);
        assert!(
            now - prev_committed <= MAX_TERRAIN_COMMITS_PER_FRAME,
            "per-frame commits exceeded cap: {prev_committed} -> {now}"
        );
        prev_committed = now;
        if now == 3
            && app
                .world()
                .resource::<EgwWorldRenderState>()
                .terrain_rebuild_queue
                .pending_count()
                == 0
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(count_committed(&app), 3);
    assert_eq!(
        app.world()
            .resource::<EgwWorldRenderState>()
            .terrain_rebuild_queue
            .pending_count(),
        0
    );

    // Small jitter below `DEFAULT_STREAMING_MOVE_THRESHOLD` stays gated (no redundant rebuild).
    *app.world_mut().get_mut::<GlobalTransform>(cam).unwrap() = GlobalTransform::from(
        Transform::from_translation(et_to_bevy_pos(Vec3::new(520.0, 512.0, 128.0))),
    );
    app.update();
    assert_eq!(
        app.world()
            .resource::<EgwWorldRenderState>()
            .terrain_rebuild_queue
            .pending_count(),
        0
    );
}

#[test]
fn spawn_egw_world_batches_dense_static_scatter_and_flattens_single_props() {
    let root = temp_vfs_dir("scatter_and_flat");
    let etmain = root.join("etmain");
    std::fs::create_dir_all(etmain.join("models/props")).expect("create models dir");
    let glb = minimal_triangle_glb_bytes();
    std::fs::write(etmain.join("models/props/pine.glb"), &glb).expect("write pine glb");
    std::fs::write(etmain.join("models/props/bunker_wall.glb"), &glb).expect("write wall glb");

    let vfs = Arc::new(
        etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
            .expect("mount vfs"),
    );

    // 5 outdoor scatter pines in chunk (0, 0) -> collapse into 1 `EgwScatterChunkEntity`
    // (zero per-prop `EgwInstanceEntity`s), plus 1 isolated gameplay occluder wall -> spawns
    // flattened directly on its root entity (`flat_root_mesh == true`, zero `EgwLodMeshPart`).
    let mut instances = Vec::new();
    for i in 0..5 {
        instances.push(EgwInstance {
            model_path: "models/props/pine.glb".to_owned(),
            origin: [128.0 + (i as f32) * 192.0, 256.0, 0.0],
            angles_deg: [0.0, (i as f32) * 30.0, 0.0],
            scale: 1.0,
            hlod_cluster: None,
            gameplay_occluder: false,
            portal_area: -1,
            lod_models: Vec::new(),
        });
    }
    instances.push(EgwInstance {
        model_path: "models/props/bunker_wall.glb".to_owned(),
        origin: [640.0, 640.0, 0.0],
        angles_deg: [0.0; 3],
        scale: 1.0,
        hlod_cluster: None,
        gameplay_occluder: true,
        portal_area: -1,
        lod_models: Vec::new(),
    });

    let manifest = test_manifest(Vec::new(), instances);
    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<Assets<Image>>()
        .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
        .init_resource::<EgwWorldRenderState>()
        .init_resource::<ClearColor>()
        .insert_resource(crate::render::MapVfsResource {
            vfs,
            shaders: Arc::new(etgold_shader::ShaderLibrary::default()),
        })
        .insert_resource(crate::render::LoadedMapAssets {
            egw: Some(Arc::new(EgwWorldAssets {
                manifest,
                tiles: Vec::new(),
            })),
            ..Default::default()
        })
        .add_systems(Update, spawn_egw_world_system);
    app.update();

    // 1. All 5 scattered pines merged into 1 GPU-culled scatter chunk (`RENDER_WORLD` + U16).
    let stats = app.world().resource::<EgwWorldRenderState>().scatter_stats;
    assert_eq!(stats.batched_instances, 5);
    assert_eq!(stats.scatter_chunk_entities, 1);

    let mut scatter_q = app.world_mut().query::<(
        &EgwScatterChunkEntity,
        &Mesh3d,
        &bevy::camera::visibility::VisibilityRange,
    )>();
    let scatter_chunks: Vec<_> = scatter_q.iter(app.world()).collect();
    assert_eq!(scatter_chunks.len(), 1);
    assert_eq!(scatter_chunks[0].0.instance_count, 5);
    assert_eq!(scatter_chunks[0].0.lod_level, 0);
    assert!(scatter_chunks[0].2.use_aabb);
    let meshes = app.world().resource::<Assets<Mesh>>();
    let scatter_mesh = meshes.get(&scatter_chunks[0].1.0).expect("scatter mesh");
    assert_eq!(scatter_mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
    assert_eq!(triangles(scatter_mesh).len(), 5);

    // 2. Only the isolated gameplay occluder spawned as an `EgwInstanceEntity`, flattened
    //    directly onto its root entity with zero `EgwLodMeshPart` child entities.
    let mut inst_q = app
        .world_mut()
        .query::<(&EgwInstanceEntity, Option<&Mesh3d>)>();
    let insts: Vec<_> = inst_q.iter(app.world()).collect();
    assert_eq!(insts.len(), 1);
    assert!(insts[0].0.flat_root_mesh);
    assert!(insts[0].0.lod_levels.is_empty());
    assert!(insts[0].1.is_some());

    let mut child_part_q = app
        .world_mut()
        .query_filtered::<Entity, With<EgwLodMeshPart>>();
    assert_eq!(child_part_q.iter(app.world()).count(), 0);

    let _ = std::fs::remove_dir_all(&root);
}
