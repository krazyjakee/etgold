//! Exact native Z-up BSP ClipMap (`CM_BoxTrace`) and `bg_pmove` movement simulation
//! for Wolfenstein: Enemy Territory.
//!
//! This crate is 100% pure Rust (Bevy-free) and preserves native id Tech 3 **right-handed
//! Z-up `f32`** Quake units across all collision queries, Bezier patch facets, and movement
//! physics.

pub mod bg_move;
pub mod body;
pub mod clipmap;
pub mod contents;
pub mod patch_collide;
pub mod pm_debug;
pub mod pm_events;
pub mod pmove;
pub mod slide;
pub mod weapon;
pub mod wet_move;

pub use body::{
    PLAYER_HEAD_PRONE_MAXS, PLAYER_HEAD_PRONE_MINS, PLAYER_LEGS_PRONE_MAXS, PLAYER_LEGS_PRONE_MINS,
    head_collision_box_offset, legs_collision_box_offset, pm_check_prone, pm_correct_all_solid,
    pm_trace_all, pm_trace_all_parts, pm_trace_head, pm_trace_legs,
};
pub use pm_events::{
    EV_CHANGE_WEAPON, EV_CHANGE_WEAPON_2, EV_FALL_DMG_10, EV_FALL_DMG_15, EV_FALL_DMG_25,
    EV_FALL_DMG_50, EV_FALL_FAR, EV_FALL_MEDIUM, EV_FALL_NDIE, EV_FALL_SHORT, EV_FILL_CLIP,
    EV_FIRE_WEAPON, EV_FIRE_WEAPON_AAGUN, EV_FIRE_WEAPON_LASTSHOT, EV_FIRE_WEAPON_MG42,
    EV_FIRE_WEAPON_MOUNTEDMG42, EV_FIRE_WEAPONB, EV_FOOTSPLASH, EV_FOOTSTEP, EV_NOAMMO,
    EV_NOFIRE_UNDERWATER, EV_NONE, EV_SPINUP, EV_STEP_4, EV_STEP_8, EV_STEP_12, EV_STEP_16,
    EV_SWIM, EV_WATER_CLEAR, EV_WATER_LEAVE, EV_WATER_TOUCH, EV_WATER_UNDER, EV_WEAP_OVERHEAT,
    FOOTSTEP_CARPET, FOOTSTEP_GRASS, FOOTSTEP_GRAVEL, FOOTSTEP_METAL, FOOTSTEP_NORMAL,
    FOOTSTEP_ROOF, FOOTSTEP_SNOW, FOOTSTEP_SPLASH, FOOTSTEP_TOTAL, FOOTSTEP_WOOD,
    bg_add_predictable_event, footstep_for_surface, pm_crash_land, pm_footsteps,
    pm_set_movement_dir, pm_water_events,
};
pub use weapon::{
    AIMSPREAD_MAXSPREAD, WEAPON_TABLE, WP_DUMMY_MG42, WP_NUM_WEAPONS, WeaponState,
    WeaponTableEntry, bg_is_skill_available, is_valid_weapon, owns_weapon,
    pm_adjust_aim_spread_scale, pm_cool_weapons, pm_weapon, pm_weapon_ammo_available,
    weapon_entry, weapon_has_all_types, weapon_has_type,
};

pub use clipmap::{ClipMap, ClipPlane, RADIUS_EPSILON, TraceResult, TraceSphere, angle_vectors};
pub use contents::{
    CONTENTS_AREAPORTAL, CONTENTS_BODY, CONTENTS_CLUSTERPORTAL, CONTENTS_CORPSE, CONTENTS_DETAIL,
    CONTENTS_DONOTENTER, CONTENTS_DONOTENTER_LARGE, CONTENTS_FOG, CONTENTS_ITEM, CONTENTS_JUMPPAD,
    CONTENTS_LAVA, CONTENTS_LIGHTGRID, CONTENTS_MISSILECLIP, CONTENTS_MONSTERCLIP, CONTENTS_MOVER,
    CONTENTS_NODROP, CONTENTS_ORIGIN, CONTENTS_PLAYERCLIP, CONTENTS_SLIME, CONTENTS_SOLID,
    CONTENTS_STRUCTURAL, CONTENTS_TELEPORTER, CONTENTS_TRANSLUCENT, CONTENTS_TRIGGER,
    CONTENTS_WATER, ContentFlags, ENTITYNUM_NONE, ENTITYNUM_WORLD, MASK_ALL, MASK_DEADSOLID,
    MASK_MISSILESIGHT, MASK_OPAQUE, MASK_PLAYERSOLID, MASK_SHOT, MASK_SOLID, MASK_WATER,
    SURF_ALPHASHADOW, SURF_CARPET, SURF_GLASS, SURF_GRASS, SURF_GRAVEL, SURF_HINT, SURF_LADDER,
    SURF_LANDMINE, SURF_LIGHTFILTER, SURF_METAL, SURF_MONSLICK_E, SURF_MONSLICK_N, SURF_MONSLICK_S,
    SURF_MONSLICK_W, SURF_MONSTERSLICK, SURF_NODAMAGE, SURF_NODLIGHT, SURF_NODRAW, SURF_NOIMPACT,
    SURF_NOLIGHTMAP, SURF_NOMARKS, SURF_NONSOLID, SURF_NOSTEPS, SURF_POINTLIGHT, SURF_ROOF,
    SURF_RUBBLE, SURF_SKIP, SURF_SKY, SURF_SLICK, SURF_SNOW, SURF_SPLASH, SURF_WOOD,
    SURFACE_CLIP_EPSILON, SurfaceFlags,
};
pub use patch_collide::{DEFAULT_COLLISION_PATCH_SUBDIVISIONS, PatchCollide, PatchFacet};
pub use pmove::{
    BUTTON_LEANLEFT, BUTTON_LEANRIGHT, Buttons, ChargeTimes, CompositeWorld, DT_BACK, DT_FORWARD,
    DynamicEntityCollider, EXTENDEDPRONE_TIME, EntityFlags, GroundState, HOLDBREATHTIME,
    INV_BINOCS, MAX_PERSISTANT, MAX_POWERUPS, MAX_PS_EVENTS, MAX_STATS, MAX_WEAPONS,
    PERS_HWEAPON_USE, PERS_TEAM, PM_JUMP_DELAY, PRONEDELAY_JUMP, PRONEDELAY_TOGGLE, PmFlags,
    PmType, PmoveConfig, PmoveExt, PmoveInput, PmoveLocals, PmovePlayerState, PmoveWorld,
    STAT_AIRLEFT, STAT_HEALTH, STAT_KEYS, STAT_PLAYER_CLASS, TEAM_SPECTATOR, WButtons,
    pm_accelerate, pm_air_move, pm_check_jump, pm_cmd_scale, pm_cmd_scale_2d, pm_drop_timers,
    pm_friction, pm_ground_trace, pm_ground_trace_full, pm_walk_move, pmove, pmove_final_time,
    pmove_single, snap_vector,
};
pub use slide::{
    DEAD_SQUARE_MAXS, MAX_CLIP_PLANES, OVERCLIP, pm_clip_velocity, pm_slide_move,
    pm_step_slide_move,
};
pub use wet_move::{
    BACK_MOVE_SCALE, CROUCH_MAXS, CROUCH_MINS, CROUCH_MOVE_SCALE, CROUCH_VIEWHEIGHT, DEAD_MAXS,
    DEAD_VIEWHEIGHT, FLY_ACCELERATE, FLY_FRICTION, JUMP_STAMINA_COST, LADDER_ACCELERATE,
    LADDER_JUMPOFF_SPEED, LADDER_SPEED, LADDER_STRAFE_SPEED, LEAN_MAX_OFFSET, LEAN_RATE,
    LadderState, MAX_SPRINT_TIME, PRONE_MAX_PITCH_DEG, PRONE_MAX_TURN_RATE_DEG, PRONE_MAXS,
    PRONE_MINS, PRONE_MOVE_SCALE, PRONE_VIEWHEIGHT, PW_ADRENALINE, SPRINT_BACK_SCALE,
    SPRINT_DRAIN_RATE, SPRINT_FORWARD_SCALE, SPRINT_REGEN_MOVE_RATE, SPRINT_REGEN_STILL_RATE,
    SPRINT_STRAFE_SCALE, STAND_MAXS, STAND_MINS, STAND_VIEWHEIGHT, STAT_SPRINTTIME,
    STRAFE_MOVE_SCALE, WATER_ACCELERATE, WATER_FRICTION, WATER_IDLE_SINK_SPEED,
    WATER_JUMP_VELOCITY, WATER_SWIM_SCALE, WATER_WADE_SCALE, calc_lean_view_origin, has_clearance,
    pm_check_duck, pm_check_ladder, pm_check_water_jump, pm_dead_move, pm_freeze_move,
    pm_ladder_move, pm_movement_speed_scale, pm_noclip_move, pm_set_water_level, pm_spectator_move,
    pm_update_lean, pm_update_sprint, pm_update_view_angles, pm_update_view_angles_with_world,
    pm_water_jump_move, pm_water_move,
};

#[cfg(test)]
mod tests {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspDrawVert, BspFace, BspHeader, BspLeaf,
        BspMap, BspModel, BspNode, BspPlane, BspShader, BspVisData, FaceType, LUMP_COUNT,
        LightGrid, LumpDirEntry,
    };
    use glam::{Vec2, Vec3};

    use super::*;

    /// Ergonomic builder for constructing synthetic `BspMap` collision worlds in unit tests.
    struct TestBspBuilder {
        shaders: Vec<BspShader>,
        planes: Vec<BspPlane>,
        brushes: Vec<BspBrush>,
        brush_sides: Vec<BspBrushSide>,
        draw_verts: Vec<BspDrawVert>,
        faces: Vec<BspFace>,
        world_brushes: Vec<i32>,
        world_faces: Vec<i32>,
        inline_models: Vec<BspModel>,
    }

    impl TestBspBuilder {
        fn new() -> Self {
            let mut b = Self {
                shaders: Vec::new(),
                planes: Vec::new(),
                brushes: Vec::new(),
                brush_sides: Vec::new(),
                draw_verts: Vec::new(),
                faces: Vec::new(),
                world_brushes: Vec::new(),
                world_faces: Vec::new(),
                inline_models: Vec::new(),
            };
            // Plane 0: root BSP splitting plane at x = 0.
            b.add_plane(Vec3::X, 0.0);
            b
        }

        fn add_shader(&mut self, name: &str, surface_flags: u32, content_flags: u32) -> i32 {
            let idx = self.shaders.len() as i32;
            self.shaders.push(BspShader {
                name: name.to_owned(),
                surface_flags: surface_flags as i32,
                content_flags: content_flags as i32,
            });
            idx
        }

        fn add_plane(&mut self, normal: Vec3, dist: f32) -> i32 {
            let idx = self.planes.len() as i32;
            self.planes.push(BspPlane { normal, dist });
            idx
        }

        /// Add an axial box brush `[mins, maxs]` to the worldspawn model.
        fn add_world_box(&mut self, mins: Vec3, maxs: Vec3, shader_num: i32) -> i32 {
            let brush_idx = self.push_box_brush(mins, maxs, shader_num);
            self.world_brushes.push(brush_idx);
            brush_idx
        }

        /// Add a custom convex brush defined by outward `(normal, dist)` planes to worldspawn.
        fn add_world_convex_brush(&mut self, planes: &[(Vec3, f32)], shader_num: i32) -> i32 {
            let first_side = self.brush_sides.len() as i32;
            for &(normal, dist) in planes {
                let plane_num = self.add_plane(normal.normalize(), dist);
                self.brush_sides.push(BspBrushSide {
                    plane_num,
                    shader_num,
                });
            }
            let brush_idx = self.brushes.len() as i32;
            self.brushes.push(BspBrush {
                first_side,
                num_sides: planes.len() as i32,
                shader_num,
            });
            self.world_brushes.push(brush_idx);
            brush_idx
        }

        /// Add an inline brush model (`*1`, `*2`, ...) containing a single axial box brush.
        fn add_inline_box_model(&mut self, mins: Vec3, maxs: Vec3, shader_num: i32) -> usize {
            let brush_idx = self.push_box_brush(mins, maxs, shader_num);
            let model_idx = 1 + self.inline_models.len();
            self.inline_models.push(BspModel {
                mins,
                maxs,
                first_face: 0,
                num_faces: 0,
                first_brush: brush_idx,
                num_brushes: 1,
            });
            model_idx
        }

        /// Add a `FaceType::Patch` Bezier patch to worldspawn.
        fn add_world_patch(
            &mut self,
            control_points: &[Vec3],
            width: i32,
            height: i32,
            shader_num: i32,
        ) -> i32 {
            let first_vert = self.draw_verts.len() as i32;
            for &pos in control_points {
                self.draw_verts.push(BspDrawVert {
                    position: pos,
                    uv0: Vec2::ZERO,
                    uv1: Vec2::ZERO,
                    normal: Vec3::Z,
                    color: [255, 255, 255, 255],
                });
            }
            let face_idx = self.faces.len() as i32;
            self.faces.push(BspFace {
                shader_num,
                fog_num: -1,
                face_type: FaceType::Patch,
                first_vert,
                num_verts: control_points.len() as i32,
                first_index: 0,
                num_indexes: 0,
                lightmap_num: -1,
                lightmap_x: 0,
                lightmap_y: 0,
                lightmap_width: 0,
                lightmap_height: 0,
                lightmap_origin: Vec3::ZERO,
                lightmap_vecs: [Vec3::X, Vec3::Y, Vec3::Z],
                patch_width: width,
                patch_height: height,
            });
            self.world_faces.push(face_idx);
            face_idx
        }

        fn push_box_brush(&mut self, mins: Vec3, maxs: Vec3, shader_num: i32) -> i32 {
            let first_side = self.brush_sides.len() as i32;
            let sides = [
                (Vec3::X, maxs.x),
                (-Vec3::X, -mins.x),
                (Vec3::Y, maxs.y),
                (-Vec3::Y, -mins.y),
                (Vec3::Z, maxs.z),
                (-Vec3::Z, -mins.z),
            ];
            for (normal, dist) in sides {
                let plane_num = self.add_plane(normal, dist);
                self.brush_sides.push(BspBrushSide {
                    plane_num,
                    shader_num,
                });
            }
            let brush_idx = self.brushes.len() as i32;
            self.brushes.push(BspBrush {
                first_side,
                num_sides: 6,
                shader_num,
            });
            brush_idx
        }

        fn build(self) -> ClipMap {
            let num_world_brushes = self.world_brushes.len() as i32;
            let num_world_faces = self.world_faces.len() as i32;

            // 2 leaves on either side of plane 0 (x = 0); both reference all world brushes/patches
            // so arbitrary geometries across x = 0 are tested (and deduplicated by ClipMap).
            let leaves = vec![
                BspLeaf {
                    cluster: 0,
                    area: 0,
                    mins: [0, -4096, -4096],
                    maxs: [4096, 4096, 4096],
                    first_leaf_face: 0,
                    num_leaf_faces: num_world_faces,
                    first_leaf_brush: 0,
                    num_leaf_brushes: num_world_brushes,
                },
                BspLeaf {
                    cluster: 1,
                    area: 0,
                    mins: [-4096, -4096, -4096],
                    maxs: [0, 4096, 4096],
                    first_leaf_face: 0,
                    num_leaf_faces: num_world_faces,
                    first_leaf_brush: 0,
                    num_leaf_brushes: num_world_brushes,
                },
            ];

            let nodes = vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-4096, -4096, -4096],
                maxs: [4096, 4096, 4096],
            }];

            let mut models = vec![BspModel {
                mins: Vec3::splat(-4096.0),
                maxs: Vec3::splat(4096.0),
                first_face: 0,
                num_faces: num_world_faces,
                first_brush: 0,
                num_brushes: num_world_brushes,
            }];
            models.extend(self.inline_models);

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
                shaders: self.shaders,
                planes: self.planes,
                nodes,
                leaves,
                leaf_faces: self.world_faces,
                leaf_brushes: self.world_brushes,
                models,
                brushes: self.brushes,
                brush_sides: self.brush_sides,
                draw_verts: self.draw_verts,
                draw_indexes: Vec::new(),
                fogs: Vec::new(),
                faces: self.faces,
                lightmaps: Vec::new(),
                light_grid: LightGrid::empty(),
                vis_data: BspVisData::default(),
            };

            ClipMap::from_bsp(&bsp)
        }
    }

    fn build_flat_floor_map() -> ClipMap {
        let mut b = TestBspBuilder::new();
        let solid = b.add_shader("textures/common/stone", SURF_METAL, CONTENTS_SOLID);
        b.add_world_box(
            Vec3::new(-2048.0, -2048.0, -64.0),
            Vec3::new(2048.0, 2048.0, 0.0),
            solid,
        );
        b.build()
    }

    // -----------------------------------------------------------------------
    // Issue #19 Tests: ClipMap, Bevels, StartSolid/AllSolid, Rotated Models,
    // TempBox, and PatchCollide
    // -----------------------------------------------------------------------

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

    // -----------------------------------------------------------------------
    // Issue #20 Tests: SnapVector, Strafe-Jump Air Accel, 18-unit Stairs,
    // and pmove_fixed Determinism
    // -----------------------------------------------------------------------

    #[test]
    fn snap_vector_rounds_to_nearest_integer_without_negative_zero() {
        let mut v = Vec3::new(12.6, -3.4, -0.2);
        snap_vector(&mut v);
        assert_eq!(v, Vec3::new(13.0, -3.0, 0.0));
        assert!(v.z.is_sign_positive());
    }

    #[test]
    fn air_strafe_jump_gains_speed_above_base_320_ups() {
        let world = ClipMap::empty();
        let config = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..PmoveConfig::default()
        };
        let mut ps = PmovePlayerState {
            origin: Vec3::new(0.0, 0.0, 1000.0),
            velocity: Vec3::new(320.0, 0.0, 150.0),
            ..PmovePlayerState::default()
        };

        let initial_horiz = ps.velocity.x.hypot(ps.velocity.y);
        for tick in 1..=50 {
            let vel_yaw = ps.velocity.y.atan2(ps.velocity.x).to_degrees();
            let input = PmoveInput {
                server_time: tick * 8,
                forward_move: 127,
                right_move: 127,
                angles: Vec3::new(0.0, vel_yaw, 0.0),
                ..PmoveInput::default()
            };
            pmove(&mut ps, &input, &world, &config);
        }

        let final_horiz = ps.velocity.x.hypot(ps.velocity.y);
        // `PM_CmdScale` caps the wish speed at `320 * runSpeedScale (0.8) = 256`, so holding
        // the 45 deg strafe angle tops out near 256 / cos(45 deg) = 362 ups.
        assert!(
            final_horiz > initial_horiz + 25.0,
            "authentic Q3/W:ET strafe-jump must accelerate beyond 320 ups: initial={initial_horiz}, final={final_horiz}"
        );
    }

    #[test]
    fn step_slide_move_climbs_16_unit_stair_and_blocks_24_unit_ledge() {
        let mut b = TestBspBuilder::new();
        let solid = b.add_shader("textures/stairs", 0, CONTENTS_SOLID);
        // Base floor z in [-64, 0]
        b.add_world_box(
            Vec3::new(-256.0, -128.0, -64.0),
            Vec3::new(512.0, 128.0, 0.0),
            solid,
        );
        // 16-unit climbable step (<= 18 step_size) at x in [40, 160], z in [0, 16]
        b.add_world_box(
            Vec3::new(40.0, -128.0, 0.0),
            Vec3::new(160.0, 128.0, 16.0),
            solid,
        );
        // 24-unit unclimbable wall above the step (> 18 step_size) at x in [160, 256], z in [0, 40]
        b.add_world_box(
            Vec3::new(160.0, -128.0, 0.0),
            Vec3::new(256.0, 128.0, 40.0),
            solid,
        );
        let cm = b.build();

        let config = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..PmoveConfig::default()
        };
        let mut ps = PmovePlayerState {
            origin: Vec3::new(0.0, 0.0, 24.125),
            ..PmovePlayerState::default()
        };

        // Walk forward 50 ticks (400ms) -> should step smoothly onto the 16-unit stair.
        for tick in 1..=50 {
            let input = PmoveInput {
                server_time: tick * 8,
                forward_move: 127,
                ..PmoveInput::default()
            };
            pmove(&mut ps, &input, &cm, &config);
        }
        assert!(
            ps.origin.x > 40.0,
            "expected to cross stair x=40, got {:?}",
            ps.origin
        );
        assert!(
            (ps.origin.z - 40.125).abs() < 0.25,
            "expected player standing on 16u step at z=40.125, got {:?}",
            ps.origin
        );

        // Keep walking 100 more ticks -> must be blocked by the 24-unit ledge at x=160.
        for tick in 51..=150 {
            let input = PmoveInput {
                server_time: tick * 8,
                forward_move: 127,
                ..PmoveInput::default()
            };
            pmove(&mut ps, &input, &cm, &config);
        }
        assert!(
            ps.origin.x <= 142.1,
            "24-unit ledge must block player before x=142, got {:?}",
            ps.origin
        );
        assert!(
            (ps.origin.z - 40.125).abs() < 0.25,
            "player must remain at z=40.125, got {:?}",
            ps.origin
        );
    }

    #[test]
    fn pmove_fixed_is_bit_for_bit_deterministic_across_framerates() {
        let cm = build_flat_floor_map();
        let config = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..PmoveConfig::default()
        };

        let initial = PmovePlayerState {
            origin: Vec3::new(0.0, 0.0, 24.125),
            ..PmovePlayerState::default()
        };

        // Simulate 400ms at 125 Hz (8ms steps), running then crouch-walking. (A held jump is
        // not frame-rate independent in the reference: `Pmove` rewrites `upmove` to 20 for the
        // remaining slices of a usercmd, which changes `PM_CmdScale`.)
        let mut ps_125hz = initial.clone();
        for t in (8..=400).step_by(8) {
            let input = PmoveInput {
                server_time: t,
                forward_move: 127,
                up_move: if t > 160 { -127 } else { 0 },
                ..PmoveInput::default()
            };
            pmove(&mut ps_125hz, &input, &cm, &config);
        }

        // Simulate the exact same 400ms at 50 Hz (20ms steps).
        let mut ps_50hz = initial;
        for t in (20..=400).step_by(20) {
            let input = PmoveInput {
                server_time: t,
                forward_move: 127,
                up_move: if t > 160 { -127 } else { 0 },
                ..PmoveInput::default()
            };
            pmove(&mut ps_50hz, &input, &cm, &config);
        }

        assert_eq!(ps_125hz.command_time, 400);
        assert_eq!(ps_50hz.command_time, 400);
        assert_eq!(ps_125hz.origin, ps_50hz.origin);
        assert_eq!(ps_125hz.velocity, ps_50hz.velocity);
        assert!(ps_125hz.origin.x > 30.0, "{:?}", ps_125hz.origin);
    }

    // -----------------------------------------------------------------------
    // Issue #21 Tests: Crouch/Prone Clearance, Sprint/Stamina, Leaning,
    // Ladders, Water Buoyancy/Swimming, and Special Movement Modes
    // -----------------------------------------------------------------------

    #[test]
    fn crouch_and_prone_respect_low_ceiling_clearance_and_turn_clamping() {
        let mut b = TestBspBuilder::new();
        let solid = b.add_shader("textures/ceiling", 0, CONTENTS_SOLID);
        // Floor z in [-64, 0]
        b.add_world_box(
            Vec3::new(-512.0, -512.0, -64.0),
            Vec3::new(512.0, 512.0, 0.0),
            solid,
        );
        // Crouch-only ceiling at z in [56, 100] over x in [0, 128]
        // (stand max z = 72.125 blocked; crouch max z = 48.125 clear; prone max z = 40.125 clear)
        b.add_world_box(
            Vec3::new(-32.0, -64.0, 56.0),
            Vec3::new(128.0, 64.0, 100.0),
            solid,
        );
        // Prone-only ceiling at z in [44, 100] over x in [128, 256]
        // (both stand & crouch blocked; prone max z = 40.125 clear)
        b.add_world_box(
            Vec3::new(128.0, -64.0, 44.0),
            Vec3::new(256.0, 64.0, 100.0),
            solid,
        );
        let cm = b.build();
        let config = PmoveConfig::default();

        // Start crouched under the 56u ceiling at x = 32. Server times start well past the
        // reference `pronedelay` (750ms) so the first prone request is honoured.
        let mut ps = PmovePlayerState {
            origin: Vec3::new(32.0, 0.0, 24.125),
            mins: CROUCH_MINS,
            maxs: CROUCH_MAXS,
            view_height: CROUCH_VIEWHEIGHT,
            pm_flags: PmFlags::DUCKED,
            command_time: 10_000,
            ..PmovePlayerState::default()
        };

        // Release crouch key -> standing is blocked by the 56u ceiling, must stay crouched!
        pmove(
            &mut ps,
            &PmoveInput {
                server_time: 10_016,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
        assert!(ps.is_crouched());
        assert_eq!(ps.maxs, CROUCH_MAXS);
        assert_eq!(ps.view_height, CROUCH_VIEWHEIGHT);

        // Toggle prone -> transitions into prone stance with prone bounds & view height.
        pmove(
            &mut ps,
            &PmoveInput {
                server_time: 10_032,
                wbuttons: WButtons::PRONE,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
        assert!(ps.is_prone());
        assert_eq!(ps.mins, PRONE_MINS);
        assert_eq!(ps.maxs, PRONE_MAXS);
        assert_eq!(ps.view_height, PRONE_VIEWHEIGHT);

        // ET:Legacy has no prone turn-rate limit: a 90 deg yaw turn is allowed when the legs
        // and head boxes have room, but pitch is clamped to +-40 deg around
        // `pmext->mountedWeaponAngles` (zero here).
        pmove(
            &mut ps,
            &PmoveInput {
                server_time: 10_048,
                angles: Vec3::new(80.0, 90.0, 0.0),
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
        assert!(
            (ps.view_angles.y - 90.0).abs() < 1e-3,
            "prone yaw turn into free space is allowed, got {}",
            ps.view_angles.y
        );
        assert!(
            // `AngleNormalize180` quantises to 16-bit angles (39.9957).
            (ps.view_angles.x - 40.0).abs() < 0.01,
            "prone pitch must be clamped to 40 deg, got {}",
            ps.view_angles.x
        );

        // Holding prone past the 750ms prone delay leaves prone; standing is blocked by the
        // 56u ceiling, so the player ends up crouched (`PM_CheckProne` -> `PM_CheckDuck`).
        pmove(
            &mut ps,
            &PmoveInput {
                server_time: 10_800,
                wbuttons: WButtons::PRONE,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
        assert!(!ps.is_prone());
        assert!(ps.is_crouched());
        assert_eq!(ps.view_height, CROUCH_VIEWHEIGHT);

        // Now place player prone under the 44u prone-only ceiling at x = 192.
        ps.origin = Vec3::new(192.0, 0.0, 24.125);
        ps.eflags.insert(EntityFlags::PRONE);
        ps.pm_flags.remove(PmFlags::DUCKED);
        ps.maxs = PRONE_MAXS;
        ps.view_height = PRONE_VIEWHEIGHT;
        ps.old_wbuttons = WButtons::empty();

        // Trying to exit prone under 44u ceiling must keep player prone!
        pmove(
            &mut ps,
            &PmoveInput {
                server_time: 10_816,
                wbuttons: WButtons::PRONE,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
        assert!(
            ps.is_prone(),
            "44u ceiling must prevent crouching or standing from prone"
        );
        assert_eq!(ps.maxs, PRONE_MAXS);
    }

    #[test]
    fn sprint_stamina_drains_regens_scales_directionally_and_respects_adrenaline() {
        let cm = build_flat_floor_map();
        let config = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..PmoveConfig::default()
        };

        let mut ps = PmovePlayerState {
            origin: Vec3::new(0.0, 0.0, 24.125),
            ..PmovePlayerState::default()
        };
        assert_eq!(ps.sprint_time, MAX_SPRINT_TIME);
        assert_eq!(ps.stats[STAT_SPRINTTIME], MAX_SPRINT_TIME);

        // Sprint forward for 1000ms: `PM_Sprint` drains `5000 * frametime` (40 per 8ms slice)
        // and `PM_CmdScale` uses `sprintSpeedScale` (320 * 1.1 = 352 ups).
        for t in (8..=1000).step_by(8) {
            pmove(
                &mut ps,
                &PmoveInput {
                    server_time: t,
                    buttons: Buttons::SPRINT,
                    forward_move: 127,
                    ..PmoveInput::default()
                },
                &cm,
                &config,
            );
        }
        assert_eq!(ps.sprint_time, MAX_SPRINT_TIME - 5000);
        assert_eq!(ps.stats[STAT_SPRINTTIME], MAX_SPRINT_TIME - 5000);
        let forward_sprint_speed = ps.velocity.x;
        assert!(
            forward_sprint_speed > 335.0,
            "forward sprint should exceed base 320 ups, got {forward_sprint_speed}"
        );

        // Stand still for 400ms (50 slices): recharge `500 * frametime`, doubled above 5000.
        for t in (1008..=1400).step_by(8) {
            pmove(
                &mut ps,
                &PmoveInput {
                    server_time: t,
                    ..PmoveInput::default()
                },
                &cm,
                &config,
            );
        }
        assert_eq!(ps.sprint_time, MAX_SPRINT_TIME - 5000 + 400);

        // The reference has no directional sprint scale: backpedal sprint is as fast.
        let mut ps_back = PmovePlayerState {
            origin: Vec3::new(0.0, 0.0, 24.125),
            ..PmovePlayerState::default()
        };
        for t in (8..=800).step_by(8) {
            pmove(
                &mut ps_back,
                &PmoveInput {
                    server_time: t,
                    buttons: Buttons::SPRINT,
                    forward_move: -127,
                    ..PmoveInput::default()
                },
                &cm,
                &config,
            );
        }
        assert!(
            (forward_sprint_speed + ps_back.velocity.x).abs() < 1.0,
            "backpedal sprint ({}) must match forward sprint ({forward_sprint_speed})",
            ps_back.velocity.x
        );

        // Adrenaline overrides stamina drain completely.
        ps.powerups[PW_ADRENALINE] = 10_000;
        for t in (1408..=2400).step_by(8) {
            pmove(
                &mut ps,
                &PmoveInput {
                    server_time: t,
                    buttons: Buttons::SPRINT,
                    forward_move: 127,
                    ..PmoveInput::default()
                },
                &cm,
                &config,
            );
        }
        assert_eq!(ps.sprint_time, MAX_SPRINT_TIME);
    }

    #[test]
    fn leaning_interpolates_smoothly_and_clips_camera_against_wall() {
        let mut b = TestBspBuilder::new();
        let solid = b.add_shader("textures/wall", 0, CONTENTS_SOLID);
        // Floor
        b.add_world_box(
            Vec3::new(-256.0, -256.0, -64.0),
            Vec3::new(256.0, 256.0, 0.0),
            solid,
        );
        // Wall immediately to the player's right (facing +X, right is -Y) at y in [-20, -10].
        b.add_world_box(
            Vec3::new(-64.0, -20.0, 0.0),
            Vec3::new(64.0, -10.0, 128.0),
            solid,
        );
        let cm = b.build();
        let config = PmoveConfig::default();

        // `PM_UpdateLean`: `leanf` is an offset in units, `LEAN_MAX = 28` reached in 200ms.
        let mut ps = PmovePlayerState {
            origin: Vec3::new(0.0, 120.0, 24.125),
            ..PmovePlayerState::default()
        };

        // Hold lean right for 50ms -> 50 / 200 * 28 = 7 units.
        pmove(
            &mut ps,
            &PmoveInput {
                server_time: 50,
                wbuttons: WButtons::LEANRIGHT,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
        assert!((ps.leanf - 7.0).abs() < 1e-4, "leanf={}", ps.leanf);

        // Hold lean right until fully leaned.
        for step in 2..=10 {
            pmove(
                &mut ps,
                &PmoveInput {
                    server_time: step * 50,
                    wbuttons: WButtons::LEANRIGHT,
                    ..PmoveInput::default()
                },
                &cm,
                &config,
            );
        }
        assert!((ps.leanf - 28.0).abs() < 1e-4, "leanf={}", ps.leanf);

        // Next to the wall the lean trace clips the offset.
        let mut near = PmovePlayerState {
            origin: Vec3::new(0.0, 20.0, 24.125),
            ..PmovePlayerState::default()
        };
        for step in 1..=10 {
            pmove(
                &mut near,
                &PmoveInput {
                    server_time: step * 50,
                    wbuttons: WButtons::LEANRIGHT,
                    ..PmoveInput::default()
                },
                &cm,
                &config,
            );
        }
        assert!(
            near.leanf > 0.0 && near.leanf < 27.0,
            "leanf={}",
            near.leanf
        );

        // Place player close to the right wall (y = -2.0; wall is at y = -10.0) and verify
        // `calc_lean_view_origin` clips the 4-unit camera probe before the wall!
        let clipped_eye = calc_lean_view_origin(
            Vec3::new(0.0, -2.0, 24.125),
            STAND_VIEWHEIGHT,
            Vec3::ZERO,
            16.0,
            &cm,
        );
        // Without clipping, eye.y would be -2.0 - 16.0 = -18.0 (inside wall).
        // With clipping, eye.y stops at -10.0 + 4.0 + 0.125 = -5.875.
        assert!(
            clipped_eye.y > -6.1 && clipped_eye.y < -5.5,
            "lean camera must clip before wall at y=-10, got {:?}",
            clipped_eye
        );
    }

    #[test]
    fn ladder_ascent_and_jumpoff_work_on_surf_ladder() {
        let mut b = TestBspBuilder::new();
        let floor = b.add_shader("textures/floor", 0, CONTENTS_SOLID);
        let ladder = b.add_shader("textures/ladder", SURF_LADDER, CONTENTS_SOLID);
        b.add_world_box(
            Vec3::new(-256.0, -256.0, -64.0),
            Vec3::new(256.0, 256.0, 0.0),
            floor,
        );
        // Vertical ladder wall at x in [20, 36], y in [-32, 32], z in [0, 256].
        b.add_world_box(
            Vec3::new(20.0, -32.0, 0.0),
            Vec3::new(36.0, 32.0, 256.0),
            ladder,
        );
        let cm = b.build();

        let config = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..PmoveConfig::default()
        };
        let mut ps = PmovePlayerState {
            origin: Vec3::new(1.5, 0.0, 24.125), // front edge at x=19.5, within 2u of ladder at x=20
            ..PmovePlayerState::default()
        };

        // Hold forward to climb up for 50 ticks (400ms).
        for tick in 1..=50 {
            pmove(
                &mut ps,
                &PmoveInput {
                    server_time: tick * 8,
                    forward_move: 127,
                    ..PmoveInput::default()
                },
                &cm,
                &config,
            );
        }
        assert!(ps.pm_flags.contains(PmFlags::LADDER));
        assert!(
            ps.origin.z > 50.0,
            "player should ascend ladder significantly, got {:?}",
            ps.origin
        );

        // Releasing forward: `PM_LadderMove` bleeds the vertical speed off with gravity and
        // the player hangs on the ladder (no jump-off impulse in the reference).
        let z_hold = ps.origin.z;
        for tick in 51..=100 {
            pmove(
                &mut ps,
                &PmoveInput {
                    server_time: tick * 8,
                    ..PmoveInput::default()
                },
                &cm,
                &config,
            );
        }
        assert!(ps.pm_flags.contains(PmFlags::LADDER));
        assert_eq!(ps.velocity.z, 0.0, "{:?}", ps.velocity);
        assert!(ps.origin.z >= z_hold, "{:?}", ps.origin);
    }

    #[test]
    fn water_levels_buoyancy_swimming_and_wading_scale() {
        let mut b = TestBspBuilder::new();
        let floor = b.add_shader("textures/floor", 0, CONTENTS_SOLID);
        let water = b.add_shader("textures/water", 0, CONTENTS_WATER);
        b.add_world_box(
            Vec3::new(-512.0, -512.0, -64.0),
            Vec3::new(512.0, 512.0, 0.0),
            floor,
        );
        // Deep water pool z in [0, 200]
        b.add_world_box(
            Vec3::new(-512.0, -512.0, 0.0),
            Vec3::new(512.0, 512.0, 200.0),
            water,
        );
        let cm = b.build();

        let config = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..PmoveConfig::default()
        };

        // Submerged idle player at z = 100 -> water_level == 3, buoyancy prevents freefall.
        let mut ps_sub = PmovePlayerState {
            origin: Vec3::new(0.0, 0.0, 100.0),
            ..PmovePlayerState::default()
        };
        for tick in 1..=50 {
            pmove(
                &mut ps_sub,
                &PmoveInput {
                    server_time: tick * 8,
                    ..PmoveInput::default()
                },
                &cm,
                &config,
            );
        }
        assert_eq!(ps_sub.water_level, 3);
        assert_eq!(ps_sub.water_type, CONTENTS_WATER);
        // In dry air 400ms of 800 ups² gravity drops velocity to -320 and z by -64u;
        // water buoyancy keeps sink velocity gentle (> -70 ups).
        assert!(
            ps_sub.velocity.z > -70.0,
            "water buoyancy must resist freefall gravity, got {:?}",
            ps_sub.velocity
        );

        // Holding up_move > 0 swims upward toward the surface.
        let z_before_swim = ps_sub.origin.z;
        for tick in 51..=100 {
            pmove(
                &mut ps_sub,
                &PmoveInput {
                    server_time: tick * 8,
                    up_move: 127,
                    ..PmoveInput::default()
                },
                &cm,
                &config,
            );
        }
        assert!(
            ps_sub.origin.z > z_before_swim + 10.0,
            "holding jump underwater must swim upward: before={z_before_swim}, after={}",
            ps_sub.origin.z
        );
    }

    #[test]
    fn special_movement_modes_noclip_spectator_dead_and_mg42() {
        let mut b = TestBspBuilder::new();
        let solid = b.add_shader("textures/wall", 0, CONTENTS_SOLID);
        b.add_world_box(
            Vec3::new(-256.0, -256.0, -64.0),
            Vec3::new(256.0, 256.0, 0.0),
            solid,
        );
        // Solid wall at x in [30, 50]
        b.add_world_box(
            Vec3::new(30.0, -128.0, 0.0),
            Vec3::new(50.0, 128.0, 128.0),
            solid,
        );
        let cm = b.build();
        let config = PmoveConfig {
            pmove_fixed: true,
            pmove_msec: 8,
            ..PmoveConfig::default()
        };

        // PM_NOCLIP passes straight through the wall.
        let mut noclip = PmovePlayerState {
            origin: Vec3::new(0.0, 0.0, 40.0),
            pm_type: PmType::Noclip,
            ..PmovePlayerState::default()
        };
        for tick in 1..=50 {
            pmove(
                &mut noclip,
                &PmoveInput {
                    server_time: tick * 8,
                    forward_move: 127,
                    ..PmoveInput::default()
                },
                &cm,
                &config,
            );
        }
        assert!(
            noclip.origin.x > 60.0,
            "noclip must pass through solid wall, got {:?}",
            noclip.origin
        );

        // PM_SPECTATOR flies freely in 3D but is stopped by the wall.
        let mut spec = PmovePlayerState {
            origin: Vec3::new(0.0, 0.0, 40.0),
            pm_type: PmType::Spectator,
            ..PmovePlayerState::default()
        };
        for tick in 1..=50 {
            pmove(
                &mut spec,
                &PmoveInput {
                    server_time: tick * 8,
                    forward_move: 127,
                    ..PmoveInput::default()
                },
                &cm,
                &config,
            );
        }
        assert!(
            spec.origin.x <= 12.1,
            "spectator must collide with wall at x=30, got {:?}",
            spec.origin
        );

        // Mounted MG42 (`PERS_HWEAPON_USE`) zeroes the movement input.
        let mut mg42 = PmovePlayerState {
            origin: Vec3::new(0.0, 0.0, 24.125),
            eflags: EntityFlags::MG42_ACTIVE,
            ..PmovePlayerState::default()
        };
        mg42.persistant[PERS_HWEAPON_USE] = 1;
        pmove(
            &mut mg42,
            &PmoveInput {
                server_time: 100,
                forward_move: 127,
                angles: Vec3::new(0.0, 30.0, 0.0),
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
        assert_eq!(mg42.origin, Vec3::new(0.0, 0.0, 24.125));
        assert_eq!(mg42.velocity, Vec3::ZERO);

        // PM_DEAD drops view_height to DEAD_VIEWHEIGHT and ignores movement input.
        let mut dead = PmovePlayerState {
            origin: Vec3::new(0.0, 0.0, 24.125),
            pm_type: PmType::Dead,
            ..PmovePlayerState::default()
        };
        pmove(
            &mut dead,
            &PmoveInput {
                server_time: 100,
                forward_move: 127,
                ..PmoveInput::default()
            },
            &cm,
            &config,
        );
        assert_eq!(dead.view_height, DEAD_VIEWHEIGHT);
        assert_eq!(dead.origin.x, 0.0);
    }
}
