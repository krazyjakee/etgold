use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspMap, BspModel, BspNode,
    BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
};
use glam::Vec3;

use super::{
    CollisionWorld, IbspCollisionWorld, LinkedEntity, MAX_AREA_PORTALS, MAX_MAP_AREA_BYTES,
};
use crate::contents::{
    CONTENTS_BODY, CONTENTS_SOLID, CONTENTS_WATER, ENTITYNUM_NONE, ENTITYNUM_WORLD, MASK_SHOT,
    MASK_SOLID,
};
use crate::pmove::PmoveWorld;

fn make_axial_box_brush(
    planes: &mut Vec<BspPlane>,
    brush_sides: &mut Vec<BspBrushSide>,
    brushes: &mut Vec<BspBrush>,
    mins: Vec3,
    maxs: Vec3,
    shader_num: i32,
) -> i32 {
    let first_side = brush_sides.len() as i32;
    let faces = [
        (Vec3::X, maxs.x),
        (-Vec3::X, -mins.x),
        (Vec3::Y, maxs.y),
        (-Vec3::Y, -mins.y),
        (Vec3::Z, maxs.z),
        (-Vec3::Z, -mins.z),
    ];
    for (normal, dist) in faces {
        let plane_num = planes.len() as i32;
        planes.push(BspPlane { normal, dist });
        brush_sides.push(BspBrushSide {
            plane_num,
            shader_num,
        });
    }
    let brush_idx = brushes.len() as i32;
    brushes.push(BspBrush {
        first_side,
        num_sides: 6,
        shader_num,
    });
    brush_idx
}

/// Build a synthetic 3-leaf BSP split by `x = 0` and `x = 100`:
/// - Leaf 0 (`x < 0`): cluster 0, area 0
/// - Leaf 1 (`0 <= x < 100`): cluster 1, area 1
/// - Leaf 2 (`x >= 100`): cluster 2, area 2
///
/// Includes a solid world floor brush (`z in [-64, 0]`) and inline model `*1` (`[-16, -8, -8]`
/// to `[16, 8, 8]`, solid) plus inline model `*2` (`[-10, -10, -10]` to `[10, 10, 10]`, water).
fn make_three_area_bsp(vis_data: BspVisData) -> BspMap {
    let shaders = vec![
        BspShader {
            name: "textures/test/solid".to_owned(),
            surface_flags: 0,
            content_flags: CONTENTS_SOLID as i32,
        },
        BspShader {
            name: "textures/test/water".to_owned(),
            surface_flags: 0,
            content_flags: CONTENTS_WATER as i32,
        },
    ];

    // Plane 0: x = 0, Plane 1: x = 100
    let mut planes = vec![
        BspPlane {
            normal: Vec3::X,
            dist: 0.0,
        },
        BspPlane {
            normal: Vec3::X,
            dist: 100.0,
        },
    ];
    let mut brush_sides = Vec::new();
    let mut brushes = Vec::new();

    // World brush 0: solid floor z in [-64, 0].
    let floor_brush = make_axial_box_brush(
        &mut planes,
        &mut brush_sides,
        &mut brushes,
        Vec3::new(-512.0, -512.0, -64.0),
        Vec3::new(512.0, 512.0, 0.0),
        0,
    );

    // Inline model *1: asymmetric box (32x16x16) to make 90-degree rotation observable.
    let door_mins = Vec3::new(-16.0, -8.0, -8.0);
    let door_maxs = Vec3::new(16.0, 8.0, 8.0);
    let door_brush = make_axial_box_brush(
        &mut planes,
        &mut brush_sides,
        &mut brushes,
        door_mins,
        door_maxs,
        0,
    );

    // Inline model *2: water volume.
    let water_mins = Vec3::new(-10.0, -10.0, -10.0);
    let water_maxs = Vec3::new(10.0, 10.0, 10.0);
    let water_brush = make_axial_box_brush(
        &mut planes,
        &mut brush_sides,
        &mut brushes,
        water_mins,
        water_maxs,
        1,
    );

    // Node 0: x >= 0 -> Node 1, x < 0 -> Leaf 0 (!0 = -1)
    // Node 1: x >= 100 -> Leaf 2 (!2 = -3), x < 100 -> Leaf 1 (!1 = -2)
    let nodes = vec![
        BspNode {
            plane: 0,
            children: [1, -1],
            mins: [-512, -512, -512],
            maxs: [512, 512, 512],
        },
        BspNode {
            plane: 1,
            children: [-3, -2],
            mins: [0, -512, -512],
            maxs: [512, 512, 512],
        },
    ];

    let leaf_brushes = vec![floor_brush];
    let leaves = vec![
        BspLeaf {
            cluster: 0,
            area: 0,
            mins: [-512, -512, -512],
            maxs: [0, 512, 512],
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 1,
        },
        BspLeaf {
            cluster: 1,
            area: 1,
            mins: [0, -512, -512],
            maxs: [100, 512, 512],
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 1,
        },
        BspLeaf {
            cluster: 2,
            area: 2,
            mins: [100, -512, -512],
            maxs: [512, 512, 512],
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: 1,
        },
    ];

    let models = vec![
        BspModel {
            mins: Vec3::new(-512.0, -512.0, -64.0),
            maxs: Vec3::new(512.0, 512.0, 512.0),
            first_face: 0,
            num_faces: 0,
            first_brush: floor_brush,
            num_brushes: 1,
        },
        BspModel {
            mins: door_mins,
            maxs: door_maxs,
            first_face: 0,
            num_faces: 0,
            first_brush: door_brush,
            num_brushes: 1,
        },
        BspModel {
            mins: water_mins,
            maxs: water_maxs,
            first_face: 0,
            num_faces: 0,
            first_brush: water_brush,
            num_brushes: 1,
        },
    ];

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
        shaders,
        planes,
        nodes,
        leaves,
        leaf_faces: Vec::new(),
        leaf_brushes,
        models,
        brushes,
        brush_sides,
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data,
    }
}

#[test]
fn empty_world_is_safe() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<IbspCollisionWorld>();

    let mut world = IbspCollisionWorld::empty();
    let dyn_world: &dyn CollisionWorld = &world;
    assert_eq!(dyn_world.entity_string(), "");
    assert_eq!(dyn_world.num_inline_models(), 0);
    assert_eq!(dyn_world.inline_model_bounds(0), None);
    assert_eq!(dyn_world.point_leafnum(Vec3::ZERO), 0);
    assert!(
        dyn_world
            .box_leafnums(Vec3::splat(-10.0), Vec3::splat(10.0), 16)
            .is_empty()
    );
    assert_eq!(dyn_world.leaf_cluster(0), -1);
    assert_eq!(dyn_world.leaf_area(0), -1);
    assert_eq!(dyn_world.num_clusters(), 0);
    assert_eq!(dyn_world.cluster_pvs(0), None);
    assert_eq!(dyn_world.cluster_pvs(-1), None);
    assert!(!dyn_world.areas_connected(0, 0));
    assert!(!dyn_world.areas_connected(-1, -1));
    assert!(!dyn_world.in_pvs(Vec3::ZERO, Vec3::X));
    assert!(dyn_world.in_pvs_ignore_portals(Vec3::ZERO, Vec3::X));

    let mut area_bits = [0xAA_u8; MAX_MAP_AREA_BYTES];
    assert_eq!(dyn_world.write_area_bits(0, &mut area_bits), 0);

    let tr = dyn_world.box_trace(
        Vec3::ZERO,
        Vec3::X * 64.0,
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    assert_eq!(tr.fraction, 1.0);
    assert_eq!(tr.entity_num, ENTITYNUM_NONE);
    assert_eq!(dyn_world.point_contents(Vec3::ZERO, 0), 0);
    assert_eq!(
        dyn_world.point_contents_world_and_entities(Vec3::ZERO, ENTITYNUM_NONE),
        0
    );
    assert!(
        dyn_world
            .entities_in_box(Vec3::splat(-100.0), Vec3::splat(100.0), usize::MAX)
            .is_empty()
    );

    // Mutating area portals on an empty world must be a safe no-op.
    world.adjust_area_portal_state(0, 1, true);
    world.adjust_area_portal_state(-1, 2, false);
    world.adjust_area_portal_state(0, MAX_AREA_PORTALS as i32, true);
}

#[test]
fn entity_linking_box_query_and_traces_with_owner_filtering() {
    let bsp = make_three_area_bsp(BspVisData::default());
    let mut world = IbspCollisionWorld::from_bsp(&bsp, "{\"classname\" \"worldspawn\"}");
    assert_eq!(world.entity_string(), "{\"classname\" \"worldspawn\"}");

    let player1 = LinkedEntity::with_world_bounds(
        1,
        Vec3::new(0.0, 0.0, 32.0),
        Vec3::ZERO,
        Vec3::new(-18.0, -18.0, -24.0),
        Vec3::new(18.0, 18.0, 48.0),
        CONTENTS_BODY,
        None,
        ENTITYNUM_NONE,
    );
    let player2 = LinkedEntity::with_world_bounds(
        2,
        Vec3::new(120.0, 0.0, 32.0),
        Vec3::ZERO,
        Vec3::new(-18.0, -18.0, -24.0),
        Vec3::new(18.0, 18.0, 48.0),
        CONTENTS_BODY,
        None,
        ENTITYNUM_NONE,
    );
    let rocket_a = LinkedEntity::with_world_bounds(
        10,
        Vec3::new(60.0, 0.0, 32.0),
        Vec3::ZERO,
        Vec3::splat(-4.0),
        Vec3::splat(4.0),
        CONTENTS_BODY,
        None,
        1, // owned by player 1
    );
    let rocket_b = LinkedEntity::with_world_bounds(
        11,
        Vec3::new(90.0, 0.0, 32.0),
        Vec3::ZERO,
        Vec3::splat(-4.0),
        Vec3::splat(4.0),
        CONTENTS_BODY,
        None,
        1, // also owned by player 1
    );

    world.link_entity(player2);
    world.link_entity(rocket_b);
    world.link_entity(player1);
    world.link_entity(rocket_a);
    assert_eq!(world.linked_entity(1), Some(&player1));

    // `entities_in_box` returns deterministic ascending order and respects `max_count`.
    let q_min = Vec3::new(-50.0, -50.0, 0.0);
    let q_max = Vec3::new(200.0, 50.0, 90.0);
    assert_eq!(world.entities_in_box(q_min, q_max, 16), vec![1, 2, 10, 11]);
    assert_eq!(world.entities_in_box(q_min, q_max, 2), vec![1, 2]);

    // Unfiltered box trace from x = -50 to x = 200 hits player 1 first.
    let hit_p1 = world.trace_world_and_entities(
        Vec3::new(-50.0, 0.0, 32.0),
        Vec3::new(200.0, 0.0, 32.0),
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_SHOT,
        false,
    );
    assert_eq!(hit_p1.entity_num, 1);
    assert!(hit_p1.fraction < 1.0);

    // Pass player 1 -> skips player 1 and both rockets owned by player 1, hitting player 2.
    for capsule in [false, true] {
        let hit_p2 = world.trace_world_and_entities(
            Vec3::new(-50.0, 0.0, 32.0),
            Vec3::new(200.0, 0.0, 32.0),
            Vec3::splat(-4.0),
            Vec3::splat(4.0),
            1,
            MASK_SHOT,
            capsule,
        );
        assert_eq!(hit_p2.entity_num, 2);
        assert!(hit_p2.fraction < 1.0);
    }

    // Pass rocket_a (owner = 1) -> skips rocket_a, player 1, and sibling rocket_b.
    let rocket_tr = world.trace_world_and_entities(
        Vec3::new(-50.0, 0.0, 32.0),
        Vec3::new(200.0, 0.0, 32.0),
        Vec3::splat(-2.0),
        Vec3::splat(2.0),
        10,
        MASK_SHOT,
        true,
    );
    assert_eq!(rocket_tr.entity_num, 2);

    // Unlinking player 2 lets the trace pass straight through to the end.
    world.unlink_entity(2);
    assert_eq!(world.linked_entity(2), None);
    let clear = world.trace_world_and_entities(
        Vec3::new(-50.0, 0.0, 32.0),
        Vec3::new(200.0, 0.0, 32.0),
        Vec3::ZERO,
        Vec3::ZERO,
        1,
        MASK_SHOT,
        false,
    );
    assert_eq!(clear.fraction, 1.0);
    assert_eq!(clear.entity_num, ENTITYNUM_NONE);

    // Point contents includes linked temp-box entities unless excluded by `pass_entity_num`.
    assert_eq!(
        world.point_contents_world_and_entities(Vec3::new(0.0, 0.0, 32.0), ENTITYNUM_NONE),
        CONTENTS_BODY
    );
    assert_eq!(
        world.point_contents_world_and_entities(Vec3::new(0.0, 0.0, 32.0), 1),
        0
    );
    // World floor solid check + PmoveWorld delegation.
    let floor_hit = PmoveWorld::trace(
        &world,
        Vec3::new(0.0, 0.0, 64.0),
        Vec3::new(0.0, 0.0, -32.0),
        Vec3::new(-18.0, -18.0, -24.0),
        Vec3::new(18.0, 18.0, 48.0),
        MASK_SOLID,
    );
    assert_eq!(floor_hit.entity_num, ENTITYNUM_WORLD);
    assert!(floor_hit.fraction < 1.0);
    assert_eq!(
        PmoveWorld::point_contents(&world, Vec3::new(0.0, 0.0, -10.0)),
        CONTENTS_SOLID
    );
}

#[test]
fn area_portals_pvs_and_write_area_bits() {
    // 3 clusters, 1 byte per row:
    // cluster 0 sees {0, 1} (NOT 2)
    // cluster 1 sees {0, 1, 2}
    // cluster 2 sees {1, 2} (NOT 0)
    let vis = BspVisData {
        num_vecs: 3,
        vec_size: 1,
        vecs: vec![0b0000_0011, 0b0000_0111, 0b0000_0110],
    };
    let bsp = make_three_area_bsp(vis);
    let mut world = IbspCollisionWorld::from_bsp(&bsp, "");

    let p_area0 = Vec3::new(-50.0, 0.0, 32.0);
    let p_area1 = Vec3::new(50.0, 0.0, 32.0);
    let p_area2 = Vec3::new(150.0, 0.0, 32.0);

    assert_eq!(world.num_clusters(), 3);
    assert_eq!(world.point_leafnum(p_area0), 0);
    assert_eq!(world.point_leafnum(p_area1), 1);
    assert_eq!(world.point_leafnum(p_area2), 2);
    assert_eq!(world.leaf_cluster(0), 0);
    assert_eq!(world.leaf_area(0), 0);
    assert_eq!(world.leaf_cluster(2), 2);
    assert_eq!(world.leaf_area(2), 2);
    assert_eq!(world.cluster_pvs(0), Some(&[0b0000_0011_u8][..]));
    assert_eq!(world.cluster_pvs(3), None);

    let leaves = world.box_leafnums(
        Vec3::new(-10.0, -10.0, 0.0),
        Vec3::new(120.0, 10.0, 64.0),
        16,
    );
    assert_eq!(leaves.len(), 3);
    assert!(leaves.contains(&0) && leaves.contains(&1) && leaves.contains(&2));

    // Initially all portals are closed: each area is connected only to itself.
    assert!(world.areas_connected(0, 0));
    assert!(!world.areas_connected(0, 1));
    assert!(!world.areas_connected(1, 2));
    assert!(!world.in_pvs(p_area0, p_area1));
    assert!(world.in_pvs_ignore_portals(p_area0, p_area1));
    assert!(!world.in_pvs_ignore_portals(p_area0, p_area2));

    // `write_area_bits`: bit i is 0 when connected (visible), 1 when occluded.
    let mut bits = [0_u8; MAX_MAP_AREA_BYTES];
    assert_eq!(world.write_area_bits(0, &mut bits), 1);
    assert_eq!(bits[0] & 0b0000_0111, 0b0000_0110); // area 0 visible; areas 1 & 2 occluded.

    // Open portal (0, 1) twice (reference counted).
    world.adjust_area_portal_state(0, 1, true);
    world.adjust_area_portal_state(0, 1, true);
    assert!(world.areas_connected(0, 1));
    assert!(world.in_pvs(p_area0, p_area1));
    assert_eq!(world.write_area_bits(0, &mut bits), 1);
    assert_eq!(bits[0] & 0b0000_0111, 0b0000_0100); // areas 0 & 1 visible; area 2 occluded.

    // Open portal (1, 2) -> transitive area connection 0 <-> 1 <-> 2,
    // yet `in_pvs(p_area0, p_area2)` remains false because cluster 2 is not in cluster 0's PVS.
    world.adjust_area_portal_state(1, 2, true);
    assert!(world.areas_connected(0, 2));
    assert!(!world.in_pvs(p_area0, p_area2));
    assert!(world.in_pvs(p_area1, p_area2));
    assert_eq!(world.write_area_bits(0, &mut bits), 1);
    assert_eq!(bits[0] & 0b0000_0111, 0b0000_0000);

    // Close portal (0, 1) once -> still open due to reference count 2 -> 1.
    world.adjust_area_portal_state(0, 1, false);
    assert!(world.areas_connected(0, 1));

    // Second close drops refcount to 0 -> disconnected; extra close saturates safely.
    world.adjust_area_portal_state(0, 1, false);
    world.adjust_area_portal_state(0, 1, false);
    assert!(!world.areas_connected(0, 1));
    assert!(!world.areas_connected(0, 2));
    assert!(!world.in_pvs(p_area0, p_area1));
    assert!(world.in_pvs_ignore_portals(p_area0, p_area1));

    // Negative area writes all-zeroes (all visible).
    assert_eq!(world.write_area_bits(-1, &mut bits), 1);
    assert_eq!(bits[0], 0x00);
}

#[test]
fn inline_models_and_transformed_queries() {
    let bsp = make_three_area_bsp(BspVisData::default());
    let mut world = IbspCollisionWorld::from_bsp(&bsp, "");

    assert_eq!(world.num_inline_models(), 3);
    let (mins, maxs) = world.inline_model_bounds(1).expect("inline model *1");
    assert_eq!(mins, Vec3::new(-16.0, -8.0, -8.0));
    assert_eq!(maxs, Vec3::new(16.0, 8.0, 8.0));
    assert_eq!(world.inline_model_bounds(99), None);

    // Rotate inline model *1 by 90 deg yaw at origin (200, 0, 40):
    // local X [-16, 16] maps to world Y [-16, 16]; local Y [-8, 8] maps to world X [-8, 8].
    let origin = Vec3::new(200.0, 0.0, 40.0);
    let angles = Vec3::new(0.0, 90.0, 0.0);

    // Point at (200, 12, 40) is inside the rotated box (outside if unrotated).
    assert_eq!(
        world.transformed_point_contents(Vec3::new(200.0, 12.0, 40.0), 1, origin, angles),
        CONTENTS_SOLID
    );
    assert_eq!(
        world.transformed_point_contents(Vec3::new(212.0, 0.0, 40.0), 1, origin, angles),
        0
    );

    // Transformed box & capsule traces along +X hit the rotated face at x = 192 (origin.x - 8).
    let box_hit = world.transformed_box_trace(
        Vec3::new(150.0, 12.0, 40.0),
        Vec3::new(250.0, 12.0, 40.0),
        Vec3::ZERO,
        Vec3::ZERO,
        1,
        MASK_SOLID,
        origin,
        angles,
    );
    assert!(box_hit.fraction < 1.0);
    assert!((box_hit.end_pos.x - 192.0).abs() < 0.25);

    let cap_hit = world.transformed_capsule_trace(
        Vec3::new(150.0, 12.0, 40.0),
        Vec3::new(250.0, 12.0, 40.0),
        Vec3::new(-4.0, -4.0, -8.0),
        Vec3::new(4.0, 4.0, 8.0),
        1,
        MASK_SOLID,
        origin,
        angles,
    );
    assert!(cap_hit.fraction < 1.0);
    assert!((cap_hit.end_pos.x - 188.0).abs() < 0.25);

    // Link the rotated inline model and verify `with_world_bounds` + `trace_world_and_entities`.
    let door = LinkedEntity::with_world_bounds(
        42,
        origin,
        angles,
        mins,
        maxs,
        CONTENTS_SOLID,
        Some(1),
        ENTITYNUM_NONE,
    );
    let radius = mins.abs().max(maxs.abs()).length();
    assert!((door.abs_maxs.x - (origin.x + radius + 1.0)).abs() < 1e-4);
    assert!((door.abs_mins.x - (origin.x - radius - 1.0)).abs() < 1e-4);

    world.link_entity(door);
    let ent_hit = world.trace_world_and_entities(
        Vec3::new(150.0, 12.0, 40.0),
        Vec3::new(250.0, 12.0, 40.0),
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_SOLID,
        false,
    );
    assert_eq!(ent_hit.entity_num, 42);
    assert!((ent_hit.end_pos.x - 192.0).abs() < 0.25);

    // Linked water inline model *2 contributes to `point_contents_world_and_entities`.
    let (wmins, wmaxs) = world.inline_model_bounds(2).expect("inline model *2");
    let water_ent = LinkedEntity::with_world_bounds(
        43,
        Vec3::new(-200.0, 0.0, 40.0),
        Vec3::ZERO,
        wmins,
        wmaxs,
        CONTENTS_WATER,
        Some(2),
        ENTITYNUM_NONE,
    );
    world.link_entity(water_ent);
    assert_eq!(
        world.point_contents_world_and_entities(Vec3::new(-200.0, 0.0, 40.0), ENTITYNUM_NONE),
        CONTENTS_WATER
    );
    assert_eq!(
        world.point_contents_world_and_entities(Vec3::new(-200.0, 0.0, 40.0), 43),
        0
    );
}

#[test]
fn corrupt_bsp_tree_and_vis_data_never_panic_or_oom() {
    let mut bsp = make_three_area_bsp(BspVisData {
        num_vecs: 100_000,
        vec_size: 16,
        vecs: vec![0xFF; 10], // truncated shorter than even 1 row
    });
    // Introduce cyclic node references and an extreme area index.
    bsp.nodes = vec![BspNode {
        plane: 0,
        children: [0, 0],
        mins: [-100, -100, -100],
        maxs: [100, 100, 100],
    }];
    bsp.leaves[0].area = i32::MAX;

    let world = IbspCollisionWorld::from_bsp(&bsp, "");
    assert_eq!(world.num_clusters(), 0);
    assert_eq!(world.cluster_pvs(0), None);
    assert_eq!(world.point_leafnum(Vec3::ZERO), 0);
    assert!(
        world
            .box_leafnums(Vec3::splat(-50.0), Vec3::splat(50.0), usize::MAX)
            .is_empty()
    );

    let mut bits = [0_u8; MAX_MAP_AREA_BYTES];
    let written = world.write_area_bits(0, &mut bits);
    assert!(written <= MAX_MAP_AREA_BYTES);
}

#[test]
fn spatial_entity_index_relink_dedup_bounds_and_scratch_buffer() {
    let mut world = IbspCollisionWorld::empty();

    // Out-of-bounds and negative entity numbers must be ignored safely without panic or OOM.
    for bad_id in [
        -1,
        i32::MIN,
        super::MAX_LINKED_ENTITY_INDEX as i32,
        i32::MAX,
    ] {
        world.link_entity(LinkedEntity::with_world_bounds(
            bad_id,
            Vec3::ZERO,
            Vec3::ZERO,
            Vec3::splat(-16.0),
            Vec3::splat(16.0),
            CONTENTS_BODY,
            None,
            ENTITYNUM_NONE,
        ));
        assert_eq!(world.linked_entity(bad_id), None);
        world.unlink_entity(bad_id);
    }

    // Entity spanning a 512-unit cell boundary (multi-cell dedup test).
    let border_ent = LinkedEntity::with_world_bounds(
        20,
        Vec3::new(512.0, 512.0, 32.0),
        Vec3::ZERO,
        Vec3::splat(-64.0),
        Vec3::splat(64.0),
        CONTENTS_BODY,
        None,
        ENTITYNUM_NONE,
    );
    // Entity in a distant cell (wrapped negative coordinates).
    let neg_ent = LinkedEntity::with_world_bounds(
        5,
        Vec3::new(-16_000.0, -16_000.0, 32.0),
        Vec3::ZERO,
        Vec3::splat(-16.0),
        Vec3::splat(16.0),
        CONTENTS_BODY,
        None,
        ENTITYNUM_NONE,
    );
    // Oversized entity routed to the `large_entities` bucket (> 16 cells across).
    let huge_ent = LinkedEntity::with_world_bounds(
        3,
        Vec3::new(0.0, 0.0, 32.0),
        Vec3::ZERO,
        Vec3::new(-5000.0, -5000.0, -16.0),
        Vec3::new(5000.0, 5000.0, 16.0),
        CONTENTS_BODY,
        None,
        ENTITYNUM_NONE,
    );
    world.link_entity(border_ent);
    world.link_entity(neg_ent);
    world.link_entity(huge_ent);

    // Reuse a scratch Vec with pre-existing garbage; verify clear + ascending order + dedup.
    let mut scratch = vec![999, 888, 777];
    world.entities_in_box_into(
        Vec3::new(400.0, 400.0, 0.0),
        Vec3::new(620.0, 620.0, 64.0),
        &mut scratch,
        16,
    );
    assert_eq!(scratch, vec![3, 20]);

    // Cap at max_count = 1 must still return the smallest entity_num.
    world.entities_in_box_into(
        Vec3::new(400.0, 400.0, 0.0),
        Vec3::new(620.0, 620.0, 64.0),
        &mut scratch,
        1,
    );
    assert_eq!(scratch, vec![3]);

    // Huge/extreme query box safely falls back without overflow or OOM.
    world.entities_in_box_into(Vec3::splat(-1e12), Vec3::splat(1e12), &mut scratch, 16);
    assert_eq!(scratch, vec![3, 5, 20]);

    // Re-link border_ent in-place (same cell rect fast path) then move across cells.
    let mut moved = border_ent;
    moved.origin.z = 40.0;
    moved = LinkedEntity::with_world_bounds(
        20,
        moved.origin,
        Vec3::ZERO,
        Vec3::splat(-64.0),
        Vec3::splat(64.0),
        CONTENTS_BODY,
        None,
        ENTITYNUM_NONE,
    );
    world.link_entity(moved);
    assert_eq!(world.linked_entity(20), Some(&moved));

    let relocated = LinkedEntity::with_world_bounds(
        20,
        Vec3::new(2500.0, 2500.0, 32.0),
        Vec3::ZERO,
        Vec3::splat(-32.0),
        Vec3::splat(32.0),
        CONTENTS_BODY,
        None,
        ENTITYNUM_NONE,
    );
    world.link_entity(relocated);

    // Old location no longer returns entity 20; new location does.
    world.entities_in_box_into(
        Vec3::new(400.0, 400.0, 0.0),
        Vec3::new(620.0, 620.0, 64.0),
        &mut scratch,
        16,
    );
    assert_eq!(scratch, vec![3]);

    // Swept diagonal trace hits relocated entity at (2500, 2500, 32) and skips unrelated ones.
    world.unlink_entity(3);
    let hit = world.trace_world_and_entities(
        Vec3::new(2000.0, 2000.0, 32.0),
        Vec3::new(3000.0, 3000.0, 32.0),
        Vec3::splat(-8.0),
        Vec3::splat(8.0),
        ENTITYNUM_NONE,
        MASK_SHOT,
        false,
    );
    assert_eq!(hit.entity_num, 20);
    assert!(hit.fraction < 1.0);
}

#[test]
fn dda_traverse_2d_handles_swept_boxes_early_exit_and_degenerate_inputs() {
    // 1. Diagonal ray across 8x8 grid with early exit at column 3.
    let mut visited = Vec::new();
    super::dda_traverse_2d(
        0.0,
        0.0,
        1.0 / 10.0,
        1.0 / 10.0,
        8,
        8,
        5.0,
        5.0,
        75.0,
        75.0,
        0.0,
        0.0,
        1.0,
        |c, r| {
            visited.push((c, r));
            if c >= 3 && r >= 3 { 0.4 } else { 1.0 }
        },
    );
    assert!(visited.contains(&(0, 0)));
    assert!(visited.contains(&(3, 3)));
    assert!(
        !visited.contains(&(7, 7)),
        "early exit should stop before reaching far corner"
    );

    // 2. Degenerate vertical / zero-length and non-finite inputs must never panic or hang.
    let mut zero_len = Vec::new();
    super::dda_traverse_2d(
        0.0,
        0.0,
        0.1,
        0.1,
        8,
        8,
        25.0,
        35.0,
        25.0,
        35.0,
        2.0,
        2.0,
        1.0,
        |c, r| {
            zero_len.push((c, r));
            1.0
        },
    );
    assert_eq!(zero_len, vec![(2, 3)]);

    let mut bad_visits = 0usize;
    for (sx, sy, ex, ey) in [
        (f32::NAN, 0.0, 10.0, 10.0),
        (0.0, f32::INFINITY, 10.0, 10.0),
        (0.0, 0.0, f32::NEG_INFINITY, 10.0),
    ] {
        super::dda_traverse_2d(
            0.0,
            0.0,
            0.1,
            0.1,
            8,
            8,
            sx,
            sy,
            ex,
            ey,
            1.0,
            1.0,
            1.0,
            |_, _| {
                bad_visits += 1;
                1.0
            },
        );
    }
    assert_eq!(bad_visits, 0);
}
