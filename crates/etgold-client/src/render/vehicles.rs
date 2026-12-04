//! Bevy 0.20 renderer for Native drivable multi-crew vehicles (`ET_VEHICLE`, issue #58 / plan §7b).
//!
//! Loads and articulates the original Wolfenstein: Enemy Territory vehicle `.md3` models directly
//! from the mounted VFS (`pak0.pk3`) with full Q3 shaders & PBR materials:
//! - **Battle Tank (`VehicleType::Tank`):**
//!   - Allies / Neutral: original temperate **Churchill Mk VII**
//!     (`models/mapobjects/tanks_sd/churchhill.md3` + `churchhill_turret.md3` +
//!     `churchhill_broken.md3`), mounted with `mg42nestbase.md3` / `mg42nest.md3` /
//!     `models/multiplayer/browning/thirdperson.md3`.
//!   - Axis: original desert **Churchill Mk VII**
//!     (`models/mapobjects/tanks_sd/churchhill_oasis.md3` + `churchhill_turret_oasis.md3` +
//!     `churchhill_broken_oasis.md3`), mounted with `mg42nestbase.md3` / `mg42nest.md3` /
//!     `models/mapobjects/tanks_sd/mg42.md3`.
//!   - Animates left & right tracks and cogwheels (`bits_forward`/`bits_backward`,
//!     `wheel_forward`/`wheel_backward`) from forward speed and neutral-steer hull rotation.
//! - **Transport Truck (`VehicleType::TransportTruck`):**
//!   - Original **Opel Blitz** (`models/mapobjects/blitz_sd/blitzbody.md3` +
//!     `blitzbody_damaged.MD3` + `blitzwheelsf.md3` + `blitzwheelsb.md3`) with front wheels split
//!     into independent steerable left/right hubs and spinning rear wheels.
//!
//! When `pak0.pk3` is not mounted (e.g. standalone `.egw` tests), gracefully falls back to bundled
//! glTF models (`models/vehicles/<name>_lod0.glb`) and then to primitive cuboids.
//!
//! All coordinates arrive in native id Tech 3 Z-up (`glam::Vec3`) and are converted to Bevy Y-up
//! strictly at this boundary via [`crate::render::coords`].
//!
//! Motion (#86): hulls are posed in `PostUpdate` after the cgame frame, from the same
//! presentation pose as the camera (sub-tick blended prediction for the local driver,
//! velocity-smoothed interpolation otherwise) plus a client-only cosmetic sprung body
//! ([`etgold_cgame::vehicles::VehicleSuspensionFx`]); seated crew are re-anchored onto the drawn
//! hull and truck wheels stay planted on the unsprung chassis.

mod impact;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::light::NotShadowCaster;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_cgame::CGameModule;
use etgold_cgame::bg_public::ET_PLAYER;
use etgold_cgame::vehicles::{
    SuspensionOffset, VehiclePoseSmoother, VehicleSuspensionFx, builtin_vehicle_registry,
    decode_vehicle_def_id, fallback_vehicle_type_for_spec, net_state_to_vehicle_move_with_spec,
    suspension_tuning_for_spec,
};
use etgold_models::{EvaluatedMesh, Md3Model};
use etgold_net::{ET_VEHICLE, VehicleNetState, decode_entity_vehicle_seat};
use etgold_physics::{
    DynamicVehicleSpec, TANK_SPEC, TRANSPORT_TRUCK_SPEC, VehicleDefId, VehicleDefRegistry,
    VehicleDefinition, VehicleMoveState, VehicleRenderDef, VehicleType, angle_vectors,
    shortest_deg_delta, vehicle_cannon_muzzle_with_spec, vehicle_local_to_world,
    vehicle_top_mg_muzzle_with_spec,
};

use self::impact::ShotHitKind;
use crate::audio::{AudioBus, PlaySoundEvent};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::LiveEntity;
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::et_to_bevy_pos;
use crate::render::material::{ModelMaterialCache, Q3EnhancedMaterial};
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, Q3ModelAssetParams, evaluated_static_mesh_to_bevy_mesh,
    glb_primitive_to_bevy_mesh_with_tangents, md3_parts_q3_custom, model_material_q3,
};
use crate::render::multiview::MultiviewCamera;
use crate::render::presets::VisualPreset;
use crate::render::sky::SkyPortalCamera;

// Original W:ET tank & truck `.md3` asset paths (`pak0.pk3`).
const CHURCHILL_HULL_ALLIES: &str = "models/mapobjects/tanks_sd/churchhill.md3";
const CHURCHILL_TURRET_ALLIES: &str = "models/mapobjects/tanks_sd/churchhill_turret.md3";
const CHURCHILL_BROKEN_ALLIES: &str = "models/mapobjects/tanks_sd/churchhill_broken.md3";
const CHURCHILL_HULL_AXIS: &str = "models/mapobjects/tanks_sd/churchhill_oasis.md3";
const CHURCHILL_TURRET_AXIS: &str = "models/mapobjects/tanks_sd/churchhill_turret_oasis.md3";
const CHURCHILL_BROKEN_AXIS: &str = "models/mapobjects/tanks_sd/churchhill_broken_oasis.md3";

const TANK_MG_BASE_MODEL: &str = "models/mapobjects/tanks_sd/mg42nestbase.md3";
const TANK_MG_NEST_MODEL: &str = "models/mapobjects/tanks_sd/mg42nest.md3";
const TANK_MG_AXIS_GUN_MODEL: &str = "models/mapobjects/tanks_sd/mg42.md3";
const TANK_MG_ALLIES_GUN_MODEL: &str = "models/multiplayer/browning/thirdperson.md3";

const TRACK_SHADER_FWD: &str = "models/mapobjects/tanks_sd/bits_forward";
const TRACK_SHADER_BACK: &str = "models/mapobjects/tanks_sd/bits_backward";
const WHEEL_SHADER_FWD: &str = "models/mapobjects/tanks_sd/wheel_forward";
const WHEEL_SHADER_BACK: &str = "models/mapobjects/tanks_sd/wheel_backward";

const BLITZ_BODY_MODEL: &str = "models/mapobjects/blitz_sd/blitzbody.md3";
const BLITZ_DAMAGED_MODEL: &str = "models/mapobjects/blitz_sd/blitzbody_damaged.MD3";
const BLITZ_WHEELS_FRONT_MODEL: &str = "models/mapobjects/blitz_sd/blitzwheelsf.md3";
const BLITZ_WHEELS_BACK_MODEL: &str = "models/mapobjects/blitz_sd/blitzwheelsb.md3";

/// Churchill hull `.md3` bottom sits at `z = -19.9`; lifting by `+20` plants the treads on `z = 0`.
const CHURCHILL_GROUND_OFFSET_ET: glam::Vec3 = glam::Vec3::new(0.0, 0.0, 20.0);
/// Fallback `tag_turret` on `churchhill.md3` when the tag entry is missing.
const CHURCHILL_TAG_TURRET_FALLBACK: glam::Vec3 = glam::Vec3::new(0.05, 0.45, 48.0);
/// Fallback `tag_player` on `churchhill_turret.md3`.
const CHURCHILL_TAG_PLAYER_FALLBACK: glam::Vec3 = glam::Vec3::new(-9.41, 16.81, 3.75);
/// Fallback `tag_mg42nest` on `mg42nestbase.md3`.
const MG42_NEST_TAG_FALLBACK: glam::Vec3 = glam::Vec3::new(0.03, -1.17, 27.98);
/// Fallback `tag_mg42` on `mg42nest.md3`.
const MG42_GUN_TAG_FALLBACK: glam::Vec3 = glam::Vec3::new(35.42, -3.19, 21.66);

/// `blitzbody.md3` spans `x = -1..281` (origin at rear bumper); `-140` centers it on the hull.
const BLITZ_CENTER_OFFSET_ET: glam::Vec3 = glam::Vec3::new(-140.0, 0.0, 0.0);
const BLITZ_TAG_WFRONT_FALLBACK: glam::Vec3 = glam::Vec3::new(239.5, 0.8, 20.62);
const BLITZ_TAG_WBACK_FALLBACK: glam::Vec3 = glam::Vec3::new(68.66, 0.81, 20.62);

// Original W:ET vehicle weapon & destruction audio paths (`pak0.pk3`).
// Continuous engine, turret traverse, and suspension audio are driven per frame by
// `crate::audio::vehicle_engine`.
const SOUND_TANK_FIRE: &str = "sound/vehicles/tank/tank_fire.wav";
const SOUND_MG42_FIRE: &str = "sound/weapons/mg42/mg42_fire.wav";
const SOUND_MG42_HEAT: &str = "sound/weapons/mg42/mg42_heat.wav";
const SOUND_BROWNING_FIRE: &str = "sound/weapons/browning/browning_fire.wav";
const SOUND_BROWNING_HEAT: &str = "sound/weapons/browning/browning_heat.wav";
const SOUND_VEHICLE_EXPLODE: &str = "sound/weapons/artillery/artillery_expl_1.wav";

/// Convert id Tech 3 Euler angles `[pitch, yaw, roll]` (degrees) into a Bevy Y-up [`Quat`] for a
/// mesh whose local axes follow `et_to_bevy_pos` (`+X` forward, `+Y` up, `+Z` right).
#[must_use]
pub fn et_model_angles_to_bevy_quat(angles_deg: glam::Vec3) -> Quat {
    let (fwd_et, right_et, up_et) = angle_vectors(angles_deg);
    let bevy_fwd = et_to_bevy_pos(fwd_et);
    let bevy_up = et_to_bevy_pos(up_et);
    let bevy_right = et_to_bevy_pos(right_et);
    Quat::from_mat3(&Mat3::from_cols(bevy_fwd, bevy_up, bevy_right)).normalize()
}

/// Client-side active [`VehicleDefRegistry`] synchronized from server configstrings
/// (`CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END`) and verified against the `sv_pure`-enforced
/// [`etgold_vfs::Vfs`] (#168).
#[derive(Resource, Debug, Clone)]
pub struct ClientVehicleDefs {
    /// Active validated vehicle definition registry (`0 = tank`, `1 = transport_truck`,
    /// `2+ = custom`).
    pub registry: Arc<VehicleDefRegistry>,
    /// Monotonic revision bumped whenever [`Self::registry`] is updated.
    pub revision: u64,
    /// Last `(cgame_vehicle_defs_revision, vfs_ptr)` synchronized from `CGameRuntime`.
    synced_key: Option<(u64, usize)>,
}

impl Default for ClientVehicleDefs {
    fn default() -> Self {
        Self {
            registry: Arc::clone(builtin_vehicle_registry()),
            revision: 0,
            synced_key: None,
        }
    }
}

impl ClientVehicleDefs {
    /// Reset back to built-in `tank` and `transport_truck` definitions (e.g. on disconnect).
    pub fn reset_to_builtins(&mut self) {
        self.registry = Arc::clone(builtin_vehicle_registry());
        self.revision = self.revision.wrapping_add(1);
        self.synced_key = None;
    }

    /// Synchronize vehicle definitions from `cgame` and `vfs` whenever the server's
    /// `CS_VEHICLE_DEFS_*` table or mounted VFS changes.
    ///
    /// Reads each referenced `vehicles/<name>.vehicle.toml` through the active `sv_pure`-enforced
    /// `vfs`, verifying its `canonical_vehicle_def_hash` against the server configstring entry.
    /// Returns `true` when the active registry changed.
    pub fn sync_from_cgame(
        &mut self,
        cgame: &mut etgold_cgame::CGameRuntime,
        vfs: Option<&etgold_vfs::Vfs>,
    ) -> bool {
        let vfs_ptr = vfs.map_or(0, |v| std::ptr::from_ref(v) as usize);
        let key = (cgame.state.vehicle_defs_revision, vfs_ptr);
        if self.synced_key == Some(key) {
            return false;
        }
        if !cgame.state.vehicle_def_wire_entries.is_empty()
            && let Some(vfs) = vfs
        {
            let report = cgame.load_vehicle_defs(true, |path| vfs.read_text(path).ok());
            tracing::info!(
                loaded = report.loaded,
                skipped = report.skipped,
                total = cgame.state.vehicle_defs.len(),
                "synchronized data-driven vehicle definitions from VFS"
            );
        }
        self.registry = Arc::clone(&cgame.state.vehicle_defs);
        self.revision = self.revision.wrapping_add(1);
        self.synced_key = Some((cgame.state.vehicle_defs_revision, vfs_ptr));
        true
    }
}

/// Pure articulated Bevy transforms derived from a [`VehicleNetState`] snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleArticulationTransforms {
    /// World transform of the vehicle hull root in Bevy Y-up space.
    pub hull: Transform,
    /// Local transform of the main turret relative to the hull root.
    pub turret_local: Transform,
    /// Local transform of the main cannon barrel relative to the turret.
    pub barrel_local: Transform,
    /// Local transform of the top-mounted MG relative to the turret (or hull when turretless).
    pub top_mg_local: Transform,
    /// Local wheel rotations `[FL, FR, RL, RR]` in Bevy Y-up space (steer + spin).
    pub wheel_rotations: [Quat; 4],
    /// Pure wheel spin rotation (non-steerable axles).
    pub wheel_spin: Quat,
    /// Combined steer * spin rotation (steerable axles).
    pub wheel_steer_spin: Quat,
}

/// Compute exact Bevy Y-up transforms for every articulated part of `net` using built-in
/// `TANK_SPEC` pivots (see [`vehicle_part_transforms_for_spec`] for any data-driven vehicle).
#[must_use]
pub fn vehicle_part_transforms(net: &VehicleNetState) -> VehicleArticulationTransforms {
    vehicle_part_transforms_inner(
        net,
        TANK_SPEC.turret_pivot_local,
        TANK_SPEC.top_mg_pivot_offset,
        true,
    )
}

/// Compute exact Bevy Y-up transforms for every articulated part of `net` using any data-driven
/// [`DynamicVehicleSpec`].
#[must_use]
pub fn vehicle_part_transforms_for_spec(
    net: &VehicleNetState,
    spec: &DynamicVehicleSpec,
) -> VehicleArticulationTransforms {
    vehicle_part_transforms_inner(
        net,
        spec.turret_pivot_local,
        spec.top_mg_pivot_offset,
        spec.turret_slew_deg_per_sec > 0.0,
    )
}

fn vehicle_part_transforms_inner(
    net: &VehicleNetState,
    turret_pivot_local: glam::Vec3,
    top_mg_pivot_offset: glam::Vec3,
    has_turret: bool,
) -> VehicleArticulationTransforms {
    let hull = Transform {
        translation: et_to_bevy_pos(net.origin),
        rotation: et_model_angles_to_bevy_quat(net.hull_angles),
        scale: Vec3::ONE,
    };

    let rel_turret_yaw = shortest_deg_delta(net.hull_angles.y, net.turret_yaw);
    let turret_local = Transform {
        translation: et_to_bevy_pos(turret_pivot_local),
        rotation: Quat::from_rotation_y(rel_turret_yaw.to_radians()),
        scale: Vec3::ONE,
    };

    // In id Tech 3, negative pitch aims UP; in Bevy model space (+X forward, +Y up, +Z right),
    // rotating +theta around +Z pitches +X upward toward +Y.
    let barrel_local = Transform {
        translation: Vec3::ZERO,
        rotation: Quat::from_rotation_z((-net.turret_pitch).to_radians()),
        scale: Vec3::ONE,
    };

    let mg_base_yaw = if has_turret {
        net.turret_yaw
    } else {
        net.hull_angles.y
    };
    let rel_mg_yaw = shortest_deg_delta(mg_base_yaw, net.top_mg_yaw);
    let top_mg_local = Transform {
        translation: et_to_bevy_pos(top_mg_pivot_offset),
        rotation: Quat::from_rotation_y(rel_mg_yaw.to_radians())
            * Quat::from_rotation_z((-net.top_mg_pitch).to_radians()),
        scale: Vec3::ONE,
    };

    let spin = Quat::from_rotation_z((-net.wheel_spin_deg).to_radians());
    let steer = Quat::from_rotation_y(net.steer_angle_deg.to_radians());
    let front_rot = steer * spin;
    let wheel_rotations = [front_rot, front_rot, spin, spin];

    VehicleArticulationTransforms {
        hull,
        turret_local,
        barrel_local,
        top_mg_local,
        wheel_rotations,
        wheel_spin: spin,
        wheel_steer_spin: front_rot,
    }
}

/// Marker component attached to the spawned Bevy root entity of a live `ET_VEHICLE`.
#[derive(Component, Debug, Clone, Copy)]
pub struct VehicleVisualRoot {
    /// Networked entity index (`EntityState::number`).
    pub entity_num: i32,
    /// Data-driven vehicle definition ID (`0 = tank`, `1 = transport_truck`, `2+ = custom`).
    pub def_id: VehicleDefId,
    /// Legacy/fallback archetype used when building this visual hierarchy.
    pub vehicle_type: VehicleType,
    /// Last synced destroyed/wreck state (triggers material or wreck-model swap on change).
    pub destroyed: bool,
    /// Last synced team affiliation (triggers skin/model swap on change).
    pub team_num: i32,
}

/// Track / cogwheel scroll direction for original Churchill `.md3` tread animation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum TrackMotion {
    #[default]
    Idle,
    Forward,
    Backward,
}

/// One animated tread or cogwheel mesh entity on a Churchill hull with its 3 shader states.
#[derive(Debug, Clone)]
struct AnimatedTrackSurface {
    entity: Entity,
    left_side: bool,
    idle: ModelMaterial,
    forward: ModelMaterial,
    backward: ModelMaterial,
    current: TrackMotion,
}

/// Geometric detail level for fallback `.glb` vehicle hulls (#58, #54).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum VehicleGlbLod {
    /// Full-detail fallback glTF rig (`*_lod0.glb`).
    #[default]
    Lod0,
    /// Simplified distant fallback glTF rig (`*_lod1.glb`).
    Lod1,
}

/// Hysteresis band (Quake units) preventing rapid LOD0 <-> LOD1 flicker at the switch boundary.
pub const VEHICLE_LOD1_HYSTERESIS: f32 = 128.0;

/// Resolved model asset selection for one `(VehicleDefinition, team_num, destroyed)` state (#168).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedVehicleRenderPaths {
    /// Built-in stock Churchill / Opel Blitz multi-`.md3` pipeline when rendering `tank` or
    /// `transport_truck`.
    pub legacy_stock_type: Option<VehicleType>,
    /// Explicit `.md3` hull path for custom `.md3` vehicles or `.md3` damaged wreck models.
    pub custom_md3_hull: Option<String>,
    /// Optional `.md3` turret path paired with [`Self::custom_md3_hull`].
    pub custom_md3_turret: Option<String>,
    /// Primary `.glb` LOD0 path (or damaged `.glb` path when `destroyed`).
    pub glb_lod0: Option<String>,
    /// Optional distant `.glb` LOD1 path (`None` when omitted or when showing a distinct
    /// `damaged_model`).
    pub glb_lod1: Option<String>,
    /// `true` when switching between intact and destroyed changes model files (requiring a rig
    /// respawn rather than a body-material tint swap).
    pub distinct_damaged_model: bool,
    /// `true` when team 1 vs team 2 uses distinct model files.
    pub distinct_team_models: bool,
}

fn is_md3_path(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".md3")
}

fn is_glb_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".glb") || lower.ends_with(".gltf")
}

/// Resolve the `.md3` / `.glb` render asset paths for any [`VehicleDefinition`], team, and
/// intact/destroyed state.
#[must_use]
pub fn resolve_vehicle_render_paths(
    def: &VehicleDefinition,
    team_num: i32,
    destroyed: bool,
) -> ResolvedVehicleRenderPaths {
    let is_axis = team_num == 1;
    let legacy_stock_type = match def.name.as_str() {
        "tank" => Some(VehicleType::Tank),
        "transport_truck" => Some(VehicleType::TransportTruck),
        _ => None,
    };
    let r = &def.render;
    let distinct_damaged_model = r.damaged_model.is_some() || r.stock_damaged_axis.is_some();
    let distinct_team_models = (r.stock_hull_axis.is_some()
        && r.stock_hull_axis != r.stock_hull_allies)
        || (r.stock_turret_axis.is_some() && r.stock_turret_axis != r.stock_turret_allies)
        || (r.stock_damaged_axis.is_some() && r.stock_damaged_axis != r.damaged_model);

    if legacy_stock_type.is_some() {
        let glb_lod0 = is_glb_path(&r.model_lod0).then(|| r.model_lod0.clone());
        let glb_lod1 = r
            .model_lod1
            .as_ref()
            .filter(|p| is_glb_path(p) && *p != &r.model_lod0)
            .cloned();
        return ResolvedVehicleRenderPaths {
            legacy_stock_type,
            custom_md3_hull: None,
            custom_md3_turret: None,
            glb_lod0,
            glb_lod1,
            distinct_damaged_model,
            distinct_team_models,
        };
    }

    if destroyed {
        let dmg_path = if is_axis {
            r.stock_damaged_axis
                .as_deref()
                .or(r.damaged_model.as_deref())
        } else {
            r.damaged_model.as_deref()
        };
        if let Some(dmg) = dmg_path {
            if is_md3_path(dmg) {
                return ResolvedVehicleRenderPaths {
                    legacy_stock_type: None,
                    custom_md3_hull: Some(dmg.to_owned()),
                    custom_md3_turret: None,
                    glb_lod0: is_glb_path(&r.model_lod0).then(|| r.model_lod0.clone()),
                    glb_lod1: None,
                    distinct_damaged_model,
                    distinct_team_models,
                };
            }
            if is_glb_path(dmg) {
                return ResolvedVehicleRenderPaths {
                    legacy_stock_type: None,
                    custom_md3_hull: None,
                    custom_md3_turret: None,
                    glb_lod0: Some(dmg.to_owned()),
                    glb_lod1: None,
                    distinct_damaged_model,
                    distinct_team_models,
                };
            }
        }
    }

    let team_hull = if is_axis {
        r.stock_hull_axis
            .as_deref()
            .or(r.stock_hull_allies.as_deref())
    } else {
        r.stock_hull_allies.as_deref()
    };
    let team_turret = if is_axis {
        r.stock_turret_axis
            .as_deref()
            .or(r.stock_turret_allies.as_deref())
    } else {
        r.stock_turret_allies.as_deref()
    };

    let custom_md3_hull = team_hull
        .filter(|p| is_md3_path(p))
        .or_else(|| is_md3_path(&r.model_lod0).then_some(r.model_lod0.as_str()))
        .map(str::to_owned);
    let custom_md3_turret = custom_md3_hull
        .as_ref()
        .and_then(|_| team_turret.filter(|p| is_md3_path(p)).map(str::to_owned));
    let glb_lod0 = is_glb_path(&r.model_lod0).then(|| r.model_lod0.clone());
    let glb_lod1 = r
        .model_lod1
        .as_ref()
        .filter(|p| is_glb_path(p) && *p != &r.model_lod0)
        .cloned();

    ResolvedVehicleRenderPaths {
        legacy_stock_type: None,
        custom_md3_hull,
        custom_md3_turret,
        glb_lod0,
        glb_lod1,
        distinct_damaged_model,
        distinct_team_models,
    }
}

/// Resolve the `.glb` VFS path for `def` at `lod` and intact/destroyed state.
#[must_use]
pub fn vehicle_glb_path_for_def(
    def: &VehicleDefinition,
    lod: VehicleGlbLod,
    destroyed: bool,
) -> Option<&str> {
    if destroyed
        && let Some(dmg) = def.render.damaged_model.as_deref()
        && is_glb_path(dmg)
    {
        return Some(dmg);
    }
    match lod {
        VehicleGlbLod::Lod0 => {
            is_glb_path(&def.render.model_lod0).then_some(&def.render.model_lod0)
        }
        VehicleGlbLod::Lod1 => def
            .render
            .model_lod1
            .as_deref()
            .filter(|p| is_glb_path(p))
            .or_else(|| is_glb_path(&def.render.model_lod0).then_some(&def.render.model_lod0)),
    }
}

/// Resolve the VFS path for `vtype` at `lod` from [`TANK_SPEC`] / [`TRANSPORT_TRUCK_SPEC`].
#[must_use]
pub const fn vehicle_glb_path(vtype: VehicleType, lod: VehicleGlbLod) -> &'static str {
    let spec = match vtype {
        VehicleType::Tank => &TANK_SPEC,
        VehicleType::TransportTruck => &TRANSPORT_TRUCK_SPEC,
    };
    match lod {
        VehicleGlbLod::Lod0 => spec.model_path,
        VehicleGlbLod::Lod1 => spec.lod1_model_path,
    }
}

/// Distance (Quake units) beyond which fallback `.glb` vehicles swap from LOD0 to LOD1,
/// calibrated per [`HardwareTier`] (#58, #54).
#[must_use]
pub const fn vehicle_lod1_distance_for_tier(tier: HardwareTier) -> f32 {
    match tier {
        HardwareTier::High => 4096.0,
        HardwareTier::Mid => 2816.0,
        HardwareTier::Low => 1536.0,
        HardwareTier::Software => 1024.0,
    }
}

/// Choose `Lod0` or `Lod1` for a fallback `.glb` vehicle at `distance_qu` Quake units from the
/// main camera, applying [`VEHICLE_LOD1_HYSTERESIS`] around `switch_distance` and degrading
/// safely to `Lod0` when LOD1 is absent or `distance_qu` is non-finite.
#[must_use]
pub fn select_vehicle_glb_lod(
    distance_qu: f32,
    switch_distance: f32,
    current_lod: VehicleGlbLod,
    has_lod1: bool,
) -> VehicleGlbLod {
    if !has_lod1
        || !distance_qu.is_finite()
        || distance_qu < 0.0
        || !switch_distance.is_finite()
        || switch_distance <= 0.0
    {
        return VehicleGlbLod::Lod0;
    }
    match current_lod {
        VehicleGlbLod::Lod0 => {
            if distance_qu >= switch_distance {
                VehicleGlbLod::Lod1
            } else {
                VehicleGlbLod::Lod0
            }
        }
        VehicleGlbLod::Lod1 => {
            let back_threshold = (switch_distance - VEHICLE_LOD1_HYSTERESIS).max(0.0);
            if distance_qu < back_threshold {
                VehicleGlbLod::Lod0
            } else {
                VehicleGlbLod::Lod1
            }
        }
    }
}

/// One spawned wheel node on a vehicle rig (supporting arbitrary axle counts and steering).
#[derive(Debug, Clone, Copy)]
struct SpawnedWheelNode {
    entity: Entity,
    pivot_bevy: Vec3,
    steerable: bool,
}

/// Articulated child subtree for one `.glb` vehicle LOD level under [`SpawnedVehicleRig::root`],
/// toggled via [`Visibility`] instead of despawning/respawning (#123).
#[derive(Debug, Clone)]
struct GlbLodBranch {
    container: Entity,
    turret: Option<Entity>,
    barrel: Option<Entity>,
    top_mg: Option<Entity>,
    wheels: Vec<SpawnedWheelNode>,
    hull_mesh_entities: Vec<Entity>,
}

/// Lazily attached LOD0 / LOD1 `.glb` subtrees for one vehicle rig (#123).
#[derive(Debug, Clone)]
struct GlbRigLods {
    active: VehicleGlbLod,
    branches: [Option<GlbLodBranch>; 2],
}

impl GlbRigLods {
    const fn slot(lod: VehicleGlbLod) -> usize {
        match lod {
            VehicleGlbLod::Lod0 => 0,
            VehicleGlbLod::Lod1 => 1,
        }
    }

    fn active_branch(&self) -> Option<&GlbLodBranch> {
        self.branches[Self::slot(self.active)].as_ref()
    }
}

/// Tracks child entity handles for one spawned Bevy vehicle hierarchy.
#[derive(Debug, Clone)]
struct SpawnedVehicleRig {
    root: Entity,
    def_id: VehicleDefId,
    /// `true` when spawned from `.md3` assets (wreck/team changes respawn the rig so broken hull
    /// models and team camo swap cleanly).
    is_stock_md3: bool,
    /// `true` when intact vs destroyed swaps model files (e.g. `damaged_model`).
    respawn_on_damage: bool,
    /// `true` when team changes swap model files.
    respawn_on_team: bool,
    /// `.glb` LOD branches toggled via [`Visibility`] (`None` for `.md3` or cuboid).
    glb_lods: Option<GlbRigLods>,
    turret: Option<Entity>,
    /// Pivot offset of the turret in Bevy Y-up hull space (stock Churchill vs GLB/primitive).
    turret_pivot_bevy: Vec3,
    barrel: Option<Entity>,
    /// Top-MG rotating yaw node (nested under turret, or directly under hull when turretless).
    top_mg: Option<Entity>,
    /// Optional separate pitch node for the stock MG42 / Browning gun mounted on `mg42nest`.
    top_mg_gun: Option<Entity>,
    wheels: Vec<SpawnedWheelNode>,
    hull_mesh_entities: Vec<Entity>,
    track_surfaces: Vec<AnimatedTrackSurface>,
    last_hull_yaw: f32,
    destroyed: bool,
    team_num: i32,
}

/// Reusable per-frame scratch maps/sets for [`sync_vehicle_entities_system`] (#123, #115).
#[derive(Default)]
pub struct VehicleSyncScratch {
    anchors: HashMap<i32, CrewAnchor>,
    seen: HashSet<i32>,
    stale: Vec<i32>,
    riders: HashMap<i32, (i32, bool)>,
    /// Cached `entity_num -> Bevy Entity` lookup for seated vehicle riders so steady-state
    /// re-anchoring visits only seated riders instead of scanning every [`LiveEntity`].
    rider_entities: HashMap<i32, Option<Entity>>,
    /// Reusable list of rider entity numbers missing from [`Self::rider_entities`] this frame.
    unresolved_riders: Vec<i32>,
}

/// Presentation-only motion of one rendered vehicle (#86): velocity feed-forward smoothing of
/// its interpolated pose and the cosmetic sprung body hung on it.
#[derive(Debug, Clone, Default)]
struct RenderedVehicleMotion {
    smoother: VehiclePoseSmoother,
    suspension: VehicleSuspensionFx,
}

/// Hull poses used to move seated crew onto the drawn hull.
#[derive(Debug, Clone, Copy)]
struct CrewAnchor {
    /// Hull the cgame placed remote crew on (the interpolated vehicle).
    interpolated: Transform,
    /// Hull the local player's seat was computed on (the predicted / ridden state).
    local: Option<Transform>,
    /// Hull actually drawn this frame.
    drawn: Transform,
    /// World yaw (ET degrees) of the drawn hull, used to extract pitch/roll tilt for seated crew.
    drawn_yaw_deg: f32,
}

/// Pitch/roll tilt component of a vehicle hull rotation (`R_hull * R_yaw^-1`) so a seated
/// character whose `rig.pivot` applies horizontal yaw inherits the hull's slope and suspension
/// pitch/roll without double-applying yaw.
fn hull_tilt_quat(hull_rot: Quat, yaw_deg: f32) -> Quat {
    let yaw_only = et_model_angles_to_bevy_quat(glam::Vec3::new(0.0, yaw_deg, 0.0));
    (hull_rot * yaw_only.inverse()).normalize()
}

/// Bevy Y-up hull root transform for a Z-up `origin` / `hull_angles`.
fn hull_transform(origin: glam::Vec3, hull_angles: glam::Vec3) -> Transform {
    Transform {
        translation: et_to_bevy_pos(origin),
        rotation: et_model_angles_to_bevy_quat(hull_angles),
        scale: Vec3::ONE,
    }
}

/// Rotation and offset of the unsprung `chassis` frame expressed in the sprung `body` frame:
/// a chassis-local point `p` sits at `offset + rotation * p` in body space.
fn chassis_in_body_space(body: &Transform, chassis: &Transform) -> (Quat, Vec3) {
    let body_inv = body.rotation.inverse();
    (
        (body_inv * chassis.rotation).normalize(),
        body_inv * (chassis.translation - body.translation),
    )
}

/// Squared position / scale tolerance (Quake units²) and quaternion component-delta² tolerance
/// (~0.001°) for [`set_transform_if_changed`], keeping parked vehicles from triggering Bevy
/// change detection and subtree transform propagation from sub-ulp smoother/suspension decay or
/// `±q` sign flips (#115).
const VEHICLE_TRANSFORM_POS_EPS_SQ: f32 = 1e-8;
const VEHICLE_TRANSFORM_ROT_EPS_SQ: f32 = 1e-10;
const VEHICLE_TRANSFORM_SCALE_EPS_SQ: f32 = 1e-8;

/// Epsilon-aware [`Transform`] comparison treating `q` and `-q` as identical rotations.
#[inline]
fn transform_approx_eq(a: &Transform, b: &Transform) -> bool {
    let aq = Vec4::from_array(a.rotation.to_array());
    let bq = Vec4::from_array(b.rotation.to_array());
    let q_diff = if a.rotation.dot(b.rotation) >= 0.0 {
        aq - bq
    } else {
        aq + bq
    };
    a.translation.distance_squared(b.translation) <= VEHICLE_TRANSFORM_POS_EPS_SQ
        && q_diff.length_squared() <= VEHICLE_TRANSFORM_ROT_EPS_SQ
        && a.scale.distance_squared(b.scale) <= VEHICLE_TRANSFORM_SCALE_EPS_SQ
}

/// Updates `tf` only when `next` differs beyond [`transform_approx_eq`], avoiding redundant Bevy
/// `Changed<Transform>` marks and hierarchy propagation on parked vehicles (#115).
#[inline]
fn set_transform_if_changed(mut tf: Mut<'_, Transform>, next: Transform) -> bool {
    if transform_approx_eq(&tf, &next) {
        return false;
    }
    tf.set_if_neq(next);
    true
}

/// Keeps `scratch.rider_entities` synchronized with currently seated `scratch.riders` in O(riders)
/// on steady frames via `Added<LiveEntity>` + direct entity validation, falling back to a single
/// `live_entities` scan only when a rider newly enters a vehicle or its cached `Entity` despawns.
/// Returns `true` when the fallback scan ran.
fn resolve_rider_entities(
    scratch: &mut VehicleSyncScratch,
    live_entities: &Query<(Entity, &LiveEntity)>,
    added_live_entities: &Query<(Entity, &LiveEntity), Added<LiveEntity>>,
) -> bool {
    scratch
        .rider_entities
        .retain(|num, _| scratch.riders.contains_key(num));
    for (entity, live) in added_live_entities {
        if scratch.riders.contains_key(&live.entity_num) {
            scratch.rider_entities.insert(live.entity_num, Some(entity));
        }
    }

    scratch.unresolved_riders.clear();
    for &rider_num in scratch.riders.keys() {
        match scratch.rider_entities.get(&rider_num) {
            Some(Some(entity)) => {
                let valid = live_entities
                    .get(*entity)
                    .is_ok_and(|(_, live)| live.entity_num == rider_num);
                if !valid {
                    scratch.unresolved_riders.push(rider_num);
                }
            }
            Some(None) => {}
            None => {
                scratch.unresolved_riders.push(rider_num);
            }
        }
    }
    if scratch.unresolved_riders.is_empty() {
        return false;
    }

    for &rider_num in &scratch.unresolved_riders {
        scratch.rider_entities.insert(rider_num, None);
    }
    let mut remaining = scratch.unresolved_riders.len();
    for (entity, live) in live_entities {
        if let Some(slot) = scratch.rider_entities.get_mut(&live.entity_num)
            && slot.is_none()
        {
            *slot = Some(entity);
            remaining -= 1;
            if remaining == 0 {
                break;
            }
        }
    }
    true
}

/// Carry `tf` rigidly from hull pose `from` to hull pose `to` (scale untouched).
fn reanchor(tf: &mut Transform, from: &Transform, to: &Transform) {
    let rot = (to.rotation * from.rotation.inverse()).normalize();
    let translation = to.translation + rot * (tf.translation - from.translation);
    let rotation = (rot * tf.rotation).normalize();
    if translation.is_finite() && rotation.is_finite() {
        tf.translation = translation;
        tf.rotation = rotation;
    }
}

/// Cached original W:ET `.md3` parts for one `(VehicleType, team_num, destroyed)` variant.
#[derive(Debug, Clone)]
struct StockMd3VehicleModel {
    hull_parts: Vec<StockSurfacePart>,
    hull_offset_bevy: Vec3,
    turret_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    turret_pivot_bevy: Vec3,
    mg_base_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    mg_base_offset_bevy: Vec3,
    mg_nest_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    mg_nest_pivot_bevy: Vec3,
    mg_gun_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    mg_gun_pivot_bevy: Vec3,
    /// `[FL, FR, RL, RR]` split wheel meshes & pivots (Opel Blitz).
    wheels: [Option<StockWheelPart>; 4],
}

#[derive(Debug, Clone)]
struct StockSurfacePart {
    mesh: Handle<Mesh>,
    material: ModelMaterial,
    /// Optional animated track/cogwheel state `(left_side, forward_mat, backward_mat)`.
    track_anim: Option<(bool, ModelMaterial, ModelMaterial)>,
    /// Whether this hull surface casts CSM shadows (`false` for small cogwheels, #122).
    casts_shadow: bool,
}

#[derive(Debug, Clone)]
struct StockWheelPart {
    pivot_bevy: Vec3,
    surfaces: Vec<(Handle<Mesh>, ModelMaterial)>,
}

/// Cache key for `.md3` vehicle models (built-in Churchill / Opel Blitz or custom `.md3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct StockModelKey {
    def_id: VehicleDefId,
    is_axis: bool,
    destroyed: bool,
}

/// Cache key for `.glb` vehicle models per definition, LOD, and intact/wreck state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct GlbModelKey {
    def_id: VehicleDefId,
    lod: VehicleGlbLod,
    destroyed: bool,
}

/// Proportional fallback cuboid meshes generated lazily from a custom [`DynamicVehicleSpec`]'s
/// hull bounds when its declared `.glb`/`.md3` asset is absent from the VFS.
#[derive(Debug, Clone)]
struct CustomCuboidMeshes {
    hull: Handle<Mesh>,
    hull_center_bevy: Vec3,
    wheel: Handle<Mesh>,
    turret: Option<Handle<Mesh>>,
    barrel: Option<Handle<Mesh>>,
}

/// Cached vehicle visuals (original W:ET `.md3`, custom `.md3`/`.glb`, and fallback cuboids).
#[derive(Resource, Default)]
pub struct VehicleVisualAssets {
    initialized: bool,
    mat_neutral: Handle<StandardMaterial>,
    mat_axis: Handle<StandardMaterial>,
    mat_allies: Handle<StandardMaterial>,
    mat_wreck: Handle<StandardMaterial>,
    mat_dark: Handle<StandardMaterial>,
    mat_wood: Handle<StandardMaterial>,
    tank_hull_mesh: Handle<Mesh>,
    tank_tread_mesh: Handle<Mesh>,
    tank_turret_mesh: Handle<Mesh>,
    tank_barrel_mesh: Handle<Mesh>,
    tank_mg_mesh: Handle<Mesh>,
    truck_cab_mesh: Handle<Mesh>,
    truck_bed_mesh: Handle<Mesh>,
    truck_wheel_mesh: Handle<Mesh>,
    custom_cuboids: HashMap<VehicleDefId, CustomCuboidMeshes>,
    spawned: HashMap<i32, SpawnedVehicleRig>,
    /// Stock or custom `.md3` vehicle rigs from VFS, keyed by `(def_id, is_axis, destroyed)`.
    stock_md3: HashMap<StockModelKey, Option<Arc<StockMd3VehicleModel>>>,
    /// glTF vehicle models (`*_lod0.glb` / `*_lod1.glb` / `damaged_model`) per `(def_id, lod,
    /// destroyed)`, read from the VFS of [`Self::gpu_state`].
    glb: HashMap<GlbModelKey, Option<Arc<VehicleGlbModel>>>,
    /// `(vfs_key, map_ptr, texture_epoch, preset, defs_ptr)` that cached GPU vehicle
    /// materials/meshes were built against; any change clears caches and respawns active rigs
    /// (#122, #168).
    gpu_state: Option<(usize, usize, u64, VisualPreset, usize)>,
    /// Presentation motion per networked vehicle (survives rig respawns / LOD swaps).
    motion: HashMap<i32, RenderedVehicleMotion>,
    /// cgame render time (ms, with sub-ms fraction) of the previous synced frame.
    last_render_time_ms: Option<f64>,
}

impl VehicleVisualAssets {
    /// Invalidates cached GPU vehicle materials/meshes whenever the VFS, loaded map,
    /// `TextureCache::epoch()` (`vid_restart`), or [`VisualPreset`] changes, returning any
    /// spawned vehicle root entities that must be despawned so they rebuild cleanly (#122).
    pub fn sync_gpu_state(
        &mut self,
        vfs_key: usize,
        map_ptr: usize,
        texture_epoch: u64,
        preset: VisualPreset,
    ) -> Vec<Entity> {
        self.sync_gpu_state_with_defs(vfs_key, map_ptr, texture_epoch, preset, 0)
    }

    /// [`Self::sync_gpu_state`] additionally keyed on the active [`VehicleDefRegistry`] pointer so
    /// newly loaded server vehicle definitions cleanly rebuild vehicle rigs (#168).
    pub fn sync_gpu_state_with_defs(
        &mut self,
        vfs_key: usize,
        map_ptr: usize,
        texture_epoch: u64,
        preset: VisualPreset,
        defs_ptr: usize,
    ) -> Vec<Entity> {
        let next = (vfs_key, map_ptr, texture_epoch, preset, defs_ptr);
        let Some(prev) = self.gpu_state else {
            self.gpu_state = Some(next);
            return Vec::new();
        };
        if prev == next {
            return Vec::new();
        }
        self.gpu_state = Some(next);
        self.stock_md3.clear();
        self.glb.clear();
        self.custom_cuboids.clear();
        if prev.0 != vfs_key || prev.1 != map_ptr {
            self.motion.clear();
            self.last_render_time_ms = None;
        }
        self.spawned.drain().map(|(_, rig)| rig.root).collect()
    }
}

/// Articulation group a glTF vehicle primitive belongs to (by its node name).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RigGroup {
    Hull,
    Turret,
    Barrel,
    TopMg,
    TrackLeft,
    TrackRight,
    Wheel { index: usize, steerable: bool },
}

/// Classify a glTF node name against a [`VehicleRenderDef`]'s declared articulation node names
/// (falling back to canonical `"turret"`, `"barrel"`, `"top_mg_mount"`, `"wheel_fl/fr/rl/rr"`).
fn classify_glb_node(node_name: &str, render: &VehicleRenderDef) -> RigGroup {
    let turret_name = render.turret_node.as_deref().unwrap_or("turret");
    if node_name.eq_ignore_ascii_case(turret_name) {
        return RigGroup::Turret;
    }
    let barrel_name = render.barrel_node.as_deref().unwrap_or("barrel");
    if node_name.eq_ignore_ascii_case(barrel_name) {
        return RigGroup::Barrel;
    }
    let top_mg_name = render.top_mg_node.as_deref().unwrap_or("top_mg_mount");
    if node_name.eq_ignore_ascii_case(top_mg_name) {
        return RigGroup::TopMg;
    }
    if !render.wheel_nodes.is_empty() {
        if let Some(index) = render
            .wheel_nodes
            .iter()
            .position(|w| w.eq_ignore_ascii_case(node_name))
        {
            let steerable = render
                .steerable_wheel_nodes
                .iter()
                .any(|s| s.eq_ignore_ascii_case(node_name));
            return RigGroup::Wheel { index, steerable };
        }
    } else {
        match node_name.to_ascii_lowercase().as_str() {
            "wheel_fl" => {
                return RigGroup::Wheel {
                    index: 0,
                    steerable: true,
                };
            }
            "wheel_fr" => {
                return RigGroup::Wheel {
                    index: 1,
                    steerable: true,
                };
            }
            "wheel_rl" => {
                return RigGroup::Wheel {
                    index: 2,
                    steerable: false,
                };
            }
            "wheel_rr" => {
                return RigGroup::Wheel {
                    index: 3,
                    steerable: false,
                };
            }
            _ => {}
        }
    }
    if render
        .track_nodes
        .iter()
        .any(|t| t.eq_ignore_ascii_case(node_name))
    {
        let lower = node_name.to_ascii_lowercase();
        let left_side = lower.contains("left") || lower.ends_with("_l") || lower.ends_with("-l");
        return if left_side {
            RigGroup::TrackLeft
        } else {
            RigGroup::TrackRight
        };
    }
    RigGroup::Hull
}

/// One mesh of a glTF vehicle model, re-centred on its articulation pivot.
#[derive(Debug, Clone)]
struct GlbRigPart {
    group: RigGroup,
    mesh: Handle<Mesh>,
    material: Handle<StandardMaterial>,
    /// Painted body panel (team tint / wreck swap).
    body: bool,
}

/// One articulated wheel hub extracted from a glTF vehicle model.
#[derive(Debug, Clone, Copy, Default)]
struct GlbWheelPivot {
    pivot_bevy: Option<Vec3>,
    steerable: bool,
}

/// A glTF vehicle model split into articulated parts.
#[derive(Debug, Clone, Default)]
struct VehicleGlbModel {
    parts: Vec<GlbRigPart>,
    /// Wheel pivots (Bevy Y-up, model space) indexed by `RigGroup::Wheel { index, .. }`.
    wheel_pivots: Vec<GlbWheelPivot>,
}

impl StockMd3VehicleModel {
    fn load_for_paths(
        paths: &ResolvedVehicleRenderPaths,
        spec: &DynamicVehicleSpec,
        is_axis: bool,
        destroyed: bool,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let vfs = ctx.vfs?;
        if let Some(legacy) = paths.legacy_stock_type {
            return match legacy {
                VehicleType::Tank => Self::load_churchill(vfs, is_axis, destroyed, ctx),
                VehicleType::TransportTruck => Self::load_blitz(vfs, destroyed, ctx),
            };
        }
        let hull_path = paths.custom_md3_hull.as_deref()?;
        Self::load_custom_md3(
            vfs,
            hull_path,
            paths.custom_md3_turret.as_deref(),
            spec,
            destroyed,
            ctx,
        )
    }

    fn load_custom_md3(
        vfs: &etgold_vfs::Vfs,
        hull_path: &str,
        turret_path: Option<&str>,
        spec: &DynamicVehicleSpec,
        destroyed: bool,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let hull_md3 = Md3Model::load_from_vfs(vfs, hull_path).ok()?;
        let hull_parts: Vec<StockSurfacePart> = md3_parts_q3_custom(&hull_md3, 0, None, None, ctx)
            .into_iter()
            .map(|(_, mesh, material)| StockSurfacePart {
                mesh,
                material,
                track_anim: None,
                casts_shadow: true,
            })
            .collect();
        if hull_parts.is_empty() {
            return None;
        }
        let tag_turret = hull_md3
            .tag("tag_turret", 0)
            .map_or(spec.turret_pivot_local, |t| t.origin);
        let turret_pivot_bevy = et_to_bevy_pos(tag_turret);
        let turret_parts: Vec<(Handle<Mesh>, ModelMaterial)> = if !destroyed {
            turret_path
                .and_then(|tp| Md3Model::load_from_vfs(vfs, tp).ok())
                .map(|m| {
                    md3_parts_q3_custom(&m, 0, None, None, ctx)
                        .into_iter()
                        .map(|(_, mesh, mat)| (mesh, mat))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        tracing::info!(
            %hull_path,
            hull_surfs = hull_parts.len(),
            turret_surfs = turret_parts.len(),
            "loaded custom .md3 vehicle model"
        );
        Some(Self {
            hull_parts,
            hull_offset_bevy: Vec3::ZERO,
            turret_parts,
            turret_pivot_bevy,
            mg_base_parts: Vec::new(),
            mg_base_offset_bevy: Vec3::ZERO,
            mg_nest_parts: Vec::new(),
            mg_nest_pivot_bevy: Vec3::ZERO,
            mg_gun_parts: Vec::new(),
            mg_gun_pivot_bevy: Vec3::ZERO,
            wheels: [None, None, None, None],
        })
    }

    fn load_churchill(
        vfs: &etgold_vfs::Vfs,
        is_axis: bool,
        destroyed: bool,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let hull_path = match (is_axis, destroyed) {
            (true, false) => CHURCHILL_HULL_AXIS,
            (true, true) => CHURCHILL_BROKEN_AXIS,
            (false, false) => CHURCHILL_HULL_ALLIES,
            (false, true) => CHURCHILL_BROKEN_ALLIES,
        };
        let hull_md3 = Md3Model::load_from_vfs(vfs, hull_path)
            .or_else(|_| {
                Md3Model::load_from_vfs(
                    vfs,
                    if destroyed {
                        CHURCHILL_BROKEN_ALLIES
                    } else {
                        CHURCHILL_HULL_ALLIES
                    },
                )
            })
            .ok()?;

        let tag_turret = hull_md3
            .tag("tag_turret", 0)
            .map_or(CHURCHILL_TAG_TURRET_FALLBACK, |t| t.origin);
        let turret_pivot_bevy = et_to_bevy_pos(tag_turret + CHURCHILL_GROUND_OFFSET_ET);

        let track_fwd = model_material_q3(ctx, TRACK_SHADER_FWD);
        let track_back = model_material_q3(ctx, TRACK_SHADER_BACK);
        let wheel_fwd = model_material_q3(ctx, WHEEL_SHADER_FWD);
        let wheel_back = model_material_q3(ctx, WHEEL_SHADER_BACK);

        let mut hull_parts = Vec::new();
        for (surf_idx, mesh, material) in md3_parts_q3_custom(&hull_md3, 0, None, None, ctx) {
            let sname = hull_md3
                .surfaces
                .get(surf_idx)
                .map_or("", |s| s.name.as_str())
                .to_ascii_lowercase();
            let track_anim = if !destroyed && sname.contains("tracks") {
                let left = sname.ends_with("-l") || sname.contains("left");
                track_fwd
                    .clone()
                    .zip(track_back.clone())
                    .map(|(f, b)| (left, f, b))
            } else if !destroyed && sname.contains("cogwheels") {
                let left = sname.ends_with("-l") || sname.contains("left");
                wheel_fwd
                    .clone()
                    .zip(wheel_back.clone())
                    .map(|(f, b)| (left, f, b))
            } else {
                None
            };
            let casts_shadow = !sname.contains("cogwheels");
            hull_parts.push(StockSurfacePart {
                mesh,
                material,
                track_anim,
                casts_shadow,
            });
        }
        if hull_parts.is_empty() {
            return None;
        }

        // Destroyed Churchill wreck displays the blown-out broken hull without an active turret.
        if destroyed {
            tracing::info!(%hull_path, parts = hull_parts.len(), "loaded original W:ET tank wreck");
            return Some(Self {
                hull_parts,
                hull_offset_bevy: et_to_bevy_pos(CHURCHILL_GROUND_OFFSET_ET),
                turret_parts: Vec::new(),
                turret_pivot_bevy,
                mg_base_parts: Vec::new(),
                mg_base_offset_bevy: Vec3::ZERO,
                mg_nest_parts: Vec::new(),
                mg_nest_pivot_bevy: Vec3::ZERO,
                mg_gun_parts: Vec::new(),
                mg_gun_pivot_bevy: Vec3::ZERO,
                wheels: [None, None, None, None],
            });
        }

        let turret_path = if is_axis {
            CHURCHILL_TURRET_AXIS
        } else {
            CHURCHILL_TURRET_ALLIES
        };
        let turret_md3 = Md3Model::load_from_vfs(vfs, turret_path)
            .or_else(|_| Md3Model::load_from_vfs(vfs, CHURCHILL_TURRET_ALLIES))
            .ok();
        let tag_player = turret_md3
            .as_ref()
            .and_then(|m| m.tag("tag_player", 0))
            .map_or(CHURCHILL_TAG_PLAYER_FALLBACK, |t| t.origin);
        let turret_parts: Vec<(Handle<Mesh>, ModelMaterial)> = turret_md3
            .as_ref()
            .map(|m| {
                md3_parts_q3_custom(m, 0, None, None, ctx)
                    .into_iter()
                    .map(|(_, mesh, mat)| (mesh, mat))
                    .collect()
            })
            .unwrap_or_default();

        // Top-mounted MG nest (`mg42nestbase` + `mg42nest` + `mg42` / `browning`).
        let base_md3 = Md3Model::load_from_vfs(vfs, TANK_MG_BASE_MODEL).ok();
        let nest_tag = base_md3
            .as_ref()
            .and_then(|m| m.tag("tag_mg42nest", 0))
            .map_or(MG42_NEST_TAG_FALLBACK, |t| t.origin);
        let mg_base_parts: Vec<(Handle<Mesh>, ModelMaterial)> = base_md3
            .as_ref()
            .map(|m| {
                md3_parts_q3_custom(m, 0, None, None, ctx)
                    .into_iter()
                    .map(|(_, mesh, mat)| (mesh, mat))
                    .collect()
            })
            .unwrap_or_default();

        let nest_md3 = Md3Model::load_from_vfs(vfs, TANK_MG_NEST_MODEL).ok();
        let gun_tag = nest_md3
            .as_ref()
            .and_then(|m| m.tag("tag_mg42", 0))
            .map_or(MG42_GUN_TAG_FALLBACK, |t| t.origin);
        let mg_nest_parts: Vec<(Handle<Mesh>, ModelMaterial)> = nest_md3
            .as_ref()
            .map(|m| {
                md3_parts_q3_custom(m, 0, None, None, ctx)
                    .into_iter()
                    .map(|(_, mesh, mat)| (mesh, mat))
                    .collect()
            })
            .unwrap_or_default();

        let gun_path = if is_axis {
            TANK_MG_AXIS_GUN_MODEL
        } else {
            TANK_MG_ALLIES_GUN_MODEL
        };
        let gun_md3 = Md3Model::load_from_vfs(vfs, gun_path)
            .or_else(|_| Md3Model::load_from_vfs(vfs, TANK_MG_AXIS_GUN_MODEL))
            .ok();
        let mg_gun_parts: Vec<(Handle<Mesh>, ModelMaterial)> = gun_md3
            .as_ref()
            .map(|m| {
                md3_parts_q3_custom(m, 0, None, None, ctx)
                    .into_iter()
                    .map(|(_, mesh, mat)| (mesh, mat))
                    .collect()
            })
            .unwrap_or_default();

        tracing::info!(
            %hull_path,
            %turret_path,
            %gun_path,
            hull_surfs = hull_parts.len(),
            turret_surfs = turret_parts.len(),
            "loaded original W:ET Churchill tank model"
        );
        Some(Self {
            hull_parts,
            hull_offset_bevy: et_to_bevy_pos(CHURCHILL_GROUND_OFFSET_ET),
            turret_parts,
            turret_pivot_bevy,
            mg_base_parts,
            mg_base_offset_bevy: et_to_bevy_pos(tag_player),
            mg_nest_parts,
            mg_nest_pivot_bevy: et_to_bevy_pos(tag_player + nest_tag),
            mg_gun_parts,
            mg_gun_pivot_bevy: et_to_bevy_pos(gun_tag),
            wheels: [None, None, None, None],
        })
    }

    fn load_blitz(
        vfs: &etgold_vfs::Vfs,
        destroyed: bool,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let body_path = if destroyed {
            BLITZ_DAMAGED_MODEL
        } else {
            BLITZ_BODY_MODEL
        };
        let body_md3 = Md3Model::load_from_vfs(vfs, body_path)
            .or_else(|_| Md3Model::load_from_vfs(vfs, BLITZ_BODY_MODEL))
            .ok()?;

        // Original `blitz_sd_windows` is an opaque envmap+diffuse shader because 2003 W:ET never
        // had a seated driver or cab interior. Swap it to translucent tinted automotive glass on
        // intact trucks (and omit shattered glass on destroyed wrecks), then add a dark inward
        // cab liner + interior (seat, dash, steering wheel, split-windshield mullion) so a seated
        // driver is clearly visible through the windshield and side windows.
        let glass_mat = (!destroyed).then(|| {
            ModelMaterial::Standard(ctx.materials.add(StandardMaterial {
                // Subtle WWII automotive glass tint with restrained specular reflectance so HDR
                // sky IBL doesn't wash out the cab interior or seated driver while still catching
                // a crisp grazing glass sheen from outside and inside.
                base_color: Color::srgba(0.32, 0.44, 0.48, 0.13),
                perceptual_roughness: 0.10,
                metallic: 0.0,
                reflectance: 0.18,
                alpha_mode: AlphaMode::Blend,
                cull_mode: None,
                double_sided: true,
                ..default()
            }))
        });

        let mut hull_parts: Vec<StockSurfacePart> = Vec::new();
        let mut window_parts: Vec<StockSurfacePart> = Vec::new();
        let mut cab_liner_eval: Option<EvaluatedMesh> = None;

        for (surf_idx, mesh, material) in md3_parts_q3_custom(&body_md3, 0, None, None, ctx) {
            let surf_name = body_md3
                .surfaces
                .get(surf_idx)
                .map_or("", |s| s.name.as_str());
            if surf_name.eq_ignore_ascii_case("windows") {
                if let Some(glass) = &glass_mat {
                    window_parts.push(StockSurfacePart {
                        mesh,
                        material: glass.clone(),
                        track_anim: None,
                        casts_shadow: false,
                    });
                }
                continue;
            }
            if surf_name.eq_ignore_ascii_case("cab")
                && let Ok(eval) = body_md3.evaluate_surface(surf_idx, 0, 0, 0.0)
            {
                cab_liner_eval = build_blitz_cab_liner(&eval);
            }
            hull_parts.push(StockSurfacePart {
                mesh,
                material,
                track_anim: None,
                casts_shadow: true,
            });
        }
        if hull_parts.is_empty() {
            return None;
        }

        append_blitz_cab_interior(
            &mut hull_parts,
            cab_liner_eval.as_ref(),
            destroyed,
            ctx.meshes,
            ctx.materials,
        );
        hull_parts.extend(window_parts);

        let tag_wfront = body_md3
            .tag("tag_wfront", 0)
            .map_or(BLITZ_TAG_WFRONT_FALLBACK, |t| t.origin);
        let tag_wback = body_md3
            .tag("tag_wback", 0)
            .map_or(BLITZ_TAG_WBACK_FALLBACK, |t| t.origin);

        let (fl, fr) = load_split_wheel_axle(
            vfs,
            BLITZ_WHEELS_FRONT_MODEL,
            tag_wfront + BLITZ_CENTER_OFFSET_ET,
            ctx,
        );
        let (rl, rr) = load_split_wheel_axle(
            vfs,
            BLITZ_WHEELS_BACK_MODEL,
            tag_wback + BLITZ_CENTER_OFFSET_ET,
            ctx,
        );

        tracing::info!(
            %body_path,
            hull_surfs = hull_parts.len(),
            "loaded original W:ET Opel Blitz truck model"
        );
        Some(Self {
            hull_parts,
            hull_offset_bevy: et_to_bevy_pos(BLITZ_CENTER_OFFSET_ET),
            turret_parts: Vec::new(),
            turret_pivot_bevy: Vec3::ZERO,
            mg_base_parts: Vec::new(),
            mg_base_offset_bevy: Vec3::ZERO,
            mg_nest_parts: Vec::new(),
            mg_nest_pivot_bevy: Vec3::ZERO,
            mg_gun_parts: Vec::new(),
            mg_gun_pivot_bevy: Vec3::ZERO,
            wheels: [fl, fr, rl, rr],
        })
    }
}

/// Build an inward-facing cab interior liner from `blitzbody.md3`'s outward-only `Cab` surface so
/// looking through the transparent windshield or side windows never reveals backface-culled roof,
/// rear wall, or door shells.
fn build_blitz_cab_liner(cab_eval: &EvaluatedMesh) -> Option<EvaluatedMesh> {
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();
    let mut remap: HashMap<u32, u32> = HashMap::new();

    for tri in cab_eval.indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0], tri[1], tri[2]);
        let (Some(&p0), Some(&p1), Some(&p2)) = (
            cab_eval.positions.get(i0 as usize),
            cab_eval.positions.get(i1 as usize),
            cab_eval.positions.get(i2 as usize),
        ) else {
            continue;
        };
        let centroid_centered = (p0 + p1 + p2) * (1.0 / 3.0) + BLITZ_CENTER_OFFSET_ET;
        // Restrict to the cab enclosure (`x = 24..86`, `z >= 26`) so hood/fenders stay single-sided.
        if !(24.0..=86.0).contains(&centroid_centered.x) || centroid_centered.z < 26.0 {
            continue;
        }
        let mut out_tri = [0u32; 3];
        for (slot, &orig_idx) in [i0, i2, i1].iter().enumerate() {
            let new_idx = *remap.entry(orig_idx).or_insert_with(|| {
                let idx = positions.len() as u32;
                let pos = cab_eval.positions[orig_idx as usize];
                let out_n = cab_eval
                    .normals
                    .get(orig_idx as usize)
                    .copied()
                    .unwrap_or(glam::Vec3::Z)
                    .normalize_or_zero();
                let in_n = -out_n;
                // Inset slightly inside the outer painted metal shell to prevent Z-fighting.
                positions.push(pos + in_n * 0.35);
                normals.push(in_n);
                uvs.push(
                    cab_eval
                        .uvs
                        .get(orig_idx as usize)
                        .copied()
                        .unwrap_or(glam::Vec2::ZERO),
                );
                idx
            });
            out_tri[slot] = new_idx;
        }
        indices.extend_from_slice(&out_tri);
    }

    if indices.is_empty() {
        return None;
    }
    Some(EvaluatedMesh {
        positions,
        normals,
        uvs,
        indices,
    })
}

/// Small mesh accumulator in ET Z-up centered coordinates (automatically shifted into `blitzbody`
/// MD3 local space and converted to Bevy Y-up with verified CCW outward winding).
#[derive(Default)]
struct BlitzInteriorMeshBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

impl BlitzInteriorMeshBuilder {
    /// Convert a centered ET Z-up point into `blitzbody.md3` local Bevy Y-up space.
    #[inline]
    fn to_md3_bevy(p_centered_et: glam::Vec3) -> Vec3 {
        et_to_bevy_pos(p_centered_et - BLITZ_CENTER_OFFSET_ET)
    }

    fn push_quad(&mut self, corners_et: [glam::Vec3; 4], normal_et: glam::Vec3) {
        let base = self.positions.len() as u32;
        let p = corners_et.map(Self::to_md3_bevy);
        let n = et_to_bevy_pos(normal_et).normalize_or_zero();
        for v in p {
            self.positions.push(v.to_array());
            self.normals.push(n.to_array());
        }
        self.uvs
            .extend_from_slice(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
        if (p[1] - p[0]).cross(p[2] - p[0]).dot(n) >= 0.0 {
            self.indices
                .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        } else {
            self.indices
                .extend_from_slice(&[base, base + 2, base + 1, base, base + 3, base + 2]);
        }
    }

    fn push_box(&mut self, min: glam::Vec3, max: glam::Vec3) {
        let (x0, y0, z0) = (min.x, min.y, min.z);
        let (x1, y1, z1) = (max.x, max.y, max.z);
        let v = |x, y, z| glam::Vec3::new(x, y, z);
        // +X front
        self.push_quad([v(x1, y0, z0), v(x1, y1, z0), v(x1, y1, z1), v(x1, y0, z1)], glam::Vec3::X);
        // -X rear
        self.push_quad([v(x0, y1, z0), v(x0, y0, z0), v(x0, y0, z1), v(x0, y1, z1)], glam::Vec3::NEG_X);
        // +Y left
        self.push_quad([v(x1, y1, z0), v(x0, y1, z0), v(x0, y1, z1), v(x1, y1, z1)], glam::Vec3::Y);
        // -Y right
        self.push_quad([v(x0, y0, z0), v(x1, y0, z0), v(x1, y0, z1), v(x0, y0, z1)], glam::Vec3::NEG_Y);
        // +Z top
        self.push_quad([v(x0, y0, z1), v(x1, y0, z1), v(x1, y1, z1), v(x0, y1, z1)], glam::Vec3::Z);
        // -Z bottom
        self.push_quad([v(x0, y1, z0), v(x1, y1, z0), v(x1, y0, z0), v(x0, y0, z0)], glam::Vec3::NEG_Z);
    }

    /// Push a rectangular prism aligned along the segment `a -> b` with rectangular cross-section
    /// half-extents `(half_u, half_v)` perpendicular to the segment.
    fn push_beam(
        &mut self,
        a: glam::Vec3,
        b: glam::Vec3,
        half_u: f32,
        half_v: f32,
        up_hint: glam::Vec3,
    ) {
        let axis = (b - a).normalize_or_zero();
        if axis.length_squared() < 1e-6 {
            return;
        }
        let u = axis.cross(up_hint).normalize_or_zero();
        let u = if u.length_squared() < 1e-6 {
            axis.cross(glam::Vec3::X).normalize_or_zero()
        } else {
            u
        };
        let v = u.cross(axis).normalize_or_zero();
        let ring = |c: glam::Vec3| -> [glam::Vec3; 4] {
            [
                c - u * half_u - v * half_v,
                c + u * half_u - v * half_v,
                c + u * half_u + v * half_v,
                c - u * half_u + v * half_v,
            ]
        };
        let ra = ring(a);
        let rb = ring(b);
        let side_normals = [-v, u, v, -u];
        for i in 0..4 {
            let j = (i + 1) % 4;
            self.push_quad([ra[i], ra[j], rb[j], rb[i]], side_normals[i]);
        }
        self.push_quad([ra[3], ra[2], ra[1], ra[0]], -axis);
        self.push_quad([rb[0], rb[1], rb[2], rb[3]], axis);
    }

    /// Push a 3-spoke steering wheel ring centered at `center` with plane normal `normal_et`
    /// pointing toward the driver.
    fn push_steering_wheel(
        &mut self,
        center: glam::Vec3,
        normal_et: glam::Vec3,
        radius: f32,
        rim_half_thick: f32,
    ) {
        let n = normal_et.normalize_or_zero();
        let right = glam::Vec3::Z.cross(n).normalize_or_zero();
        let up = n.cross(right).normalize_or_zero();
        const SEGMENTS: usize = 12;
        let pt = |angle: f32, r: f32| -> glam::Vec3 {
            center + (right * angle.cos() + up * angle.sin()) * r
        };
        for i in 0..SEGMENTS {
            let a0 = (i as f32 / SEGMENTS as f32) * std::f32::consts::TAU;
            let a1 = ((i + 1) as f32 / SEGMENTS as f32) * std::f32::consts::TAU;
            self.push_beam(
                pt(a0, radius),
                pt(a1, radius),
                rim_half_thick,
                rim_half_thick,
                n,
            );
        }
        // Center hub + 3 spokes (bottom, upper-left, upper-right).
        self.push_beam(
            center - n * 1.4,
            center + n * 1.4,
            2.1,
            2.1,
            up,
        );
        for deg in [270.0_f32, 30.0, 150.0] {
            let a = deg.to_radians();
            self.push_beam(center, pt(a, radius - rim_half_thick * 0.5), 0.75, 0.55, n);
        }
    }

    fn finish(self) -> Option<Mesh> {
        if self.indices.is_empty() {
            return None;
        }
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, self.positions);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, self.uvs);
        mesh.insert_indices(Indices::U32(self.indices));
        Some(mesh)
    }
}

/// Append the Opel Blitz cab interior (inward shell liner, floorboard, firewall, dashboard,
/// split-windshield divider, bench seat, steering column/wheel, and gearshift) to `hull_parts`.
fn append_blitz_cab_interior(
    hull_parts: &mut Vec<StockSurfacePart>,
    cab_liner_eval: Option<&EvaluatedMesh>,
    destroyed: bool,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
) {
    let steel_color = if destroyed {
        Color::srgb(0.08, 0.08, 0.08)
    } else {
        Color::srgb(0.15, 0.16, 0.15)
    };
    let seat_color = if destroyed {
        Color::srgb(0.07, 0.06, 0.06)
    } else {
        Color::srgb(0.28, 0.20, 0.14)
    };
    let wheel_color = if destroyed {
        Color::srgb(0.05, 0.05, 0.05)
    } else {
        Color::srgb(0.08, 0.08, 0.09)
    };

    let steel_mat = ModelMaterial::Standard(materials.add(StandardMaterial {
        base_color: steel_color,
        perceptual_roughness: 0.78,
        metallic: 0.22,
        ..default()
    }));
    let seat_mat = ModelMaterial::Standard(materials.add(StandardMaterial {
        base_color: seat_color,
        perceptual_roughness: 0.88,
        metallic: 0.02,
        ..default()
    }));
    let wheel_mat = ModelMaterial::Standard(materials.add(StandardMaterial {
        base_color: wheel_color,
        perceptual_roughness: 0.48,
        metallic: 0.15,
        ..default()
    }));

    if let Some(liner) = cab_liner_eval {
        let liner_mesh = evaluated_static_mesh_to_bevy_mesh(liner, false);
        hull_parts.push(StockSurfacePart {
            mesh: meshes.add(liner_mesh),
            material: steel_mat.clone(),
            track_anim: None,
            casts_shadow: false,
        });
    }

    // 1. Painted-steel interior structure: floorboard, firewall, dashboard, windshield mullion,
    //    steering column, and gearshift stalk.
    let mut steel = BlitzInteriorMeshBuilder::default();
    // Cab floorboard (sits cleanly above frame rails & wheel arches).
    steel.push_box(glam::Vec3::new(28.5, -39.0, 47.0), glam::Vec3::new(81.0, 41.5, 49.5));
    // Front firewall behind dashboard.
    steel.push_box(glam::Vec3::new(79.5, -37.0, 49.0), glam::Vec3::new(82.0, 39.5, 78.5));
    // Dashboard cowl & driver instrument binnacle.
    steel.push_box(glam::Vec3::new(71.5, -36.5, 70.5), glam::Vec3::new(80.5, 39.0, 78.5));
    steel.push_box(glam::Vec3::new(69.8, 11.0, 73.0), glam::Vec3::new(72.0, 25.0, 78.8));
    // Split-windshield center divider bar (matches `blitzbody.md3`'s +1.35 Y center, seated flush
    // into bottom sill and top header).
    steel.push_beam(
        glam::Vec3::new(82.6, 1.35, 78.8),
        glam::Vec3::new(77.0, 1.35, 99.4),
        1.0,
        0.9,
        glam::Vec3::Y,
    );
    // Steering column shaft from firewall up to the steering wheel hub (LHD: +Y).
    steel.push_beam(
        glam::Vec3::new(80.5, 18.0, 64.0),
        glam::Vec3::new(66.0, 18.0, 77.0),
        1.25,
        1.25,
        glam::Vec3::Z,
    );
    // Center gearshift stalk.
    steel.push_beam(
        glam::Vec3::new(62.5, 1.35, 49.5),
        glam::Vec3::new(57.5, 1.35, 72.0),
        0.65,
        0.65,
        glam::Vec3::Y,
    );
    if let Some(mesh) = steel.finish() {
        hull_parts.push(StockSurfacePart {
            mesh: meshes.add(mesh),
            material: steel_mat,
            track_anim: None,
            casts_shadow: false,
        });
    }

    // 2. Full-width leather/canvas cab bench seat & slightly reclined backrest.
    let mut seat = BlitzInteriorMeshBuilder::default();
    seat.push_box(glam::Vec3::new(31.0, -37.0, 49.5), glam::Vec3::new(53.5, 39.5, 61.5));
    seat.push_box(glam::Vec3::new(29.0, -37.0, 61.0), glam::Vec3::new(35.5, 39.5, 72.5));
    seat.push_box(glam::Vec3::new(28.5, -37.0, 72.0), glam::Vec3::new(34.0, 39.5, 83.0));
    if let Some(mesh) = seat.finish() {
        hull_parts.push(StockSurfacePart {
            mesh: meshes.add(mesh),
            material: seat_mat,
            track_anim: None,
            casts_shadow: false,
        });
    }

    // 3. Three-spoke WWII steering wheel + gearshift knob.
    let mut controls = BlitzInteriorMeshBuilder::default();
    controls.push_steering_wheel(
        glam::Vec3::new(65.5, 18.0, 77.5),
        glam::Vec3::new(-0.78, 0.0, 0.62),
        8.0,
        0.9,
    );
    controls.push_box(
        glam::Vec3::new(56.2, 0.05, 71.8),
        glam::Vec3::new(58.8, 2.65, 74.4),
    );
    if let Some(mesh) = controls.finish() {
        hull_parts.push(StockSurfacePart {
            mesh: meshes.add(mesh),
            material: wheel_mat,
            track_anim: None,
            casts_shadow: false,
        });
    }
}

/// Split a dual-wheel Opel Blitz axle `.md3` (`blitzwheelsf.md3` / `blitzwheelsb.md3`) across
/// `et_y = 0` into independent left (`y > 0`) and right (`y <= 0`) wheel meshes re-centered on
/// their respective wheel hubs so front wheels can steer and spin independently.
fn load_split_wheel_axle(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    axle_origin_et: glam::Vec3,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> (Option<StockWheelPart>, Option<StockWheelPart>) {
    let Ok(md3) = Md3Model::load_from_vfs(vfs, path) else {
        return (None, None);
    };
    let mut left_surfs: Vec<(EvaluatedMesh, ModelMaterial)> = Vec::new();
    let mut right_surfs: Vec<(EvaluatedMesh, ModelMaterial)> = Vec::new();

    for idx in 0..md3.surfaces.len() {
        let Ok(eval) = md3.evaluate_surface(idx, 0, 0, 0.0) else {
            continue;
        };
        let Some(shader) = md3.resolve_shader(idx, None) else {
            continue;
        };
        let Some(material) = model_material_q3(ctx, shader) else {
            continue;
        };
        let (l_mesh, r_mesh) = split_evaluated_mesh_by_y(&eval);
        if !l_mesh.indices.is_empty() {
            left_surfs.push((l_mesh, material.clone()));
        }
        if !r_mesh.indices.is_empty() {
            right_surfs.push((r_mesh, material));
        }
    }

    let build_side = |surfs: Vec<(EvaluatedMesh, ModelMaterial)>,
                      ctx: &mut Q3ModelAssetCtx<'_>|
     -> Option<StockWheelPart> {
        if surfs.is_empty() {
            return None;
        }
        let mut lo = glam::Vec3::splat(f32::INFINITY);
        let mut hi = glam::Vec3::splat(f32::NEG_INFINITY);
        for (eval, _) in &surfs {
            for &p in &eval.positions {
                lo = lo.min(p);
                hi = hi.max(p);
            }
        }
        if !lo.is_finite() || !hi.is_finite() {
            return None;
        }
        let center = (lo + hi) * 0.5;
        let surfaces = surfs
            .into_iter()
            .map(|(mut eval, mat)| {
                for p in &mut eval.positions {
                    *p -= center;
                }
                let needs_tangents = mat.needs_tangents(ctx.materials, ctx.q3_materials);
                let mesh = evaluated_static_mesh_to_bevy_mesh(&eval, needs_tangents);
                (ctx.meshes.add(mesh), mat)
            })
            .collect();
        Some(StockWheelPart {
            pivot_bevy: et_to_bevy_pos(axle_origin_et + center),
            surfaces,
        })
    };

    let left = build_side(left_surfs, ctx);
    let right = build_side(right_surfs, ctx);
    (left, right)
}

/// Partition an evaluated ET-space mesh into `y > 0` (left) and `y <= 0` (right) triangles.
fn split_evaluated_mesh_by_y(eval: &EvaluatedMesh) -> (EvaluatedMesh, EvaluatedMesh) {
    let mut left = EvaluatedMesh {
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
    };
    let mut right = EvaluatedMesh {
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
    };
    let mut l_map: HashMap<u32, u32> = HashMap::new();
    let mut r_map: HashMap<u32, u32> = HashMap::new();

    for tri in eval.indices.as_chunks::<3>().0 {
        let i0 = tri[0] as usize;
        let i1 = tri[1] as usize;
        let i2 = tri[2] as usize;
        if i0 >= eval.positions.len() || i1 >= eval.positions.len() || i2 >= eval.positions.len() {
            continue;
        }
        let avg_y = (eval.positions[i0].y + eval.positions[i1].y + eval.positions[i2].y) / 3.0;
        let (dst, map) = if avg_y > 0.0 {
            (&mut left, &mut l_map)
        } else {
            (&mut right, &mut r_map)
        };
        for &src in tri {
            let new_idx = *map.entry(src).or_insert_with(|| {
                let id = dst.positions.len() as u32;
                let s = src as usize;
                dst.positions.push(eval.positions[s]);
                dst.normals
                    .push(eval.normals.get(s).copied().unwrap_or(glam::Vec3::Z));
                dst.uvs.push(eval.uvs.get(s).copied().unwrap_or_default());
                id
            });
            dst.indices.push(new_idx);
        }
    }

    (left, right)
}

impl VehicleGlbModel {
    fn load_for_def(
        vfs: &etgold_vfs::Vfs,
        path: &str,
        def: &VehicleDefinition,
        spec: &DynamicVehicleSpec,
        lod: VehicleGlbLod,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
    ) -> Option<Self> {
        let scene = crate::render::egw_world::read_glb_scene(vfs, path)?;
        let mats: Vec<(Handle<StandardMaterial>, bool, bool)> = scene
            .materials
            .iter()
            .map(|m| {
                let body = m
                    .name
                    .as_deref()
                    .is_some_and(|n| n.ends_with("_armor") || n.ends_with("_body"));
                let has_normal = m.normal_texture.is_some();
                (
                    materials.add(crate::render::egw_world::glb_standard_material(m)),
                    body,
                    has_normal,
                )
            })
            .collect();
        let default_mat = materials.add(StandardMaterial::default());
        let has_turret = spec.turret_slew_deg_per_sec > 0.0;
        let turret_pivot = spec.turret_pivot_local;
        let mg_pivot = if has_turret {
            turret_pivot + spec.top_mg_pivot_offset
        } else {
            spec.top_mg_pivot_offset
        };
        let mut model = Self::default();
        for prim in &scene.primitives {
            let group = classify_glb_node(prim.node_name.as_deref().unwrap_or(""), &def.render);
            let pivot = match group {
                RigGroup::Hull | RigGroup::TrackLeft | RigGroup::TrackRight => glam::Vec3::ZERO,
                RigGroup::Turret | RigGroup::Barrel => turret_pivot,
                RigGroup::TopMg => mg_pivot,
                RigGroup::Wheel { index, steerable } => {
                    let (lo, hi) = prim.positions.iter().fold(
                        (glam::Vec3::splat(f32::MAX), glam::Vec3::splat(f32::MIN)),
                        |(lo, hi), p| (lo.min(*p), hi.max(*p)),
                    );
                    let center = if lo.is_finite() && hi.is_finite() {
                        (lo + hi) * 0.5
                    } else {
                        glam::Vec3::ZERO
                    };
                    if model.wheel_pivots.len() <= index {
                        model
                            .wheel_pivots
                            .resize(index + 1, GlbWheelPivot::default());
                    }
                    model.wheel_pivots[index] = GlbWheelPivot {
                        pivot_bevy: Some(et_to_bevy_pos(center)),
                        steerable,
                    };
                    center
                }
            };
            let mut local = prim.clone();
            for p in &mut local.positions {
                *p -= pivot;
            }
            let (material, body, has_normal) = prim
                .material
                .and_then(|i| mats.get(i).cloned())
                .unwrap_or_else(|| (default_mat.clone(), false, false));
            let mesh = meshes.add(glb_primitive_to_bevy_mesh_with_tangents(&local, has_normal));
            model.parts.push(GlbRigPart {
                group,
                mesh,
                material,
                body,
            });
        }
        tracing::info!(
            %path,
            vehicle = %def.name,
            ?lod,
            parts = model.parts.len(),
            wheels = model.wheel_pivots.len(),
            "loaded glTF vehicle model"
        );
        (!model.parts.is_empty()).then_some(model)
    }
}

impl VehicleVisualAssets {
    fn ensure_initialized(
        &mut self,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
    ) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        self.mat_neutral = materials.add(StandardMaterial {
            base_color: Color::srgb(0.36, 0.38, 0.32),
            metallic: 0.3,
            perceptual_roughness: 0.72,
            ..default()
        });
        self.mat_axis = materials.add(StandardMaterial {
            base_color: Color::srgb(0.34, 0.36, 0.38),
            metallic: 0.35,
            perceptual_roughness: 0.68,
            ..default()
        });
        self.mat_allies = materials.add(StandardMaterial {
            base_color: Color::srgb(0.28, 0.35, 0.24),
            metallic: 0.30,
            perceptual_roughness: 0.74,
            ..default()
        });
        self.mat_wreck = materials.add(StandardMaterial {
            base_color: Color::srgb(0.11, 0.10, 0.10),
            metallic: 0.15,
            perceptual_roughness: 0.94,
            ..default()
        });
        self.mat_dark = materials.add(StandardMaterial {
            base_color: Color::srgb(0.16, 0.17, 0.18),
            metallic: 0.55,
            perceptual_roughness: 0.55,
            ..default()
        });
        self.mat_wood = materials.add(StandardMaterial {
            base_color: Color::srgb(0.42, 0.32, 0.21),
            metallic: 0.05,
            perceptual_roughness: 0.88,
            ..default()
        });

        // Dimensions match TANK_SPEC / TRANSPORT_TRUCK_SPEC in Bevy Y-up (+X length, +Y height, +Z width).
        self.tank_hull_mesh = meshes.add(Cuboid::new(186.0, 44.0, 76.0));
        self.tank_tread_mesh = meshes.add(Cuboid::new(184.0, 38.0, 18.0));
        self.tank_turret_mesh = meshes.add(Cuboid::new(82.0, 30.0, 68.0));
        self.tank_barrel_mesh = meshes.add(Cuboid::new(92.0, 9.0, 9.0));
        self.tank_mg_mesh = meshes.add(Cuboid::new(42.0, 6.0, 6.0));

        self.truck_cab_mesh = meshes.add(Cuboid::new(82.0, 50.0, 72.0));
        self.truck_bed_mesh = meshes.add(Cuboid::new(124.0, 28.0, 82.0));
        let r = TRANSPORT_TRUCK_SPEC.wheel_radius;
        self.truck_wheel_mesh = meshes.add(Cuboid::new(r * 2.0, r * 2.0, 15.0));
    }

    fn body_material(&self, team_num: i32, destroyed: bool) -> Handle<StandardMaterial> {
        if destroyed {
            self.mat_wreck.clone()
        } else {
            match team_num {
                1 => self.mat_axis.clone(),
                2 => self.mat_allies.clone(),
                _ => self.mat_neutral.clone(),
            }
        }
    }

    fn custom_cuboid_meshes(
        &mut self,
        def_id: VehicleDefId,
        spec: &DynamicVehicleSpec,
        meshes: &mut Assets<Mesh>,
    ) -> CustomCuboidMeshes {
        self.custom_cuboids
            .entry(def_id)
            .or_insert_with(|| {
                let ext = (spec.hull_maxs - spec.hull_mins).max(glam::Vec3::splat(16.0));
                let hull_h = (spec.deck_height - spec.ground_clearance)
                    .clamp(14.0, ext.z)
                    .max(14.0);
                let hull_center_et = glam::Vec3::new(
                    (spec.hull_mins.x + spec.hull_maxs.x) * 0.5,
                    (spec.hull_mins.y + spec.hull_maxs.y) * 0.5,
                    spec.ground_clearance + hull_h * 0.5,
                );
                // Bevy Y-up: +X length, +Y height, +Z width.
                let hull = meshes.add(Cuboid::new(ext.x, hull_h, ext.y));
                let r = spec.wheel_radius.clamp(6.0, 48.0);
                let wheel = meshes.add(Cuboid::new(r * 2.0, r * 2.0, (r * 0.75).clamp(6.0, 20.0)));
                let turret = (spec.turret_slew_deg_per_sec > 0.0).then(|| {
                    let t_len = (spec.superstructure_half_length * 1.4).clamp(32.0, ext.x * 0.6);
                    let t_w = (ext.y * 0.55).clamp(24.0, ext.y);
                    let t_h = (spec.hull_maxs.z - spec.deck_height).clamp(16.0, 48.0);
                    meshes.add(Cuboid::new(t_len, t_h, t_w))
                });
                let barrel = (spec.main_cannon_damage > 0).then(|| {
                    let b_len = spec.cannon_muzzle_offset.x.abs().clamp(36.0, 140.0);
                    meshes.add(Cuboid::new(b_len, 8.0, 8.0))
                });
                CustomCuboidMeshes {
                    hull,
                    hull_center_bevy: et_to_bevy_pos(hull_center_et),
                    wheel,
                    turret,
                    barrel,
                }
            })
            .clone()
    }
}

/// Overwrite `net`'s pose and articulation with a predicted / interpolated vehicle state.
fn apply_move_state(net: &mut VehicleNetState, state: &VehicleMoveState) {
    net.origin = state.origin;
    net.hull_angles = state.hull_angles;
    net.turret_yaw = state.turret_yaw;
    net.turret_pitch = state.turret_pitch;
    net.top_mg_yaw = state.top_mg_yaw;
    net.top_mg_pitch = state.top_mg_pitch;
    net.wheel_spin_deg = state.wheel_spin_deg;
    net.steer_angle_deg = state.steer_angle_deg;
    net.forward_speed = state.forward_speed();
}

/// Determine left/right tread animation directions from forward speed and yaw rate.
fn compute_track_motion(forward_speed: f32, yaw_delta_deg: f32) -> (TrackMotion, TrackMotion) {
    if forward_speed > 8.0 {
        (TrackMotion::Forward, TrackMotion::Forward)
    } else if forward_speed < -8.0 {
        (TrackMotion::Backward, TrackMotion::Backward)
    } else if yaw_delta_deg < -0.05 {
        // Pivoting right (-yaw): left tread advances, right tread reverses.
        (TrackMotion::Forward, TrackMotion::Backward)
    } else if yaw_delta_deg > 0.05 {
        // Pivoting left (+yaw): right tread advances, left tread reverses.
        (TrackMotion::Backward, TrackMotion::Forward)
    } else {
        (TrackMotion::Idle, TrackMotion::Idle)
    }
}

/// Swap a `ModelMaterial` handle onto a mesh entity when its tread scroll state changes.
fn apply_model_material(
    entity: Entity,
    material: &ModelMaterial,
    std_mats: &mut Query<&mut MeshMaterial3d<StandardMaterial>>,
    q3_mats: &mut Query<&mut MeshMaterial3d<Q3EnhancedMaterial>>,
) {
    match material {
        ModelMaterial::Standard(h) => {
            if let Ok(mut mh) = std_mats.get_mut(entity) {
                mh.0 = h.clone();
            }
        }
        ModelMaterial::Enhanced(h) => {
            if let Ok(mut mh) = q3_mats.get_mut(entity) {
                mh.0 = h.clone();
            }
        }
    }
}

/// Synchronize live `ET_VEHICLE` entities into articulated Bevy 3D vehicle rigs.
///
/// Prefers the original W:ET `.md3` models from `pak0.pk3` (Churchill Mk VII tanks with animated
/// tracks and turret-mounted MG42/Browning nests; Opel Blitz transport trucks with steerable front
/// wheels), falling back cleanly to bundled `.glb` assets or primitive cuboids if `pak0.pk3` is
/// absent.
///
/// Runs in `PostUpdate` after the cgame frame and the live-entity sync, before transform
/// propagation, so the hull is posed from the same predicted state as this frame's camera.
/// The vehicle the local player sits in is drawn at its [`etgold_cgame::LocalSeatedVehicle`]
/// presentation pose (sub-tick blended prediction for the driver, exactly what the camera
/// uses); other vehicles follow their interpolated trajectories through a velocity
/// feed-forward smoother. Every hull carries a client-only cosmetic sprung body, seated crew
/// are carried onto the drawn hull, and truck wheels stay planted on the unsprung chassis.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn sync_vehicle_entities_system(
    mut commands: Commands,
    session: Option<Res<ClientGameSession>>,
    (vfs_res, client_defs): (
        Option<Res<crate::render::MapVfsResource>>,
        Option<Res<ClientVehicleDefs>>,
    ),
    loaded_map: Option<Res<LoadedMapAssets>>,
    hw_profile: Option<Res<HardwareProfileState>>,
    time: Res<Time>,
    live_frame: Option<Res<LiveFrame>>,
    mut assets: ResMut<VehicleVisualAssets>,
    mut model_assets: Q3ModelAssetParams,
    mut mat_cache: Option<ResMut<ModelMaterialCache>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    (live_entities, added_live_entities): (
        Query<(Entity, &LiveEntity)>,
        Query<(Entity, &LiveEntity), Added<LiveEntity>>,
    ),
    (mut transforms, mut visibilities): (Query<&mut Transform>, Query<&mut Visibility>),
    (mut std_mats, mut q3_mats): (
        Query<&mut MeshMaterial3d<StandardMaterial>>,
        Query<&mut MeshMaterial3d<Q3EnhancedMaterial>>,
    ),
    mut scratch: Local<VehicleSyncScratch>,
) {
    let Some(session) = session else {
        return;
    };
    let registry = client_defs
        .as_deref()
        .map_or(&session.cgame.state.vehicle_defs, |d| &d.registry);
    let defs_ptr = Arc::as_ptr(registry) as usize;
    let vfs_key = vfs_res
        .as_deref()
        .map_or(0, |v| Arc::as_ptr(&v.vfs) as usize);
    let map_ptr = loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |b| Arc::as_ptr(b) as usize);
    let texture_epoch = u64::from(model_assets.textures.epoch());
    let preset = model_assets.settings.preset;
    for root in assets.sync_gpu_state_with_defs(vfs_key, map_ptr, texture_epoch, preset, defs_ptr) {
        commands.entity(root).try_despawn();
    }

    // The cgame's render time this frame (what the camera was computed for).
    let render_time = live_frame
        .as_deref()
        .filter(|f| f.active)
        .map(|f| (f.cg_time_ms, f.cg_time_sub_ms));
    let now_ms = render_time.map(|(t, sub)| f64::from(t) + f64::from(sub));

    let interpolated = session.cgame.interpolated_entities();
    if !interpolated.iter().any(|ent| ent.e_type == ET_VEHICLE)
        && assets.spawned.is_empty()
        && assets.motion.is_empty()
    {
        assets.last_render_time_ms = now_ms;
        scratch.rider_entities.clear();
        return;
    }

    let tier = hw_profile
        .as_deref()
        .map_or(HardwareTier::High, |hp| hp.recommendation.tier);
    let lod1_switch_dist = vehicle_lod1_distance_for_tier(tier);
    let cam_pos = cameras.iter().next().map(GlobalTransform::translation);
    let seated = session.cgame.prediction.seated_vehicle();
    // Advance smoothing on the cgame clock (what interpolation and the camera use), falling
    // back to frame time while no cgame frame runs.
    let dt = match (now_ms, assets.last_render_time_ms) {
        (Some(now), Some(last)) => ((now - last) * 0.001).clamp(0.0, 0.25) as f32,
        (Some(_), None) => 0.0,
        (None, _) => time.delta_secs(),
    };
    assets.last_render_time_ms = now_ms;

    let scratch = &mut *scratch;
    scratch.anchors.clear();
    scratch.seen.clear();
    for ent in interpolated {
        if ent.e_type != ET_VEHICLE {
            continue;
        }
        let Some(mut net) = VehicleNetState::from_entity_state(&ent.state) else {
            continue;
        };
        let Some(def_id) = decode_vehicle_def_id(&net) else {
            continue;
        };
        let Some(def) = registry.get(def_id) else {
            continue;
        };
        let Some(spec) = registry.get_spec(def_id) else {
            continue;
        };
        let vtype = fallback_vehicle_type_for_spec(spec);
        if ent.origin.is_finite() && ent.angles.is_finite() {
            net.origin = ent.origin;
            net.hull_angles = ent.angles;
        }
        let interpolated_hull = hull_transform(net.origin, net.hull_angles);
        let mut chassis = net_state_to_vehicle_move_with_spec(&net, spec, 0);
        // Keep the smoother and sprung body of every vehicle warm (also the one the local
        // player sits in, so leaving it hands over without a jolt).
        let motion = assets.motion.entry(net.entity_num).or_default();
        if ent.teleported {
            motion.smoother.reset();
            motion.suspension.reset();
        }
        let (origin, hull_angles) =
            motion
                .smoother
                .update(chassis.origin, chassis.hull_angles, chassis.velocity, dt);
        let tuning = suspension_tuning_for_spec(spec);
        motion.suspension.advance(&tuning, origin, hull_angles, dt);
        let remote_suspension = motion.suspension.offset();
        let local = seated.filter(|s| s.vehicle_entity_num == net.entity_num);
        let suspension = if let Some(local) = local {
            let (local_chassis, local_suspension) = match render_time {
                Some((time_ms, sub_ms)) => local.presentation_at(time_ms, sub_ms),
                None => (
                    local.presentation.to.clone(),
                    local.presentation.suspension_to,
                ),
            };
            chassis = local_chassis;
            local_suspension
        } else {
            chassis.origin = origin;
            chassis.hull_angles = hull_angles;
            remote_suspension
        };
        let suspension = if suspension.is_finite() {
            suspension
        } else {
            SuspensionOffset::default()
        };
        apply_move_state(&mut net, &suspension.apply_for_spec(&chassis, spec));
        let chassis_hull = hull_transform(chassis.origin, chassis.hull_angles);
        scratch.seen.insert(net.entity_num);
        assets.ensure_initialized(&mut model_assets.meshes, &mut model_assets.materials);

        let render_paths = resolve_vehicle_render_paths(def, net.team_num, net.destroyed);
        let stock_key = StockModelKey {
            def_id,
            is_axis: net.team_num == 1,
            destroyed: net.destroyed,
        };
        let stock_model = if render_paths.legacy_stock_type.is_some()
            || render_paths.custom_md3_hull.is_some()
        {
            assets
                .stock_md3
                .entry(stock_key)
                .or_insert_with(|| {
                    let mut ctx = model_assets.ctx(vfs_res.as_deref(), mat_cache.as_deref_mut());
                    StockMd3VehicleModel::load_for_paths(
                        &render_paths,
                        spec,
                        stock_key.is_axis,
                        stock_key.destroyed,
                        &mut ctx,
                    )
                    .map(Arc::new)
                })
                .clone()
        } else {
            None
        };
        if stock_model.is_none() {
            let glb_candidates = [
                (VehicleGlbLod::Lod0, render_paths.glb_lod0.as_deref()),
                (VehicleGlbLod::Lod1, render_paths.glb_lod1.as_deref()),
            ];
            for (lod, path_opt) in glb_candidates {
                let Some(path) = path_opt else {
                    continue;
                };
                let key = GlbModelKey {
                    def_id,
                    lod,
                    destroyed: net.destroyed,
                };
                assets.glb.entry(key).or_insert_with(|| {
                    let model = vfs_res.as_deref().and_then(|v| {
                        VehicleGlbModel::load_for_def(
                            &v.vfs,
                            path,
                            def,
                            spec,
                            lod,
                            &mut model_assets.meshes,
                            &mut model_assets.materials,
                        )
                    });
                    model.map(Arc::new)
                });
            }
        }

        let xforms = vehicle_part_transforms_for_spec(&net, spec);
        scratch.anchors.insert(
            net.entity_num,
            CrewAnchor {
                interpolated: interpolated_hull,
                local: local.map(|l| hull_transform(l.state.origin, l.state.hull_angles)),
                drawn: xforms.hull,
                drawn_yaw_deg: net.hull_angles.y,
            },
        );
        // Wheels hang from the unsprung chassis: their pose in the (sprung) hull's space.
        let (wheel_rot, wheel_shift) = chassis_in_body_space(&xforms.hull, &chassis_hull);
        let has_lod1 = render_paths.glb_lod1.is_some()
            && assets
                .glb
                .get(&GlbModelKey {
                    def_id,
                    lod: VehicleGlbLod::Lod1,
                    destroyed: net.destroyed,
                })
                .is_some_and(Option::is_some);
        let current_lod = assets
            .spawned
            .get(&net.entity_num)
            .and_then(|rig| rig.glb_lods.as_ref().map(|lods| lods.active))
            .unwrap_or(VehicleGlbLod::Lod0);
        let distance_qu = cam_pos.map_or(0.0, |cam| cam.distance(xforms.hull.translation));
        let desired_lod =
            select_vehicle_glb_lod(distance_qu, lod1_switch_dist, current_lod, has_lod1);

        // Respawn when the definition changes, when intact/destroyed swaps model files (e.g.
        // `damaged_model`), or when team camo swaps `.md3` assets. `.glb` LOD0 <-> LOD1 still
        // toggles `Visibility` on lazily attached subtrees without respawning.
        let needs_respawn = assets.spawned.get(&net.entity_num).is_some_and(|rig| {
            let dmg_changed = rig.destroyed != net.destroyed;
            let team_changed = rig.team_num != net.team_num;
            rig.def_id != def_id
                || (dmg_changed && (rig.is_stock_md3 || rig.respawn_on_damage))
                || (team_changed && (rig.is_stock_md3 || rig.respawn_on_team))
                || (!rig.is_stock_md3 && stock_model.is_some())
        });
        if needs_respawn && let Some(old) = assets.spawned.remove(&net.entity_num) {
            commands.entity(old.root).try_despawn();
        }

        let body_mat = assets.body_material(net.team_num, net.destroyed);
        let desired_glb = stock_model
            .is_none()
            .then(|| {
                assets
                    .glb
                    .get(&GlbModelKey {
                        def_id,
                        lod: desired_lod,
                        destroyed: net.destroyed,
                    })
                    .cloned()
                    .flatten()
                    .or_else(|| {
                        // Fall back to intact LOD0 `.glb` if a declared damaged `.glb` failed to
                        // load.
                        net.destroyed
                            .then(|| {
                                assets
                                    .glb
                                    .get(&GlbModelKey {
                                        def_id,
                                        lod: VehicleGlbLod::Lod0,
                                        destroyed: false,
                                    })
                                    .cloned()
                                    .flatten()
                            })
                            .flatten()
                    })
            })
            .flatten();
        if let Some(rig) = assets.spawned.get_mut(&net.entity_num) {
            if let Some(glb_lods) = &mut rig.glb_lods
                && glb_lods.active != desired_lod
            {
                let old_slot = GlbRigLods::slot(glb_lods.active);
                let new_slot = GlbRigLods::slot(desired_lod);
                if glb_lods.branches[new_slot].is_none()
                    && let Some(glb_model) = desired_glb.as_deref()
                {
                    glb_lods.branches[new_slot] = Some(spawn_glb_lod_branch(
                        &mut commands,
                        &body_mat,
                        glb_model,
                        &xforms,
                        rig.root,
                        true,
                    ));
                }
                if glb_lods.branches[new_slot].is_some() {
                    if let Some(old_branch) = &glb_lods.branches[old_slot]
                        && let Ok(mut vis) = visibilities.get_mut(old_branch.container)
                    {
                        vis.set_if_neq(Visibility::Hidden);
                    }
                    if let Some(new_branch) = &glb_lods.branches[new_slot]
                        && let Ok(mut vis) = visibilities.get_mut(new_branch.container)
                    {
                        vis.set_if_neq(Visibility::Inherited);
                    }
                    glb_lods.active = desired_lod;
                }
            }

            let (turret, barrel, top_mg, top_mg_gun, wheels): (
                Option<Entity>,
                Option<Entity>,
                Option<Entity>,
                Option<Entity>,
                &[SpawnedWheelNode],
            ) = if let Some(branch) = rig.glb_lods.as_ref().and_then(GlbRigLods::active_branch) {
                (
                    branch.turret,
                    branch.barrel,
                    branch.top_mg,
                    None,
                    &branch.wheels,
                )
            } else {
                (
                    rig.turret,
                    rig.barrel,
                    rig.top_mg,
                    rig.top_mg_gun,
                    &rig.wheels,
                )
            };

            if let Ok(tf) = transforms.get_mut(rig.root) {
                set_transform_if_changed(tf, xforms.hull);
            }
            if let Some(turret) = turret
                && let Ok(tf) = transforms.get_mut(turret)
            {
                let next = Transform {
                    translation: rig.turret_pivot_bevy,
                    rotation: xforms.turret_local.rotation,
                    scale: tf.scale,
                };
                set_transform_if_changed(tf, next);
            }
            if let Some(barrel) = barrel
                && let Ok(tf) = transforms.get_mut(barrel)
            {
                set_transform_if_changed(tf, xforms.barrel_local);
            }
            if let Some(top_mg) = top_mg
                && let Ok(tf) = transforms.get_mut(top_mg)
            {
                if top_mg_gun.is_some() {
                    // Stock `mg42nest` yaws independently while the gun child pitches.
                    let rel_mg_yaw = shortest_deg_delta(net.turret_yaw, net.top_mg_yaw);
                    let next = Transform {
                        rotation: Quat::from_rotation_y(rel_mg_yaw.to_radians()),
                        ..*tf
                    };
                    set_transform_if_changed(tf, next);
                } else {
                    set_transform_if_changed(tf, xforms.top_mg_local);
                }
            }
            if let Some(top_mg_gun) = top_mg_gun
                && let Ok(tf) = transforms.get_mut(top_mg_gun)
            {
                let next = Transform {
                    rotation: Quat::from_rotation_z((-net.top_mg_pitch).to_radians()),
                    ..*tf
                };
                set_transform_if_changed(tf, next);
            }
            for wheel in wheels {
                if let Ok(tf) = transforms.get_mut(wheel.entity) {
                    let local_rot = if wheel.steerable {
                        xforms.wheel_steer_spin
                    } else {
                        xforms.wheel_spin
                    };
                    let translation = wheel_shift + wheel_rot * wheel.pivot_bevy;
                    let next = if translation.is_finite() {
                        Transform {
                            translation,
                            rotation: wheel_rot * local_rot,
                            scale: tf.scale,
                        }
                    } else {
                        Transform {
                            translation: wheel.pivot_bevy,
                            rotation: local_rot,
                            scale: tf.scale,
                        }
                    };
                    set_transform_if_changed(tf, next);
                }
            }
            // Animate Churchill tracks & cogwheels based on speed / neutral steer.
            let yaw_delta = shortest_deg_delta(rig.last_hull_yaw, net.hull_angles.y);
            rig.last_hull_yaw = net.hull_angles.y;
            if !rig.track_surfaces.is_empty() {
                let (left_m, right_m) = compute_track_motion(net.forward_speed, yaw_delta);
                for surf in &mut rig.track_surfaces {
                    let target = if surf.left_side { left_m } else { right_m };
                    if surf.current != target {
                        let mat = match target {
                            TrackMotion::Idle => &surf.idle,
                            TrackMotion::Forward => &surf.forward,
                            TrackMotion::Backward => &surf.backward,
                        };
                        apply_model_material(surf.entity, mat, &mut std_mats, &mut q3_mats);
                        surf.current = target;
                    }
                }
            }
            if !rig.is_stock_md3 && (rig.destroyed != net.destroyed || rig.team_num != net.team_num)
            {
                for &part in &rig.hull_mesh_entities {
                    if let Ok(mut mh) = std_mats.get_mut(part) {
                        mh.0 = body_mat.clone();
                    }
                }
                if let Some(glb_lods) = &rig.glb_lods {
                    for branch in glb_lods.branches.iter().flatten() {
                        for &part in &branch.hull_mesh_entities {
                            if let Ok(mut mh) = std_mats.get_mut(part) {
                                mh.0 = body_mat.clone();
                            }
                        }
                    }
                }
                rig.destroyed = net.destroyed;
                rig.team_num = net.team_num;
            }
        } else {
            let rig = if let Some(stock) = stock_model {
                spawn_stock_md3_vehicle_rig(
                    &mut commands,
                    &stock,
                    &net,
                    def_id,
                    vtype,
                    &xforms,
                    render_paths.distinct_damaged_model,
                    render_paths.distinct_team_models,
                )
            } else if let Some((chosen_lod, glb)) =
                desired_glb.map(|m| (desired_lod, m)).or_else(|| {
                    assets
                        .glb
                        .get(&GlbModelKey {
                            def_id,
                            lod: VehicleGlbLod::Lod0,
                            destroyed: net.destroyed,
                        })
                        .cloned()
                        .flatten()
                        .map(|m| (VehicleGlbLod::Lod0, m))
                })
            {
                spawn_glb_vehicle_rig(
                    &mut commands,
                    &assets,
                    &glb,
                    &net,
                    def_id,
                    vtype,
                    spec,
                    chosen_lod,
                    render_paths.distinct_damaged_model,
                    render_paths.distinct_team_models,
                )
            } else if spec.legacy_vehicle_type.is_some() {
                spawn_vehicle_rig(&mut commands, &assets, &net, vtype, &xforms)
            } else {
                let cuboid = assets.custom_cuboid_meshes(def_id, spec, &mut model_assets.meshes);
                spawn_custom_vehicle_rig(
                    &mut commands,
                    &assets,
                    &cuboid,
                    &net,
                    def_id,
                    vtype,
                    spec,
                    &xforms,
                )
            };
            assets.spawned.insert(net.entity_num, rig);
        }
    }

    // Despawn rigs for vehicles no longer present in the snapshot.
    scratch.stale.clear();
    scratch.stale.extend(
        assets
            .spawned
            .keys()
            .copied()
            .filter(|id| !scratch.seen.contains(id)),
    );
    for &id in &scratch.stale {
        if let Some(rig) = assets.spawned.remove(&id) {
            commands.entity(rig.root).try_despawn();
        }
    }
    assets.motion.retain(|id, _| scratch.seen.contains(id));

    // Seated crew: the cgame seats remote riders on the interpolated hull and the local
    // player on the predicted one; carry both rigidly onto the hull drawn this frame
    // (smoothed, sub-tick blended, sprung) so nobody floats off a bouncing or predicted hull.
    if scratch.anchors.is_empty() {
        scratch.rider_entities.clear();
        return;
    }
    scratch.riders.clear();
    for ent in interpolated {
        if ent.e_type == ET_PLAYER
            && let Some(seat) = decode_entity_vehicle_seat(&ent.state)
        {
            scratch
                .riders
                .insert(ent.number, (seat.vehicle_entity_num, false));
        }
    }
    if let Some(local) = seated {
        let local_client = session.cgame.prediction.predicted_player_state().client_num;
        scratch
            .riders
            .insert(local_client, (local.vehicle_entity_num, true));
    }
    if scratch.riders.is_empty() {
        scratch.rider_entities.clear();
        return;
    }
    let _ = resolve_rider_entities(scratch, &live_entities, &added_live_entities);
    for (&rider_num, &(vehicle, is_local)) in &scratch.riders {
        let Some(Some(entity)) = scratch.rider_entities.get(&rider_num).copied() else {
            continue;
        };
        let Some(anchor) = scratch.anchors.get(&vehicle) else {
            continue;
        };
        let from = if is_local {
            anchor.local.unwrap_or(anchor.interpolated)
        } else {
            anchor.interpolated
        };
        if let Ok(tf) = transforms.get_mut(entity) {
            let mut next = *tf;
            if from != anchor.drawn {
                reanchor(&mut next, &from, &anchor.drawn);
            }
            // Apply the hull's terrain + suspension pitch/roll tilt while letting `rig.pivot`
            // own horizontal yaw (prevents clipping through roof/doors on hills or bumps).
            let tilt = hull_tilt_quat(anchor.drawn.rotation, anchor.drawn_yaw_deg);
            if tilt.is_finite() {
                next.rotation = tilt;
            }
            set_transform_if_changed(tf, next);
        }
    }
}

/// `WP_PANZERFAUST`: muzzle-flash profile reused for the tank main cannon.
const CANNON_FLASH_WEAPON: u16 = 5;
/// `WP_MOBILE_MG42_SET`: muzzle-flash profile reused for the tank top MG.
const TOP_MG_FLASH_WEAPON: u16 = 47;
/// Stock tank cannon muzzle flash model (`pak0.pk3`).
const TANK_CANNON_FLASH_MODEL: &str = "models/mapobjects/tanks_sd/churchhill_flash.mdc";
/// Stock tank top-MG muzzle flash model (`pak0.pk3`).
const TANK_MG_FLASH_MODEL: &str = "models/weapons2/machinegun/mg42_flash.mdc";
/// Effect trace range (Quake units), the server's `VEHICLE_WEAPON_MAX_RANGE`.
const VEHICLE_WEAPON_TRACE_RANGE: f32 = 24_000.0;

/// Spawns a transient 30 ms (`MUZZLE_FLASH_TIME_MS`) stock 3D muzzle flash model at a vehicle
/// muzzle (`muzzle_bevy`, pointing along `dir_bevy`), rolled `±10°` around forward (`+X`).
#[allow(clippy::too_many_arguments)]
fn spawn_vehicle_flash_model(
    commands: &mut Commands,
    weapons: &mut crate::render::weapons::WeaponAssetCache,
    ctx: &mut crate::render::models::Q3ModelAssetCtx<'_>,
    model_path: &str,
    muzzle_bevy: Vec3,
    dir_bevy: Vec3,
    scale: f32,
    roll_deg: f32,
) {
    let Some(parts) = weapons.static_parts(model_path, None, ctx) else {
        return;
    };
    let forward = dir_bevy.normalize_or(Vec3::X);
    let rot =
        Quat::from_rotation_arc(Vec3::X, forward) * Quat::from_rotation_x(roll_deg.to_radians());
    let tf = Transform {
        translation: muzzle_bevy,
        rotation: rot,
        scale: Vec3::splat(scale),
    };
    let duration_sec = (crate::render::weapons::MUZZLE_FLASH_TIME_MS as f32) / 1000.0;
    let node = commands
        .spawn((
            Name::new("VehicleMuzzleFlash"),
            tf,
            Visibility::Inherited,
            crate::vfx::particles::EphemeralVfx {
                remaining_sec: duration_sec,
            },
        ))
        .id();
    for (mesh, material) in parts.iter() {
        let child = material
            .spawn_mesh(commands, mesh.clone(), Transform::IDENTITY, node)
            .insert(NotShadowCaster)
            .id();
        crate::render::models::tag_model_deform_entity(
            commands,
            child,
            mesh,
            ctx.material_animations,
        );
    }
}

/// Interval (ms) between periodic ambient `.etgfx` exhaust / damage-smoke / fire bursts per
/// vehicle so continuous vehicle hooks stay budget-friendly at 20 Hz snapshot rates.
const VEHICLE_AMBIENT_ETGFX_INTERVAL_MS: i32 = 250;

/// Derive `(stem, full_path)` candidate `.etgfx` effect names for a `[effects]` VFS path (e.g.
/// `"effects/jeep_exhaust.etgfx"` -> `("jeep_exhaust", "effects/jeep_exhaust.etgfx")`).
#[must_use]
pub fn etgfx_effect_name_candidates(path: &str) -> (&str, &str) {
    let trimmed = path.trim();
    let file = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let stem = file
        .strip_suffix(".etgfx")
        .or_else(|| file.strip_suffix(".ETGFX"))
        .unwrap_or(file);
    (stem, trimmed)
}

#[allow(clippy::too_many_arguments)]
fn spawn_vehicle_etgfx_hook(
    commands: &mut Commands,
    mod_fx: Option<&crate::vfx::modfx::ModFx>,
    path: Option<&str>,
    pos_bevy: Vec3,
    dir_bevy: Vec3,
    power: f32,
    quality: crate::vfx::VfxQuality,
    seed: &mut u32,
) -> bool {
    let Some(mod_fx) = mod_fx else {
        return false;
    };
    let Some(raw) = path else {
        return false;
    };
    let (stem, full) = etgfx_effect_name_candidates(raw);
    if mod_fx
        .spawn_named_effect(commands, stem, pos_bevy, dir_bevy, power, quality, seed)
        .is_some()
    {
        return true;
    }
    full != stem
        && mod_fx
            .spawn_named_effect(commands, full, pos_bevy, dir_bevy, power, quality, seed)
            .is_some()
}

/// Per-vehicle state of the last snapshot handled by [`vehicle_weapon_fx_system`].
#[derive(Debug, Clone, Copy, Default)]
pub struct VehicleFxState {
    cannon_ready_time: i32,
    destroyed: bool,
    mg_overheated: bool,
    snapshot_time: i32,
    next_ambient_fx_ms: i32,
}

/// Reusable scratch storage for [`vehicle_weapon_fx_system`] (#123).
#[derive(Default)]
pub struct VehicleFxScratch {
    seen: HashMap<i32, VehicleFxState>,
    alive: HashSet<i32>,
    shot_targets: Vec<impact::FrameShotTarget>,
    last_snapshot_time: Option<i32>,
    etgfx_seed: u32,
}

/// Cannon / top-MG / wreck VFX, `.etgfx` exhaust/damage/destruction hooks, and vehicle weapon
/// audio (cannon blast, MG42/Browning/custom gunfire, overheat steam, destruction explosion)
/// driven by server snapshots and the active [`VehicleDefRegistry`].
/// Continuous engine, turret traverse, and suspension audio run per frame in
/// [`crate::audio::vehicle_engine::update_vehicle_engine_audio`].
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub fn vehicle_weapon_fx_system(
    mut commands: Commands,
    session: Option<Res<ClientGameSession>>,
    client_defs: Option<Res<ClientVehicleDefs>>,
    cvars: Option<Res<crate::ui::CvarStore>>,
    vfs: Option<Res<crate::render::bsp_loader::MapVfsResource>>,
    mod_fx: Option<Res<crate::vfx::modfx::ModFx>>,
    vfx_quality: Option<Res<crate::vfx::VfxQuality>>,
    mut weapons: Option<ResMut<crate::render::weapons::WeaponAssetCache>>,
    mut material_cache: Option<ResMut<crate::render::material::ModelMaterialCache>>,
    mut asset_params: crate::render::models::Q3ModelAssetParams,
    mut vfx: MessageWriter<crate::vfx::SpawnVfxEvent>,
    mut sound_writer: Option<ResMut<Messages<PlaySoundEvent>>>,
    mut scratch: Local<VehicleFxScratch>,
) {
    use crate::vfx::SpawnVfxEvent;
    let Some(session) = session else {
        return;
    };
    let scratch = &mut *scratch;
    let Some(snap) = session.cgame.interpolator.snap() else {
        scratch.seen.clear();
        scratch.last_snapshot_time = None;
        return;
    };

    // Unchanged snapshot: nothing new to fire (zero work between 20 Hz server snapshots).
    if scratch.last_snapshot_time == Some(snap.server_time) {
        return;
    }
    scratch.last_snapshot_time = Some(snap.server_time);

    if scratch.seen.is_empty() && !snap.entities.iter().any(|es| es.e_type == ET_VEHICLE) {
        return;
    }

    let registry = client_defs
        .as_deref()
        .map_or(&session.cgame.state.vehicle_defs, |d| &d.registry);
    let quality = vfx_quality
        .as_deref()
        .copied()
        .unwrap_or(crate::vfx::VfxQuality::Enhanced);
    let clip = session.link.clipmap.as_deref();
    let seated = session.cgame.prediction.seated_vehicle();
    let allow_vehicle_flash = cvars
        .as_deref()
        .and_then(|c| c.0.get_i32("cg_muzzleFlash"))
        .unwrap_or(1)
        != 0;
    if let (Some(vfs), Some(weapons)) = (vfs.as_deref(), weapons.as_deref_mut()) {
        weapons.sync_vfs(&vfs.vfs);
    }
    let mut flash_ctx = vfs
        .as_deref()
        .map(|v| asset_params.ctx(Some(v), material_cache.as_deref_mut()));
    // #88 / #123: lazily collect shot targets once per frame on the first vehicle shot and reuse
    // `scratch.shot_targets` across all cannon/top-MG shots this snapshot.
    let mut targets_ready = false;
    let mut shot_impact = |shooter: i32,
                           start: glam::Vec3,
                           dir: glam::Vec3,
                           targets: &mut Vec<impact::FrameShotTarget>|
     -> (glam::Vec3, ShotHitKind) {
        if !targets_ready {
            impact::collect_frame_shot_targets_into(
                session.cgame.interpolated_entities(),
                registry,
                seated.map(|s| (s.vehicle_entity_num, s.spec.as_ref(), &s.presentation.to)),
                Some(session.cgame.prediction.predicted_player_state()),
                targets,
            );
            targets_ready = true;
        }
        impact::vehicle_shot_impact_from_frame(
            clip,
            shooter,
            start,
            dir,
            VEHICLE_WEAPON_TRACE_RANGE,
            targets,
        )
    };
    scratch.alive.clear();
    for es in &snap.entities {
        if es.e_type != ET_VEHICLE {
            continue;
        }
        let Some(net) = VehicleNetState::from_entity_state(es) else {
            continue;
        };
        let Some(def_id) = decode_vehicle_def_id(&net) else {
            continue;
        };
        let Some(def) = registry.get(def_id) else {
            continue;
        };
        let Some(spec) = registry.get_spec(def_id) else {
            continue;
        };
        let state = net_state_to_vehicle_move_with_spec(&net, spec, snap.server_time);
        scratch.alive.insert(net.entity_num);

        let prev_next_ambient = scratch
            .seen
            .get(&net.entity_num)
            .map_or(snap.server_time, |s| s.next_ambient_fx_ms);
        let prev = scratch.seen.insert(
            net.entity_num,
            VehicleFxState {
                cannon_ready_time: net.cannon_ready_time,
                destroyed: net.destroyed,
                mg_overheated: net.mg_overheated,
                snapshot_time: snap.server_time,
                next_ambient_fx_ms: prev_next_ambient,
            },
        );
        let Some(prev) = prev else {
            continue;
        };
        if prev.snapshot_time == snap.server_time {
            continue;
        }
        if net.destroyed && !prev.destroyed {
            let boom_pos = et_to_bevy_pos(net.origin + glam::Vec3::new(0.0, 0.0, 48.0));
            let _ = spawn_vehicle_etgfx_hook(
                &mut commands,
                mod_fx.as_deref(),
                def.effects.destruction.as_deref(),
                boom_pos,
                Vec3::Y,
                1.0,
                quality,
                &mut scratch.etgfx_seed,
            );
            vfx.write(SpawnVfxEvent::Explosion {
                pos: boom_pos,
                radius: 420.0,
                kind: crate::vfx::particles::ExplosionKind::Artillery,
            });
            if let Some(sounds) = sound_writer.as_deref_mut() {
                let explode_path = def
                    .audio
                    .destruction
                    .as_deref()
                    .unwrap_or(SOUND_VEHICLE_EXPLODE);
                sounds.write(PlaySoundEvent::Spatial {
                    path: explode_path.to_owned(),
                    pos: boom_pos,
                    volume: 1.0,
                    max_distance: 3200.0,
                    bus: AudioBus::Effects,
                });
            }
        }
        // Periodic `.etgfx` exhaust, damaged smoke, and critical fire hooks.
        if !net.destroyed
            && (def.effects.exhaust.is_some()
                || def.effects.damaged_smoke.is_some()
                || def.effects.critical_fire.is_some())
            && snap.server_time >= prev_next_ambient
        {
            if let Some(fx_state) = scratch.seen.get_mut(&net.entity_num) {
                fx_state.next_ambient_fx_ms = snap
                    .server_time
                    .saturating_add(VEHICLE_AMBIENT_ETGFX_INTERVAL_MS);
            }
            if def.effects.exhaust.is_some()
                && (net.occupied_count() > 0 || net.forward_speed.abs() > 8.0)
            {
                let exhaust_local =
                    glam::Vec3::new(spec.hull_mins.x, 0.0, spec.ground_clearance + 16.0);
                let exhaust_pos = et_to_bevy_pos(vehicle_local_to_world(
                    net.origin,
                    net.hull_angles,
                    exhaust_local,
                ));
                let (fwd, _, _) = angle_vectors(net.hull_angles);
                let exhaust_dir = et_to_bevy_pos(-fwd).normalize_or(Vec3::Y);
                let _ = spawn_vehicle_etgfx_hook(
                    &mut commands,
                    mod_fx.as_deref(),
                    def.effects.exhaust.as_deref(),
                    exhaust_pos,
                    exhaust_dir,
                    1.0,
                    quality,
                    &mut scratch.etgfx_seed,
                );
            }
            let max_hp = net.max_health.max(spec.max_health).max(1) as f32;
            let hp_frac = (net.health.max(0) as f32 / max_hp).clamp(0.0, 1.0);
            let dmg_hook = if hp_frac <= 0.25 {
                def.effects
                    .critical_fire
                    .as_deref()
                    .or(def.effects.damaged_smoke.as_deref())
            } else if hp_frac <= 0.50 {
                def.effects.damaged_smoke.as_deref()
            } else {
                None
            };
            if dmg_hook.is_some() {
                let deck_local = glam::Vec3::new(spec.hull_mins.x * 0.4, 0.0, spec.deck_height);
                let deck_pos = et_to_bevy_pos(vehicle_local_to_world(
                    net.origin,
                    net.hull_angles,
                    deck_local,
                ));
                let _ = spawn_vehicle_etgfx_hook(
                    &mut commands,
                    mod_fx.as_deref(),
                    dmg_hook,
                    deck_pos,
                    Vec3::Y,
                    1.0,
                    quality,
                    &mut scratch.etgfx_seed,
                );
            }
        }
        // The local crew's own vehicle is drawn at its presentation pose: fire from there.
        let muzzle_state = seated
            .filter(|s| s.vehicle_entity_num == net.entity_num)
            .map_or(&state, |s| &s.presentation.to);
        if net.cannon_ready_time > prev.cannon_ready_time
            && let Some((muzzle, dir)) = vehicle_cannon_muzzle_with_spec(muzzle_state, spec)
        {
            tracing::debug!(vehicle = net.entity_num, ?muzzle, "vehicle cannon fired");
            let muzzle_bevy = et_to_bevy_pos(muzzle);
            let dir_bevy = et_to_bevy_pos(dir);
            let _ = spawn_vehicle_etgfx_hook(
                &mut commands,
                mod_fx.as_deref(),
                def.effects.main_muzzle.as_deref(),
                muzzle_bevy,
                dir_bevy,
                1.0,
                quality,
                &mut scratch.etgfx_seed,
            );
            if allow_vehicle_flash
                && let (Some(weapons), Some(ctx)) = (weapons.as_deref_mut(), flash_ctx.as_mut())
            {
                let roll =
                    crate::render::weapons::muzzle_flash_roll_deg(snap.server_time, net.entity_num);
                spawn_vehicle_flash_model(
                    &mut commands,
                    weapons,
                    ctx,
                    TANK_CANNON_FLASH_MODEL,
                    muzzle_bevy,
                    dir_bevy,
                    1.8,
                    roll,
                );
            }
            vfx.write(SpawnVfxEvent::MuzzleFlash {
                pos: muzzle_bevy,
                dir: dir_bevy,
                weapon_id: CANNON_FLASH_WEAPON,
                follow_local_muzzle: false,
            });
            if let Some(sounds) = sound_writer.as_deref_mut() {
                let fire_path = def
                    .audio
                    .main_weapon_fire
                    .as_deref()
                    .unwrap_or(SOUND_TANK_FIRE);
                sounds.write(PlaySoundEvent::Spatial {
                    path: fire_path.to_owned(),
                    pos: muzzle_bevy,
                    volume: 1.0,
                    max_distance: 3200.0,
                    bus: AudioBus::Effects,
                });
            }
        }
        if net.mg_firing
            && let Some((muzzle, dir)) = vehicle_top_mg_muzzle_with_spec(muzzle_state, spec)
        {
            let (impact, hit) = shot_impact(net.entity_num, muzzle, dir, &mut scratch.shot_targets);
            let muzzle_bevy = et_to_bevy_pos(muzzle);
            let dir_bevy = et_to_bevy_pos(dir);
            let _ = spawn_vehicle_etgfx_hook(
                &mut commands,
                mod_fx.as_deref(),
                def.effects.mg_muzzle.as_deref(),
                muzzle_bevy,
                dir_bevy,
                1.0,
                quality,
                &mut scratch.etgfx_seed,
            );
            if allow_vehicle_flash
                && let (Some(weapons), Some(ctx)) = (weapons.as_deref_mut(), flash_ctx.as_mut())
            {
                let roll = crate::render::weapons::muzzle_flash_roll_deg(
                    snap.server_time,
                    net.entity_num.wrapping_add(1),
                );
                spawn_vehicle_flash_model(
                    &mut commands,
                    weapons,
                    ctx,
                    TANK_MG_FLASH_MODEL,
                    muzzle_bevy,
                    dir_bevy,
                    0.85,
                    roll,
                );
            }
            vfx.write(SpawnVfxEvent::MuzzleFlash {
                pos: muzzle_bevy,
                dir: dir_bevy,
                weapon_id: TOP_MG_FLASH_WEAPON,
                follow_local_muzzle: false,
            });
            vfx.write(SpawnVfxEvent::Tracer {
                start: muzzle_bevy,
                end: et_to_bevy_pos(impact),
                color: Color::srgb(1.0, 0.9, 0.6),
            });
            vfx.write(SpawnVfxEvent::ImpactSparks {
                pos: et_to_bevy_pos(impact),
                normal: et_to_bevy_pos(-dir).normalize_or(Vec3::Y),
                surface: match hit {
                    ShotHitKind::Vehicle => crate::vfx::ImpactSurface::Metal,
                    ShotHitKind::Player => crate::vfx::ImpactSurface::Flesh,
                    ShotHitKind::World => crate::vfx::ImpactSurface::Dirt,
                },
            });
            if let Some(sounds) = sound_writer.as_deref_mut() {
                let fire_path = if def.name == "tank" {
                    if net.team_num == 1 {
                        SOUND_MG42_FIRE
                    } else {
                        SOUND_BROWNING_FIRE
                    }
                } else {
                    def.audio
                        .mg_fire
                        .as_deref()
                        .unwrap_or(if net.team_num == 1 {
                            SOUND_MG42_FIRE
                        } else {
                            SOUND_BROWNING_FIRE
                        })
                };
                sounds.write(PlaySoundEvent::Spatial {
                    path: fire_path.to_owned(),
                    pos: muzzle_bevy,
                    volume: 0.85,
                    max_distance: 2200.0,
                    bus: AudioBus::Effects,
                });
            }
        }
        if net.mg_overheated
            && !prev.mg_overheated
            && let Some(sounds) = sound_writer.as_deref_mut()
        {
            let heat_path = if def.name == "tank" {
                if net.team_num == 1 {
                    SOUND_MG42_HEAT
                } else {
                    SOUND_BROWNING_HEAT
                }
            } else {
                def.audio
                    .mg_overheat
                    .as_deref()
                    .unwrap_or(if net.team_num == 1 {
                        SOUND_MG42_HEAT
                    } else {
                        SOUND_BROWNING_HEAT
                    })
            };
            sounds.write(PlaySoundEvent::Spatial {
                path: heat_path.to_owned(),
                pos: et_to_bevy_pos(net.origin + glam::Vec3::new(0.0, 0.0, 96.0)),
                volume: 0.75,
                max_distance: 900.0,
                bus: AudioBus::Effects,
            });
        }
    }
    scratch.seen.retain(|num, _| scratch.alive.contains(num));
}

/// Spawn an articulated rig from `.md3` vehicle models (stock Churchill/Blitz or custom `.md3`).
#[allow(clippy::too_many_arguments)]
fn spawn_stock_md3_vehicle_rig(
    commands: &mut Commands,
    model: &StockMd3VehicleModel,
    net: &VehicleNetState,
    def_id: VehicleDefId,
    vtype: VehicleType,
    xforms: &VehicleArticulationTransforms,
    respawn_on_damage: bool,
    respawn_on_team: bool,
) -> SpawnedVehicleRig {
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
                def_id,
                vehicle_type: vtype,
                destroyed: net.destroyed,
                team_num: net.team_num,
            },
        ))
        .id();

    let hull_local = Transform::from_translation(model.hull_offset_bevy);
    let mut track_surfaces = Vec::new();
    for part in &model.hull_parts {
        let child = part.material.spawn_child(
            commands,
            part.mesh.clone(),
            hull_local,
            root,
            part.casts_shadow,
            None,
        );
        if let Some((left_side, ref fwd, ref back)) = part.track_anim {
            track_surfaces.push(AnimatedTrackSurface {
                entity: child,
                left_side,
                idle: part.material.clone(),
                forward: fwd.clone(),
                backward: back.clone(),
                current: TrackMotion::Idle,
            });
        }
    }

    let turret = (!model.turret_parts.is_empty()).then(|| {
        let turret_ent = commands
            .spawn((
                Transform {
                    translation: model.turret_pivot_bevy,
                    rotation: xforms.turret_local.rotation,
                    scale: Vec3::ONE,
                },
                Visibility::default(),
                ChildOf(root),
            ))
            .id();
        for (mesh, mat) in &model.turret_parts {
            mat.spawn_child(
                commands,
                mesh.clone(),
                Transform::IDENTITY,
                turret_ent,
                true,
                None,
            );
        }
        // Stationary MG42 nest base attached to turret `tag_player` (too small for CSM shadows).
        if !model.mg_base_parts.is_empty() {
            let base_tf = Transform::from_translation(model.mg_base_offset_bevy);
            for (mesh, mat) in &model.mg_base_parts {
                mat.spawn_child(commands, mesh.clone(), base_tf, turret_ent, false, None);
            }
        }
        turret_ent
    });

    let mut top_mg = None;
    let mut top_mg_gun = None;
    if let Some(turret_ent) = turret
        && (!model.mg_nest_parts.is_empty() || !model.mg_gun_parts.is_empty())
    {
        let rel_mg_yaw = shortest_deg_delta(net.turret_yaw, net.top_mg_yaw);
        let nest_ent = commands
            .spawn((
                Transform {
                    translation: model.mg_nest_pivot_bevy,
                    rotation: Quat::from_rotation_y(rel_mg_yaw.to_radians()),
                    scale: Vec3::ONE,
                },
                Visibility::default(),
                ChildOf(turret_ent),
            ))
            .id();
        for (mesh, mat) in &model.mg_nest_parts {
            mat.spawn_child(
                commands,
                mesh.clone(),
                Transform::IDENTITY,
                nest_ent,
                false,
                None,
            );
        }
        if !model.mg_gun_parts.is_empty() {
            let gun_ent = commands
                .spawn((
                    Transform {
                        translation: model.mg_gun_pivot_bevy,
                        rotation: Quat::from_rotation_z((-net.top_mg_pitch).to_radians()),
                        scale: Vec3::ONE,
                    },
                    Visibility::default(),
                    ChildOf(nest_ent),
                ))
                .id();
            for (mesh, mat) in &model.mg_gun_parts {
                mat.spawn_child(
                    commands,
                    mesh.clone(),
                    Transform::IDENTITY,
                    gun_ent,
                    false,
                    None,
                );
            }
            top_mg_gun = Some(gun_ent);
        }
        top_mg = Some(nest_ent);
    }

    let mut wheels = Vec::new();
    for (i, wheel_def) in model.wheels.iter().enumerate() {
        let Some(wheel) = wheel_def else {
            continue;
        };
        let steerable = i < 2;
        let wheel_ent = commands
            .spawn((
                Transform {
                    translation: wheel.pivot_bevy,
                    rotation: if steerable {
                        xforms.wheel_steer_spin
                    } else {
                        xforms.wheel_spin
                    },
                    scale: Vec3::ONE,
                },
                Visibility::default(),
                ChildOf(root),
            ))
            .id();
        for (mesh, mat) in &wheel.surfaces {
            mat.spawn_child(
                commands,
                mesh.clone(),
                Transform::IDENTITY,
                wheel_ent,
                true,
                None,
            );
        }
        wheels.push(SpawnedWheelNode {
            entity: wheel_ent,
            pivot_bevy: wheel.pivot_bevy,
            steerable,
        });
    }

    SpawnedVehicleRig {
        root,
        def_id,
        is_stock_md3: true,
        respawn_on_damage,
        respawn_on_team,
        glb_lods: None,
        turret,
        turret_pivot_bevy: model.turret_pivot_bevy,
        barrel: None,
        top_mg,
        top_mg_gun,
        wheels,
        hull_mesh_entities: Vec::new(),
        track_surfaces,
        last_hull_yaw: net.hull_angles.y,
        destroyed: net.destroyed,
        team_num: net.team_num,
    }
}

/// Spawn one articulated LOD branch (`LOD0` or `LOD1`) of a glTF vehicle model under `root`, so
/// crossing `lod1_switch_dist` toggles `Visibility` instead of respawning (#123).
fn spawn_glb_lod_branch(
    commands: &mut Commands,
    body_mat: &Handle<StandardMaterial>,
    model: &VehicleGlbModel,
    xforms: &VehicleArticulationTransforms,
    root: Entity,
    visible: bool,
) -> GlbLodBranch {
    let container = commands
        .spawn((
            Transform::IDENTITY,
            if visible {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            },
            ChildOf(root),
        ))
        .id();
    let has = |g: RigGroup| model.parts.iter().any(|p| p.group == g);
    let turret = (has(RigGroup::Turret) || has(RigGroup::Barrel)).then(|| {
        commands
            .spawn((xforms.turret_local, Visibility::default()))
            .id()
    });
    let barrel = turret.filter(|_| has(RigGroup::Barrel)).map(|_| {
        commands
            .spawn((xforms.barrel_local, Visibility::default()))
            .id()
    });
    let top_mg = has(RigGroup::TopMg).then(|| {
        commands
            .spawn((xforms.top_mg_local, Visibility::default()))
            .id()
    });
    let mut wheel_slots: Vec<Option<Entity>> = vec![None; model.wheel_pivots.len()];
    let mut wheels = Vec::new();
    for (i, wdef) in model.wheel_pivots.iter().enumerate() {
        let Some(pivot) = wdef.pivot_bevy else {
            continue;
        };
        let rot = if wdef.steerable {
            xforms.wheel_steer_spin
        } else {
            xforms.wheel_spin
        };
        let ent = commands
            .spawn((
                Transform {
                    translation: pivot,
                    rotation: rot,
                    scale: Vec3::ONE,
                },
                Visibility::default(),
            ))
            .id();
        wheel_slots[i] = Some(ent);
        wheels.push(SpawnedWheelNode {
            entity: ent,
            pivot_bevy: pivot,
            steerable: wdef.steerable,
        });
    }
    let mut hull_mesh_entities = Vec::new();
    for part in &model.parts {
        let parent = match part.group {
            RigGroup::Hull | RigGroup::TrackLeft | RigGroup::TrackRight => Some(container),
            RigGroup::Turret => turret,
            RigGroup::Barrel => barrel,
            RigGroup::TopMg => top_mg,
            RigGroup::Wheel { index, .. } => wheel_slots.get(index).copied().flatten(),
        };
        let Some(parent) = parent else {
            continue;
        };
        let material = if part.body {
            body_mat.clone()
        } else {
            part.material.clone()
        };
        let mut ec = commands.spawn((Mesh3d(part.mesh.clone()), MeshMaterial3d(material)));
        // Thin cannon barrels and top MGs skip CSM shadow passes (#122).
        if matches!(part.group, RigGroup::Barrel | RigGroup::TopMg) {
            ec.insert(NotShadowCaster);
        }
        let child = ec.id();
        if part.body {
            hull_mesh_entities.push(child);
        }
        commands.entity(parent).add_child(child);
    }
    if let Some(turret) = turret {
        if let Some(barrel) = barrel {
            commands.entity(turret).add_child(barrel);
        }
        if let Some(top_mg) = top_mg {
            commands.entity(turret).add_child(top_mg);
        }
        commands.entity(container).add_child(turret);
    } else if let Some(top_mg) = top_mg {
        // Turretless vehicle with pedestal MG (e.g. armed scout jeep): attach directly to hull.
        commands.entity(container).add_child(top_mg);
    }
    for wheel in &wheels {
        commands.entity(container).add_child(wheel.entity);
    }
    GlbLodBranch {
        container,
        turret,
        barrel,
        top_mg,
        wheels,
        hull_mesh_entities,
    }
}

/// Spawn an articulated rig from a glTF vehicle model.
#[allow(clippy::too_many_arguments)]
fn spawn_glb_vehicle_rig(
    commands: &mut Commands,
    assets: &VehicleVisualAssets,
    model: &VehicleGlbModel,
    net: &VehicleNetState,
    def_id: VehicleDefId,
    vtype: VehicleType,
    spec: &DynamicVehicleSpec,
    lod: VehicleGlbLod,
    respawn_on_damage: bool,
    respawn_on_team: bool,
) -> SpawnedVehicleRig {
    let xforms = vehicle_part_transforms_for_spec(net, spec);
    let body_mat = assets.body_material(net.team_num, net.destroyed);
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
                def_id,
                vehicle_type: vtype,
                destroyed: net.destroyed,
                team_num: net.team_num,
            },
        ))
        .id();
    let branch = spawn_glb_lod_branch(commands, &body_mat, model, &xforms, root, true);
    let mut branches = [None, None];
    branches[GlbRigLods::slot(lod)] = Some(branch);
    SpawnedVehicleRig {
        root,
        def_id,
        is_stock_md3: false,
        respawn_on_damage,
        respawn_on_team,
        glb_lods: Some(GlbRigLods {
            active: lod,
            branches,
        }),
        turret: None,
        turret_pivot_bevy: xforms.turret_local.translation,
        barrel: None,
        top_mg: None,
        top_mg_gun: None,
        wheels: Vec::new(),
        hull_mesh_entities: Vec::new(),
        track_surfaces: Vec::new(),
        last_hull_yaw: net.hull_angles.y,
        destroyed: net.destroyed,
        team_num: net.team_num,
    }
}

fn spawn_vehicle_rig(
    commands: &mut Commands,
    assets: &VehicleVisualAssets,
    net: &VehicleNetState,
    vtype: VehicleType,
    xforms: &VehicleArticulationTransforms,
) -> SpawnedVehicleRig {
    let def_id = VehicleDefId::from_vehicle_type(vtype);
    let body_mat = assets.body_material(net.team_num, net.destroyed);
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
                def_id,
                vehicle_type: vtype,
                destroyed: net.destroyed,
                team_num: net.team_num,
            },
        ))
        .id();

    let mut hull_mesh_entities = Vec::new();
    match vtype {
        VehicleType::Tank => {
            let hull_body = commands
                .spawn((
                    Mesh3d(assets.tank_hull_mesh.clone()),
                    MeshMaterial3d(body_mat.clone()),
                    Transform::from_translation(Vec3::new(0.0, 34.0, 0.0)),
                ))
                .id();
            hull_mesh_entities.push(hull_body);

            let tread_l = commands
                .spawn((
                    Mesh3d(assets.tank_tread_mesh.clone()),
                    MeshMaterial3d(assets.mat_dark.clone()),
                    Transform::from_translation(Vec3::new(0.0, 19.0, -47.0)),
                ))
                .id();
            let tread_r = commands
                .spawn((
                    Mesh3d(assets.tank_tread_mesh.clone()),
                    MeshMaterial3d(assets.mat_dark.clone()),
                    Transform::from_translation(Vec3::new(0.0, 19.0, 47.0)),
                ))
                .id();

            let turret = commands
                .spawn((
                    Mesh3d(assets.tank_turret_mesh.clone()),
                    MeshMaterial3d(body_mat),
                    xforms.turret_local,
                ))
                .id();
            hull_mesh_entities.push(turret);

            let barrel = commands
                .spawn((xforms.barrel_local, Visibility::default()))
                .with_children(|parent| {
                    parent.spawn((
                        Mesh3d(assets.tank_barrel_mesh.clone()),
                        MeshMaterial3d(assets.mat_dark.clone()),
                        Transform::from_translation(Vec3::new(78.0, 10.0, 0.0)),
                        NotShadowCaster,
                    ));
                })
                .id();

            let top_mg = commands
                .spawn((xforms.top_mg_local, Visibility::default()))
                .with_children(|parent| {
                    parent.spawn((
                        Mesh3d(assets.tank_mg_mesh.clone()),
                        MeshMaterial3d(assets.mat_dark.clone()),
                        Transform::from_translation(Vec3::new(14.0, 2.0, 0.0)),
                        NotShadowCaster,
                    ));
                })
                .id();

            commands.entity(turret).add_child(barrel);
            commands.entity(turret).add_child(top_mg);
            for child in [hull_body, tread_l, tread_r, turret] {
                commands.entity(root).add_child(child);
            }

            SpawnedVehicleRig {
                root,
                def_id,
                is_stock_md3: false,
                respawn_on_damage: false,
                respawn_on_team: false,
                glb_lods: None,
                turret: Some(turret),
                turret_pivot_bevy: xforms.turret_local.translation,
                barrel: Some(barrel),
                top_mg: Some(top_mg),
                top_mg_gun: None,
                wheels: Vec::new(),
                hull_mesh_entities,
                track_surfaces: Vec::new(),
                last_hull_yaw: net.hull_angles.y,
                destroyed: net.destroyed,
                team_num: net.team_num,
            }
        }
        VehicleType::TransportTruck => {
            let cab = commands
                .spawn((
                    Mesh3d(assets.truck_cab_mesh.clone()),
                    MeshMaterial3d(body_mat),
                    Transform::from_translation(Vec3::new(62.0, 50.0, 0.0)),
                ))
                .id();
            hull_mesh_entities.push(cab);

            let bed = commands
                .spawn((
                    Mesh3d(assets.truck_bed_mesh.clone()),
                    MeshMaterial3d(assets.mat_wood.clone()),
                    Transform::from_translation(Vec3::new(-44.0, 44.0, 0.0)),
                ))
                .id();

            let r = TRANSPORT_TRUCK_SPEC.wheel_radius;
            let wheel_offsets = [
                (et_to_bevy_pos(glam::Vec3::new(72.0, 38.0, r)), true),
                (et_to_bevy_pos(glam::Vec3::new(72.0, -38.0, r)), true),
                (et_to_bevy_pos(glam::Vec3::new(-64.0, 38.0, r)), false),
                (et_to_bevy_pos(glam::Vec3::new(-64.0, -38.0, r)), false),
            ];
            let mut wheels = Vec::with_capacity(4);
            let mut children = vec![cab, bed];
            for (pos, steerable) in wheel_offsets {
                let w = commands
                    .spawn((
                        Mesh3d(assets.truck_wheel_mesh.clone()),
                        MeshMaterial3d(assets.mat_dark.clone()),
                        Transform {
                            translation: pos,
                            rotation: if steerable {
                                xforms.wheel_steer_spin
                            } else {
                                xforms.wheel_spin
                            },
                            scale: Vec3::ONE,
                        },
                    ))
                    .id();
                wheels.push(SpawnedWheelNode {
                    entity: w,
                    pivot_bevy: pos,
                    steerable,
                });
                children.push(w);
            }
            for child in children {
                commands.entity(root).add_child(child);
            }

            SpawnedVehicleRig {
                root,
                def_id,
                is_stock_md3: false,
                respawn_on_damage: false,
                respawn_on_team: false,
                glb_lods: None,
                turret: None,
                turret_pivot_bevy: Vec3::ZERO,
                barrel: None,
                top_mg: None,
                top_mg_gun: None,
                wheels,
                hull_mesh_entities,
                track_surfaces: Vec::new(),
                last_hull_yaw: net.hull_angles.y,
                destroyed: net.destroyed,
                team_num: net.team_num,
            }
        }
    }
}

/// Spawn a proportional primitive cuboid fallback rig for any custom [`DynamicVehicleSpec`] whose
/// `.glb` / `.md3` assets are missing from the VFS (graceful degradation without panicking).
#[allow(clippy::too_many_arguments)]
fn spawn_custom_vehicle_rig(
    commands: &mut Commands,
    assets: &VehicleVisualAssets,
    cuboid: &CustomCuboidMeshes,
    net: &VehicleNetState,
    def_id: VehicleDefId,
    vtype: VehicleType,
    spec: &DynamicVehicleSpec,
    xforms: &VehicleArticulationTransforms,
) -> SpawnedVehicleRig {
    let body_mat = assets.body_material(net.team_num, net.destroyed);
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
                def_id,
                vehicle_type: vtype,
                destroyed: net.destroyed,
                team_num: net.team_num,
            },
        ))
        .id();

    let mut hull_mesh_entities = Vec::new();
    let hull_body = commands
        .spawn((
            Mesh3d(cuboid.hull.clone()),
            MeshMaterial3d(body_mat.clone()),
            Transform::from_translation(cuboid.hull_center_bevy),
        ))
        .id();
    hull_mesh_entities.push(hull_body);
    commands.entity(root).add_child(hull_body);

    let turret = cuboid.turret.as_ref().map(|t_mesh| {
        let ent = commands
            .spawn((
                Mesh3d(t_mesh.clone()),
                MeshMaterial3d(body_mat.clone()),
                xforms.turret_local,
            ))
            .id();
        hull_mesh_entities.push(ent);
        commands.entity(root).add_child(ent);
        ent
    });
    let barrel = turret.zip(cuboid.barrel.as_ref()).map(|(t_ent, b_mesh)| {
        let half_len = (spec.cannon_muzzle_offset.x.abs() * 0.5).clamp(18.0, 70.0);
        let ent = commands
            .spawn((xforms.barrel_local, Visibility::default()))
            .with_children(|parent| {
                parent.spawn((
                    Mesh3d(b_mesh.clone()),
                    MeshMaterial3d(assets.mat_dark.clone()),
                    Transform::from_translation(Vec3::new(half_len, 4.0, 0.0)),
                    NotShadowCaster,
                ));
            })
            .id();
        commands.entity(t_ent).add_child(ent);
        ent
    });
    let top_mg = (spec.top_mg_damage > 0).then(|| {
        let ent = commands
            .spawn((xforms.top_mg_local, Visibility::default()))
            .with_children(|parent| {
                parent.spawn((
                    Mesh3d(assets.tank_mg_mesh.clone()),
                    MeshMaterial3d(assets.mat_dark.clone()),
                    Transform::from_translation(Vec3::new(12.0, 2.0, 0.0)),
                    NotShadowCaster,
                ));
            })
            .id();
        if let Some(t_ent) = turret {
            commands.entity(t_ent).add_child(ent);
        } else {
            commands.entity(root).add_child(ent);
        }
        ent
    });

    let mut wheels = Vec::new();
    if !spec.tracked {
        let r = spec.wheel_radius.clamp(6.0, 48.0);
        for probe in &spec.suspension_probes {
            let steerable = probe.x > 0.0 && spec.max_steer_angle_deg > 0.0;
            let pos = et_to_bevy_pos(glam::Vec3::new(probe.x, probe.y, r));
            let w = commands
                .spawn((
                    Mesh3d(cuboid.wheel.clone()),
                    MeshMaterial3d(assets.mat_dark.clone()),
                    Transform {
                        translation: pos,
                        rotation: if steerable {
                            xforms.wheel_steer_spin
                        } else {
                            xforms.wheel_spin
                        },
                        scale: Vec3::ONE,
                    },
                ))
                .id();
            commands.entity(root).add_child(w);
            wheels.push(SpawnedWheelNode {
                entity: w,
                pivot_bevy: pos,
                steerable,
            });
        }
    }

    SpawnedVehicleRig {
        root,
        def_id,
        is_stock_md3: false,
        respawn_on_damage: false,
        respawn_on_team: false,
        glb_lods: None,
        turret,
        turret_pivot_bevy: xforms.turret_local.translation,
        barrel,
        top_mg,
        top_mg_gun: None,
        wheels,
        hull_mesh_entities,
        track_surfaces: Vec::new(),
        last_hull_yaw: net.hull_angles.y,
        destroyed: net.destroyed,
        team_num: net.team_num,
    }
}

/// Bevy plugin wiring Native drivable vehicle rendering into `EtRenderPlugin`.
#[derive(Debug, Default, Clone, Copy)]
pub struct VehicleRenderPlugin;

impl Plugin for VehicleRenderPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ClientVehicleDefs>()
            .init_resource::<VehicleVisualAssets>()
            .add_systems(Update, vehicle_weapon_fx_system)
            // #86: pose hulls from this frame's prediction (the cgame frame and the camera run
            // in `PostUpdate`), after live entities so seated crew can be re-anchored, and
            // before transforms propagate, so hull and camera never sit a frame apart.
            .add_systems(
                PostUpdate,
                sync_vehicle_entities_system
                    .after(crate::bridge::net_loop::net_frame_system)
                    .after(crate::bridge::world::sync_live_entities_system)
                    .before(TransformSystems::Propagate),
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_angles_and_vehicle_articulation_preserve_yup_axes() {
        let q_zero = et_model_angles_to_bevy_quat(glam::Vec3::ZERO);
        assert!((q_zero * Vec3::X - Vec3::X).length() < 1e-5);
        assert!((q_zero * Vec3::Y - Vec3::Y).length() < 1e-5);
        assert!((q_zero * Vec3::Z - Vec3::Z).length() < 1e-5);

        // +90 deg yaw (ET North = +Y) maps local +X nose to Bevy -Z.
        let q_north = et_model_angles_to_bevy_quat(glam::Vec3::new(0.0, 90.0, 0.0));
        assert!((q_north * Vec3::X - Vec3::NEG_Z).length() < 1e-5);

        let net = VehicleNetState {
            entity_num: 512,
            vehicle_type_id: VehicleType::Tank.to_wire_u8(),
            origin: glam::Vec3::new(100.0, 200.0, 32.0),
            hull_angles: glam::Vec3::new(0.0, 90.0, 0.0),
            turret_yaw: 180.0,
            turret_pitch: -15.0,
            top_mg_yaw: 270.0,
            top_mg_pitch: -30.0,
            wheel_spin_deg: 45.0,
            steer_angle_deg: 15.0,
            ..Default::default()
        };
        let xforms = vehicle_part_transforms(&net);
        assert_eq!(xforms.hull.translation, Vec3::new(100.0, 32.0, -200.0));
        assert!((xforms.turret_local.rotation * Vec3::X - Vec3::NEG_Z).length() < 1e-4);
        assert!((xforms.barrel_local.rotation * Vec3::X).y > 0.2);

        // Track motion follows forward speed and neutral-steer turning cleanly.
        assert_eq!(
            compute_track_motion(120.0, 0.0),
            (TrackMotion::Forward, TrackMotion::Forward)
        );
        assert_eq!(
            compute_track_motion(-60.0, 0.0),
            (TrackMotion::Backward, TrackMotion::Backward)
        );
        assert_eq!(
            compute_track_motion(0.0, -1.0),
            (TrackMotion::Forward, TrackMotion::Backward)
        );
        assert_eq!(
            compute_track_motion(0.0, 0.0),
            (TrackMotion::Idle, TrackMotion::Idle)
        );
    }

    #[test]
    fn crew_reanchor_and_planted_wheels_follow_the_right_frames() {
        let raw_origin = glam::Vec3::new(100.0, 0.0, 0.0);
        let drawn_origin = glam::Vec3::new(110.0, 0.0, 4.0);
        let drawn_angles = glam::Vec3::new(3.0, 90.0, -2.0);
        let from = hull_transform(raw_origin, glam::Vec3::ZERO);
        let to = hull_transform(drawn_origin, drawn_angles);
        // A rider 50 units forward / 80 up keeps that seat offset on the drawn hull.
        let mut rider =
            Transform::from_translation(et_to_bevy_pos(glam::Vec3::new(150.0, 0.0, 80.0)));
        reanchor(&mut rider, &from, &to);
        let expected = et_to_bevy_pos(etgold_physics::vehicle_local_to_world(
            drawn_origin,
            drawn_angles,
            glam::Vec3::new(50.0, 0.0, 80.0),
        ));
        assert!((rider.translation - expected).length() < 1e-3, "{rider:?}");
        let mut still = Transform::from_translation(Vec3::new(1.0, 2.0, 3.0));
        reanchor(&mut still, &from, &from);
        assert!((still.translation - Vec3::new(1.0, 2.0, 3.0)).length() < 1e-5);

        // A wheel hub posed in the bouncing body's space lands where the chassis puts it.
        let chassis = hull_transform(drawn_origin, glam::Vec3::new(0.0, 90.0, 0.0));
        let (rot, offset) = chassis_in_body_space(&to, &chassis);
        let hub = Vec3::new(72.0, 20.0, 38.0);
        let via_body = to.transform_point(offset + rot * hub);
        assert!((via_body - chassis.transform_point(hub)).length() < 1e-3);
        let (rot, offset) = chassis_in_body_space(&chassis, &chassis);
        assert!(offset.length() < 1e-5 && rot.angle_between(Quat::IDENTITY) < 1e-4);
    }

    #[test]
    fn vehicle_glb_lod1_paths_and_distance_thresholds_scale_with_tier_and_hysteresis() {
        assert_eq!(
            vehicle_glb_path(VehicleType::Tank, VehicleGlbLod::Lod0),
            TANK_SPEC.model_path
        );
        assert_eq!(
            vehicle_glb_path(VehicleType::Tank, VehicleGlbLod::Lod1),
            TANK_SPEC.lod1_model_path
        );
        assert_eq!(
            vehicle_glb_path(VehicleType::TransportTruck, VehicleGlbLod::Lod0),
            TRANSPORT_TRUCK_SPEC.model_path
        );
        assert_eq!(
            vehicle_glb_path(VehicleType::TransportTruck, VehicleGlbLod::Lod1),
            TRANSPORT_TRUCK_SPEC.lod1_model_path
        );

        let low = vehicle_lod1_distance_for_tier(HardwareTier::Low);
        let mid = vehicle_lod1_distance_for_tier(HardwareTier::Mid);
        let high = vehicle_lod1_distance_for_tier(HardwareTier::High);
        assert!(low < mid && mid < high);

        // Near vehicle stays LOD0; crossing `low` switches to LOD1.
        assert_eq!(
            select_vehicle_glb_lod(low - 1.0, low, VehicleGlbLod::Lod0, true),
            VehicleGlbLod::Lod0
        );
        assert_eq!(
            select_vehicle_glb_lod(low, low, VehicleGlbLod::Lod0, true),
            VehicleGlbLod::Lod1
        );

        // Hysteresis keeps LOD1 active until clearly inside `low - VEHICLE_LOD1_HYSTERESIS`.
        assert_eq!(
            select_vehicle_glb_lod(low - 32.0, low, VehicleGlbLod::Lod1, true),
            VehicleGlbLod::Lod1
        );
        assert_eq!(
            select_vehicle_glb_lod(
                low - VEHICLE_LOD1_HYSTERESIS - 1.0,
                low,
                VehicleGlbLod::Lod1,
                true
            ),
            VehicleGlbLod::Lod0
        );

        // Missing LOD1 asset or invalid distance safely degrades to LOD0.
        assert_eq!(
            select_vehicle_glb_lod(low * 4.0, low, VehicleGlbLod::Lod0, false),
            VehicleGlbLod::Lod0
        );
        assert_eq!(
            select_vehicle_glb_lod(f32::NAN, low, VehicleGlbLod::Lod1, true),
            VehicleGlbLod::Lod0
        );
    }

    #[test]
    fn parked_vehicle_transform_guard_suppresses_sub_epsilon_jitter_and_quat_sign_flip() {
        #[derive(Resource, Default)]
        struct NextTransform(Option<Transform>);

        #[derive(Resource, Default)]
        struct ChangedCount(usize);

        fn apply_next(next: Res<NextTransform>, mut q: Query<&mut Transform>) {
            if let Some(target) = next.0 {
                for tf in &mut q {
                    set_transform_if_changed(tf, target);
                }
            }
        }

        fn count_changed(q: Query<(), Changed<Transform>>, mut count: ResMut<ChangedCount>) {
            count.0 = q.iter().count();
        }

        let mut app = App::new();
        app.init_resource::<NextTransform>()
            .init_resource::<ChangedCount>()
            .add_systems(Update, (apply_next, count_changed).chain());

        let base = Transform {
            translation: Vec3::new(128.0, 20.0, -64.0),
            rotation: Quat::from_rotation_y(0.75_f32).normalize(),
            scale: Vec3::ONE,
        };
        let ent = app.world_mut().spawn(base).id();
        // Initial spawn counts as changed on the first tick.
        app.update();
        assert_eq!(app.world().resource::<ChangedCount>().0, 1);

        // Identical transform, sub-epsilon position jitter, and negated identical quaternion (-q)
        // must not trigger Bevy change detection.
        let jittered_flipped = Transform {
            translation: base.translation + Vec3::new(1e-5, -1e-5, 1e-5),
            rotation: -base.rotation,
            scale: Vec3::ONE,
        };
        app.world_mut().resource_mut::<NextTransform>().0 = Some(jittered_flipped);
        app.update();
        assert_eq!(app.world().resource::<ChangedCount>().0, 0);

        // Real motion updates the transform and triggers change detection.
        let moved = Transform {
            translation: base.translation + Vec3::new(2.0, 0.0, 0.0),
            rotation: Quat::from_rotation_y(0.80_f32).normalize(),
            scale: Vec3::ONE,
        };
        app.world_mut().resource_mut::<NextTransform>().0 = Some(moved);
        app.update();
        assert_eq!(app.world().resource::<ChangedCount>().0, 1);
        assert_eq!(*app.world().get::<Transform>(ent).unwrap(), moved);
    }

    #[test]
    fn rider_entity_cache_resolves_seated_riders_without_full_scan_on_steady_frames() {
        #[derive(Resource, Default)]
        struct RiderTestState {
            scratch: VehicleSyncScratch,
            scanned: bool,
        }

        fn resolve_system(
            mut state: ResMut<RiderTestState>,
            live: Query<(Entity, &LiveEntity)>,
            added: Query<(Entity, &LiveEntity), Added<LiveEntity>>,
        ) {
            state.scanned = resolve_rider_entities(&mut state.scratch, &live, &added);
        }

        let mut app = App::new();
        app.init_resource::<RiderTestState>()
            .add_systems(Update, resolve_system);

        // Populate many unrelated non-rider LiveEntities alongside one remote rider (client 7),
        // then advance a tick so `Added<LiveEntity>` is no longer set when the riders enter.
        for num in 20..120 {
            app.world_mut().spawn(LiveEntity { entity_num: num });
        }
        let remote_rider = app.world_mut().spawn(LiveEntity { entity_num: 7 }).id();
        app.update();
        assert!(!app.world().resource::<RiderTestState>().scanned);

        // Seat remote rider (7) and first-person local driver (0, currently has no LiveEntity).
        {
            let mut state = app.world_mut().resource_mut::<RiderTestState>();
            state.scratch.riders.insert(7, (512, false));
            state.scratch.riders.insert(0, (512, true));
        }

        // Frame 1: initial cold lookup scans once to populate both entries.
        app.update();
        {
            let state = app.world().resource::<RiderTestState>();
            let entities = &state.scratch.rider_entities;
            assert!(state.scanned);
            assert_eq!(entities.get(&7), Some(&Some(remote_rider)));
            assert_eq!(entities.get(&0), Some(&None));
        }

        // Frame 2: steady state skips scanning `live_entities` even with an unspawned 1P rider.
        app.update();
        assert!(!app.world().resource::<RiderTestState>().scanned);

        // Frame 3: local driver switches to 3P -> `Added<LiveEntity>` updates cache without scan.
        let local_rider = app.world_mut().spawn(LiveEntity { entity_num: 0 }).id();
        app.update();
        {
            let state = app.world().resource::<RiderTestState>();
            let entities = &state.scratch.rider_entities;
            assert!(!state.scanned);
            assert_eq!(entities.get(&0), Some(&Some(local_rider)));
        }

        // Frame 4: remote rider despawns -> invalid handle detected once, then steady again.
        app.world_mut().entity_mut(remote_rider).despawn();
        app.update();
        {
            let state = app.world().resource::<RiderTestState>();
            assert!(state.scanned);
            assert_eq!(state.scratch.rider_entities.get(&7), Some(&None));
        }
        app.update();
        assert!(!app.world().resource::<RiderTestState>().scanned);
    }

    #[test]
    fn vehicle_visual_assets_invalidates_on_map_epoch_and_preset_change() {
        let mut world = World::new();
        let r1 = world.spawn_empty().id();
        let r2 = world.spawn_empty().id();
        let r3 = world.spawn_empty().id();

        let make_rig = |root: Entity| SpawnedVehicleRig {
            root,
            def_id: VehicleDefId::TANK,
            is_stock_md3: false,
            respawn_on_damage: false,
            respawn_on_team: false,
            glb_lods: None,
            turret: None,
            turret_pivot_bevy: Vec3::ZERO,
            barrel: None,
            top_mg: None,
            top_mg_gun: None,
            wheels: Vec::new(),
            hull_mesh_entities: Vec::new(),
            track_surfaces: Vec::new(),
            last_hull_yaw: 0.0,
            destroyed: false,
            team_num: 1,
        };

        let mut assets = VehicleVisualAssets::default();
        assert!(
            assets
                .sync_gpu_state(0x100, 0x200, 1, VisualPreset::EtGold)
                .is_empty()
        );
        let stock_key = StockModelKey {
            def_id: VehicleDefId::TANK,
            is_axis: true,
            destroyed: false,
        };
        let glb_key = GlbModelKey {
            def_id: VehicleDefId::TANK,
            lod: VehicleGlbLod::Lod0,
            destroyed: false,
        };
        assets.stock_md3.insert(stock_key, None);
        assets.glb.insert(glb_key, None);
        assets.spawned.insert(10, make_rig(r1));
        assets.motion.insert(10, RenderedVehicleMotion::default());

        // Identical state keeps caches and spawned rigs untouched.
        assert!(
            assets
                .sync_gpu_state(0x100, 0x200, 1, VisualPreset::EtGold)
                .is_empty()
        );
        assert_eq!(assets.stock_md3.len(), 1);
        assert_eq!(assets.glb.len(), 1);
        assert_eq!(assets.spawned.len(), 1);

        // `vid_restart` (texture_epoch change) clears GPU caches and returns spawned roots while
        // preserving motion smoothing on the same map.
        let despawned = assets.sync_gpu_state(0x100, 0x200, 2, VisualPreset::EtGold);
        assert_eq!(despawned, vec![r1]);
        assert!(assets.stock_md3.is_empty());
        assert!(assets.glb.is_empty());
        assert_eq!(assets.motion.len(), 1);

        // Preset switch invalidates GPU caches and respawns active rigs.
        assets.stock_md3.insert(stock_key, None);
        assets.spawned.insert(10, make_rig(r2));
        let despawned = assets.sync_gpu_state(0x100, 0x200, 2, VisualPreset::Classic);
        assert_eq!(despawned, vec![r2]);
        assert!(assets.stock_md3.is_empty());

        // Map change invalidates GPU caches, despawns rigs, and clears motion state.
        assets.glb.insert(glb_key, None);
        assets.spawned.insert(10, make_rig(r3));
        let despawned = assets.sync_gpu_state(0x100, 0x300, 2, VisualPreset::Classic);
        assert_eq!(despawned, vec![r3]);
        assert!(assets.glb.is_empty());
        assert!(assets.motion.is_empty());
    }

    #[test]
    fn small_vehicle_subparts_carry_not_shadow_caster() {
        use bevy::ecs::world::CommandQueue;

        let mut world = World::new();
        let mut meshes = Assets::<Mesh>::default();
        let mut materials = Assets::<StandardMaterial>::default();
        let mut assets = VehicleVisualAssets::default();
        assets.ensure_initialized(&mut meshes, &mut materials);

        let net = VehicleNetState {
            entity_num: 42,
            vehicle_type_id: VehicleType::Tank.to_wire_u8(),
            team_num: 1,
            ..Default::default()
        };
        let xforms = vehicle_part_transforms(&net);

        // 1) Fallback cuboid tank: barrel and top_mg children omit shadow casting.
        let mut queue = CommandQueue::default();
        let mut commands = Commands::new(&mut queue, &world);
        let rig = spawn_vehicle_rig(&mut commands, &assets, &net, VehicleType::Tank, &xforms);
        queue.apply(&mut world);
        let barrel = rig.barrel.expect("barrel pivot");
        let top_mg = rig.top_mg.expect("top_mg pivot");
        let barrel_children: Vec<Entity> = world
            .get::<Children>(barrel)
            .expect("barrel children")
            .iter()
            .collect();
        let mg_children: Vec<Entity> = world
            .get::<Children>(top_mg)
            .expect("top_mg children")
            .iter()
            .collect();
        assert!(
            barrel_children
                .iter()
                .all(|&e| world.get::<NotShadowCaster>(e).is_some())
        );
        assert!(
            mg_children
                .iter()
                .all(|&e| world.get::<NotShadowCaster>(e).is_some())
        );
        assert!(
            rig.hull_mesh_entities
                .iter()
                .all(|&e| world.get::<NotShadowCaster>(e).is_none())
        );

        // 2) Stock MD3 vehicle: cogwheels and top MG parts carry NotShadowCaster; hull casts.
        let mesh = meshes.add(Cuboid::new(1.0, 1.0, 1.0));
        let mat = ModelMaterial::Standard(materials.add(StandardMaterial::default()));
        let stock = StockMd3VehicleModel {
            hull_parts: vec![
                StockSurfacePart {
                    mesh: mesh.clone(),
                    material: mat.clone(),
                    track_anim: None,
                    casts_shadow: true,
                },
                StockSurfacePart {
                    mesh: mesh.clone(),
                    material: mat.clone(),
                    track_anim: None,
                    casts_shadow: false,
                },
            ],
            hull_offset_bevy: Vec3::ZERO,
            turret_parts: vec![(mesh.clone(), mat.clone())],
            turret_pivot_bevy: Vec3::ZERO,
            mg_base_parts: vec![(mesh.clone(), mat.clone())],
            mg_base_offset_bevy: Vec3::ZERO,
            mg_nest_parts: vec![(mesh.clone(), mat.clone())],
            mg_nest_pivot_bevy: Vec3::ZERO,
            mg_gun_parts: vec![(mesh, mat)],
            mg_gun_pivot_bevy: Vec3::ZERO,
            wheels: [None, None, None, None],
        };
        let mut queue = CommandQueue::default();
        let mut commands = Commands::new(&mut queue, &world);
        let md3_rig = spawn_stock_md3_vehicle_rig(
            &mut commands,
            &stock,
            &net,
            VehicleDefId::TANK,
            VehicleType::Tank,
            &xforms,
            true,
            true,
        );
        queue.apply(&mut world);
        let mg_nest = md3_rig.top_mg.expect("mg nest");
        let mg_gun = md3_rig.top_mg_gun.expect("mg gun");
        for node in [mg_nest, mg_gun] {
            let children: Vec<Entity> = world
                .get::<Children>(node)
                .expect("mg children")
                .iter()
                .collect();
            assert!(
                children
                    .iter()
                    .filter(|&&e| world.get::<Mesh3d>(e).is_some())
                    .all(|&e| world.get::<NotShadowCaster>(e).is_some())
            );
        }
        // Exactly 1 hull surface (hull armor) casts shadows; cogwheels has NotShadowCaster.
        let root_meshes: Vec<Entity> = world
            .get::<Children>(md3_rig.root)
            .expect("root children")
            .iter()
            .filter(|&e| world.get::<Mesh3d>(e).is_some())
            .collect();
        assert_eq!(root_meshes.len(), 2);
        let non_casters = root_meshes
            .iter()
            .filter(|&&e| world.get::<NotShadowCaster>(e).is_some())
            .count();
        assert_eq!(non_casters, 1);
    }

    #[test]
    fn custom_vehicle_render_paths_nodes_and_etgfx_hooks_resolve_data_driven() {
        const CUSTOM_ARMORED_CAR_TOML: &str = r#"
schema_version = 1
name = "sdkfz_222"
display_name = "Sd.Kfz. 222"
class = "wheeled"

[hull]
mins = [-84.0, -38.0, 0.0]
maxs = [84.0, 38.0, 74.0]
ground_clearance = 16.0

[handling]
max_forward_speed = 460.0
max_reverse_speed = 140.0
acceleration = 300.0
brake_decel = 420.0
rolling_drag = 1.25
lateral_grip = 8.5
turn_rate_deg_per_sec = 76.0
max_steer_angle_deg = 32.0
wheel_radius = 18.0
step_height = 22.0
max_climb_deg = 30.0

[suspension]
probes = [[60.0, 30.0], [60.0, -30.0], [-60.0, 30.0], [-60.0, -30.0]]
sag = 7.0
travel = 11.0
droop = 10.0
damping = 0.42
tilt_rate = 10.0

[health]
max_health = 240

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [18.0, 0.0, 34.0]
eye_offset = [0.0, 0.0, 22.0]
exposed = false
pitch_min_deg = -25.0
pitch_max_deg = 25.0
exit_local_offset = [18.0, 68.0, 0.0]

[[seats]]
label = "Pedestal MG"
role = "gunner"
attach_tag = "tag_seat_top_mg"
local_offset = [-12.0, 0.0, 56.0]
eye_offset = [0.0, 0.0, 20.0]
exposed = true
weapon_slot = "top_mg"
pitch_min_deg = -55.0
pitch_max_deg = 15.0
exit_local_offset = [-12.0, -68.0, 0.0]

[weapons.top_mg]
pivot_offset = [-8.0, 0.0, 66.0]
fire_interval_ms = 85
damage = 22
heat_per_shot = 10
cool_per_sec = 65.0

[render]
model_lod0 = "models/vehicles/sdkfz_222_lod0.glb"
model_lod1 = "models/vehicles/sdkfz_222_lod1.glb"
damaged_model = "models/vehicles/sdkfz_222_wreck.glb"
hull_node = "car_hull"
turret_node = "car_turret"
barrel_node = "car_20mm"
top_mg_node = "car_mg_mount"
track_nodes = ["side_track_left", "side_track_right"]
wheel_nodes = ["hub_fl", "hub_fr", "hub_ml", "hub_mr", "hub_rl", "hub_rr"]
steerable_wheel_nodes = ["hub_fl", "hub_fr"]

[effects]
exhaust = "effects/sdkfz_exhaust.etgfx"
damaged_smoke = "effects/sdkfz_smoke.etgfx"
destruction = "effects/sdkfz_boom.etgfx"
"#;

        let def = VehicleDefinition::parse_toml(CUSTOM_ARMORED_CAR_TOML).expect("valid custom def");
        let spec = def.to_vehicle_spec();

        let intact = resolve_vehicle_render_paths(&def, 1, false);
        assert_eq!(intact.legacy_stock_type, None);
        assert_eq!(intact.custom_md3_hull, None);
        assert_eq!(
            intact.glb_lod0.as_deref(),
            Some("models/vehicles/sdkfz_222_lod0.glb")
        );
        assert_eq!(
            intact.glb_lod1.as_deref(),
            Some("models/vehicles/sdkfz_222_lod1.glb")
        );
        assert!(intact.distinct_damaged_model);

        let wreck = resolve_vehicle_render_paths(&def, 1, true);
        assert_eq!(
            wreck.glb_lod0.as_deref(),
            Some("models/vehicles/sdkfz_222_wreck.glb")
        );
        assert_eq!(wreck.glb_lod1, None);
        assert_eq!(
            vehicle_glb_path_for_def(&def, VehicleGlbLod::Lod1, false),
            Some("models/vehicles/sdkfz_222_lod1.glb")
        );
        assert_eq!(
            vehicle_glb_path_for_def(&def, VehicleGlbLod::Lod0, true),
            Some("models/vehicles/sdkfz_222_wreck.glb")
        );

        // Custom glTF node classification supports custom turret/barrel/MG, 6 wheels, and tracks.
        assert_eq!(
            classify_glb_node("car_turret", &def.render),
            RigGroup::Turret
        );
        assert_eq!(classify_glb_node("car_20mm", &def.render), RigGroup::Barrel);
        assert_eq!(
            classify_glb_node("car_mg_mount", &def.render),
            RigGroup::TopMg
        );
        assert_eq!(
            classify_glb_node("hub_fl", &def.render),
            RigGroup::Wheel {
                index: 0,
                steerable: true
            }
        );
        assert_eq!(
            classify_glb_node("hub_rr", &def.render),
            RigGroup::Wheel {
                index: 5,
                steerable: false
            }
        );
        assert_eq!(
            classify_glb_node("side_track_left", &def.render),
            RigGroup::TrackLeft
        );
        assert_eq!(
            classify_glb_node("side_track_right", &def.render),
            RigGroup::TrackRight
        );

        // Turretless pedestal MG uses hull yaw as base and the spec's `top_mg_pivot_offset`.
        let net = VehicleNetState {
            entity_num: 900,
            vehicle_type_id: 3,
            hull_angles: glam::Vec3::new(0.0, 90.0, 0.0),
            top_mg_yaw: 180.0,
            top_mg_pitch: -10.0,
            ..Default::default()
        };
        let xforms = vehicle_part_transforms_for_spec(&net, &spec);
        assert_eq!(
            xforms.top_mg_local.translation,
            et_to_bevy_pos(spec.top_mg_pivot_offset)
        );
        // Built-in Tank keeps legacy Churchill stock MD3 path selection untouched.
        let reg = VehicleDefRegistry::with_builtins();
        let tank_def = reg.get(VehicleDefId::TANK).expect("tank def");
        let tank_paths = resolve_vehicle_render_paths(tank_def, 2, false);
        assert_eq!(tank_paths.legacy_stock_type, Some(VehicleType::Tank));

        // `.etgfx` effect path stem extraction works cleanly.
        assert_eq!(
            etgfx_effect_name_candidates("effects/sdkfz_exhaust.etgfx"),
            ("sdkfz_exhaust", "effects/sdkfz_exhaust.etgfx")
        );
    }
}
