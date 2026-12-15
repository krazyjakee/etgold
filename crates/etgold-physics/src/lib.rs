//! Exact native Z-up BSP ClipMap (`CM_BoxTrace`) and `bg_pmove` movement simulation
//! for Wolfenstein: Enemy Territory.
//!
//! This crate is 100% pure Rust (Bevy-free) and preserves native id Tech 3 **right-handed
//! Z-up `f32`** Quake units across all collision queries, Bezier patch facets, and movement
//! physics.

pub mod bg_classes;
pub mod bg_move;
pub mod bg_rules;
pub mod body;
pub mod clipmap;
pub mod collision_world;
pub mod contents;
pub mod egw_collision;
pub mod game_dialect;
pub mod game_profile;
pub mod patch_collide;
pub mod pm_debug;
pub mod pm_events;
pub mod pmove;
pub mod slide;
pub mod spatial_util;
pub mod vehicle;
pub mod weapon;
pub mod wet_move;

pub use bg_rules::{
    MAX_REINFSEEDS, REINF_BLUEDELT, REINF_RANGE, REINF_REDDELT, REINF_SEEDS, SKILL_XP_THRESHOLDS,
    ZOOM_PITCH_AMPLITUDE, ZOOM_PITCH_FREQUENCY, ZOOM_PITCH_MIN_AMPLITUDE, ZOOM_YAW_AMPLITUDE,
    ZOOM_YAW_FREQUENCY, ZOOM_YAW_MIN_AMPLITUDE, angle_normalize_180, angle_normalize_180_q3,
    angle_normalize_360, angle_normalize_360_q3, lerp_angle, reinf_seed_offset, scoped_sway_angles,
    skill_level_for_xp, skill_level_for_xp_f32,
};
pub use body::{
    PLAYER_HEAD_PRONE_MAXS, PLAYER_HEAD_PRONE_MINS, PLAYER_LEGS_PRONE_MAXS, PLAYER_LEGS_PRONE_MINS,
    head_collision_box_offset, legs_collision_box_offset, pm_check_prone, pm_correct_all_solid,
    pm_trace_all, pm_trace_all_parts, pm_trace_head, pm_trace_legs,
};
pub use pm_events::{
    EV_CHANGE_WEAPON, EV_CHANGE_WEAPON_2, EV_FALL_DMG_10, EV_FALL_DMG_15, EV_FALL_DMG_25,
    EV_FALL_DMG_50, EV_FALL_FAR, EV_FALL_MEDIUM, EV_FALL_NDIE, EV_FALL_SHORT, EV_FILL_CLIP,
    EV_FIRE_WEAPON, EV_FIRE_WEAPON_AAGUN, EV_FIRE_WEAPON_LASTSHOT, EV_FIRE_WEAPON_MG42,
    EV_FIRE_WEAPON_MOUNTEDMG42, EV_FIRE_WEAPONB, EV_FOOTSPLASH, EV_FOOTSTEP, EV_JUMP, EV_NOAMMO,
    EV_NOFIRE_UNDERWATER, EV_NONE, EV_SPINUP, EV_STEP_4, EV_STEP_8, EV_STEP_12, EV_STEP_16,
    EV_SWIM, EV_VENOM, EV_WATER_CLEAR, EV_WATER_LEAVE, EV_WATER_TOUCH, EV_WATER_UNDER,
    EV_WEAP_OVERHEAT, FOOTSTEP_CARPET, FOOTSTEP_GRASS, FOOTSTEP_GRAVEL, FOOTSTEP_METAL,
    FOOTSTEP_NORMAL, FOOTSTEP_ROOF, FOOTSTEP_SNOW, FOOTSTEP_SPLASH, FOOTSTEP_TOTAL, FOOTSTEP_WOOD,
    bg_add_predictable_event, footstep_for_surface, pm_crash_land, pm_footsteps,
    pm_set_movement_dir, pm_water_events,
};
pub use weapon::{
    AIMSPREAD_MAXSPREAD, ETMAIN_WEAPON_TABLE, WEAPON_TABLE, WP_DUMMY_MG42, WP_NUM_WEAPONS,
    WeaponState, WeaponTableEntry, bg_is_skill_available, is_valid_weapon, is_valid_weapon_for,
    owns_weapon, pm_adjust_aim_spread_scale, pm_cool_weapons, pm_weapon, pm_weapon_ammo_available,
    weapon_entry, weapon_entry_for, weapon_has_all_types, weapon_has_type,
};

pub use game_dialect::{GameDialect, WireLayout};
pub use game_profile::{
    ET_UNMAPPED, GameProfile, MOD_MOD_BAR, MOD_MOD_CENSORED, MOD_MOD_FEAR, MOD_MOD_GOOMBA,
    MOD_MOD_JOHNSON, MOD_MOD_JOHNSON_SCOPE, MOD_MOD_POISON, MOD_MOD_PORTAL_GUN, MOD_MOD_PPSH,
    MOD_MOD_SHOTGUN, MOD_MOD_STG44, MOD_MOD_THROWING_KNIFE, MOD_MOD_TRIPMINE, MOD_MOD_VENOM,
    ModCapabilities, WP_JAY_ADRENALINE_SHARE, WP_JAY_LANDMINE_BBETTY, WP_JAY_LANDMINE_PGAS,
    WP_JAY_MOLOTOV, WP_JAY_POISON_GAS, WP_MOD_ARTILLERY, WP_MOD_POISON_SYRINGE, WP_MOD_PORTAL_GUN,
    WP_MOD_PPSH, WP_MOD_SHOTGUN, WP_MOD_THROWING_KNIFE, WP_MOD_TRIPMINE, WP_NQ_BAR, WP_NQ_BAR_SET,
    WP_NQ_JOHNSON, WP_NQ_JOHNSON_SCOPE, WP_NQ_STG44, WP_NQ_VENOM,
};

pub use clipmap::{
    ClipMap, ClipPlane, RADIUS_EPSILON, TraceResult, TraceSphere, angle_vectors,
    vanilla_patch_planes_for_server,
};
pub use collision_world::{
    CollisionWorld, CollisionWorldPmoveAdapter, IbspCollisionWorld, LinkedEntity, MAX_AREA_PORTALS,
    MAX_MAP_AREA_BYTES,
};
pub use contents::{
    CONTENTS_AREAPORTAL, CONTENTS_BODY, CONTENTS_CLUSTERPORTAL, CONTENTS_CORPSE, CONTENTS_DETAIL,
    CONTENTS_DONOTENTER, CONTENTS_DONOTENTER_LARGE, CONTENTS_FOG, CONTENTS_ITEM, CONTENTS_JUMPPAD,
    CONTENTS_LAVA, CONTENTS_LIGHTGRID, CONTENTS_MISSILECLIP, CONTENTS_MONSTERCLIP, CONTENTS_MOVER,
    CONTENTS_NODROP, CONTENTS_ORIGIN, CONTENTS_PLAYERCLIP, CONTENTS_SLIME, CONTENTS_SOLID,
    CONTENTS_STRUCTURAL, CONTENTS_TELEPORTER, CONTENTS_TRANSLUCENT, CONTENTS_TRIGGER,
    CONTENTS_WATER, ENTITYNUM_NONE, ENTITYNUM_WORLD, MASK_ALL, MASK_DEADSOLID, MASK_MISSILESIGHT,
    MASK_OPAQUE, MASK_PLAYERSOLID, MASK_SHOT, MASK_SOLID, MASK_WATER, SURF_ALPHASHADOW,
    SURF_CARPET, SURF_GLASS, SURF_GRASS, SURF_GRAVEL, SURF_HINT, SURF_LADDER, SURF_LANDMINE,
    SURF_LIGHTFILTER, SURF_METAL, SURF_MONSLICK_E, SURF_MONSLICK_N, SURF_MONSLICK_S,
    SURF_MONSLICK_W, SURF_MONSTERSLICK, SURF_NODAMAGE, SURF_NODLIGHT, SURF_NODRAW, SURF_NOIMPACT,
    SURF_NOJUMPDELAY, SURF_NOLIGHTMAP, SURF_NOMARKS, SURF_NONSOLID, SURF_NOSTEPS, SURF_POINTLIGHT,
    SURF_ROOF, SURF_RUBBLE, SURF_SKIP, SURF_SKY, SURF_SLICK, SURF_SNOW, SURF_SPLASH, SURF_WOOD,
    SURFACE_CLIP_EPSILON,
};
pub use egw_collision::{
    ESL_MAGIC, EgwBspPrefabCollider, EgwCollisionWorld, EgwHeightfieldData, EgwTileSplatLayers,
    MAX_SPLAT_LAYER_DIM,
};
pub use pmove::{
    Buttons, ChargeTimes, CompositeColliderIndex, CompositeWorld, DT_BACK, DT_FORWARD,
    DynamicEntityCollider, EXTENDEDPRONE_TIME, EntityFlags, ForcedWeaponSelect, GroundState,
    HOLDBREATHTIME, INV_BINOCS, IndexedCompositeWorld, MAX_PERSISTANT, MAX_POWERUPS, MAX_PS_EVENTS,
    MAX_STATS, MAX_WEAPONS, PERS_HWEAPON_USE, PERS_TEAM, PM_JUMP_DELAY, PRONEDELAY_JUMP,
    PRONEDELAY_TOGGLE, PRONE_JUMP_DELAY_TIME, PmFlags, PmType, PmoveConfig, PmoveExt, PmoveInput,
    PmoveLocals, PmovePlayerState, PmoveWorld, STAT_AIRLEFT, STAT_HEALTH, STAT_KEYS,
    STAT_PLAYER_CLASS, TEAM_SPECTATOR, WButtons, etjump_map_has_jump_delay_bug, pm_drop_timers,
    pmove, pmove_final_time, snap_vector,
};
pub use slide::{
    DEAD_SQUARE_MAXS, MAX_CLIP_PLANES, OVERCLIP, pm_clip_velocity, pm_slide_move,
    pm_step_slide_move,
};
pub use spatial_util::compute_sweep_aabb;
pub use vehicle::definition::{
    BUILTIN_TANK_VEHICLE_TOML, BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML, DynamicSeatSpec,
    DynamicVehicleSpec, DynamicVehicleWeaponSpec, MAX_CUSTOM_VEHICLE_WEAPONS,
    MAX_HULL_COLLISION_BOXES, MAX_SUSPENSION_PROBES, MAX_VEHICLE_DEF_BYTES, MAX_VEHICLE_DEFS,
    MAX_VEHICLE_DISPLAY_NAME_LEN, MAX_VEHICLE_HEALTH, MAX_VEHICLE_NAME_LEN, MAX_VEHICLE_NODE_NAMES,
    MAX_VEHICLE_TAG_LEN, MAX_VEHICLE_VFS_PATH_LEN, MIN_SUSPENSION_PROBES,
    VEHICLE_DEF_SCHEMA_VERSION, VehicleAudioDef, VehicleAudioProfile, VehicleBuoyancyDef,
    VehicleClass, VehicleCustomWeaponDef, VehicleDamageMultipliers, VehicleDefError, VehicleDefId,
    VehicleDefRegistry, VehicleDefinition, VehicleEffectsDef, VehicleHandlingDef, VehicleHealthDef,
    VehicleHullBox, VehicleHullDef, VehicleMainCannonDef, VehicleRenderDef, VehicleSeatDef,
    VehicleSuspensionDef, VehicleTopMgDef, VehicleWeaponFireMode, VehicleWeaponsDef,
    canonical_vehicle_def_hash, format_vehicle_def_hash, normalize_vehicle_name, to_vehicle_spec,
    validate_vehicle_name, validate_vfs_path, vehicle_seat_weapon_muzzle_with_spec,
};
pub use vehicle::{
    DEFAULT_VMOVE_MSEC, MAX_VEHICLE_SEATS, OrientedBox, SeatRole, SeatSpec, SeatWorldPose,
    TANK_SPEC, TRANSPORT_TRUCK_SPEC, VEHICLE_CHASE_CAM_BACK_DIST, VEHICLE_CHASE_CAM_PITCH_MAX_DEG,
    VEHICLE_CHASE_CAM_PITCH_MIN_DEG, VEHICLE_CHASE_CAM_TRACE_HALF_EXTENT,
    VEHICLE_CHASE_CAM_UP_OFFSET, VehicleMoveInput, VehicleMoveState, VehicleSpec, VehicleType,
    VmoveConfig, approach_angle_deg, find_clear_exit_origin, find_clear_exit_origin_with_spec,
    is_oriented_hull_entity, mark_oriented_hull_entity, normalize_deg_360, point_in_oriented_box,
    shortest_deg_delta, tank_cannon_muzzle, tank_top_mg_muzzle, trace_oriented_box,
    vehicle_cannon_muzzle_with_spec, vehicle_chase_arm_direction, vehicle_local_to_world,
    vehicle_roof_exit_origin, vehicle_roof_exit_origin_with_spec, vehicle_seat_world_transform,
    vehicle_seat_world_transform_with_spec, vehicle_spec, vehicle_top_mg_muzzle_with_spec,
    vehicle_world_bounds, vehicle_world_bounds_with_spec, vmove, vmove_with_spec,
};
pub use wet_move::{
    CROUCH_MAXS, CROUCH_MINS, CROUCH_VIEWHEIGHT, DEAD_VIEWHEIGHT, MAX_SPRINT_TIME, PRONE_MAXS,
    PRONE_MINS, PRONE_VIEWHEIGHT, PW_ADRENALINE, STAND_MAXS, STAND_MINS, STAND_VIEWHEIGHT,
    STAT_SPRINTTIME, pm_update_view_angles, pm_update_view_angles_with_world,
};

#[cfg(test)]
mod tests;
