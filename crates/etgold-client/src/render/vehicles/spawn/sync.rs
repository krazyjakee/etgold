use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::bg_public::ET_PLAYER;
use etgold_cgame::vehicles::{
    SuspensionOffset, decode_vehicle_def_id, fallback_vehicle_type_for_spec,
    net_state_to_vehicle_move_with_spec, suspension_tuning_for_spec,
};
use etgold_cgame::{CGameModule, CGameRenderEvent};
use etgold_net::{ET_VEHICLE, VehicleNetState, decode_entity_vehicle_seat};
use etgold_physics::{
    DynamicVehicleSpec, SeatRole, VehicleDefId, VehicleMoveState, VehicleType, shortest_deg_delta,
    vehicle_seat_world_transform_with_spec,
};

use super::super::articulation::{
    TrackMotion, VehicleGlbLod, apply_model_material, apply_move_state, chassis_in_body_space,
    compute_track_motion, et_model_angles_to_bevy_quat, hull_transform, reanchor,
    resolve_vehicle_render_paths, select_vehicle_glb_lod, set_transform_if_changed,
    vehicle_lod1_distance_for_tier, vehicle_part_transforms_for_spec,
};
use super::super::assets::{
    ClientVehicleDefs, GlbModelKey, GlbRigLods, SpawnedWheelNode, StockMd3VehicleModel,
    StockModelKey, VehicleGlbModel, VehicleVisualAssets,
};
use super::super::wreck::{apply_wreck_hull_slump, attach_vehicle_wreck_dressing};
use super::rig::{
    spawn_custom_vehicle_rig, spawn_glb_lod_branch, spawn_glb_vehicle_rig,
    spawn_stock_md3_vehicle_rig, spawn_vehicle_rig,
};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::LiveEntity;
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::MapVfsResource;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::et_to_bevy_pos;
use crate::render::material::{ModelMaterialCache, Q3EnhancedMaterial};
use crate::render::models::Q3ModelAssetParams;
use crate::render::multiview::MultiviewCamera;
use crate::render::sky::SkyPortalCamera;
use crate::vfx::particles::{VfxEffectPresets, VfxQuality};
use crate::vfx::soft_particles::SoftParticleDepth;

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

/// Reusable per-frame scratch maps/sets for [`sync_vehicle_entities_system`].
#[derive(Default)]
pub struct VehicleSyncScratch {
    anchors: HashMap<i32, CrewAnchor>,
    seen: HashSet<i32>,
    stale: Vec<i32>,
    pub(in crate::render::vehicles) riders: HashMap<i32, (i32, bool)>,
    /// Cached `entity_num -> Bevy Entity` lookup for seated vehicle riders so steady-state
    /// re-anchoring visits only seated riders instead of scanning every [`LiveEntity`].
    pub(in crate::render::vehicles) rider_entities: HashMap<i32, Option<Entity>>,
    /// Reusable list of rider entity numbers missing from [`Self::rider_entities`] this frame.
    unresolved_riders: Vec<i32>,
    /// Seat index of each rider in [`Self::riders`] this frame.
    rider_seats: HashMap<i32, u8>,
}

/// Hull poses used to move seated crew onto the drawn hull.
#[derive(Debug, Clone)]
struct CrewAnchor {
    /// Hull the cgame placed remote crew on (the interpolated vehicle).
    interpolated: Transform,
    /// Hull the local player's seat was computed on (the predicted / ridden state).
    local: Option<Transform>,
    /// Hull actually drawn this frame.
    drawn: Transform,
    /// Vehicle state of the hull drawn this frame (sprung body): seated crew are placed on its
    /// seats directly.
    drawn_state: VehicleMoveState,
    /// Vehicle definition (seat layout).
    def_id: VehicleDefId,
    /// World yaw (ET degrees) of the drawn hull, used to extract pitch/roll tilt for seated crew.
    drawn_yaw_deg: f32,
    /// Hull-space (Bevy) shift carrying turret-attached crew onto a drawn turret whose pivot
    /// (stock `.md3` `tag_turret`) differs horizontally from the spec's `turret_pivot_local`:
    /// the seat pose rotates about the spec pivot, the drawn turret about its tag, which differ
    /// by exactly this constant in hull space at every turret yaw.
    turret_seat_shift: Vec3,
    /// Bit `i` set when seat `i` is `attached_to_turret`.
    turret_seat_mask: u64,
}

/// Horizontal hull-space (Bevy) offset from the spec turret pivot to the drawn one.
fn turret_seat_shift(drawn_pivot_bevy: Vec3, spec_pivot_et: glam::Vec3) -> Vec3 {
    let delta = drawn_pivot_bevy - et_to_bevy_pos(spec_pivot_et);
    let shift = Vec3::new(delta.x, 0.0, delta.z);
    if shift.is_finite() { shift } else { Vec3::ZERO }
}

/// Bevy translation of seat `seat_index`'s anchor (a seated player's origin) on the hull in
/// `state`, or `None` for an unknown seat or a non-finite pose.
pub(in crate::render::vehicles) fn seat_translation_on_hull(
    state: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
    seat_index: u8,
) -> Option<Vec3> {
    let pose = vehicle_seat_world_transform_with_spec(state, spec, seat_index)?;
    let translation = et_to_bevy_pos(pose.origin);
    translation.is_finite().then_some(translation)
}

/// Pitch/roll tilt component of a vehicle hull rotation (`R_hull * R_yaw^-1`) so a seated
/// character whose `rig.pivot` applies horizontal yaw inherits the hull's slope and suspension
/// pitch/roll without double-applying yaw.
fn hull_tilt_quat(hull_rot: Quat, yaw_deg: f32) -> Quat {
    let yaw_only = et_model_angles_to_bevy_quat(glam::Vec3::new(0.0, yaw_deg, 0.0));
    (hull_rot * yaw_only.inverse()).normalize()
}

/// Keeps `scratch.rider_entities` synchronized with currently seated `scratch.riders` in O(riders)
/// on steady frames via `Added<LiveEntity>` + direct entity validation, falling back to a single
/// `live_entities` scan only when a rider newly enters a vehicle or its cached `Entity` despawns.
/// Returns `true` when the fallback scan ran.
pub(in crate::render::vehicles) fn resolve_rider_entities(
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
    (vfs_res, client_defs): (Option<Res<MapVfsResource>>, Option<Res<ClientVehicleDefs>>),
    (loaded_map, vfx_presets, vfx_quality, soft_depth): (
        Option<Res<LoadedMapAssets>>,
        Option<Res<VfxEffectPresets>>,
        Option<Res<VfxQuality>>,
        Option<Res<SoftParticleDepth>>,
    ),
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
    // `CG_AttachBitsToTank` hides the MG nest and gun from the first-person tank gunner (the
    // first-person mounted MG replaces them): the same for a Native mounted MG seat.
    let camera_third_person = live_frame
        .as_deref()
        .and_then(|f| {
            f.output.render.iter().rev().find_map(|ev| match ev {
                CGameRenderEvent::CameraUpdate { third_person, .. } => Some(*third_person),
                _ => None,
            })
        })
        .unwrap_or(true);
    let first_person_gunner_vehicle = seated
        .filter(|s| s.role == SeatRole::Gunner && !camera_third_person)
        .map(|s| s.vehicle_entity_num);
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
        let (def, spec) = match (registry.get(def_id), registry.get_spec(def_id)) {
            (Some(def), Some(spec)) => (def, spec),
            _ => {
                let fallback_id = VehicleDefId::TRANSPORT_TRUCK;
                let (Some(def), Some(spec)) =
                    (registry.get(fallback_id), registry.get_spec(fallback_id))
                else {
                    continue;
                };
                if !assets.spawned.contains_key(&net.entity_num) {
                    tracing::warn!(
                        entity = net.entity_num,
                        def_id = def_id.0,
                        "vehicle def_id missing from client registry; rendering transport truck fallback"
                    );
                }
                (def, spec)
            }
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
        let drawn_state = suspension.apply_for_spec(&chassis, spec);
        apply_move_state(&mut net, &drawn_state);
        let chassis_hull = hull_transform(chassis.origin, chassis.hull_angles);
        scratch.seen.insert(net.entity_num);
        assets.ensure_initialized(
            &mut model_assets.meshes,
            &mut model_assets.materials,
            &mut model_assets.q3_materials,
            &model_assets.settings,
        );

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
        let mut xforms = vehicle_part_transforms_for_spec(&net, spec);
        if net.destroyed {
            xforms.hull = apply_wreck_hull_slump(xforms.hull, net.entity_num, spec);
        }
        let turret_shift = stock_model
            .as_deref()
            .filter(|m| !m.turret_parts.is_empty())
            .map_or(Vec3::ZERO, |m| {
                turret_seat_shift(m.turret_pivot_bevy, spec.turret_pivot_local)
            });
        let turret_seat_mask = spec
            .seats
            .iter()
            .enumerate()
            .take(64)
            .filter(|(_, seat)| seat.attached_to_turret)
            .fold(0u64, |mask, (idx, _)| mask | (1u64 << idx));
        scratch.anchors.insert(
            net.entity_num,
            CrewAnchor {
                interpolated: interpolated_hull,
                local: local.map(|l| hull_transform(l.state.origin, l.state.hull_angles)),
                drawn: xforms.hull,
                drawn_state,
                def_id,
                drawn_yaw_deg: net.hull_angles.y,
                turret_seat_shift: turret_shift,
                turret_seat_mask,
            },
        );
        // Wheels hang from the unsprung chassis: their pose in the (sprung) hull's space.
        let (wheel_rot, wheel_shift) = chassis_in_body_space(&xforms.hull, &chassis_hull);
        let current_lod = assets
            .spawned
            .get(&net.entity_num)
            .and_then(|rig| rig.glb_lods.as_ref().map(|lods| lods.active))
            .unwrap_or(VehicleGlbLod::Lod0);
        let distance_qu = cam_pos.map_or(0.0, |cam| cam.distance(xforms.hull.translation));
        let mut desired_lod = select_vehicle_glb_lod(
            distance_qu,
            lod1_switch_dist,
            current_lod,
            render_paths.glb_lod1.is_some(),
        );
        if stock_model.is_none() {
            // Load only the requested level. A missing or malformed distant model must
            // still fall back to the full-detail asset on this very frame.
            let mut load = |lod, path: Option<&str>| {
                let Some(path) = path else {
                    return false;
                };
                let key = GlbModelKey {
                    def_id,
                    lod,
                    destroyed: net.destroyed,
                };
                assets
                    .glb
                    .entry(key)
                    .or_insert_with(|| {
                        let v = vfs_res.as_deref()?;
                        let mut ctx = model_assets.ctx(Some(v), None);
                        VehicleGlbModel::load_for_def(
                            &v.vfs,
                            path,
                            def,
                            spec,
                            lod,
                            net.destroyed,
                            &mut ctx,
                        )
                        .map(Arc::new)
                    })
                    .is_some()
            };
            if desired_lod == VehicleGlbLod::Lod1 && !load(desired_lod, render_paths.glb_lod1) {
                desired_lod = VehicleGlbLod::Lod0;
            }
            if desired_lod == VehicleGlbLod::Lod0 {
                load(desired_lod, render_paths.glb_lod0);
            }
        }

        // Respawn when the definition changes, when intact <-> destroyed transitions (so every
        // vehicle rebuilds with scorched wreck geometry, blown-off turret, collapsed wheels, fire,
        // and smoke, or returns cleanly intact on respawn), or when team camo swaps `.md3` assets.
        let needs_respawn = assets.spawned.get(&net.entity_num).is_some_and(|rig| {
            let dmg_changed = rig.destroyed != net.destroyed;
            let team_changed = rig.team_num != net.team_num;
            rig.def_id != def_id
                || dmg_changed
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
                        net.entity_num,
                        net.destroyed,
                        spec.turret_slew_deg_per_sec > 0.0,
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
            // Destroyed wrecks keep their blown-off turret, slumped barrel, and broken-axle wheel
            // poses frozen rather than snapping back to live articulation transforms.
            if !net.destroyed {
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
                        let mg_base_yaw = if rig.top_mg_on_hull {
                            net.hull_angles.y
                        } else {
                            net.turret_yaw
                        };
                        let rel_mg_yaw = shortest_deg_delta(mg_base_yaw, net.top_mg_yaw);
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
                if let Some(top_mg) = top_mg
                    && let Ok(mut vis) = visibilities.get_mut(top_mg)
                {
                    vis.set_if_neq(if first_person_gunner_vehicle == Some(net.entity_num) {
                        Visibility::Hidden
                    } else {
                        Visibility::Inherited
                    });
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
                    if let Ok(mut mh) = q3_mats.get_mut(part) {
                        mh.0 = body_mat.clone();
                    }
                }
                if let Some(glb_lods) = &rig.glb_lods {
                    for branch in glb_lods.branches.iter().flatten() {
                        for &part in &branch.hull_mesh_entities {
                            if let Ok(mut mh) = q3_mats.get_mut(part) {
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
            if net.destroyed {
                attach_vehicle_wreck_dressing(
                    &mut commands,
                    rig.root,
                    net.entity_num,
                    spec,
                    &assets.wreck_kit,
                    vfx_presets.as_deref(),
                    vfx_quality.as_deref().copied().unwrap_or_default(),
                    soft_depth.as_deref(),
                );
            }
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
    scratch.rider_seats.clear();
    for ent in interpolated {
        if ent.e_type == ET_PLAYER
            && let Some(seat) = decode_entity_vehicle_seat(&ent.state)
        {
            scratch
                .riders
                .insert(ent.number, (seat.vehicle_entity_num, false));
            scratch.rider_seats.insert(ent.number, seat.seat_index);
        }
    }
    if let Some(local) = seated {
        let local_client = session.cgame.prediction.predicted_player_state().client_num;
        scratch
            .riders
            .insert(local_client, (local.vehicle_entity_num, true));
        scratch.rider_seats.insert(local_client, local.seat_index);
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
        let seat = scratch.rider_seats.get(&rider_num).copied();
        // The seat on the hull drawn this frame, independent of the rider's own networked or
        // predicted origin (sampled at a different time than the hull, it rocked the rider back
        // and forth against the hull, #181).
        let seat_translation = seat.and_then(|seat| {
            seat_translation_on_hull(&anchor.drawn_state, registry.get_spec(anchor.def_id)?, seat)
        });
        if let Ok(tf) = transforms.get_mut(entity) {
            let mut next = *tf;
            if let Some(translation) = seat_translation {
                next.translation = translation;
            } else {
                let from = if is_local {
                    anchor.local.unwrap_or(anchor.interpolated)
                } else {
                    anchor.interpolated
                };
                if from != anchor.drawn {
                    reanchor(&mut next, &from, &anchor.drawn);
                }
            }
            let on_turret =
                seat.is_some_and(|seat| seat < 64 && anchor.turret_seat_mask & (1u64 << seat) != 0);
            if on_turret && anchor.turret_seat_shift != Vec3::ZERO {
                next.translation += anchor.drawn.rotation * anchor.turret_seat_shift;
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
