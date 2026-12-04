use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::CGameModule;
use etgold_cgame::bg_public::ET_PLAYER;
use etgold_cgame::vehicles::{SuspensionOffset, suspension_tuning};
use etgold_net::{ET_VEHICLE, VehicleNetState, decode_entity_vehicle_seat};
use etgold_physics::{VehicleType, shortest_deg_delta};

use super::super::articulation::{
    TrackMotion, VehicleGlbLod, apply_model_material, apply_move_state, chassis_in_body_space,
    compute_track_motion, hull_transform, reanchor, select_vehicle_glb_lod,
    set_transform_if_changed, vehicle_lod1_distance_for_tier, vehicle_part_transforms,
};
use super::super::assets::{
    GlbRigLods, StockMd3VehicleModel, StockModelKey, VehicleGlbModel, VehicleVisualAssets,
};
use super::rig::{
    spawn_glb_lod_branch, spawn_glb_vehicle_rig, spawn_stock_md3_vehicle_rig, spawn_vehicle_rig,
};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::LiveEntity;
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::MapVfsResource;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::material::{ModelMaterialCache, Q3EnhancedMaterial};
use crate::render::models::Q3ModelAssetParams;
use crate::render::multiview::MultiviewCamera;
use crate::render::sky::SkyPortalCamera;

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
    vfs_res: Option<Res<MapVfsResource>>,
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
