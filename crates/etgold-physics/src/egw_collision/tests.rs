use etgold_bsp::egw::EgwHeightfieldCutoutMask;
use etgold_bsp::{
    EGW_FORMAT_VERSION, EgwBrushPlane, EgwCollisionBrush, EgwHeightfieldTile,
    EgwHeightfieldTileData, EgwInlineModel, EgwManifest, EgwMaterialRef, EgwPortalArea,
    EgwSunLight,
};
use glam::Vec3;

use super::{EgwBspPrefabCollider, EgwCollisionWorld, EgwHeightfieldData, EgwTileSplatLayers};
use crate::clipmap::TraceResult;
use crate::collision_world::{CollisionWorld, IbspCollisionWorld, LinkedEntity};
use crate::contents::{
    CONTENTS_SOLID, ENTITYNUM_NONE, ENTITYNUM_WORLD, MASK_PLAYERSOLID, MASK_SOLID, SURF_GRASS,
    SURF_GRAVEL, SURF_METAL, SURF_RUBBLE, SURF_SNOW, SURFACE_CLIP_EPSILON,
};
use crate::pm_events::{
    FOOTSTEP_GRASS, FOOTSTEP_GRAVEL, FOOTSTEP_NORMAL, FOOTSTEP_SNOW, footstep_for_surface,
};
use crate::pmove::{PmoveConfig, PmoveInput, PmovePlayerState, pmove};
use crate::wet_move::{STAND_MAXS, STAND_MINS};

fn make_box_brush(mins: Vec3, maxs: Vec3, contents: u32, surface_flags: u32) -> EgwCollisionBrush {
    EgwCollisionBrush {
        mins: mins.to_array(),
        maxs: maxs.to_array(),
        contents,
        planes: vec![
            EgwBrushPlane {
                normal: [1.0, 0.0, 0.0],
                dist: maxs.x,
                surface_flags,
            },
            EgwBrushPlane {
                normal: [-1.0, 0.0, 0.0],
                dist: -mins.x,
                surface_flags,
            },
            EgwBrushPlane {
                normal: [0.0, 1.0, 0.0],
                dist: maxs.y,
                surface_flags,
            },
            EgwBrushPlane {
                normal: [0.0, -1.0, 0.0],
                dist: -mins.y,
                surface_flags,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: maxs.z,
                surface_flags,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, -1.0],
                dist: -mins.z,
                surface_flags,
            },
        ],
    }
}

fn base_manifest() -> EgwManifest {
    EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "test_world".to_owned(),
        world_mins: [-2048.0, -2048.0, -512.0],
        world_maxs: [2048.0, 2048.0, 2048.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: "{\n\"classname\" \"worldspawn\"\n}\n".to_owned(),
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
    }
}

/// Build a 17x17 heightfield over `[-512, 512]^2`: flat at `z = 0` for `x <= 0`, then a
/// walkable 0.25-grade ramp rising linearly from `z = 0` at `x = 0` to `z = 128` at `x = 512`.
fn make_flat_and_ramp_world() -> EgwCollisionWorld {
    let res = 17_u32;
    let min_z = 0.0_f32;
    let max_z = 256.0_f32;
    let mut samples = Vec::with_capacity((res * res) as usize);
    for _gy in 0..res {
        for gx in 0..res {
            let x = -512.0 + (gx as f32) * (1024.0 / (res - 1) as f32);
            let z = if x <= 0.0 { 0.0 } else { 0.25 * x };
            let norm = ((z - min_z) / (max_z - min_z)).clamp(0.0, 1.0);
            samples.push((norm * f32::from(u16::MAX)).round() as u16);
        }
    }
    let tile = EgwHeightfieldTile {
        origin_xy: [-512.0, -512.0],
        tile_size: 1024.0,
        resolution: res,
        min_z,
        max_z,
        height_path: "maps/test/tile_0_0.ehf".to_owned(),
        splat_path: None,
        surface_flags: SURF_GRASS,
        material_layers: vec!["grass".to_owned()],
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z,
        max_z,
        samples,
    };
    let mut manifest = base_manifest();
    manifest.tiles.push(tile.clone());
    EgwCollisionWorld::from_manifest(&manifest, vec![EgwHeightfieldData::new(tile, data)])
}

#[test]
fn egw_backed_clipmap_answers_like_the_egw_world_and_pmove_matches() {
    let reference = make_flat_and_ramp_world();
    let clip = crate::ClipMap::from_egw(std::sync::Arc::new(make_flat_and_ramp_world()));
    assert!(clip.egw_world().is_some());
    assert_eq!(clip.num_models(), reference.num_inline_models());
    assert_eq!(clip.model_bounds(0), reference.inline_model_bounds(0));

    for (start, end) in [
        (
            Vec3::new(-200.0, 0.0, 200.0),
            Vec3::new(-200.0, 0.0, -100.0),
        ),
        (Vec3::new(-300.0, 50.0, 40.0), Vec3::new(400.0, 50.0, 40.0)),
    ] {
        let a = clip.box_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
        let b = reference.box_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
        assert!(a.fraction < 1.0, "trace should hit the terrain");
        assert_eq!((a.fraction, a.end_pos), (b.fraction, b.end_pos));
        let a = clip.capsule_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
        let b = reference.capsule_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
        assert_eq!((a.fraction, a.end_pos), (b.fraction, b.end_pos));
    }
    let below = Vec3::new(-200.0, 0.0, -8.0);
    assert_eq!(
        clip.point_contents(below, 0),
        CollisionWorld::point_contents(&reference, below, 0)
    );

    // Client prediction on the EGW-backed clip map runs `bg_pmove` bit-identically to the
    // server's EGW collision world.
    let config = PmoveConfig::default();
    let mut on_clip = PmovePlayerState {
        origin: Vec3::new(-300.0, 0.0, 40.0),
        ..Default::default()
    };
    let mut on_world = on_clip.clone();
    for i in 1..=200 {
        let input = PmoveInput {
            server_time: i * 8,
            forward_move: 127,
            ..Default::default()
        };
        pmove(&mut on_clip, &input, &clip, &config);
        pmove(&mut on_world, &input, &reference, &config);
        assert_eq!(on_clip.origin, on_world.origin, "diverged at command {i}");
    }
    assert!(on_clip.origin.x > 0.0, "walked onto the ramp");
}

#[test]
fn pmove_heightfield_standing_ramp_climbing_and_determinism() {
    let server_world = make_flat_and_ramp_world();
    let client_world = make_flat_and_ramp_world();

    let config = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };

    // 1. Standing on flat heightfield section (x = -128, z = 0 -> origin.z ~ 24.03125).
    let mut ps_server = PmovePlayerState {
        origin: Vec3::new(-128.0, 0.0, 26.0),
        ..PmovePlayerState::default()
    };
    let mut ps_client = ps_server.clone();

    for tick in 1..=30 {
        let input = PmoveInput {
            server_time: tick * 8,
            ..PmoveInput::default()
        };
        pmove(&mut ps_server, &input, &server_world, &config);
        pmove(&mut ps_client, &input, &client_world, &config);
    }

    assert_eq!(ps_server.ground_entity_num, ENTITYNUM_WORLD);
    assert!(
        (ps_server.origin.z - 24.03125).abs() < 0.25,
        "player must settle on z=0 heightfield, got origin={:?}",
        ps_server.origin
    );
    assert_eq!(ps_server.origin, ps_client.origin);
    assert_eq!(ps_server.velocity, ps_client.velocity);

    // 2. Walk forward (+X) from flat floor across x=0 and climb the 0.25-grade ramp.
    for tick in 31..=190 {
        let input = PmoveInput {
            server_time: tick * 8,
            forward_move: 127,
            angles: Vec3::ZERO,
            ..PmoveInput::default()
        };
        pmove(&mut ps_server, &input, &server_world, &config);
        pmove(&mut ps_client, &input, &client_world, &config);
    }

    assert_eq!(ps_server.ground_entity_num, ENTITYNUM_WORLD);
    assert!(
        ps_server.origin.x > 120.0,
        "player should walk smoothly across flat-to-ramp seam, got x={}",
        ps_server.origin.x
    );
    let expected_ground_z = 0.25 * ps_server.origin.x;
    let player_feet_z = ps_server.origin.z + STAND_MINS.z;
    assert!(
        (player_feet_z - expected_ground_z).abs() < 4.0,
        "player feet ({player_feet_z}) must track ramp surface ({expected_ground_z}) at x={}",
        ps_server.origin.x
    );

    // Bit-exact determinism between independent server and client EgwCollisionWorld instances.
    assert_eq!(ps_server.origin, ps_client.origin);
    assert_eq!(ps_server.velocity, ps_client.velocity);
    assert_eq!(ps_server.ground_entity_num, ps_client.ground_entity_num);

    // Verify terrain point_contents & surface flags on downward trace.
    assert_eq!(
        server_world.point_contents(Vec3::new(100.0, 0.0, 10.0), 0),
        CONTENTS_SOLID
    );
    assert_eq!(
        server_world.point_contents(Vec3::new(100.0, 0.0, 40.0), 0),
        0
    );
    let down = server_world.capsule_trace(
        Vec3::new(100.0, 0.0, 100.0),
        Vec3::new(100.0, 0.0, 0.0),
        STAND_MINS,
        STAND_MAXS,
        0,
        MASK_PLAYERSOLID,
    );
    assert!(down.fraction < 1.0);
    assert_eq!(down.surface_flags, SURF_GRASS);
    assert!(down.plane_normal.z > 0.9 && down.plane_normal.x < -0.2);
}

#[test]
fn convex_brush_box_capsule_traces_and_point_contents() {
    let mut manifest = base_manifest();
    manifest.collision_brushes.push(make_box_brush(
        Vec3::new(100.0, -64.0, 0.0),
        Vec3::new(164.0, 64.0, 128.0),
        CONTENTS_SOLID,
        SURF_METAL,
    ));
    let world = EgwCollisionWorld::from_manifest(&manifest, Vec::new());
    assert_eq!(world.brush_count(), 1);

    // Box trace along +X
    let box_hit = world.box_trace(
        Vec3::new(0.0, 0.0, 64.0),
        Vec3::new(200.0, 0.0, 64.0),
        Vec3::splat(-16.0),
        Vec3::splat(16.0),
        0,
        MASK_SOLID,
    );
    assert!(!box_hit.start_solid && !box_hit.all_solid);
    assert!((box_hit.end_pos.x - (84.0 - SURFACE_CLIP_EPSILON)).abs() < 1e-3);
    assert_eq!(box_hit.plane_normal, -Vec3::X);
    assert_eq!(box_hit.surface_flags, SURF_METAL);
    assert_eq!(box_hit.contents, CONTENTS_SOLID);
    assert_eq!(box_hit.entity_num, ENTITYNUM_WORLD);

    // Capsule trace along +X (STAND_MINS/MAXS has radius 18)
    let cap_hit = world.capsule_trace(
        Vec3::new(0.0, 0.0, 64.0),
        Vec3::new(200.0, 0.0, 64.0),
        STAND_MINS,
        STAND_MAXS,
        0,
        MASK_PLAYERSOLID,
    );
    assert!(!cap_hit.start_solid && !cap_hit.all_solid);
    assert!((cap_hit.end_pos.x - (82.0 - SURFACE_CLIP_EPSILON)).abs() < 1e-3);
    assert_eq!(cap_hit.plane_normal, -Vec3::X);
    assert_eq!(cap_hit.contents, CONTENTS_SOLID);

    // Position test inside brush
    let inside = world.box_trace(
        Vec3::new(132.0, 0.0, 64.0),
        Vec3::new(132.0, 0.0, 64.0),
        Vec3::splat(-4.0),
        Vec3::splat(4.0),
        0,
        MASK_SOLID,
    );
    assert!(inside.start_solid && inside.all_solid);
    assert_eq!(inside.fraction, 0.0);

    // Point contents inside vs outside
    assert_eq!(
        world.point_contents(Vec3::new(132.0, 0.0, 64.0), 0),
        CONTENTS_SOLID
    );
    assert_eq!(world.point_contents(Vec3::new(0.0, 0.0, 64.0), 0), 0);
}

#[test]
fn inline_model_transformed_trace_linked_entities_and_area_portals() {
    let mut manifest = base_manifest();
    manifest.inline_models.push(EgwInlineModel {
        mins: [-32.0, -8.0, -32.0],
        maxs: [32.0, 8.0, 32.0],
        brushes: vec![make_box_brush(
            Vec3::new(-32.0, -8.0, -32.0),
            Vec3::new(32.0, 8.0, 32.0),
            CONTENTS_SOLID,
            SURF_METAL,
        )],
    });
    manifest.portal_areas = vec![
        EgwPortalArea {
            area_id: 0,
            mins: [-512.0, -512.0, -64.0],
            maxs: [0.0, 512.0, 256.0],
            connected_areas: Vec::new(),
        },
        EgwPortalArea {
            area_id: 1,
            mins: [0.0, -512.0, -64.0],
            maxs: [512.0, 512.0, 256.0],
            connected_areas: Vec::new(),
        },
    ];

    let mut world = EgwCollisionWorld::from_manifest(&manifest, Vec::new());
    assert_eq!(world.num_inline_models(), 2);
    assert_eq!(
        world.inline_model_bounds(1),
        Some((Vec3::new(-32.0, -8.0, -32.0), Vec3::new(32.0, 8.0, 32.0)))
    );

    // Inline model *1 placed at (200, 0, 64) rotated +90 deg around Z:
    // local X [-32, 32] maps to world Y [-32, 32]; local Y [-8, 8] maps to world X [-8, 8].
    let origin = Vec3::new(200.0, 0.0, 64.0);
    let angles = Vec3::new(0.0, 90.0, 0.0);

    let tr = world.transformed_box_trace(
        Vec3::new(100.0, 0.0, 64.0),
        Vec3::new(300.0, 0.0, 64.0),
        Vec3::ZERO,
        Vec3::ZERO,
        1,
        MASK_SOLID,
        origin,
        angles,
    );
    assert!(tr.fraction < 1.0);
    assert!((tr.end_pos.x - (192.0 - SURFACE_CLIP_EPSILON)).abs() < 1e-3);
    assert!((tr.plane_normal - (-Vec3::X)).length() < 1e-3);

    assert_eq!(
        world.transformed_point_contents(Vec3::new(200.0, 24.0, 64.0), 1, origin, angles),
        CONTENTS_SOLID
    );
    assert_eq!(
        world.transformed_point_contents(Vec3::new(224.0, 0.0, 64.0), 1, origin, angles),
        0
    );

    // Link inline model entity #42 and trace world + entities.
    let door = LinkedEntity::with_world_bounds(
        42,
        origin,
        angles,
        Vec3::new(-32.0, -8.0, -32.0),
        Vec3::new(32.0, 8.0, 32.0),
        CONTENTS_SOLID,
        Some(1),
        ENTITYNUM_NONE,
    );
    world.link_entity(door);
    assert_eq!(
        world.entities_in_box(
            Vec3::new(150.0, -50.0, 0.0),
            Vec3::new(250.0, 50.0, 128.0),
            8
        ),
        vec![42]
    );

    let ent_hit = world.trace_world_and_entities(
        Vec3::new(100.0, 0.0, 64.0),
        Vec3::new(300.0, 0.0, 64.0),
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_SOLID,
        false,
    );
    assert_eq!(ent_hit.entity_num, 42);
    assert!((ent_hit.end_pos.x - (192.0 - SURFACE_CLIP_EPSILON)).abs() < 1e-3);

    let ignored = world.trace_world_and_entities(
        Vec3::new(100.0, 0.0, 64.0),
        Vec3::new(300.0, 0.0, 64.0),
        Vec3::ZERO,
        Vec3::ZERO,
        42,
        MASK_SOLID,
        false,
    );
    assert_eq!(ignored.fraction, 1.0);
    assert_eq!(ignored.entity_num, ENTITYNUM_NONE);

    world.unlink_entity(42);
    assert!(world.linked_entity(42).is_none());

    // Reference-counted area portal flood fill & inverted areamask bits.
    let p0 = Vec3::new(-100.0, 0.0, 32.0);
    let p1 = Vec3::new(100.0, 0.0, 32.0);
    assert!(!world.areas_connected(0, 1));
    assert!(!world.in_pvs(p0, p1));

    let mut bits = [0_u8; 4];
    assert_eq!(world.write_area_bits(0, &mut bits), 1);
    assert_eq!(bits[0] & 0b01, 0); // area 0 visible
    assert_ne!(bits[0] & 0b10, 0); // area 1 occluded

    // Open twice -> requires two closes to disconnect.
    world.adjust_area_portal_state(0, 1, true);
    world.adjust_area_portal_state(0, 1, true);
    assert!(world.areas_connected(0, 1));
    assert!(world.in_pvs(p0, p1));
    world.write_area_bits(0, &mut bits);
    assert_eq!(bits[0] & 0b11, 0);

    world.adjust_area_portal_state(0, 1, false);
    assert!(world.areas_connected(0, 1));
    world.adjust_area_portal_state(0, 1, false);
    assert!(!world.areas_connected(0, 1));
    assert!(!world.in_pvs(p0, p1));
}

#[test]
fn heightfield_dda_and_mip_pyramid_match_brute_force() {
    let res = 65_u32; // 64x64 quads -> 2 coarse max_z mip levels (16x16 and 4x4)
    let min_z = 0.0_f32;
    let max_z = 320.0_f32;
    let mut samples = Vec::with_capacity((res * res) as usize);
    for gy in 0..res {
        let y = -1024.0 + (gy as f32) * (2048.0 / (res - 1) as f32);
        for gx in 0..res {
            let x = -1024.0 + (gx as f32) * (2048.0 / (res - 1) as f32);
            // Keep y < -512 low (valley <= 40) and build rolling hills elsewhere up to ~280.
            let z = if y < -512.0 {
                20.0 + 15.0 * (x * 0.005).sin()
            } else {
                120.0
                    + 90.0 * (x * 0.0045).sin() * (y * 0.0045).cos()
                    + 50.0 * ((x + y) * 0.003).cos()
            };
            let norm = ((z - min_z) / (max_z - min_z)).clamp(0.0, 1.0);
            samples.push((norm * f32::from(u16::MAX)).round() as u16);
        }
    }
    let tile = EgwHeightfieldTile {
        origin_xy: [-1024.0, -1024.0],
        tile_size: 2048.0,
        resolution: res,
        min_z,
        max_z,
        height_path: "maps/test/hills.ehf".to_owned(),
        splat_path: None,
        surface_flags: SURF_GRASS,
        material_layers: vec!["grass".to_owned()],
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z,
        max_z,
        samples,
    };
    let collider = super::EgwHeightfieldCollider::from_entry(EgwHeightfieldData::new(tile, data))
        .expect("valid heightfield collider");
    assert_eq!(collider.mip_levels.len(), 2);

    let rays: [(&str, Vec3, Vec3, Vec3, Vec3, bool); 13] = [
        // Diagonal rays in all 4 quadrants
        (
            "diag +X+Y",
            Vec3::new(-900.0, -900.0, 260.0),
            Vec3::new(900.0, 900.0, 20.0),
            Vec3::ZERO,
            Vec3::ZERO,
            false,
        ),
        (
            "diag -X-Y",
            Vec3::new(900.0, 900.0, 260.0),
            Vec3::new(-900.0, -900.0, 10.0),
            Vec3::ZERO,
            Vec3::ZERO,
            false,
        ),
        (
            "diag -X+Y",
            Vec3::new(900.0, -900.0, 240.0),
            Vec3::new(-900.0, 900.0, 20.0),
            Vec3::ZERO,
            Vec3::ZERO,
            false,
        ),
        (
            "diag +X-Y",
            Vec3::new(-900.0, 900.0, 240.0),
            Vec3::new(900.0, -900.0, 10.0),
            Vec3::ZERO,
            Vec3::ZERO,
            false,
        ),
        // Vertical interior & boundary rays
        (
            "vertical interior",
            Vec3::new(128.0, 256.0, 350.0),
            Vec3::new(128.0, 256.0, -20.0),
            Vec3::ZERO,
            Vec3::ZERO,
            false,
        ),
        (
            "vertical max border",
            Vec3::new(1024.0, 1024.0, 350.0),
            Vec3::new(1024.0, 1024.0, -20.0),
            Vec3::ZERO,
            Vec3::ZERO,
            false,
        ),
        // Axis-aligned rays
        (
            "axis +X",
            Vec3::new(-1200.0, 100.0, 150.0),
            Vec3::new(1200.0, 100.0, 150.0),
            Vec3::ZERO,
            Vec3::ZERO,
            false,
        ),
        (
            "axis -Y",
            Vec3::new(200.0, 1200.0, 160.0),
            Vec3::new(200.0, -1200.0, 80.0),
            Vec3::ZERO,
            Vec3::ZERO,
            false,
        ),
        // Swept player capsule
        (
            "swept capsule",
            Vec3::new(-700.0, -200.0, 280.0),
            Vec3::new(700.0, 600.0, 40.0),
            STAND_MINS,
            STAND_MAXS,
            true,
        ),
        // Oversized vehicle hull box spanning multiple quads/coarse blocks
        (
            "swept tank hull",
            Vec3::new(-800.0, -300.0, 260.0),
            Vec3::new(800.0, 500.0, 60.0),
            Vec3::new(-96.0, -56.0, 0.0),
            Vec3::new(96.0, 56.0, 68.0),
            false,
        ),
        // Elevated ray over low valley (skipped by coarse max_z pyramid)
        (
            "elevated valley miss",
            Vec3::new(-950.0, -800.0, 120.0),
            Vec3::new(950.0, -700.0, 120.0),
            Vec3::splat(-8.0),
            Vec3::splat(8.0),
            false,
        ),
        // High elevated ray above whole tile
        (
            "elevated sky miss",
            Vec3::new(-1200.0, -1200.0, 400.0),
            Vec3::new(1200.0, 1200.0, 380.0),
            Vec3::ZERO,
            Vec3::ZERO,
            false,
        ),
        // Outside-to-outside diagonal ray crossing the tile
        (
            "outside to outside",
            Vec3::new(-1600.0, -1400.0, 260.0),
            Vec3::new(1600.0, 1400.0, 30.0),
            Vec3::splat(-12.0),
            Vec3::splat(12.0),
            false,
        ),
    ];

    for (label, start, end, mins, maxs, capsule) in rays {
        let offset = (mins + maxs) * 0.5;
        let size_mins = mins - offset;
        let size_maxs = maxs - offset;
        let sphere = capsule.then(|| crate::clipmap::TraceSphere::from_symmetric_size(size_maxs));
        let tw = super::EgwTraceWork::with_sphere(
            start + offset,
            end + offset,
            size_mins,
            size_maxs,
            MASK_SOLID,
            sphere,
        );

        let mut dda = crate::clipmap::TraceResult::clear(end);
        let mut brute = crate::clipmap::TraceResult::clear(end);
        collider.trace(&tw, &mut dda);
        collider.trace_brute_force(&tw, &mut brute);

        assert!(
            (dda.fraction - brute.fraction).abs() <= 1e-6,
            "{label}: fraction mismatch dda={} vs brute={}",
            dda.fraction,
            brute.fraction
        );
        assert_eq!(dda.start_solid, brute.start_solid, "{label}: start_solid");
        assert_eq!(dda.all_solid, brute.all_solid, "{label}: all_solid");
        assert_eq!(dda.contents, brute.contents, "{label}: contents");
        assert_eq!(
            dda.surface_flags, brute.surface_flags,
            "{label}: surface_flags"
        );
        if brute.fraction < 1.0 {
            assert!(
                (dda.plane_normal - brute.plane_normal).length() <= 1e-4,
                "{label}: normal mismatch dda={:?} vs brute={:?}",
                dda.plane_normal,
                brute.plane_normal
            );
        }
    }

    // Degenerate NaN / Inf inputs must safely no-op without panic or hang.
    for bad_end in [
        Vec3::new(f32::NAN, 0.0, 0.0),
        Vec3::new(f32::INFINITY, 0.0, 0.0),
        Vec3::new(0.0, f32::NEG_INFINITY, 0.0),
    ] {
        let tw = super::EgwTraceWork::with_sphere(
            Vec3::new(0.0, 0.0, 200.0),
            bad_end,
            Vec3::ZERO,
            Vec3::ZERO,
            MASK_SOLID,
            None,
        );
        let mut tr = crate::clipmap::TraceResult::clear(bad_end);
        collider.trace(&tw, &mut tr);
        assert_eq!(tr.fraction, 1.0);
    }
}

#[test]
fn spatial_grid_2d_dda_and_entity_index_queries() {
    let mut manifest = base_manifest();
    // Two walls along the +X/+Y diagonal: near wall at (200, 200), far wall at (900, 900).
    manifest.collision_brushes.push(make_box_brush(
        Vec3::new(160.0, 160.0, 0.0),
        Vec3::new(240.0, 240.0, 128.0),
        CONTENTS_SOLID,
        SURF_METAL,
    ));
    manifest.collision_brushes.push(make_box_brush(
        Vec3::new(860.0, 860.0, 0.0),
        Vec3::new(940.0, 940.0, 128.0),
        CONTENTS_SOLID,
        SURF_GRASS,
    ));

    let mut world = EgwCollisionWorld::from_manifest(&manifest, Vec::new());

    // Forward diagonal ray hits near wall (SURF_METAL); reverse hits far wall (SURF_GRASS).
    let fwd = world.box_trace(
        Vec3::new(-400.0, -400.0, 64.0),
        Vec3::new(1200.0, 1200.0, 64.0),
        Vec3::splat(-8.0),
        Vec3::splat(8.0),
        0,
        MASK_SOLID,
    );
    assert!(fwd.fraction < 0.5);
    assert_eq!(fwd.surface_flags, SURF_METAL);

    let rev = world.box_trace(
        Vec3::new(1200.0, 1200.0, 64.0),
        Vec3::new(-400.0, -400.0, 64.0),
        Vec3::splat(-8.0),
        Vec3::splat(8.0),
        0,
        MASK_SOLID,
    );
    assert!(rev.fraction < 0.5);
    assert_eq!(rev.surface_flags, SURF_GRASS);

    // Linked entity spatial index + zero-alloc `entities_in_box_into` scratch reuse.
    let e1 = LinkedEntity::with_world_bounds(
        12,
        Vec3::new(-200.0, -200.0, 64.0),
        Vec3::ZERO,
        Vec3::splat(-24.0),
        Vec3::splat(24.0),
        crate::contents::CONTENTS_BODY,
        None,
        ENTITYNUM_NONE,
    );
    let e2 = LinkedEntity::with_world_bounds(
        4,
        Vec3::new(-180.0, -180.0, 64.0),
        Vec3::ZERO,
        Vec3::splat(-24.0),
        Vec3::splat(24.0),
        crate::contents::CONTENTS_BODY,
        None,
        ENTITYNUM_NONE,
    );
    world.link_entity(e1);
    world.link_entity(e2);

    let mut scratch = vec![777];
    world.entities_in_box_into(
        Vec3::new(-250.0, -250.0, 0.0),
        Vec3::new(-100.0, -100.0, 128.0),
        &mut scratch,
        8,
    );
    assert_eq!(scratch, vec![4, 12]);
    world.entities_in_box_into(
        Vec3::new(-250.0, -250.0, 0.0),
        Vec3::new(-100.0, -100.0, 128.0),
        &mut scratch,
        1,
    );
    assert_eq!(scratch, vec![4]);

    let ent_tr = world.trace_world_and_entities(
        Vec3::new(-400.0, -400.0, 64.0),
        Vec3::new(1200.0, 1200.0, 64.0),
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        crate::contents::MASK_SHOT,
        false,
    );
    assert_eq!(ent_tr.entity_num, 12);
    assert!(ent_tr.fraction < fwd.fraction);
}

fn single_box_ibsp_world(mins: Vec3, maxs: Vec3, contents: u32) -> IbspCollisionWorld {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspLeaf, BspMap, BspModel, BspPlane,
        BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };

    let planes = vec![
        BspPlane {
            normal: Vec3::NEG_X,
            dist: -mins.x,
        },
        BspPlane {
            normal: Vec3::X,
            dist: maxs.x,
        },
        BspPlane {
            normal: Vec3::NEG_Y,
            dist: -mins.y,
        },
        BspPlane {
            normal: Vec3::Y,
            dist: maxs.y,
        },
        BspPlane {
            normal: Vec3::NEG_Z,
            dist: -mins.z,
        },
        BspPlane {
            normal: Vec3::Z,
            dist: maxs.z,
        },
    ];
    let brush_sides: Vec<BspBrushSide> = (0..6)
        .map(|plane_num| BspBrushSide {
            plane_num,
            shader_num: 0,
        })
        .collect();
    let bsp = BspMap {
        header: etgold_bsp::BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders: vec![BspShader {
            name: "textures/prefab/wall".to_owned(),
            surface_flags: 0,
            content_flags: contents as i32,
        }],
        planes,
        nodes: Vec::new(),
        leaves: vec![BspLeaf {
            cluster: 0,
            area: 0,
            mins: [mins.x as i32, mins.y as i32, mins.z as i32],
            maxs: [maxs.x as i32, maxs.y as i32, maxs.z as i32],
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 1,
        }],
        leaf_faces: Vec::new(),
        leaf_brushes: vec![0],
        models: vec![BspModel {
            mins,
            maxs,
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes: 1,
        }],
        brushes: vec![BspBrush {
            first_side: 0,
            num_sides: 6,
            shader_num: 0,
        }],
        brush_sides,
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    };
    IbspCollisionWorld::from_bsp(&bsp, "")
}

#[test]
fn bsp_prefab_collider_transforms_traces_normals_and_point_contents() {
    let local_mins = Vec3::new(-32.0, -64.0, 0.0);
    let local_maxs = Vec3::new(32.0, 64.0, 128.0);
    let ibsp = single_box_ibsp_world(local_mins, local_maxs, CONTENTS_SOLID);

    // Place prefab at (1000, 500, 100) rotated +90 deg yaw so local +X faces world +Y.
    let origin = Vec3::new(1000.0, 500.0, 100.0);
    let angles_deg = Vec3::new(0.0, 90.0, 0.0);
    let prefab = EgwBspPrefabCollider::new(origin, angles_deg, -1, ibsp);
    let world = EgwCollisionWorld::empty().with_bsp_prefabs([prefab]);
    assert_eq!(world.bsp_prefab_count(), 1);

    // Local X [-32, 32] rotates onto world Y [500-32, 500+32] = [468, 532].
    // Local Y [-64, 64] rotates onto world X [1000-64, 1000+64] = [936, 1064].
    // Sweep along -Y from (1000, 700, 164) to (1000, 400, 164): hits +Y face at y = 532.
    let hit = world.box_trace(
        Vec3::new(1000.0, 700.0, 164.0),
        Vec3::new(1000.0, 400.0, 164.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        CONTENTS_SOLID,
    );
    assert!(hit.fraction < 1.0, "expected trace to hit rotated prefab");
    assert!(
        (hit.end_pos.y - 532.0).abs() < 0.5,
        "end_pos.y={} expected ~532",
        hit.end_pos.y
    );
    assert!(
        hit.plane_normal.y > 0.99 && hit.plane_normal.x.abs() < 1e-3,
        "expected world +Y normal, got {:?}",
        hit.plane_normal
    );
    assert_eq!(hit.entity_num, ENTITYNUM_WORLD);

    // Capsule trace against the rotated prefab also hits cleanly.
    let cap = world.capsule_trace(
        Vec3::new(1000.0, 700.0, 164.0),
        Vec3::new(1000.0, 400.0, 164.0),
        Vec3::new(-16.0, -16.0, -24.0),
        Vec3::new(16.0, 16.0, 24.0),
        0,
        CONTENTS_SOLID,
    );
    assert!(cap.fraction < 1.0);
    assert!((cap.end_pos.y - 548.0).abs() < 0.5);

    // Miss outside rotated footprint (x = 1050 is inside rotated [-64, 64] = [936, 1064],
    // whereas y = 550 is outside [468, 532]).
    assert_eq!(
        world.point_contents(Vec3::new(1050.0, 500.0, 164.0), 0),
        CONTENTS_SOLID
    );
    assert_eq!(world.point_contents(Vec3::new(1000.0, 550.0, 164.0), 0), 0);
    assert_eq!(world.point_contents(Vec3::new(900.0, 500.0, 164.0), 0), 0);

    let miss = world.box_trace(
        Vec3::new(1000.0, 700.0, 164.0),
        Vec3::new(1000.0, 560.0, 164.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        CONTENTS_SOLID,
    );
    assert_eq!(miss.fraction, 1.0);
}

#[test]
fn per_splat_layer_terrain_traces_return_distinct_surface_flags_and_footsteps() {
    // 17x17 flat tile over [-512, 512]^2 with a 4x4 RGBA splat map split into 4 biomes:
    //   SW (u<0.5, v<0.5): layer 0 = grass  (SURF_GRASS)
    //   SE (u>=0.5, v<0.5): layer 1 = road   (SURF_GRAVEL)
    //   NW (u<0.5, v>=0.5): layer 2 = rock   (SURF_RUBBLE -> FOOTSTEP_NORMAL)
    //   NE (u>=0.5, v>=0.5): layer 3 = snow  (SURF_SNOW)
    let res = 17_u32;
    let tile = EgwHeightfieldTile {
        origin_xy: [-512.0, -512.0],
        tile_size: 1024.0,
        resolution: res,
        min_z: 0.0,
        max_z: 256.0,
        height_path: "maps/test/biomes.ehf".to_owned(),
        splat_path: Some("maps/test/biomes_splat.png".to_owned()),
        surface_flags: SURF_METAL,
        material_layers: vec![
            "grass".to_owned(),
            "road".to_owned(),
            "rock".to_owned(),
            "snow".to_owned(),
        ],
        layer_surface_flags: vec![SURF_GRASS, SURF_GRAVEL, SURF_RUBBLE, SURF_SNOW],
    };
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z: 0.0,
        max_z: 256.0,
        samples: vec![0; (res * res) as usize],
    };

    let mut rgba = Vec::with_capacity(4 * 4 * 4);
    for y in 0..4 {
        for x in 0..4 {
            let px = match (x >= 2, y >= 2) {
                (false, false) => [240_u8, 10, 5, 0],
                (true, false) => [15, 230, 10, 0],
                (false, true) => [10, 20, 225, 0],
                (true, true) => [0, 10, 20, 225],
            };
            rgba.extend_from_slice(&px);
        }
    }

    let mut manifest = base_manifest();
    manifest.tiles.push(tile.clone());
    let hf = EgwHeightfieldData::new(tile, data).with_rgba_splat(4, 4, &rgba, 4);
    let world = EgwCollisionWorld::from_manifest(&manifest, vec![hf]);

    let cases = [
        (-256.0_f32, -256.0_f32, SURF_GRASS, FOOTSTEP_GRASS),
        (256.0, -256.0, SURF_GRAVEL, FOOTSTEP_GRAVEL),
        (-256.0, 256.0, SURF_RUBBLE, FOOTSTEP_NORMAL),
        (256.0, 256.0, SURF_SNOW, FOOTSTEP_SNOW),
    ];

    for (x, y, expected_flags, expected_step) in cases {
        assert_eq!(world.terrain_surface_flags_at(x, y), Some(expected_flags));

        let start = Vec3::new(x, y, 64.0);
        let end = Vec3::new(x, y, -32.0);
        let ray = world.box_trace(start, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_SOLID);
        assert!(ray.fraction < 1.0);
        assert_eq!(ray.surface_flags, expected_flags);
        assert_eq!(footstep_for_surface(ray.surface_flags), expected_step);

        let cap = world.capsule_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
        assert!(cap.fraction < 1.0);
        assert_eq!(cap.surface_flags, expected_flags);
        assert_eq!(footstep_for_surface(cap.surface_flags), expected_step);
    }
}

#[test]
fn per_splat_layer_inherits_material_surface_flags_and_falls_back_when_absent() {
    let res = 9_u32;
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z: 0.0,
        max_z: 128.0,
        samples: vec![0; (res * res) as usize],
    };
    let tile = EgwHeightfieldTile {
        origin_xy: [0.0, 0.0],
        tile_size: 512.0,
        resolution: res,
        min_z: 0.0,
        max_z: 128.0,
        height_path: "maps/test/fallback.ehf".to_owned(),
        splat_path: None,
        surface_flags: SURF_GRAVEL,
        material_layers: vec!["grass".to_owned(), "snow".to_owned()],
        layer_surface_flags: Vec::new(),
    };

    let mut manifest = base_manifest();
    manifest.tiles.push(tile.clone());
    manifest.materials = vec![
        EgwMaterialRef {
            name: "grass".to_owned(),
            ktx2_path: None,
            fallback_path: "textures/terrain/grass.tga".to_owned(),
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
            fallback_path: "textures/terrain/snow.tga".to_owned(),
            normal_ktx2_path: None,
            normal_fallback_path: None,
            orm_ktx2_path: None,
            orm_fallback_path: None,
            surface_flags: SURF_SNOW,
            uv_world_size: None,
        },
    ];

    // 1. Without splat data attached, trace falls back cleanly to `tile.surface_flags`.
    let mut world =
        EgwCollisionWorld::from_manifest(&manifest, vec![EgwHeightfieldData::new(tile, data)]);
    let hit = world.box_trace(
        Vec3::new(128.0, 128.0, 64.0),
        Vec3::new(128.0, 128.0, -32.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    assert_eq!(hit.surface_flags, SURF_GRAVEL);

    // 2. Attaching splat layers activates material-inherited SURF_* flags, and an out-of-range
    //    layer index (3) still falls back safely to `tile.surface_flags`.
    let splat =
        EgwTileSplatLayers::from_dominant_layers(2, 2, vec![0, 1, 3, 1]).expect("valid 2x2 splat");
    assert!(world.set_tile_splat_layers(0, splat));
    assert_eq!(
        world.terrain_surface_flags_at(128.0, 128.0),
        Some(SURF_GRASS)
    );
    assert_eq!(
        world.terrain_surface_flags_at(384.0, 128.0),
        Some(SURF_SNOW)
    );
    assert_eq!(
        world.terrain_surface_flags_at(128.0, 384.0),
        Some(SURF_GRAVEL)
    );
}

#[test]
fn tile_splat_layers_rgba_downsampling_and_esl_codec_round_trip() {
    // 4x4 RGBA splat downsampled to 2x2: each 2x2 quadrant has a distinct dominant channel.
    let mut rgba = Vec::with_capacity(4 * 4 * 4);
    for y in 0..4 {
        for x in 0..4 {
            let px = match (x >= 2, y >= 2) {
                (false, false) => [200_u8, 20, 0, 0],
                (true, false) => [10, 210, 0, 0],
                (false, true) => [0, 10, 220, 0],
                (true, true) => [0, 0, 10, 230],
            };
            rgba.extend_from_slice(&px);
        }
    }
    let down =
        EgwTileSplatLayers::from_rgba_downsampled(4, 4, &rgba, 4, 2).expect("valid downsample");
    assert_eq!((down.width, down.height), (2, 2));
    assert_eq!(down.dominant_layer, vec![0, 1, 2, 3]);

    // Round-trip compact ESL1 binary encoding.
    let encoded = down.encode_esl();
    let decoded = EgwTileSplatLayers::decode_esl(&encoded).expect("valid esl");
    assert_eq!(decoded, down);

    // Corrupt / truncated / oversized inputs return None without panicking.
    assert!(EgwTileSplatLayers::decode_esl(&encoded[..8]).is_none());
    let mut bad_magic = encoded;
    bad_magic[0] = b'X';
    assert!(EgwTileSplatLayers::decode_esl(&bad_magic).is_none());
    let bad_rgba = EgwTileSplatLayers::from_rgba(4, 4, &rgba[..12], 4);
    assert!(bad_rgba.is_none());
    let bad_dims = EgwTileSplatLayers::from_dominant_layers(0, 4, Vec::new());
    assert!(bad_dims.is_none());
}

#[test]
fn heightfield_cutout_mask_lets_traces_pass_through_hole_while_neighbors_stay_solid() {
    // 17x17 flat tile (16x16 quads, exercises mip-pyramid traversal) over [0..1024]^2 at z=64.
    // Each quad is 64x64 Quake units.
    let res = 17_u32;
    let tile = EgwHeightfieldTile {
        origin_xy: [0.0, 0.0],
        tile_size: 1024.0,
        resolution: res,
        min_z: 0.0,
        max_z: 128.0,
        height_path: "maps/bunker/tile_0.ehf".to_owned(),
        splat_path: None,
        surface_flags: SURF_GRASS,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z: 0.0,
        max_z: 128.0,
        // Midpoint ~32768 -> flat ground at z ~= 64.0.
        samples: vec![32768; (res * res) as usize],
    };

    // Punch a 4x4 bunker entrance hole at quads cx=6..10, cy=6..10 (world x,y in [384..640]).
    let mut mask = EgwHeightfieldCutoutMask::new(res - 1, res - 1).expect("mask");
    for cy in 6..10 {
        for cx in 6..10 {
            mask.set_cell_cutout(cx, cy, true);
        }
    }
    let ecm1 = mask.encode_ecm1();

    let mut manifest = base_manifest();
    manifest.world_mins = [0.0, 0.0, -128.0];
    manifest.world_maxs = [1024.0, 1024.0, 256.0];
    manifest.tiles = vec![tile.clone()];

    let hf = EgwHeightfieldData::new(tile.clone(), data.clone()).with_ecm1_cutout(&ecm1);
    let world = EgwCollisionWorld::from_manifest(&manifest, vec![hf]);

    // 1. Ray, infantry standing box, capsule, and zero-length position test pass straight
    //    through the center of the cutout hole (512, 512) without colliding.
    let hole_ray = world.box_trace(
        Vec3::new(512.0, 512.0, 160.0),
        Vec3::new(512.0, 512.0, -32.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    assert_eq!(hole_ray.fraction, 1.0);
    assert!(!hole_ray.start_solid && !hole_ray.all_solid);

    let hole_box = world.box_trace(
        Vec3::new(512.0, 512.0, 160.0),
        Vec3::new(512.0, 512.0, -32.0),
        Vec3::new(-18.0, -18.0, -24.0),
        Vec3::new(18.0, 18.0, 48.0),
        0,
        MASK_SOLID,
    );
    assert_eq!(hole_box.fraction, 1.0);
    assert!(!hole_box.start_solid && !hole_box.all_solid);

    let hole_capsule = world.capsule_trace(
        Vec3::new(512.0, 512.0, 160.0),
        Vec3::new(512.0, 512.0, -32.0),
        Vec3::new(-18.0, -18.0, -24.0),
        Vec3::new(18.0, 18.0, 48.0),
        0,
        MASK_SOLID,
    );
    assert_eq!(hole_capsule.fraction, 1.0);

    let hole_pos_test = world.box_trace(
        Vec3::new(512.0, 512.0, 32.0),
        Vec3::new(512.0, 512.0, 32.0),
        Vec3::new(-18.0, -18.0, -24.0),
        Vec3::new(18.0, 18.0, 48.0),
        0,
        MASK_SOLID,
    );
    assert!(!hole_pos_test.start_solid && !hole_pos_test.all_solid);

    // point_contents and terrain_surface_flags_at treat the cutout hole as empty air.
    assert_eq!(
        world.point_contents(Vec3::new(512.0, 512.0, 32.0), 0) & CONTENTS_SOLID,
        0
    );
    assert_eq!(world.terrain_surface_flags_at(512.0, 512.0), None);

    // 2. Solid neighboring cells outside the hole still collide accurately and report solid.
    let solid_hit = world.box_trace(
        Vec3::new(160.0, 160.0, 160.0),
        Vec3::new(160.0, 160.0, -32.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    assert!(solid_hit.fraction < 1.0);
    assert!((solid_hit.end_pos.z - 64.0).abs() < 0.25);
    assert_eq!(solid_hit.surface_flags, SURF_GRASS);
    assert_ne!(
        world.point_contents(Vec3::new(160.0, 160.0, 32.0), 0) & CONTENTS_SOLID,
        0
    );
    assert_eq!(
        world.terrain_surface_flags_at(160.0, 160.0),
        Some(SURF_GRASS)
    );

    // 3. Mip-pyramid trace and brute-force trace match identically across the hole boundary.
    let collider = super::EgwHeightfieldCollider::from_entry(
        EgwHeightfieldData::new(tile.clone(), data.clone()).with_cutout_mask(mask),
    )
    .expect("collider");
    let tw = super::EgwTraceWork::with_sphere(
        Vec3::new(320.0, 512.0, 128.0),
        Vec3::new(704.0, 512.0, 0.0),
        Vec3::ZERO,
        Vec3::ZERO,
        MASK_SOLID,
        None,
    );
    let mut fast = TraceResult::clear(tw.end);
    let mut brute = TraceResult::clear(tw.end);
    collider.trace(&tw, &mut fast);
    collider.trace_brute_force(&tw, &mut brute);
    assert!((fast.fraction - brute.fraction).abs() < 1e-5);

    // 4. Malformed ECM1 bytes degrade gracefully to solid terrain without panicking.
    let bad_hf = EgwHeightfieldData::new(tile, data).with_ecm1_cutout(b"BAD!");
    assert!(bad_hf.cutout_mask.is_none());
    let solid_world = EgwCollisionWorld::from_manifest(&manifest, vec![bad_hf]);
    assert_ne!(
        solid_world.point_contents(Vec3::new(512.0, 512.0, 32.0), 0) & CONTENTS_SOLID,
        0
    );
}

#[test]
fn pmove_heightfield_sharp_spike_has_no_phantom_solid_trap() {
    // 17x17 heightfield over [-512, 512]^2 (64u cell spacing, matching Iron Valley) with a
    // sharp single-vertex pyramid spike at (64, 64, 80) rising out of flat z = 0 ground.
    let res = 17_u32;
    let min_z = 0.0_f32;
    let max_z = 128.0_f32;
    let mut samples = vec![0_u16; (res * res) as usize];
    let spike_gx = 9_usize; // -512 + 9 * 64 = +64
    let spike_gy = 9_usize;
    let spike_z = 80.0_f32;
    samples[spike_gy * res as usize + spike_gx] =
        ((spike_z - min_z) / (max_z - min_z) * f32::from(u16::MAX)).round() as u16;

    let tile = EgwHeightfieldTile {
        origin_xy: [-512.0, -512.0],
        tile_size: 1024.0,
        resolution: res,
        min_z,
        max_z,
        height_path: "maps/test/spike.ehf".to_owned(),
        splat_path: None,
        surface_flags: SURF_GRASS,
        material_layers: vec!["grass".to_owned()],
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z,
        max_z,
        samples,
    };
    let mut manifest = base_manifest();
    manifest.tiles.push(tile.clone());
    let world =
        EgwCollisionWorld::from_manifest(&manifest, vec![EgwHeightfieldData::new(tile, data)]);

    // Standing boxes on the lower slopes next to sloped diagonal and axial ridge edges must NOT
    // be falsely flagged as `start_solid` / `all_solid` by adjacent unbeveled triangle prisms.
    for pos in [
        Vec3::new(10.0, 20.0, 24.0 + 35.1),
        Vec3::new(110.0, 80.0, 24.0 + 45.1),
        Vec3::new(80.0, 110.0, 24.0 + 45.1),
        Vec3::new(110.0, 18.0, 24.0 + 25.1),
    ] {
        let tr = world.box_trace(pos, pos, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
        assert!(
            !tr.start_solid && !tr.all_solid,
            "phantom solid trap at {pos:?}: start_solid={} all_solid={}",
            tr.start_solid,
            tr.all_solid
        );
    }

    // Walk straight into the spike from all four cardinal/diagonal directions, then back away
    // without jumping: the player must never get trapped in solid terrain.
    let config = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };
    let approaches = [
        (Vec3::new(-40.0, 20.0, 25.0), 0.0_f32), // +X into west flank
        (Vec3::new(168.0, 80.0, 25.0), 180.0_f32), // -X into east flank
        (Vec3::new(40.0, -40.0, 25.0), 90.0_f32), // +Y into south flank
        (Vec3::new(80.0, 168.0, 25.0), -90.0_f32), // -Y into north flank
        (Vec3::new(-30.0, -30.0, 25.0), 45.0_f32), // diagonal into SW crest
    ];
    for (start, yaw) in approaches {
        let mut ps = PmovePlayerState {
            origin: start,
            ..PmovePlayerState::default()
        };
        let mut t = 0_i32;
        // Push into the spike for 120 ticks (~1s).
        for _ in 0..120 {
            t += 8;
            let input = PmoveInput {
                server_time: t,
                forward_move: 127,
                angles: Vec3::new(0.0, yaw, 0.0),
                ..PmoveInput::default()
            };
            pmove(&mut ps, &input, &world, &config);
        }
        let near_spike = ps.origin;
        // Now back straight out with no jumping: must move freely away from the spike.
        for _ in 0..120 {
            t += 8;
            let input = PmoveInput {
                server_time: t,
                forward_move: -127,
                angles: Vec3::new(0.0, yaw, 0.0),
                ..PmoveInput::default()
            };
            pmove(&mut ps, &input, &world, &config);
        }
        let retreated = (ps.origin - near_spike).truncate().length();
        assert!(
            retreated > 100.0,
            "player trapped near spike from {start:?} (yaw {yaw}): stuck at {near_spike:?} -> {:?} \
             (moved {retreated:.1}u)",
            ps.origin
        );
    }
}
