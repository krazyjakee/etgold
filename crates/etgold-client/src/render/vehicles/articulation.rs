use bevy::prelude::*;
use etgold_net::VehicleNetState;
use etgold_physics::{
    DynamicVehicleSpec, SeatRole, TANK_SPEC, TRANSPORT_TRUCK_SPEC, VehicleDefinition,
    VehicleMoveState, VehicleType, angle_vectors, shortest_deg_delta,
};

use crate::hardware_profile::HardwareTier;
use crate::render::coords::et_to_bevy_pos;
use crate::render::material::Q3EnhancedMaterial;
use crate::render::models::ModelMaterial;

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
    let mg_on_turret = spec.turret_slew_deg_per_sec > 0.0
        && spec
            .seats
            .iter()
            .find(|s| s.role == SeatRole::Gunner)
            .is_none_or(|s| s.attached_to_turret);
    vehicle_part_transforms_inner(
        net,
        spec.turret_pivot_local,
        spec.top_mg_pivot_offset,
        mg_on_turret,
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

/// Track / cogwheel scroll direction for original Churchill `.md3` tread animation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum TrackMotion {
    #[default]
    Idle,
    Forward,
    Backward,
}

/// One animated tread or cogwheel mesh entity on a Churchill hull with its 3 shader states.
#[derive(Debug, Clone)]
pub(super) struct AnimatedTrackSurface {
    pub(super) entity: Entity,
    pub(super) left_side: bool,
    pub(super) idle: ModelMaterial,
    pub(super) forward: ModelMaterial,
    pub(super) backward: ModelMaterial,
    pub(super) current: TrackMotion,
}

/// Geometric detail level for fallback `.glb` vehicle hulls.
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

/// Resolved model asset selection for one `(VehicleDefinition, team_num, destroyed)` state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedVehicleRenderPaths {
    /// Built-in stock Churchill / Opel Blitz multi-`.md3` pipeline when rendering `tank`,
    /// `transport_truck`, or a definition declaring `[render] stock_rig`.
    pub legacy_stock_type: Option<VehicleType>,
    /// Team / wreck `.md3` hull override for the [`Self::legacy_stock_type`] rig (the
    /// definition's `stock_hull_*` / `damaged_model` / `stock_damaged_axis`; e.g. the flatbed
    /// Opel Blitz of the Allied truck, #172).
    pub stock_rig_hull: Option<String>,
    /// Team `.md3` turret override for the [`Self::legacy_stock_type`] rig.
    pub stock_rig_turret: Option<String>,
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
    let r = &def.render;
    let legacy_stock_type = match def.name.as_str() {
        "tank" => Some(VehicleType::Tank),
        "transport_truck" => Some(VehicleType::TransportTruck),
        _ => r.stock_rig_type(),
    };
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
        let team_path = |axis: &Option<String>, allies: &Option<String>| {
            let path = if is_axis {
                axis.as_ref().or(allies.as_ref())
            } else {
                allies.as_ref()
            };
            path.filter(|p| is_md3_path(p)).cloned()
        };
        let stock_rig_hull = if destroyed {
            team_path(&r.stock_damaged_axis, &r.damaged_model)
        } else {
            team_path(&r.stock_hull_axis, &r.stock_hull_allies)
        };
        return ResolvedVehicleRenderPaths {
            legacy_stock_type,
            stock_rig_hull,
            stock_rig_turret: team_path(&r.stock_turret_axis, &r.stock_turret_allies),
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
                    stock_rig_hull: None,
                    stock_rig_turret: None,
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
                    stock_rig_hull: None,
                    stock_rig_turret: None,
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
        stock_rig_hull: None,
        stock_rig_turret: None,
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
/// calibrated per [`HardwareTier`].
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

/// Bevy Y-up hull root transform for a Z-up `origin` / `hull_angles`.
pub(super) fn hull_transform(origin: glam::Vec3, hull_angles: glam::Vec3) -> Transform {
    Transform {
        translation: et_to_bevy_pos(origin),
        rotation: et_model_angles_to_bevy_quat(hull_angles),
        scale: Vec3::ONE,
    }
}

/// Rotation and offset of the unsprung `chassis` frame expressed in the sprung `body` frame:
/// a chassis-local point `p` sits at `offset + rotation * p` in body space.
pub(super) fn chassis_in_body_space(body: &Transform, chassis: &Transform) -> (Quat, Vec3) {
    let body_inv = body.rotation.inverse();
    (
        (body_inv * chassis.rotation).normalize(),
        body_inv * (chassis.translation - body.translation),
    )
}

/// Squared position / scale tolerance (Quake units²) and quaternion component-delta² tolerance
/// (~0.001°) for [`set_transform_if_changed`], keeping parked vehicles from triggering Bevy
/// change detection and subtree transform propagation from sub-ulp smoother/suspension decay or
/// `±q` sign flips.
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
/// `Changed<Transform>` marks and hierarchy propagation on parked vehicles.
#[inline]
pub(super) fn set_transform_if_changed(mut tf: Mut<'_, Transform>, next: Transform) -> bool {
    if transform_approx_eq(&tf, &next) {
        return false;
    }
    tf.set_if_neq(next);
    true
}

/// Carry `tf` rigidly from hull pose `from` to hull pose `to` (scale untouched).
pub(super) fn reanchor(tf: &mut Transform, from: &Transform, to: &Transform) {
    let rot = (to.rotation * from.rotation.inverse()).normalize();
    let translation = to.translation + rot * (tf.translation - from.translation);
    let rotation = (rot * tf.rotation).normalize();
    if translation.is_finite() && rotation.is_finite() {
        tf.translation = translation;
        tf.rotation = rotation;
    }
}

/// Overwrite `net`'s pose and articulation with a predicted / interpolated vehicle state.
pub(super) fn apply_move_state(net: &mut VehicleNetState, state: &VehicleMoveState) {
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
pub(super) fn compute_track_motion(
    forward_speed: f32,
    yaw_delta_deg: f32,
) -> (TrackMotion, TrackMotion) {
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
pub(super) fn apply_model_material(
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
