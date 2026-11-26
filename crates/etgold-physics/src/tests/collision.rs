use glam::Vec3;

use super::{TestBspBuilder, build_flat_floor_map};
use crate::*;

#[test]
fn box_trace_hits_floor_with_exact_surface_clip_epsilon_and_flags() {
    let cm = build_flat_floor_map();
    let start = Vec3::new(0.0, 0.0, 44.0); // feet at z = 20
    let end = Vec3::new(0.0, 0.0, 4.0); // feet at z = -20

    let tr = cm.box_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
    assert!(!tr.start_solid);
    assert!(!tr.all_solid);
    assert!(tr.fraction < 1.0);
    // Expected resting origin: 0.0 + 24.0 + 0.125 = 24.125
    assert!(
        (tr.end_pos.z - 24.125).abs() < 1e-4,
        "end_pos={:?}",
        tr.end_pos
    );
    assert!((tr.plane_normal - Vec3::Z).length() < 1e-5);
    assert!(tr.plane_dist.abs() < 1e-5);
    assert_eq!(tr.surface_flags, SURF_METAL);
    assert_eq!(tr.contents, CONTENTS_SOLID);
    assert_eq!(tr.entity_num, ENTITYNUM_WORLD);

    // Point contents check
    assert_eq!(
        cm.point_contents(Vec3::new(0.0, 0.0, -10.0), 0),
        CONTENTS_SOLID
    );
    assert_eq!(cm.point_contents(Vec3::new(0.0, 0.0, 10.0), 0), 0);
}

#[test]
fn box_trace_clips_against_45_degree_bevel_brush_plane() {
    let mut b = TestBspBuilder::new();
    let solid = b.add_shader("textures/bevel", 0, CONTENTS_SOLID);
    let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
    let bevel_normal = Vec3::new(-inv_sqrt2, -inv_sqrt2, 0.0);
    // Box x in [0, 64], y in [0, 64], z in [0, 64] with a 45° chamfer cutting the (0, 0) corner:
    // points satisfy bevel_normal · p <= -16 * sqrt(2)  <=>  x + y >= 32.
    let bevel_dist = -32.0 * inv_sqrt2;
    b.add_world_convex_brush(
        &[
            (Vec3::X, 64.0),
            (-Vec3::X, 0.0),
            (Vec3::Y, 64.0),
            (-Vec3::Y, 0.0),
            (Vec3::Z, 64.0),
            (-Vec3::Z, 0.0),
            (bevel_normal, bevel_dist),
        ],
        solid,
    );
    let cm = b.build();

    // Sweep a point ray diagonally from (-32, -32, 32) toward (+32, +32, 32).
    let tr = cm.box_trace(
        Vec3::new(-32.0, -32.0, 32.0),
        Vec3::new(32.0, 32.0, 32.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    assert!(!tr.start_solid);
    assert!(tr.fraction < 1.0);
    assert!((tr.plane_normal - bevel_normal).length() < 1e-4);
    // Intersection with x + y = 32 along x == y is at (16, 16, 32), offset back by epsilon.
    assert!(
        (tr.end_pos.x - 16.0).abs() < 0.2,
        "end_pos={:?}",
        tr.end_pos
    );
    assert!(
        (tr.end_pos.y - 16.0).abs() < 0.2,
        "end_pos={:?}",
        tr.end_pos
    );
}

#[test]
fn box_trace_reports_start_solid_and_all_solid_accurately() {
    let mut b = TestBspBuilder::new();
    let solid = b.add_shader("textures/solid", 0, CONTENTS_SOLID);
    b.add_world_box(Vec3::new(0.0, 0.0, 0.0), Vec3::new(64.0, 64.0, 64.0), solid);
    let cm = b.build();

    // Completely inside brush from start to end -> both start_solid and all_solid.
    let tr_all = cm.box_trace(
        Vec3::new(20.0, 20.0, 20.0),
        Vec3::new(40.0, 40.0, 40.0),
        Vec3::splat(-4.0),
        Vec3::splat(4.0),
        0,
        MASK_SOLID,
    );
    assert!(tr_all.start_solid);
    assert!(tr_all.all_solid);
    assert_eq!(tr_all.fraction, 0.0);
    // `CM_TraceThroughBrush` leaves `contents` unset for sweeps starting inside a brush.
    assert_eq!(tr_all.contents, 0);

    // Starts inside brush, ends outside -> start_solid true, all_solid false.
    let tr_exit = cm.box_trace(
        Vec3::new(32.0, 32.0, 32.0),
        Vec3::new(128.0, 32.0, 32.0),
        Vec3::splat(-4.0),
        Vec3::splat(4.0),
        0,
        MASK_SOLID,
    );
    assert!(tr_exit.start_solid);
    assert!(!tr_exit.all_solid);
    // Leaving the brush is not a hit: no contents and no entity (`ENTITYNUM_NONE`).
    assert_eq!(tr_exit.fraction, 1.0);
    assert_eq!(tr_exit.contents, 0);
    assert_eq!(tr_exit.entity_num, crate::contents::ENTITYNUM_NONE);

    // Zero-length position test inside solid -> start_solid and all_solid.
    let tr_pos = cm.box_trace(
        Vec3::new(32.0, 32.0, 32.0),
        Vec3::new(32.0, 32.0, 32.0),
        Vec3::splat(-4.0),
        Vec3::splat(4.0),
        0,
        MASK_SOLID,
    );
    assert!(tr_pos.start_solid);
    assert!(tr_pos.all_solid);
}

#[test]
fn transformed_box_trace_handles_rotated_and_translated_inline_model() {
    let mut b = TestBspBuilder::new();
    let solid = b.add_shader("textures/door", SURF_METAL, CONTENTS_SOLID);
    // Inline model *1: local bounds [0..32, -8..8, 0..64].
    let door_model =
        b.add_inline_box_model(Vec3::new(0.0, -8.0, 0.0), Vec3::new(32.0, 8.0, 64.0), solid);
    let cm = b.build();

    // Place door at world origin (100, 50, 0) rotated 90° CCW around +Z:
    // local +X becomes world +Y, so world bounds are [92..108, 50..82, 0..64].
    let tr = cm.transformed_box_trace(
        Vec3::new(100.0, 120.0, 32.0),
        Vec3::new(100.0, 40.0, 32.0),
        Vec3::splat(-4.0),
        Vec3::splat(4.0),
        door_model,
        MASK_SOLID,
        Vec3::new(100.0, 50.0, 0.0),
        Vec3::new(0.0, 90.0, 0.0),
    );
    assert!(!tr.start_solid);
    assert!(tr.fraction < 1.0);
    // Should hit the rotated +Y face at y = 82 + 4 + 0.125 = 86.125 with normal +Y.
    assert!(
        (tr.end_pos.y - 86.125).abs() < 1e-3,
        "end_pos={:?}",
        tr.end_pos
    );
    assert!(
        (tr.plane_normal - Vec3::Y).length() < 1e-4,
        "normal={:?}",
        tr.plane_normal
    );
    assert_eq!(tr.surface_flags, SURF_METAL);
}

#[test]
fn trace_temp_box_collides_with_dynamic_entity_bounds() {
    let tr = ClipMap::trace_temp_box(
        Vec3::new(0.0, 0.0, 24.0),
        Vec3::new(100.0, 0.0, 24.0),
        STAND_MINS,
        STAND_MAXS,
        Vec3::new(60.0, 0.0, 24.0),
        STAND_MINS,
        STAND_MAXS,
        CONTENTS_BODY,
    );
    assert!(!tr.start_solid);
    assert!(tr.fraction < 1.0);
    // Swept maxs.x = +18 hits target mins.x = 60 - 18 = 42 -> stops at 24 - 0.125 = 23.875.
    assert!(
        (tr.end_pos.x - 23.875).abs() < 1e-3,
        "end_pos={:?}",
        tr.end_pos
    );
    assert!((tr.plane_normal - (-Vec3::X)).length() < 1e-5);
    assert_eq!(tr.contents, CONTENTS_BODY);
}

// -----------------------------------------------------------------------
// ET capsule traces (`CM_Trace(..., capsule = qtrue)`)
// -----------------------------------------------------------------------

/// Big solid block whose top is the ramp `0.6 x + 0.8 z <= 0` (36.87°), bounded by its 6
/// axial sides first, as q3map emits brushes.
fn build_ramp_map() -> ClipMap {
    let mut b = TestBspBuilder::new();
    let solid = b.add_shader("textures/terrain", 0, CONTENTS_SOLID);
    b.add_world_convex_brush(
        &[
            (Vec3::X, 512.0),
            (-Vec3::X, 512.0),
            (Vec3::Y, 512.0),
            (-Vec3::Y, 512.0),
            (Vec3::Z, 512.0),
            (-Vec3::Z, 512.0),
            (Vec3::new(0.6, 0.0, 0.8), 0.0),
        ],
        solid,
    );
    b.build()
}

#[test]
fn trace_sphere_matches_et_sphere_t_construction() {
    // Standing: symmetric half size (18, 18, 36) -> radius 18, offset 36 - 18.
    let s = TraceSphere::from_symmetric_size(Vec3::new(18.0, 18.0, 36.0));
    assert_eq!(s.radius, 18.0);
    assert_eq!(s.half_height, 36.0);
    assert_eq!(s.offset, Vec3::new(0.0, 0.0, 18.0));
    // Prone legs: half size (13.5, 13.5, 4.8) -> a sphere of radius 4.8.
    let legs = TraceSphere::from_symmetric_size(Vec3::new(13.5, 13.5, 4.8));
    assert!((legs.radius - 4.8).abs() < 1e-6);
    assert!(legs.offset.z.abs() < 1e-6);
}

#[test]
fn capsule_trace_rests_on_flat_floor_at_same_height_as_box() {
    let cm = build_flat_floor_map();
    let start = Vec3::new(0.0, 0.0, 44.0);
    let end = Vec3::new(0.0, 0.0, 4.0);

    let boxed = cm.box_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
    let capsule = cm.capsule_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
    assert!(!capsule.start_solid && !capsule.all_solid);
    assert!(capsule.fraction < 1.0);
    assert!(
        (capsule.end_pos.z - 24.125).abs() < 1e-4,
        "end_pos={:?}",
        capsule.end_pos
    );
    assert!((capsule.end_pos.z - boxed.end_pos.z).abs() < 1e-4);
    assert!((capsule.plane_normal - Vec3::Z).length() < 1e-5);
    assert_eq!(capsule.surface_flags, SURF_METAL);
    assert_eq!(capsule.contents, CONTENTS_SOLID);
    assert_eq!(capsule.entity_num, ENTITYNUM_WORLD);

    // Crouched and prone bodies too (all axial planes: capsule == box).
    for maxs in [CROUCH_MAXS, PRONE_MAXS] {
        let b = cm.box_trace(start, end, STAND_MINS, maxs, 0, MASK_PLAYERSOLID);
        let c = cm.capsule_trace(start, end, STAND_MINS, maxs, 0, MASK_PLAYERSOLID);
        assert!((b.end_pos.z - c.end_pos.z).abs() < 1e-4, "{b:?} vs {c:?}");
    }
}

#[test]
fn capsule_trace_sits_lower_than_box_on_a_slope() {
    let cm = build_ramp_map();
    let start = Vec3::new(0.0, 0.0, 200.0);
    let end = Vec3::new(0.0, 0.0, -200.0);
    let n = Vec3::new(0.6, 0.0, 0.8);

    // Box: dist = 0 - offsets[0]·n = 10.8 + 28.8 = 39.6 on the centre (origin + 12):
    // 0.8 (z + 12) - 39.6 = 0.125 -> z = 37.65625.
    let boxed = cm.box_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
    assert!(
        (boxed.end_pos.z - 37.656_25).abs() < 1e-3,
        "box end_pos={:?}",
        boxed.end_pos
    );

    // Capsule: n·offset > 0 so the bottom sphere centre (origin + 12 - 18) is tested
    // against dist + radius: 0.8 (z - 6) - 18 = 0.125 -> z = 28.65625.
    let capsule = cm.capsule_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
    assert!(!capsule.start_solid);
    assert!(
        (capsule.end_pos.z - 28.656_25).abs() < 1e-3,
        "capsule end_pos={:?}",
        capsule.end_pos
    );
    assert!((capsule.plane_normal - n).length() < 1e-4);
    assert!((boxed.end_pos.z - capsule.end_pos.z - 9.0).abs() < 2e-3);

    // `PmoveWorld::trace` (`pm->trace`) on a ClipMap is the capsule trace.
    let pm = PmoveWorld::trace(&cm, start, end, STAND_MINS, STAND_MAXS, MASK_PLAYERSOLID);
    assert_eq!(pm, capsule);
}

#[test]
fn capsule_trace_rounds_off_a_45_degree_bevel() {
    let mut b = TestBspBuilder::new();
    let solid = b.add_shader("textures/bevel", 0, CONTENTS_SOLID);
    let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
    let bevel_normal = Vec3::new(-inv_sqrt2, -inv_sqrt2, 0.0);
    b.add_world_convex_brush(
        &[
            (Vec3::X, 64.0),
            (-Vec3::X, 0.0),
            (Vec3::Y, 64.0),
            (-Vec3::Y, 0.0),
            (Vec3::Z, 64.0),
            (-Vec3::Z, 0.0),
            (bevel_normal, -32.0 * inv_sqrt2),
        ],
        solid,
    );
    let cm = b.build();
    let start = Vec3::new(-64.0, -64.0, 32.0);
    let end = Vec3::new(32.0, 32.0, 32.0);

    // Box corner offset along the bevel normal is 18√2, the capsule's only its radius 18.
    // Box: -√2 x - (-16√2 + 18√2) = 0.125 -> x = -2 - 0.125/√2.
    let boxed = cm.box_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_SOLID);
    let expected_box = -2.0 - 0.125 * inv_sqrt2;
    assert!(
        (boxed.end_pos.x - expected_box).abs() < 1e-2,
        "box end_pos={:?}",
        boxed.end_pos
    );
    // Capsule: -√2 x - (-16√2 + 18) = 0.125 -> x = 16 - (18 + 0.125)/√2.
    let capsule = cm.capsule_trace(start, end, STAND_MINS, STAND_MAXS, 0, MASK_SOLID);
    let expected_capsule = 16.0 - 18.125 * inv_sqrt2;
    assert!(
        (capsule.end_pos.x - expected_capsule).abs() < 1e-2,
        "capsule end_pos={:?}",
        capsule.end_pos
    );
    assert!((capsule.plane_normal - bevel_normal).length() < 1e-4);
    assert!(capsule.end_pos.x > boxed.end_pos.x + 5.0);
}

#[test]
fn capsule_position_tests_report_start_solid() {
    let cm = build_ramp_map();
    // Between the capsule (28.5) and box (37.5) contact heights over the ramp at x = 0.
    let p = Vec3::new(0.0, 0.0, 32.0);
    let boxed = cm.box_trace(p, p, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
    assert!(boxed.start_solid && boxed.all_solid);
    let capsule = cm.capsule_trace(p, p, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
    assert!(!capsule.start_solid && !capsule.all_solid, "{capsule:?}");
    assert_eq!(capsule.fraction, 1.0);

    // Below the capsule contact height: solid.
    let low = Vec3::new(0.0, 0.0, 27.0);
    let tr = cm.capsule_trace(low, low, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID);
    assert!(tr.start_solid && tr.all_solid);
    assert_eq!(tr.fraction, 0.0);
    assert_eq!(tr.contents, CONTENTS_SOLID);

    // Starting inside and sweeping out: start_solid but not all_solid.
    let out = cm.capsule_trace(
        low,
        Vec3::new(0.0, 0.0, 128.0),
        STAND_MINS,
        STAND_MAXS,
        0,
        MASK_PLAYERSOLID,
    );
    assert!(out.start_solid && !out.all_solid);

    // Capsule vs. temp box (other players): overlapping start is solid.
    let tb = ClipMap::trace_temp_box_capsule(
        Vec3::new(20.0, 0.0, 24.0),
        Vec3::new(20.0, 0.0, 24.0),
        STAND_MINS,
        STAND_MAXS,
        Vec3::new(0.0, 0.0, 24.0),
        STAND_MINS,
        STAND_MAXS,
        CONTENTS_BODY,
    );
    assert!(tb.start_solid && tb.all_solid);
    assert_eq!(tb.contents, CONTENTS_BODY);
    let clear = ClipMap::trace_temp_box_capsule(
        Vec3::new(40.0, 0.0, 24.0),
        Vec3::new(40.0, 0.0, 24.0),
        STAND_MINS,
        STAND_MAXS,
        Vec3::new(0.0, 0.0, 24.0),
        STAND_MINS,
        STAND_MAXS,
        CONTENTS_BODY,
    );
    assert!(!clear.start_solid && clear.fraction == 1.0);
}

#[test]
fn capsule_vs_temp_box_and_inline_model_match_box_on_axial_faces() {
    // Players are temp boxes; a capsule sweeping into one stops like a box on its faces.
    let args = (
        Vec3::new(0.0, 0.0, 24.0),
        Vec3::new(100.0, 0.0, 24.0),
        Vec3::new(60.0, 0.0, 24.0),
    );
    let boxed = ClipMap::trace_temp_box(
        args.0,
        args.1,
        STAND_MINS,
        STAND_MAXS,
        args.2,
        STAND_MINS,
        STAND_MAXS,
        CONTENTS_BODY,
    );
    let capsule = ClipMap::trace_temp_box_capsule(
        args.0,
        args.1,
        STAND_MINS,
        STAND_MAXS,
        args.2,
        STAND_MINS,
        STAND_MAXS,
        CONTENTS_BODY,
    );
    assert!((capsule.end_pos.x - 23.875).abs() < 1e-3, "{capsule:?}");
    assert!((capsule.end_pos - boxed.end_pos).length() < 1e-3);
    assert!((capsule.plane_normal - (-Vec3::X)).length() < 1e-5);
    assert_eq!(capsule.contents, CONTENTS_BODY);

    let mut b = TestBspBuilder::new();
    let solid = b.add_shader("textures/door", SURF_METAL, CONTENTS_SOLID);
    let door_model =
        b.add_inline_box_model(Vec3::new(0.0, -8.0, 0.0), Vec3::new(32.0, 8.0, 64.0), solid);
    let cm = b.build();
    let tr = cm.transformed_capsule_trace(
        Vec3::new(100.0, 120.0, 32.0),
        Vec3::new(100.0, 40.0, 32.0),
        Vec3::splat(-4.0),
        Vec3::splat(4.0),
        door_model,
        MASK_SOLID,
        Vec3::new(100.0, 50.0, 0.0),
        Vec3::new(0.0, 90.0, 0.0),
    );
    assert!(!tr.start_solid);
    assert!(
        (tr.end_pos.y - 86.125).abs() < 1e-3,
        "end_pos={:?}",
        tr.end_pos
    );
    assert!((tr.plane_normal - Vec3::Y).length() < 1e-4);
    assert_eq!(tr.surface_flags, SURF_METAL);
}

#[test]
fn capsule_through_capsule_hits_expanded_cylinder() {
    // Tracer (standing capsule, radius 18) sweeps +X into an identical capsule model at
    // x = 100: the expanded cylinder has radius 18 + 18 and the hit is solved against
    // radius + RADIUS_EPSILON = 37 -> centre distance 37 -> stop at x = 63.
    let tr = ClipMap::trace_temp_capsule(
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(200.0, 0.0, 0.0),
        STAND_MINS,
        STAND_MAXS,
        Vec3::new(100.0, 0.0, 0.0),
        STAND_MINS,
        STAND_MAXS,
        MASK_PLAYERSOLID,
        CONTENTS_BODY,
        true,
    );
    assert!(!tr.start_solid);
    assert!((tr.fraction - 0.315).abs() < 1e-4, "{tr:?}");
    assert!((tr.end_pos.x - 63.0).abs() < 1e-2, "{tr:?}");
    assert!((tr.plane_normal - (-Vec3::X)).length() < 1e-4);
    assert_eq!(tr.contents, CONTENTS_BODY);

    // Dropping onto it from above hits the top sphere instead: sphere centres 36 + 1 apart.
    let down = ClipMap::trace_temp_capsule(
        Vec3::new(100.0, 0.0, 200.0),
        Vec3::new(100.0, 0.0, 0.0),
        STAND_MINS,
        STAND_MAXS,
        Vec3::new(100.0, 0.0, 0.0),
        STAND_MINS,
        STAND_MAXS,
        MASK_PLAYERSOLID,
        CONTENTS_BODY,
        true,
    );
    // Model top sphere centre z = 12 + 18 = 30; tracer bottom sphere centre = origin - 6.
    assert!(
        (down.end_pos.z - (30.0 + 37.0 + 6.0)).abs() < 1e-2,
        "{down:?}"
    );
    assert!((down.plane_normal - Vec3::Z).length() < 1e-4);

    // Position tests: overlapping spheres are solid, separated ones are not.
    let inside = ClipMap::trace_temp_capsule(
        Vec3::new(20.0, 0.0, 0.0),
        Vec3::new(20.0, 0.0, 0.0),
        STAND_MINS,
        STAND_MAXS,
        Vec3::ZERO,
        STAND_MINS,
        STAND_MAXS,
        MASK_PLAYERSOLID,
        CONTENTS_BODY,
        true,
    );
    assert!(inside.start_solid && inside.all_solid);
    assert_eq!(inside.fraction, 0.0);
    let apart = ClipMap::trace_temp_capsule(
        Vec3::new(80.0, 0.0, 0.0),
        Vec3::new(80.0, 0.0, 0.0),
        STAND_MINS,
        STAND_MAXS,
        Vec3::ZERO,
        STAND_MINS,
        STAND_MAXS,
        MASK_PLAYERSOLID,
        CONTENTS_BODY,
        true,
    );
    assert!(!apart.start_solid && apart.fraction == 1.0);

    // Box tracer vs. capsule model (`CM_TraceBoundingBoxThroughCapsule`): the box planes
    // are swept by the model's capsule; stops 18 + 18 + epsilon before the centres meet.
    let bbox = ClipMap::trace_temp_capsule(
        Vec3::new(60.0, 0.0, 0.0),
        Vec3::new(100.0, 0.0, 0.0),
        STAND_MINS,
        STAND_MAXS,
        Vec3::new(100.0, 0.0, 0.0),
        STAND_MINS,
        STAND_MAXS,
        MASK_PLAYERSOLID,
        CONTENTS_BODY,
        false,
    );
    assert!(bbox.fraction < 1.0, "{bbox:?}");
    assert!((bbox.end_pos.x - (100.0 - 36.125)).abs() < 1e-2, "{bbox:?}");
}

#[test]
fn composite_world_uses_capsules_for_world_and_entities() {
    let cm = build_ramp_map();
    let world = CompositeWorld {
        clipmap: &cm,
        entities: &[DynamicEntityCollider::TempBox {
            entity_num: 7,
            origin: Vec3::new(300.0, 0.0, 300.0),
            mins: STAND_MINS,
            maxs: STAND_MAXS,
            contents: CONTENTS_BODY,
        }],
    };
    let start = Vec3::new(0.0, 0.0, 200.0);
    let end = Vec3::new(0.0, 0.0, -200.0);
    let tr = world.trace(start, end, STAND_MINS, STAND_MAXS, MASK_PLAYERSOLID);
    assert!((tr.end_pos.z - 28.656_25).abs() < 1e-3, "{tr:?}");
    assert_eq!(tr.entity_num, ENTITYNUM_WORLD);
}

#[test]
fn vanilla_patch_planes_follow_the_server_systeminfo() {
    // ET:Legacy servers always send the key; vanilla 2.60b servers never do.
    assert!(!vanilla_patch_planes_for_server(
        "\\cm_optimizePatchPlanes\\0\\sv_pure\\1"
    ));
    assert!(vanilla_patch_planes_for_server(
        "\\sv_pure\\1\\CM_OPTIMIZEPATCHPLANES\\1"
    ));
    assert!(vanilla_patch_planes_for_server(
        "\\sv_pure\\1\\fs_game\\etmain"
    ));
    assert!(vanilla_patch_planes_for_server(""));
}

#[test]
fn patch_collide_sweeps_against_curved_bezier_arch_via_clipmap() {
    let mut b = TestBspBuilder::new();
    let stone = b.add_shader("textures/arch", SURF_WOOD, CONTENTS_SOLID);

    // 3x3 curved arch spanning x in [0, 64], y in [0, 64], peaking at z = 16 at x = 32.
    let mut ctrl = Vec::with_capacity(9);
    for r in 0..3 {
        for c in 0..3 {
            let x = c as f32 * 32.0;
            let y = r as f32 * 32.0;
            let z = if c == 1 { 32.0 } else { 0.0 }; // quadratic Bezier peak at u=0.5 is 16.0
            ctrl.push(Vec3::new(x, y, z));
        }
    }
    b.add_world_patch(&ctrl, 3, 3, stone);
    let cm = b.build();
    assert_eq!(cm.patch_count(), 1);

    // Point trace straight down onto the arch apex (32, 32): exact Bezier height is 16.0.
    let hit = cm.box_trace(
        Vec3::new(32.0, 32.0, 64.0),
        Vec3::new(32.0, 32.0, -16.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    assert!(!hit.start_solid);
    assert!(hit.fraction < 1.0);
    assert!(
        (hit.end_pos.z - 16.125).abs() < 0.5,
        "expected arch apex ~16.125, got {:?}",
        hit.end_pos
    );
    // `CM_GeneratePatchCollide` subdivides once (SUBDIVIDE_DISTANCE 16), so the apex lies on
    // the edge of two facets sloping 1:2 (normal z = 2/sqrt(5) ~ 0.894).
    assert!(
        (hit.plane_normal.z - 0.894).abs() < 0.01,
        "normal={:?}",
        hit.plane_normal
    );
    assert_eq!(hit.surface_flags, SURF_WOOD);

    // Trace outside patch XY bounds misses completely.
    let miss = cm.box_trace(
        Vec3::new(128.0, 128.0, 64.0),
        Vec3::new(128.0, 128.0, -16.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_SOLID,
    );
    assert_eq!(miss.fraction, 1.0);
}
