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

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_cgame::CGameModule;
use etgold_cgame::bg_public::ET_PLAYER;
use etgold_cgame::vehicles::{
    SuspensionOffset, VehiclePoseSmoother, VehicleSuspensionFx, suspension_tuning,
};
use etgold_models::{EvaluatedMesh, Md3Model};
use etgold_net::{ET_VEHICLE, VehicleNetState, decode_entity_vehicle_seat};
use etgold_physics::{
    TANK_SPEC, TRANSPORT_TRUCK_SPEC, VehicleMoveState, VehicleType, angle_vectors,
    shortest_deg_delta,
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

/// Pure articulated Bevy transforms derived from a [`VehicleNetState`] snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleArticulationTransforms {
    /// World transform of the vehicle hull root in Bevy Y-up space.
    pub hull: Transform,
    /// Local transform of the Tank main turret relative to the hull root.
    pub turret_local: Transform,
    /// Local transform of the Tank main cannon barrel relative to the turret.
    pub barrel_local: Transform,
    /// Local transform of the Tank top-mounted MG relative to the turret.
    pub top_mg_local: Transform,
    /// Local wheel rotations `[FL, FR, RL, RR]` in Bevy Y-up space (steer + spin).
    pub wheel_rotations: [Quat; 4],
}

/// Compute exact Bevy Y-up transforms for every articulated part of `net`.
#[must_use]
pub fn vehicle_part_transforms(net: &VehicleNetState) -> VehicleArticulationTransforms {
    let hull = Transform {
        translation: et_to_bevy_pos(net.origin),
        rotation: et_model_angles_to_bevy_quat(net.hull_angles),
        scale: Vec3::ONE,
    };

    let rel_turret_yaw = shortest_deg_delta(net.hull_angles.y, net.turret_yaw);
    let turret_local = Transform {
        translation: et_to_bevy_pos(TANK_SPEC.turret_pivot_local),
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

    let rel_mg_yaw = shortest_deg_delta(net.turret_yaw, net.top_mg_yaw);
    let top_mg_local = Transform {
        translation: et_to_bevy_pos(TANK_SPEC.top_mg_pivot_offset),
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
    }
}

/// Marker component attached to the spawned Bevy root entity of a live `ET_VEHICLE`.
#[derive(Component, Debug, Clone, Copy)]
pub struct VehicleVisualRoot {
    /// Networked entity index (`EntityState::number`).
    pub entity_num: i32,
    /// Archetype used when building this visual hierarchy.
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

/// Articulated child subtree for one fallback `.glb` vehicle LOD level under
/// [`SpawnedVehicleRig::root`], toggled via [`Visibility`] instead of despawning/respawning (#123).
#[derive(Debug, Clone)]
struct GlbLodBranch {
    container: Entity,
    turret: Option<Entity>,
    barrel: Option<Entity>,
    top_mg: Option<Entity>,
    wheels: [Option<Entity>; 4],
    wheel_pivots: [Vec3; 4],
    hull_mesh_entities: Vec<Entity>,
}

/// Lazily attached LOD0 / LOD1 fallback `.glb` subtrees for one vehicle rig (#123).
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
    vehicle_type: VehicleType,
    /// `true` when spawned from original W:ET `.md3` assets (wreck/team changes respawn the rig
    /// so broken hull models and team camo swap cleanly).
    is_stock_md3: bool,
    /// Fallback `.glb` LOD branches toggled via [`Visibility`] (`None` for stock `.md3` or cuboid).
    glb_lods: Option<GlbRigLods>,
    turret: Option<Entity>,
    /// Pivot offset of the turret in Bevy Y-up hull space (stock Churchill vs GLB/primitive).
    turret_pivot_bevy: Vec3,
    barrel: Option<Entity>,
    /// Top-MG rotating yaw node (nested under turret).
    top_mg: Option<Entity>,
    /// Optional separate pitch node for the stock MG42 / Browning gun mounted on `mg42nest`.
    top_mg_gun: Option<Entity>,
    wheels: [Option<Entity>; 4],
    /// Hub positions of [`Self::wheels`] in Bevy Y-up hull space (kept planted on the unsprung
    /// chassis while the body bounces).
    wheel_pivots: [Vec3; 4],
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

/// Cache key for original W:ET `.md3` vehicle models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct StockModelKey {
    vehicle_type: VehicleType,
    is_axis: bool,
    destroyed: bool,
}

/// Cached vehicle visuals (original W:ET `.md3`, fallback `.glb`, and fallback primitive cuboids).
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
    spawned: HashMap<i32, SpawnedVehicleRig>,
    /// Original W:ET `.md3` vehicle rigs from `pak0.pk3`, keyed by archetype / team / wreck state.
    stock_md3: HashMap<StockModelKey, Option<Arc<StockMd3VehicleModel>>>,
    /// Fallback glTF vehicle models (`*_lod0.glb` / `*_lod1.glb`) per archetype & LOD, read
    /// from the VFS of [`Self::gpu_state`] when `pak0.pk3` is absent.
    glb: HashMap<(VehicleType, VehicleGlbLod), Option<Arc<VehicleGlbModel>>>,
    /// `(vfs_key, map_ptr, texture_epoch, preset)` that cached GPU vehicle materials/meshes were
    /// built against; any change clears caches and respawns active rigs (#122).
    gpu_state: Option<(usize, usize, u64, VisualPreset)>,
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
        let next = (vfs_key, map_ptr, texture_epoch, preset);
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
    Wheel(usize),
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

/// A glTF vehicle model split into articulated parts.
#[derive(Debug, Clone, Default)]
struct VehicleGlbModel {
    parts: Vec<GlbRigPart>,
    /// Wheel pivots (Bevy Y-up, model space) for `wheel_fl, wheel_fr, wheel_rl, wheel_rr`.
    wheel_pivots: [Option<Vec3>; 4],
}

impl StockMd3VehicleModel {
    fn load(key: StockModelKey, ctx: &mut Q3ModelAssetCtx<'_>) -> Option<Self> {
        let vfs = ctx.vfs?;
        match key.vehicle_type {
            VehicleType::Tank => Self::load_churchill(vfs, key.is_axis, key.destroyed, ctx),
            VehicleType::TransportTruck => Self::load_blitz(vfs, key.destroyed, ctx),
        }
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

        let hull_parts: Vec<StockSurfacePart> = md3_parts_q3_custom(&body_md3, 0, None, None, ctx)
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
    fn load(
        vfs: &etgold_vfs::Vfs,
        vtype: VehicleType,
        lod: VehicleGlbLod,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
    ) -> Option<Self> {
        let path = vehicle_glb_path(vtype, lod);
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
        let turret_pivot = TANK_SPEC.turret_pivot_local;
        let mg_pivot = turret_pivot + TANK_SPEC.top_mg_pivot_offset;
        let mut model = Self::default();
        for prim in &scene.primitives {
            let group = match prim.node_name.as_deref().unwrap_or("") {
                "turret" => RigGroup::Turret,
                "barrel" => RigGroup::Barrel,
                "top_mg_mount" => RigGroup::TopMg,
                "wheel_fl" => RigGroup::Wheel(0),
                "wheel_fr" => RigGroup::Wheel(1),
                "wheel_rl" => RigGroup::Wheel(2),
                "wheel_rr" => RigGroup::Wheel(3),
                _ => RigGroup::Hull,
            };
            let pivot = match group {
                RigGroup::Hull => glam::Vec3::ZERO,
                RigGroup::Turret | RigGroup::Barrel => turret_pivot,
                RigGroup::TopMg => mg_pivot,
                RigGroup::Wheel(i) => {
                    let (lo, hi) = prim.positions.iter().fold(
                        (glam::Vec3::splat(f32::MAX), glam::Vec3::splat(f32::MIN)),
                        |(lo, hi), p| (lo.min(*p), hi.max(*p)),
                    );
                    let center = (lo + hi) * 0.5;
                    model.wheel_pivots[i] = Some(et_to_bevy_pos(center));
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
            ?lod,
            parts = model.parts.len(),
            "loaded fallback glTF vehicle model"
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
    vfs_res: Option<Res<crate::render::MapVfsResource>>,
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
    let vfs_key = vfs_res
        .as_deref()
        .map_or(0, |v| Arc::as_ptr(&v.vfs) as usize);
    let map_ptr = loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |b| Arc::as_ptr(b) as usize);
    let texture_epoch = u64::from(model_assets.textures.epoch());
    let preset = model_assets.settings.preset;
    for root in assets.sync_gpu_state(vfs_key, map_ptr, texture_epoch, preset) {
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
        let Some(vtype) = VehicleType::from_wire_u8(net.vehicle_type_id) else {
            continue;
        };
        if ent.origin.is_finite() && ent.angles.is_finite() {
            net.origin = ent.origin;
            net.hull_angles = ent.angles;
        }
        let interpolated_hull = hull_transform(net.origin, net.hull_angles);
        let Some(mut chassis) = etgold_cgame::net_state_to_vehicle_move(&net, 0) else {
            continue;
        };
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
        motion
            .suspension
            .advance(suspension_tuning(vtype), origin, hull_angles, dt);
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
        apply_move_state(&mut net, &suspension.apply(&chassis));
        let chassis_hull = hull_transform(chassis.origin, chassis.hull_angles);
        scratch.seen.insert(net.entity_num);
        assets.ensure_initialized(&mut model_assets.meshes, &mut model_assets.materials);

        let stock_key = StockModelKey {
            vehicle_type: vtype,
            is_axis: net.team_num == 1,
            destroyed: net.destroyed,
        };
        let stock_model = assets
            .stock_md3
            .entry(stock_key)
            .or_insert_with(|| {
                let mut ctx = model_assets.ctx(vfs_res.as_deref(), mat_cache.as_deref_mut());
                StockMd3VehicleModel::load(stock_key, &mut ctx).map(Arc::new)
            })
            .clone();
        if stock_model.is_none() {
            for lod in [VehicleGlbLod::Lod0, VehicleGlbLod::Lod1] {
                let entry = assets.glb.entry((vtype, lod));
                entry.or_insert_with(|| {
                    let model = vfs_res.as_deref().and_then(|v| {
                        VehicleGlbModel::load(
                            &v.vfs,
                            vtype,
                            lod,
                            &mut model_assets.meshes,
                            &mut model_assets.materials,
                        )
                    });
                    model.map(Arc::new)
                });
            }
        }

        let xforms = vehicle_part_transforms(&net);
        scratch.anchors.insert(
            net.entity_num,
            CrewAnchor {
                interpolated: interpolated_hull,
                local: local.map(|l| hull_transform(l.state.origin, l.state.hull_angles)),
                drawn: xforms.hull,
            },
        );
        // Wheels hang from the unsprung chassis: their pose in the (sprung) hull's space.
        let (wheel_rot, wheel_shift) = chassis_in_body_space(&xforms.hull, &chassis_hull);
        let has_lod1 = assets
            .glb
            .get(&(vtype, VehicleGlbLod::Lod1))
            .is_some_and(Option::is_some);
        let current_lod = assets
            .spawned
            .get(&net.entity_num)
            .and_then(|rig| rig.glb_lods.as_ref().map(|lods| lods.active))
            .unwrap_or(VehicleGlbLod::Lod0);
        let distance_qu = cam_pos.map_or(0.0, |cam| cam.distance(xforms.hull.translation));
        let desired_lod =
            select_vehicle_glb_lod(distance_qu, lod1_switch_dist, current_lod, has_lod1);

        // Respawn when the archetype changes or when a stock MD3 rig switches intact/wreck or team
        // camo (Churchill temperate vs oasis, or intact vs broken hull). Fallback `.glb` vehicles
        // toggle `Visibility` between lazily attached LOD0 / LOD1 subtrees instead of respawning.
        let needs_respawn = assets.spawned.get(&net.entity_num).is_some_and(|rig| {
            let state_changed = rig.destroyed != net.destroyed || rig.team_num != net.team_num;
            rig.vehicle_type != vtype
                || (rig.is_stock_md3 && state_changed)
                || (!rig.is_stock_md3 && stock_model.is_some())
        });
        if needs_respawn && let Some(old) = assets.spawned.remove(&net.entity_num) {
            commands.entity(old.root).try_despawn();
        }

        let body_mat = assets.body_material(net.team_num, net.destroyed);
        let desired_glb = stock_model
            .is_none()
            .then(|| assets.glb.get(&(vtype, desired_lod)).cloned().flatten())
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

            let (turret, barrel, top_mg, top_mg_gun, wheels, wheel_pivots) =
                if let Some(branch) = rig.glb_lods.as_ref().and_then(GlbRigLods::active_branch) {
                    (
                        branch.turret,
                        branch.barrel,
                        branch.top_mg,
                        None,
                        branch.wheels,
                        branch.wheel_pivots,
                    )
                } else {
                    (
                        rig.turret,
                        rig.barrel,
                        rig.top_mg,
                        rig.top_mg_gun,
                        rig.wheels,
                        rig.wheel_pivots,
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
            for (i, wheel_opt) in wheels.iter().enumerate() {
                if let Some(wheel) = wheel_opt
                    && let Ok(tf) = transforms.get_mut(*wheel)
                {
                    let translation = wheel_shift + wheel_rot * wheel_pivots[i];
                    let next = if translation.is_finite() {
                        Transform {
                            translation,
                            rotation: wheel_rot * xforms.wheel_rotations[i],
                            scale: tf.scale,
                        }
                    } else {
                        Transform {
                            translation: wheel_pivots[i],
                            rotation: xforms.wheel_rotations[i],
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
                spawn_stock_md3_vehicle_rig(&mut commands, &stock, &net, vtype, &xforms)
            } else if let Some((chosen_lod, glb)) =
                desired_glb.map(|m| (desired_lod, m)).or_else(|| {
                    assets
                        .glb
                        .get(&(vtype, VehicleGlbLod::Lod0))
                        .cloned()
                        .flatten()
                        .map(|m| (VehicleGlbLod::Lod0, m))
                })
            {
                spawn_glb_vehicle_rig(&mut commands, &assets, &glb, &net, vtype, chosen_lod)
            } else {
                spawn_vehicle_rig(&mut commands, &assets, &net, vtype, &xforms)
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
        if from == anchor.drawn {
            continue;
        }
        if let Ok(tf) = transforms.get_mut(entity) {
            let mut next = *tf;
            reanchor(&mut next, &from, &anchor.drawn);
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

/// Per-vehicle state of the last snapshot handled by [`vehicle_weapon_fx_system`].
#[derive(Debug, Clone, Copy, Default)]
pub struct VehicleFxState {
    cannon_ready_time: i32,
    destroyed: bool,
    mg_overheated: bool,
    snapshot_time: i32,
}

/// Reusable scratch storage for [`vehicle_weapon_fx_system`] (#123).
#[derive(Default)]
pub struct VehicleFxScratch {
    seen: HashMap<i32, VehicleFxState>,
    alive: HashSet<i32>,
    shot_targets: Vec<impact::FrameShotTarget>,
    last_snapshot_time: Option<i32>,
}

/// Cannon / top-MG / wreck VFX and original W:ET vehicle weapon audio (cannon blast,
/// MG42/Browning gunfire, overheat steam, destruction explosion) driven by server snapshots.
/// Continuous engine, turret traverse, and suspension audio run per frame in
/// [`crate::audio::vehicle_engine::update_vehicle_engine_audio`].
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub fn vehicle_weapon_fx_system(
    mut commands: Commands,
    session: Option<Res<ClientGameSession>>,
    cvars: Option<Res<crate::ui::CvarStore>>,
    vfs: Option<Res<crate::render::bsp_loader::MapVfsResource>>,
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
                seated.map(|s| (s.vehicle_entity_num, &s.presentation.to)),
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
        let Some(state) = etgold_cgame::net_state_to_vehicle_move(&net, snap.server_time) else {
            continue;
        };
        scratch.alive.insert(net.entity_num);

        let prev = scratch.seen.insert(
            net.entity_num,
            VehicleFxState {
                cannon_ready_time: net.cannon_ready_time,
                destroyed: net.destroyed,
                mg_overheated: net.mg_overheated,
                snapshot_time: snap.server_time,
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
            vfx.write(SpawnVfxEvent::Explosion {
                pos: boom_pos,
                radius: 420.0,
                kind: crate::vfx::particles::ExplosionKind::Artillery,
            });
            if let Some(sounds) = sound_writer.as_deref_mut() {
                sounds.write(PlaySoundEvent::Spatial {
                    path: SOUND_VEHICLE_EXPLODE.to_owned(),
                    pos: boom_pos,
                    volume: 1.0,
                    max_distance: 3200.0,
                    bus: AudioBus::Effects,
                });
            }
        }
        // The local crew's own vehicle is drawn at its presentation pose: fire from there.
        let muzzle_state = seated
            .filter(|s| s.vehicle_entity_num == net.entity_num)
            .map_or(&state, |s| &s.presentation.to);
        if net.cannon_ready_time > prev.cannon_ready_time
            && let Some((muzzle, dir)) = etgold_physics::tank_cannon_muzzle(muzzle_state)
        {
            tracing::debug!(vehicle = net.entity_num, ?muzzle, "vehicle cannon fired");
            let muzzle_bevy = et_to_bevy_pos(muzzle);
            let dir_bevy = et_to_bevy_pos(dir);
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
                sounds.write(PlaySoundEvent::Spatial {
                    path: SOUND_TANK_FIRE.to_owned(),
                    pos: muzzle_bevy,
                    volume: 1.0,
                    max_distance: 3200.0,
                    bus: AudioBus::Effects,
                });
            }
        }
        if net.mg_firing
            && let Some((muzzle, dir)) = etgold_physics::tank_top_mg_muzzle(muzzle_state)
        {
            let (impact, hit) = shot_impact(net.entity_num, muzzle, dir, &mut scratch.shot_targets);
            let muzzle_bevy = et_to_bevy_pos(muzzle);
            let dir_bevy = et_to_bevy_pos(dir);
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
                let fire_path = if net.team_num == 1 {
                    SOUND_MG42_FIRE
                } else {
                    SOUND_BROWNING_FIRE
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
            let heat_path = if net.team_num == 1 {
                SOUND_MG42_HEAT
            } else {
                SOUND_BROWNING_HEAT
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

/// Spawn an articulated rig from the original W:ET `.md3` vehicle models (`pak0.pk3`).
fn spawn_stock_md3_vehicle_rig(
    commands: &mut Commands,
    model: &StockMd3VehicleModel,
    net: &VehicleNetState,
    vtype: VehicleType,
    xforms: &VehicleArticulationTransforms,
) -> SpawnedVehicleRig {
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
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

    let mut wheels = [None; 4];
    let mut wheel_pivots = [Vec3::ZERO; 4];
    for (i, wheel_def) in model.wheels.iter().enumerate() {
        let Some(wheel) = wheel_def else {
            continue;
        };
        wheel_pivots[i] = wheel.pivot_bevy;
        let wheel_ent = commands
            .spawn((
                Transform {
                    translation: wheel.pivot_bevy,
                    rotation: xforms.wheel_rotations[i],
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
        wheels[i] = Some(wheel_ent);
    }

    SpawnedVehicleRig {
        root,
        vehicle_type: vtype,
        is_stock_md3: true,
        glb_lods: None,
        turret,
        turret_pivot_bevy: model.turret_pivot_bevy,
        barrel: None,
        top_mg,
        top_mg_gun,
        wheels,
        wheel_pivots,
        hull_mesh_entities: Vec::new(),
        track_surfaces,
        last_hull_yaw: net.hull_angles.y,
        destroyed: net.destroyed,
        team_num: net.team_num,
    }
}

/// Spawn one articulated LOD branch (`LOD0` or `LOD1`) of a fallback glTF vehicle model under
/// `root`, so crossing `lod1_switch_dist` toggles `Visibility` instead of respawning (#123).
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
    let turret =
        (has(RigGroup::Turret) || has(RigGroup::Barrel) || has(RigGroup::TopMg)).then(|| {
            commands
                .spawn((xforms.turret_local, Visibility::default()))
                .id()
        });
    let barrel = turret.filter(|_| has(RigGroup::Barrel)).map(|_| {
        commands
            .spawn((xforms.barrel_local, Visibility::default()))
            .id()
    });
    let top_mg = turret.filter(|_| has(RigGroup::TopMg)).map(|_| {
        commands
            .spawn((xforms.top_mg_local, Visibility::default()))
            .id()
    });
    let mut wheels = [None; 4];
    let wheel_pivots = model.wheel_pivots.map(Option::unwrap_or_default);
    for (i, slot) in wheels.iter_mut().enumerate() {
        if let Some(pivot) = model.wheel_pivots[i] {
            *slot = Some(
                commands
                    .spawn((
                        Transform {
                            translation: pivot,
                            rotation: xforms.wheel_rotations[i],
                            scale: Vec3::ONE,
                        },
                        Visibility::default(),
                    ))
                    .id(),
            );
        }
    }
    let mut hull_mesh_entities = Vec::new();
    for part in &model.parts {
        let parent = match part.group {
            RigGroup::Hull => Some(container),
            RigGroup::Turret => turret,
            RigGroup::Barrel => barrel,
            RigGroup::TopMg => top_mg,
            RigGroup::Wheel(i) => wheels[i],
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
        for child in [barrel, top_mg].into_iter().flatten() {
            commands.entity(turret).add_child(child);
        }
        commands.entity(container).add_child(turret);
    }
    for wheel in wheels.iter().flatten() {
        commands.entity(container).add_child(*wheel);
    }
    GlbLodBranch {
        container,
        turret,
        barrel,
        top_mg,
        wheels,
        wheel_pivots,
        hull_mesh_entities,
    }
}

/// Spawn an articulated rig from the fallback glTF vehicle model.
fn spawn_glb_vehicle_rig(
    commands: &mut Commands,
    assets: &VehicleVisualAssets,
    model: &VehicleGlbModel,
    net: &VehicleNetState,
    vtype: VehicleType,
    lod: VehicleGlbLod,
) -> SpawnedVehicleRig {
    let xforms = vehicle_part_transforms(net);
    let body_mat = assets.body_material(net.team_num, net.destroyed);
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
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
        vehicle_type: vtype,
        is_stock_md3: false,
        glb_lods: Some(GlbRigLods {
            active: lod,
            branches,
        }),
        turret: None,
        turret_pivot_bevy: xforms.turret_local.translation,
        barrel: None,
        top_mg: None,
        top_mg_gun: None,
        wheels: [None; 4],
        wheel_pivots: [Vec3::ZERO; 4],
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
    let body_mat = assets.body_material(net.team_num, net.destroyed);
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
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
                vehicle_type: vtype,
                is_stock_md3: false,
                glb_lods: None,
                turret: Some(turret),
                turret_pivot_bevy: xforms.turret_local.translation,
                barrel: Some(barrel),
                top_mg: Some(top_mg),
                top_mg_gun: None,
                wheels: [None; 4],
                wheel_pivots: [Vec3::ZERO; 4],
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
                et_to_bevy_pos(glam::Vec3::new(72.0, 38.0, r)),
                et_to_bevy_pos(glam::Vec3::new(72.0, -38.0, r)),
                et_to_bevy_pos(glam::Vec3::new(-64.0, 38.0, r)),
                et_to_bevy_pos(glam::Vec3::new(-64.0, -38.0, r)),
            ];
            let mut wheels = [None; 4];
            let mut children = vec![cab, bed];
            for (i, pos) in wheel_offsets.into_iter().enumerate() {
                let w = commands
                    .spawn((
                        Mesh3d(assets.truck_wheel_mesh.clone()),
                        MeshMaterial3d(assets.mat_dark.clone()),
                        Transform {
                            translation: pos,
                            rotation: xforms.wheel_rotations[i],
                            scale: Vec3::ONE,
                        },
                    ))
                    .id();
                wheels[i] = Some(w);
                children.push(w);
            }
            for child in children {
                commands.entity(root).add_child(child);
            }

            SpawnedVehicleRig {
                root,
                vehicle_type: vtype,
                is_stock_md3: false,
                glb_lods: None,
                turret: None,
                turret_pivot_bevy: Vec3::ZERO,
                barrel: None,
                top_mg: None,
                top_mg_gun: None,
                wheels,
                wheel_pivots: wheel_offsets,
                hull_mesh_entities,
                track_surfaces: Vec::new(),
                last_hull_yaw: net.hull_angles.y,
                destroyed: net.destroyed,
                team_num: net.team_num,
            }
        }
    }
}

/// Bevy plugin wiring Native drivable vehicle rendering into `EtRenderPlugin`.
#[derive(Debug, Default, Clone, Copy)]
pub struct VehicleRenderPlugin;

impl Plugin for VehicleRenderPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<VehicleVisualAssets>()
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
            vehicle_type: VehicleType::Tank,
            is_stock_md3: false,
            glb_lods: None,
            turret: None,
            turret_pivot_bevy: Vec3::ZERO,
            barrel: None,
            top_mg: None,
            top_mg_gun: None,
            wheels: [None; 4],
            wheel_pivots: [Vec3::ZERO; 4],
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
            vehicle_type: VehicleType::Tank,
            is_axis: true,
            destroyed: false,
        };
        let glb_key = (VehicleType::Tank, VehicleGlbLod::Lod0);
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
        let md3_rig =
            spawn_stock_md3_vehicle_rig(&mut commands, &stock, &net, VehicleType::Tank, &xforms);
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
}
