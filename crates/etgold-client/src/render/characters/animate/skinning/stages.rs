use bevy::light::NotShadowCaster;
use bevy::mesh::MeshTag;
use bevy::prelude::*;
use etgold_cgame::bg_public::{EF_CROUCHING, EF_MOUNTEDTANK, EF_PRONE, EF_ZOOMING};
use etgold_models::animscript::{ANIMFL_FIRINGANIM, BodyPart, MOUNTED_MG42, cond, movetype};
use etgold_models::character::angle_subtract;
use etgold_models::mdm::select_discrete_lod_tier;
use etgold_models::{
    AnimConditions, CharacterAnimation, LerpFrame, LerpPart, LoadedCharacter, PlayerAngleInput,
    Swing, skin_surface_into,
};
use etgold_physics::ClipMap;

use super::super::attachments::{
    PLAYER_IMPOSTOR_FEET_Y, PlayerImpostorQuad, player_impostor_transform,
};
use super::super::pose_eval::PoseEvalJob;
use super::CharacterSkinScratch;
use crate::bridge::net_loop::LiveFrame;
use crate::render::PresentationClock;
use crate::render::characters::budget::{
    MainCameraView, SkinCadenceRecord, staggered_cadence_bucket,
};
use crate::render::characters::gpu_skin::{MdmBonePaletteAtlas, MdmSkinnedMaterial};
use crate::render::characters::seated_pose::{SEATED_LEGS_SWIVEL_DEG, seated_legs_anim};
use crate::render::characters::{
    AttachKind, CharacterAnimState, CharacterRig, EF_DEAD, EF_FIRING, RigSurfaceMode, rig_mesh,
    travel_lean,
};
use crate::render::models::{
    tag_pose_to_bevy, update_bevy_mesh_skinned_lod_indices,
    update_bevy_mesh_skinned_prefix_in_place,
};
use crate::render::ragdoll::{RagdollPose, hand_back};
use crate::vfx::clamp_visual_dt;

/// Resolve `(now_ms, now_sub_ms, frametime_ms)` from the live cgame clock or wall-clock
/// preview timer.
pub(super) fn resolve_anim_clock(
    frame: Option<&LiveFrame>,
    clock: Option<&PresentationClock>,
    time: &Time,
    scratch: &mut CharacterSkinScratch,
) -> (i32, f32, f32) {
    match frame.filter(|f| f.active) {
        Some(f) => {
            let now = f.cg_time_ms;
            let sub = if f.cg_time_sub_ms.is_finite() {
                f.cg_time_sub_ms.clamp(0.0, 0.9999)
            } else {
                0.0
            };
            let dt = scratch.last_cg_time.map_or(0.0, |(last_ms, last_sub)| {
                ((i64::from(now) - i64::from(last_ms)) as f32 + (sub - last_sub)).max(0.0)
            });
            scratch.last_cg_time = Some((now, sub));
            (now, sub, dt)
        }
        None => {
            scratch.last_cg_time = None;
            let dt_sec = clamp_visual_dt(PresentationClock::resolve_delta_secs(clock, time));
            let elapsed_ms = PresentationClock::resolve_elapsed_secs_f64(clock, time) * 1000.0;
            let whole = elapsed_ms.floor() as i32;
            let sub = (elapsed_ms - elapsed_ms.floor()).clamp(0.0, 0.9999) as f32;
            (whole, sub, dt_sec * 1000.0)
        }
    }
}

/// Allocate a GPU bone-palette slot on frame 0 and bind pending GPU skinning materials before
/// any visibility or cadence early-outs.
pub(super) fn bind_gpu_skinning_slot(
    entity: Entity,
    rig: &mut CharacterRig,
    bone_atlas: &mut Option<ResMut<MdmBonePaletteAtlas>>,
    mdm_materials: &mut Option<ResMut<Assets<MdmSkinnedMaterial>>>,
    commands: &mut Commands,
) {
    if !rig.uses_gpu_skinning() {
        return;
    }
    let (Some(atlas), Some(mdm_mats)) = (bone_atlas.as_deref_mut(), mdm_materials.as_deref_mut())
    else {
        return;
    };
    let slot = match rig.gpu_slot {
        Some(slot) => Some(slot),
        None => {
            let allocated = atlas.alloc_slot(entity);
            rig.gpu_slot = allocated;
            allocated
        }
    };
    let Some(slot) = slot else {
        return;
    };
    let tag = MeshTag::new(slot);
    for surface in &mut rig.surfaces {
        if let RigSurfaceMode::Gpu {
            pending_material, ..
        } = &mut surface.mode
            && let Some(pending) = pending_material.take()
        {
            let handle = atlas.get_or_insert_material(
                &pending.shader_key,
                &pending.base_material,
                pending.classic,
                pending.texture_epoch,
                mdm_mats,
            );
            commands
                .entity(surface.entity)
                .insert((MeshMaterial3d(handle), tag.clone()));
        }
    }
}

/// Show/update the distant `Low`-tier player impostor billboard and hide `rig.pivot`.
#[allow(clippy::too_many_arguments)]
pub(super) fn sync_player_impostor(
    entity: Entity,
    state: &CharacterAnimState,
    rig: &CharacterRig,
    camera: Option<&MainCameraView>,
    root_transform: Option<&GlobalTransform>,
    dead: bool,
    scratch: &mut CharacterSkinScratch,
    meshes: &mut Assets<Mesh>,
    materials: &mut Option<ResMut<Assets<StandardMaterial>>>,
    transforms: &mut Query<&mut Transform, Without<CharacterRig>>,
    visibilities: &mut Query<&mut Visibility, Without<CharacterRig>>,
    commands: &mut Commands,
) {
    if let Ok(mut pivot_vis) = visibilities.get_mut(rig.pivot) {
        pivot_vis.set_if_neq(Visibility::Hidden);
    }
    let impostor_tf = match (camera, root_transform) {
        (Some(cam), Some(root)) => {
            player_impostor_transform(root.translation(), root.rotation(), cam.position, dead)
        }
        _ => Transform::from_translation(Vec3::new(0.0, PLAYER_IMPOSTOR_FEET_Y, 0.0)),
    };
    if let Some(mats) = materials.as_deref_mut() {
        if let Some(&(imp_ent, cached_team)) = scratch.impostor_entities.get(&entity) {
            if let Ok(mut imp_vis) = visibilities.get_mut(imp_ent) {
                imp_vis.set_if_neq(Visibility::Inherited);
            }
            if let Ok(mut imp_tf) = transforms.get_mut(imp_ent) {
                imp_tf.set_if_neq(impostor_tf);
            }
            if cached_team != state.team {
                let (_, team_mat) = scratch.impostor_mesh_and_material(state.team, meshes, mats);
                commands.entity(imp_ent).insert(MeshMaterial3d(team_mat));
                scratch
                    .impostor_entities
                    .insert(entity, (imp_ent, state.team));
            }
        } else {
            let (quad_mesh, team_mat) =
                scratch.impostor_mesh_and_material(state.team, meshes, mats);
            let imp_ent = commands
                .spawn((
                    Name::new("PlayerImpostorQuad"),
                    PlayerImpostorQuad,
                    Mesh3d(quad_mesh),
                    MeshMaterial3d(team_mat),
                    impostor_tf,
                    Visibility::Inherited,
                    NotShadowCaster,
                    ChildOf(entity),
                ))
                .id();
            scratch
                .impostor_entities
                .insert(entity, (imp_ent, state.team));
        }
    }
    scratch.impostor_active.insert(entity);
}

/// Hide an active impostor quad and restore `rig.pivot` visibility when a rig moves back inside
/// the skeletal LOD range.
pub(super) fn restore_rig_from_impostor(
    entity: Entity,
    rig: &CharacterRig,
    scratch: &mut CharacterSkinScratch,
    visibilities: &mut Query<&mut Visibility, Without<CharacterRig>>,
) {
    if let Ok(mut pivot_vis) = visibilities.get_mut(rig.pivot) {
        pivot_vis.set_if_neq(Visibility::Inherited);
    }
    if let Some(&(imp_ent, _)) = scratch.impostor_entities.get(&entity)
        && let Ok(mut imp_vis) = visibilities.get_mut(imp_ent)
    {
        imp_vis.set_if_neq(Visibility::Hidden);
    }
    scratch.impostor_active.remove(&entity);
}

/// Advance player legs/torso/head angles, lean, animation script overrides, and `LerpFrame`
/// interpolation for one rig; returns `(legs_angles, torso_offset, head_angles, torso_angles)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn advance_rig_angles_and_anims(
    state: &mut CharacterAnimState,
    ch: &LoadedCharacter,
    idle: bool,
    legs_def: Option<&CharacterAnimation>,
    swing_speed: f32,
    frametime_ms: f32,
    now_ms: i32,
    now_sub_ms: f32,
    ragdoll_hand_back: bool,
) -> (glam::Vec3, glam::Vec3, glam::Vec3, glam::Vec3) {
    let anims = &ch.animations;
    let dead = state.e_flags & EF_DEAD != 0;

    let mut view_angles = state.view_angles;
    if state.corpse {
        // `ET_CORPSE`: `headAngles[PITCH] = headAngles[ROLL] = 0`.
        view_angles.x = 0.0;
        view_angles.z = 0.0;
    }
    let input = PlayerAngleInput {
        view_angles,
        move_yaw: state.move_yaw,
        idle,
        strafing: legs_def.is_some_and(|a| a.name.contains("strafe")),
        firing: state.e_flags & EF_FIRING != 0,
        // Dead bodies and tank gunners do not twitch (`EF_DEAD | EF_MOUNTEDTANK`).
        locked: state.e_flags & (EF_DEAD | EF_MOUNTEDTANK) != 0,
        prone: state.e_flags & EF_PRONE != 0,
        swing_speed,
        frametime_ms,
    };
    let (mut legs_angles, mut torso_angles, mut head_angles) = state.angles.update(&input);
    // Seated vehicle drivers face forward in the cab while their head glances toward their
    // view direction within natural neck limits (never twisting backwards in the seat when
    // orbiting a chase camera).
    if !dead
        && !state.corpse
        && let Some(seat_yaw) = state.vehicle_body_yaw
    {
        legs_angles = glam::Vec3::new(0.0, seat_yaw, 0.0);
        let rel_yaw = angle_subtract(view_angles.y, seat_yaw).clamp(-55.0, 55.0);
        torso_angles = glam::Vec3::new(0.0, seat_yaw + rel_yaw * 0.15, 0.0);
        head_angles = glam::Vec3::new(view_angles.x.clamp(-25.0, 25.0), seat_yaw + rel_yaw, 0.0);
    } else if state.sits_in_vehicle()
        && let Some(hull_yaw) = state.vehicle_hull_yaw
    {
        // Armed riders turn the torso to aim but stay in their seat: the legs swivel only a
        // little off hull-forward instead of swinging out through the vehicle's sides.
        let rel_yaw = angle_subtract(torso_angles.y, hull_yaw)
            .clamp(-SEATED_LEGS_SWIVEL_DEG, SEATED_LEGS_SWIVEL_DEG);
        legs_angles = glam::Vec3::new(0.0, hull_yaw + rel_yaw, 0.0);
    }
    let smoothed_vel = state.update_smoothed_velocity(frametime_ms);
    // Lean towards the direction of travel (standing/crouching locomotion only), then
    // `CG_PredictLean` rolls torso and head.
    if !dead
        && !state.corpse
        && !state.vehicle_seated
        && state.e_flags & (EF_PRONE | EF_MOUNTEDTANK) == 0
    {
        let (travel_pitch, travel_roll) = travel_lean(smoothed_vel, legs_angles.y);
        legs_angles.x += travel_pitch;
        legs_angles.z += travel_roll;
    }
    let lean = state.update_lean(frametime_ms);
    torso_angles.z += lean * 1.25;
    head_angles.z += lean;
    state.legs_yaw = legs_angles.y;
    state.torso_yaw = torso_angles.y;
    state.torso_pitch = torso_angles.x;

    // Native vehicle crew ride with the torso in the crouched idle of their weapon (the legs sit,
    // see `seated_pose`); a live player whose server sends no animation at all (`legsAnim ==
    // torsoAnim == 0`, e.g. a game host without animation scripts) stands idle / runs instead of
    // lying in frame 0.
    let mut legs_anim = state.legs_anim;
    let mut torso_override = None;
    let no_server_anim = state.legs_anim == 0 && state.torso_anim == 0;
    if !dead && !state.corpse && state.vehicle_seated && state.vehicle_mounted_mg {
        // Mounted-MG crew (tank cupola MG) stand at the gun like a W:ET `EF_MOUNTEDTANK`
        // gunner: `mounted mg42` -> `both stand_mg42` (`firing_mg42` while firing). No weapon
        // condition, so the `weapons ...` items ahead of it in the script never match.
        let firing = state.e_flags & EF_FIRING != 0;
        let mut conds = AnimConditions::default();
        conds.set(cond::MOUNTED, MOUNTED_MG42);
        if firing {
            conds.set(cond::FIRING, 1);
        }
        let scripted = ch
            .script
            .as_ref()
            .and_then(|script| script.script_animation(&conds, 0, movetype::IDLE, state.client_num))
            .and_then(|command| command.parts[0])
            .map(|part| part.anim_index);
        let fallback = || {
            if firing {
                anims.index_of("firing_mg42")
            } else {
                None
            }
            .or_else(|| anims.index_of("stand_mg42"))
        };
        if let Some(idx) = scripted.or_else(fallback) {
            legs_anim = idx as i32;
            torso_override = Some(idx as i32);
        }
    } else if !dead
        && !state.corpse
        && (state.vehicle_seated || no_server_anim)
        && let Some(script) = &ch.script
    {
        let mut conds = AnimConditions::default();
        // Non-firing seated crew (e.g. truck driver) use a two-handed crouched idle (`WP_MP40`)
        // with their personal weapon hidden so both hands reach naturally forward toward the
        // steering wheel rather than holding a pistol at the hip or poking a rifle through glass.
        let anim_weapon = if state.vehicle_seated && state.vehicle_hide_weapon {
            3 // WP_MP40 -> two-handed crouched idle (`alert_crchidle_2h`)
        } else {
            state.weapon
        };
        conds.set(cond::WEAPON, anim_weapon);
        let crouch = state.vehicle_seated || state.e_flags & EF_CROUCHING != 0;
        let mt = if crouch {
            conds.set(cond::CROUCHING, 1);
            movetype::IDLECR
        } else if state.velocity.truncate().length() > 60.0 {
            movetype::RUN
        } else {
            movetype::IDLE
        };
        let command = script
            .script_animation(&conds, 0, mt, state.client_num)
            .or_else(|| script.script_animation(&conds, 0, movetype::IDLE, state.client_num))
            .or_else(|| {
                if anim_weapon >= 56 || anim_weapon == 0 {
                    conds.set(cond::WEAPON, 3);
                    script
                        .script_animation(&conds, 0, mt, state.client_num)
                        .or_else(|| {
                            script.script_animation(&conds, 0, movetype::IDLE, state.client_num)
                        })
                } else {
                    None
                }
            });
        // `BG_PlayAnim` per part: `both x` (stored as a single part) drives legs *and* torso, and
        // `torso x legs y` lists the torso first. Mapping by slot instead left a `both` command's
        // torso on networked anim 0 (`default_animation` / `death_machinegun_1`), whose held last
        // frame folds the upper body ~90° forward over standing legs.
        for part in command.iter().flat_map(|c| c.parts.iter().flatten()) {
            let idx = part.anim_index as i32;
            match part.body_part {
                BodyPart::Legs => legs_anim = idx,
                BodyPart::Torso => torso_override = Some(idx),
                BodyPart::Both => {
                    legs_anim = idx;
                    torso_override = Some(idx);
                }
            }
        }
        // `alert_crchidle_2h` twists the shoulders ~51° sideways into a rifle stance. For
        // non-firing seated crew (e.g. truck driver), play `satchel_remote_stand` on the torso:
        // square forward shoulders (+0.5°), centered head, and both hands symmetrically
        // forward on the steering wheel.
        if state.vehicle_seated
            && state.vehicle_hide_weapon
            && let Some(idx) = anims.index_of("satchel_remote_stand")
        {
            torso_override = Some(idx as i32);
        }
    }
    // Sitting riders play standing idle legs, which `seated_pose` bends into a seated posture
    // once the skeleton is evaluated.
    if let Some(idx) = seated_legs_anim(state, anims) {
        legs_anim = idx;
    }

    // Local turn shuffle (`CG_PlayerAnimation`: legs yawing -> TURNLEFT / TURNRIGHT).
    if !dead
        && !state.vehicle_seated
        && idle
        && state.angles.legs_yawing != Swing::None
        && let Some(script) = &ch.script
    {
        let mut conds = AnimConditions::default();
        let anim_weapon = if state.vehicle_seated && state.vehicle_hide_weapon {
            3
        } else {
            state.weapon
        };
        conds.set(cond::WEAPON, anim_weapon);
        if state.e_flags & EF_CROUCHING != 0 {
            conds.set(cond::CROUCHING, 1);
        }
        if state.e_flags & EF_ZOOMING != 0 {
            conds.set_bit(cond::GEN_BITFLAG, 0);
        }
        let mt = if state.angles.legs_yawing == Swing::Right {
            movetype::TURNRIGHT
        } else {
            movetype::TURNLEFT
        };
        let turn = script
            .get_animation(&conds, 0, mt, state.client_num)
            .or_else(|| {
                if anim_weapon >= 56 || anim_weapon == 0 {
                    conds.set(cond::WEAPON, 3);
                    script.get_animation(&conds, 0, mt, state.client_num)
                } else {
                    None
                }
            });
        if let Some(turn) = turn {
            legs_anim = turn as i32;
        }
    }

    // A ragdolling body holds its death fall at the lying-down frame until it has landed,
    // and restarts from a lying frame when the ragdoll hands back.
    let legs_anim = state.ragdoll.anim_input(anims, LerpPart::Legs, legs_anim);
    let torso_anim = state.ragdoll.anim_input(
        anims,
        LerpPart::Torso,
        torso_override.unwrap_or(state.torso_anim),
    );
    if ragdoll_hand_back {
        hand_back(&mut state.legs, anims, legs_anim, LerpPart::Legs, now_ms);
        hand_back(&mut state.torso, anims, torso_anim, LerpPart::Torso, now_ms);
    }

    let speed = glam::Vec2::new(smoothed_vel.x, smoothed_vel.y).length();
    // When legs and torso play the same non-locomotion clip (`move_speed == 0`), legs sync to
    // torso — advance torso first so legs lock onto the new keyframe on the same frame
    // instead of stalling for a frame against stale torso state.
    let legs_syncs_to_torso = (legs_anim & !etgold_models::ANIM_TOGGLEBIT)
        == (torso_anim & !etgold_models::ANIM_TOGGLEBIT)
        && anims
            .get(legs_anim)
            .is_some_and(|a| a.move_speed == 0 && (a.flags & ANIMFL_FIRINGANIM) == 0);
    let (legs, torso) = (&mut state.legs, &mut state.torso);
    let run_torso = |torso: &mut LerpFrame, legs: &LerpFrame| {
        torso.run_sub_ms(
            anims,
            torso_anim,
            now_ms,
            now_sub_ms,
            LerpPart::Torso,
            Some(speed),
            Some(legs),
        );
    };
    if legs_syncs_to_torso {
        run_torso(torso, legs);
    }
    legs.run_sub_ms(
        anims,
        legs_anim,
        now_ms,
        now_sub_ms,
        LerpPart::Legs,
        Some(speed),
        Some(&*torso),
    );
    if !legs_syncs_to_torso {
        run_torso(torso, legs);
    }

    let torso_offset = glam::Vec3::new(
        angle_subtract(torso_angles.x, legs_angles.x),
        angle_subtract(torso_angles.y, legs_angles.y),
        angle_subtract(torso_angles.z, legs_angles.z),
    );
    (legs_angles, torso_offset, head_angles, torso_angles)
}

/// Apply an evaluated pose job: optional ragdoll pose override, GPU bone palette or CPU surface
/// skinning, LOD mesh swap, body/weapon tag attachments, and cadence tracking.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_pose_job_to_rig(
    mut job: PoseEvalJob,
    state: &mut CharacterAnimState,
    rig: &mut CharacterRig,
    now_ms: i32,
    now_ms_f64: f64,
    frametime_ms: f32,
    clock: Option<&PresentationClock>,
    clip: Option<&ClipMap>,
    scratch: &mut CharacterSkinScratch,
    bone_atlas: &mut Option<ResMut<MdmBonePaletteAtlas>>,
    meshes: &mut Assets<Mesh>,
    transforms: &mut Query<&mut Transform, Without<CharacterRig>>,
    mesh_handles: &mut Query<&mut Mesh3d, Without<CharacterRig>>,
) {
    let ch = &*rig.character;
    let body_mesh = rig_mesh(ch, rig.undressed);

    let ragdoll_live = job.ragdoll_owns
        && match (ch.reference_skeleton(), job.body_origin) {
            (Some(skeleton), Some(origin)) => state.ragdoll.apply(
                &RagdollPose {
                    bones: &skeleton.bones,
                    origin,
                    axis: rig.last_legs_axis,
                    frametime_ms,
                    seed: clock
                        .and_then(|c| c.derive_seed_u32("ragdoll", state.client_num as u64))
                        .unwrap_or_else(|| {
                            (state.client_num as u32).wrapping_mul(31) ^ now_ms as u32
                        }),
                    clip,
                    quality: job.ragdoll_quality,
                },
                &mut job.bone_matrices,
            ),
            _ => {
                state.ragdoll.cancel();
                false
            }
        };

    if let Some(slot) = rig.gpu_slot
        && let Some(atlas) = bone_atlas.as_deref_mut()
    {
        atlas.write_rig_pose(slot, &job.bone_matrices);
    }

    scratch.pose.bone_matrices = job.bone_matrices;
    for rig_surface in &mut rig.surfaces {
        let Some(surface) = body_mesh.surfaces.get(rig_surface.index) else {
            continue;
        };
        match &mut rig_surface.mode {
            RigSurfaceMode::Gpu {
                lod_vert_counts,
                lod_meshes,
                lod_tier,
                ..
            } => {
                let target_verts = surface.lod_vertex_count(job.lod_fraction);
                let new_tier = select_discrete_lod_tier(lod_vert_counts, target_verts);
                if new_tier != *lod_tier
                    && let Some(new_mesh) = lod_meshes.get(new_tier)
                    && let Ok(mut mesh3d) = mesh_handles.get_mut(rig_surface.entity)
                {
                    mesh3d.0 = new_mesh.clone();
                    *lod_tier = new_tier;
                }
            }
            RigSurfaceMode::Cpu { mesh, lod_verts } => {
                let pre_skinned = (!ragdoll_live)
                    .then(|| {
                        job.cpu_surfaces
                            .iter()
                            .find(|s| s.surface_index == rig_surface.index)
                    })
                    .flatten();
                let (target_verts, pos_slice, nrm_slice) = if let Some(out) = pre_skinned {
                    (
                        out.lod_verts,
                        out.positions.as_slice(),
                        out.normals.as_slice(),
                    )
                } else {
                    let target = surface.lod_vertex_count(job.lod_fraction);
                    if skin_surface_into(
                        surface,
                        &scratch.pose,
                        Some(target),
                        &mut scratch.positions,
                        &mut scratch.normals,
                    )
                    .is_err()
                    {
                        continue;
                    }
                    (
                        target,
                        scratch.positions.as_slice(),
                        scratch.normals.as_slice(),
                    )
                };
                let Some(mut mesh_asset) = meshes.get_mut(mesh) else {
                    continue;
                };
                if target_verts != *lod_verts {
                    update_bevy_mesh_skinned_lod_indices(
                        &mut mesh_asset,
                        surface,
                        target_verts,
                        &mut scratch.lod_indices,
                    );
                    *lod_verts = target_verts;
                }
                update_bevy_mesh_skinned_prefix_in_place(&mut mesh_asset, pos_slice, nrm_slice);
            }
        }
    }

    rig.last_head_tag_base = rig
        .head_tag_idx
        .and_then(|idx| body_mesh.evaluate_tag_pose_by_index(idx, &scratch.pose));
    for (slot, tag_idx) in rig.last_gib_tags.iter_mut().zip(rig.gib_tag_indices) {
        *slot = tag_idx.and_then(|idx| body_mesh.evaluate_tag_pose_by_index(idx, &scratch.pose));
    }

    // Update body-mounted attachments and held weapon sockets from the fresh pose.
    for attachment in &rig.attachments {
        if let AttachKind::Body(tag_idx) = attachment.kind
            && let Some(tag) = body_mesh.evaluate_tag_pose_by_index(tag_idx, &scratch.pose)
            && let Ok(mut transform) = transforms.get_mut(attachment.entity)
        {
            transform.set_if_neq(tag_pose_to_bevy(&tag));
        }
    }
    for (slot, tag_idx) in [
        (rig.weapon_slot, rig.weapon_tag_idx),
        (rig.weapon_slot2, rig.weapon_tag2_idx),
    ] {
        if let Some(tag_idx) = tag_idx
            && let Some(tag) = body_mesh.evaluate_tag_pose_by_index(tag_idx, &scratch.pose)
            && let Ok(mut transform) = transforms.get_mut(slot)
        {
            transform.set_if_neq(tag_pose_to_bevy(&tag));
        }
    }
    // While ragdolling, forget the key so the next frame re-skins (and so does the first
    // frame after the ragdoll lets go).
    rig.last_pose = (!ragdoll_live).then_some(job.pose_key);
    rig.last_skin_cadence = (!ragdoll_live).then(|| {
        let last_bucket = staggered_cadence_bucket(now_ms_f64, job.cadence_tier, job.stagger_slot);
        SkinCadenceRecord {
            last_time_ms: now_ms_f64,
            last_bucket,
            tier: job.cadence_tier,
            dead: job.dead,
        }
    });

    super::super::attachments::update_head_attachments(
        rig,
        job.head_angles,
        job.torso_angles,
        job.cadence_tier,
        true,
        transforms,
    );
}
