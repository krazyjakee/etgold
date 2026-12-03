//! Per-frame character animation: lerp frames, `CG_PlayerAngles`, lean, ragdoll hand-off,
//! CPU skinning and tag placement of attachments and weapon sockets.

use bevy::camera::primitives::Frustum;
use bevy::mesh::Indices;
use bevy::prelude::*;
use etgold_models::animscript::{ANIMFL_FIRINGANIM, cond, movetype};
use etgold_models::character::angle_subtract;
use etgold_models::{
    AnimConditions, LerpFrame, LerpPart, PlayerAngleInput, SkeletonPose, Swing, TagPose,
    angles_to_axis, lod_indices_into, skin_surface_into,
};

use crate::bridge::net_loop::LiveFrame;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::gamemodels::ModelLodSettings;
use crate::render::models::{
    et_axis_to_bevy_rotation, flip_q3_triangle_winding, tag_pose_to_bevy,
    update_bevy_mesh_skinned_prefix_in_place,
};
use crate::render::multiview::MultiviewCamera;
use crate::render::ragdoll::{RAGDOLL_CVAR, RagdollFrame, RagdollPose, hand_back};
use crate::render::sky::SkyPortalCamera;
use crate::ui::CvarStore;
use etgold_cgame::bg_public::{EF_CROUCHING, EF_MOUNTEDTANK, EF_PRONE, EF_ZOOMING};

use super::budget::*;
use super::{
    AttachKind, CharacterAnimState, CharacterPreview, CharacterRig, DEFAULT_SWING_SPEED, EF_DEAD,
    EF_FIRING, EF_HEADSHOT, rig_mesh, travel_lean,
};

/// Reusable scratch buffers for zero-allocation skeletal pose evaluation and CPU skinning.
pub struct CharacterSkinScratch {
    pose: SkeletonPose,
    positions: Vec<glam::Vec3>,
    normals: Vec<glam::Vec3>,
    /// `(cg.time, sub_ms)` of the previous live frame (`cg.frametime` source with sub-ms
    /// precision).
    last_cg_time: Option<(i32, f32)>,
    /// Reusable near-field smooth-animation candidate buffer.
    smooth_candidates: Vec<(Entity, f32)>,
    /// Winning closest visible near-field rig entities (at most [`MAX_SMOOTH_ANIM_CHARACTERS`]).
    smooth_selected: Vec<Entity>,
}

impl Default for CharacterSkinScratch {
    fn default() -> Self {
        Self {
            pose: SkeletonPose {
                bone_matrices: Vec::new(),
            },
            positions: Vec::new(),
            normals: Vec::new(),
            last_cg_time: None,
            smooth_candidates: Vec::new(),
            smooth_selected: Vec::new(),
        }
    }
}

/// Advance animations, skin meshes and place attachments for every visible [`CharacterRig`].
///
/// Pose evaluation, CPU skinning and the mesh re-upload only run when the rig's
/// [`CharacterPoseKey`] changes; the key's `backlerp` resolution and the skinned continuous-LOD
/// vertex prefix come from the main camera (shadow-cascade-only rigs update at reduced rate).
/// By default, up to [`MAX_SMOOTH_ANIM_CHARACTERS`] closest visible near-field characters within
/// [`SMOOTH_ANIM_MAX_DIST`] use continuous sub-frame `backlerp` interpolation
/// ([`SMOOTH_BACKLERP_STEPS`]), while distant visible rigs use smooth high-cadence buckets and
/// off-screen shadow casters stay on the reduced shadow cadence. Enabling Visual Lab
/// `r_expSmoothAnimations` lifts the distance and count cap for all visible main-view rigs.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn animate_characters_system(
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    frame: Option<Res<LiveFrame>>,
    cvars: Option<Res<CvarStore>>,
    (lod_settings, hw_profile): (
        Option<Res<ModelLodSettings>>,
        Option<Res<crate::hardware_profile::HardwareProfileState>>,
    ),
    cached_vl: Option<Res<crate::render::visual_lab::CachedEffectiveVisualLab>>,
    session: Option<Res<crate::bridge::ClientGameSession>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut rigs: Query<(
        Entity,
        &mut CharacterAnimState,
        &mut CharacterRig,
        Option<&InheritedVisibility>,
        Option<&GlobalTransform>,
        Option<&Transform>,
        Has<CharacterPreview>,
    )>,
    cameras: Query<
        (&GlobalTransform, &Projection, &Frustum),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    view_vis: Query<&ViewVisibility>,
    mut transforms: Query<&mut Transform, Without<CharacterRig>>,
    mut visibilities: Query<&mut Visibility, Without<CharacterRig>>,
    mut scratch: Local<CharacterSkinScratch>,
) {
    let scratch = &mut *scratch;
    // `cg.time` / `cg.frametime` with sub-millisecond fractional carry: live and demo bodies
    // follow the cgame clock (pause and `timescale` included); only cgame-less previews run on
    // the wall clock.
    let (now_ms, now_sub_ms, frametime_ms) = match frame.as_deref().filter(|f| f.active) {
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
            let dt_sec = crate::vfx::clamp_visual_dt(
                crate::render::PresentationClock::resolve_delta_secs(clock.as_deref(), &time),
            );
            let elapsed_ms =
                crate::render::PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time)
                    * 1000.0;
            let whole = elapsed_ms.floor() as i32;
            let sub = (elapsed_ms - elapsed_ms.floor()).clamp(0.0, 0.9999) as f32;
            (whole, sub, dt_sec * 1000.0)
        }
    };
    let swing_speed = cvars
        .as_deref()
        .and_then(|c| c.0.get_f32("cg_swingSpeed"))
        .unwrap_or(DEFAULT_SWING_SPEED);
    let lod_settings = lod_settings.as_deref().copied().unwrap_or_default();
    let anim_budget = hw_profile
        .as_deref()
        .map_or_else(CharacterAnimLodBudget::default, |hp| {
            CharacterAnimLodBudget::from_tier(hp.recommendation.tier)
        });
    let smooth_animations = cached_vl.as_deref().is_some_and(|c| c.0.smooth_animations);
    let camera = cameras.iter().next().map(MainCameraView::new);
    let ragdoll_enabled = cvars
        .as_deref()
        .and_then(|c| c.0.get_bool(RAGDOLL_CVAR))
        .unwrap_or(true);
    let clip = session.as_deref().and_then(|s| s.link.clipmap.as_deref());

    // Select up to `smooth_max_count` closest visible near-field rigs within `smooth_max_dist`
    // for continuous sub-frame skinning by default (scaled per hardware tier, #54). When Visual
    // Lab `r_expSmoothAnimations` is enabled, every visible main-view character upgrades to
    // continuous sub-frame skinning without a distance or count cap.
    let smooth_max_dist = SMOOTH_ANIM_MAX_DIST.min(anim_budget.throttle_distance);
    let smooth_max_count = anim_budget
        .max_smooth_characters
        .min(MAX_SMOOTH_ANIM_CHARACTERS);
    scratch.smooth_selected.clear();
    if !smooth_animations && let Some(cam) = &camera {
        scratch.smooth_candidates.clear();
        for (entity, state, rig, inh_vis, root_transform, _, preview) in rigs.iter() {
            if preview || inh_vis.is_some_and(|v| !v.get()) {
                continue;
            }
            if rig.unseen(&view_vis) {
                continue;
            }
            let (Some(root), Some((local_origin, radius))) =
                (root_transform, rig.character.frame_bounds(&state.legs))
            else {
                continue;
            };
            let center = root.translation() + et_to_bevy_pos(local_origin);
            let dist_sq = (center - cam.position).length_squared();
            if dist_sq <= smooth_max_dist * smooth_max_dist && cam.in_frustum(center, radius) {
                scratch.smooth_candidates.push((entity, dist_sq));
            }
        }
        select_smooth_near_field(
            &mut scratch.smooth_candidates,
            smooth_max_dist,
            smooth_max_count,
            &mut scratch.smooth_selected,
        );
    }

    for (entity, mut state, mut rig, inh_vis, root_transform, root_local, preview) in &mut rigs {
        if inh_vis.is_some_and(|v| !v.get()) {
            continue;
        }
        // Skip characters no view (main camera or shadow cascade) sees after their initial pose
        // has been evaluated at least once.
        if !preview && rig.unseen(&view_vis) {
            continue;
        }

        let state = &mut *state;
        let rig = &mut *rig;
        let ch = &*rig.character;
        let anims = &ch.animations;

        // `CG_Player`: `ACC_HAT` / `ACC_RANK` are not drawn after a head shot.
        let headshot = state.e_flags & EF_HEADSHOT != 0;
        if rig.last_headshot != Some(headshot) {
            for attachment in rig.attachments.iter().filter(|a| a.headshot_hides) {
                if let Ok(mut vis) = visibilities.get_mut(attachment.entity) {
                    vis.set_if_neq(if headshot {
                        Visibility::Hidden
                    } else {
                        Visibility::Inherited
                    });
                }
            }
            rig.last_headshot = Some(headshot);
        }

        let legs_def = anims.get(state.legs_anim);
        let idle_bits = (1 << movetype::IDLE) | (1 << movetype::IDLECR);
        let idle = legs_def.is_none_or(|a| a.movetype & idle_bits != 0);
        let dead = state.e_flags & EF_DEAD != 0;

        // Distance-based animation LOD cutoff (plan §6.2, #54): beyond `freeze_distance`, freeze
        // skeletal evaluation once the silhouette has been posed while keeping the player entity
        // fully visible at its exact networked position (never culled for fairness).
        let anim_lod = if preview || smooth_animations {
            CharacterAnimLod::Full
        } else if let (Some(cam), Some(root)) = (&camera, root_transform) {
            anim_budget.classify_distance((root.translation() - cam.position).length())
        } else {
            CharacterAnimLod::Full
        };
        if anim_lod == CharacterAnimLod::Frozen && !state.ragdoll.owns_pose() {
            let body_mesh = rig_mesh(ch, rig.undressed);
            let frozen_view = match (&camera, root_transform, ch.frame_bounds(&state.legs)) {
                (Some(cam), Some(root), Some((local_origin, radius))) => cam.rig_view(
                    root.translation() + et_to_bevy_pos(local_origin),
                    radius,
                    body_mesh,
                    &lod_settings,
                ),
                _ => RigView::FULL,
            };
            let frozen_key =
                frozen_silhouette_pose_key(frozen_view, dead, anim_budget.impostor_silhouette);
            if rig.last_pose == Some(frozen_key) {
                continue;
            }
        }
        // The live-entity root carries exactly the entity origin (ET Z-up once converted back).
        let body_origin = root_local.map(|t| bevy_to_et_pos(t.translation));
        let ragdoll_plan = state.ragdoll.begin_frame(&RagdollFrame {
            enabled: ragdoll_enabled && !preview && !state.corpse && body_origin.is_some(),
            dead,
            on_ground: state.on_ground,
            velocity: state.velocity,
            origin: body_origin.unwrap_or(glam::Vec3::ZERO),
            now_ms,
            frametime_ms,
        });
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
        let smoothed_vel = state.update_smoothed_velocity(frametime_ms);
        // Lean towards the direction of travel (standing/crouching locomotion only), then
        // `CG_PredictLean` rolls torso and head.
        if !dead && !state.corpse && state.e_flags & (EF_PRONE | EF_MOUNTEDTANK) == 0 {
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

        // Native vehicle crew (#58) ride in the crouched idle of their weapon; a live player
        // whose server sends no animation at all (`legsAnim == torsoAnim == 0`, e.g. a game
        // host without animation scripts) stands idle / runs instead of lying in frame 0.
        let mut legs_anim = state.legs_anim;
        let mut torso_override = None;
        let no_server_anim = state.legs_anim == 0 && state.torso_anim == 0;
        if !dead
            && !state.corpse
            && (state.vehicle_seated || no_server_anim)
            && let Some(script) = &ch.script
        {
            let mut conds = AnimConditions::default();
            conds.set(cond::WEAPON, state.weapon);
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
                .or_else(|| script.script_animation(&conds, 0, movetype::IDLE, state.client_num));
            if let Some(command) = command {
                if let Some(legs) = command.parts[0] {
                    legs_anim = legs.anim_index as i32;
                }
                torso_override = command.parts[1].map(|torso| torso.anim_index as i32);
            }
        }

        // Local turn shuffle (`CG_PlayerAnimation`: legs yawing -> TURNLEFT / TURNRIGHT).
        if !dead
            && !state.vehicle_seated
            && idle
            && state.angles.legs_yawing != Swing::None
            && let Some(script) = &ch.script
        {
            let mut conds = AnimConditions::default();
            conds.set(cond::WEAPON, state.weapon);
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
            if let Some(turn) = script.get_animation(&conds, 0, mt, state.client_num) {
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
        if ragdoll_plan.hand_back {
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
            let part = LerpPart::Torso;
            torso.run_sub_ms(
                anims,
                torso_anim,
                now_ms,
                now_sub_ms,
                part,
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
        let body_mesh = rig_mesh(ch, rig.undressed);
        // `R_MDM`: LOD and culling from `refent->origin + frame->localOrigin`, `frame->radius`.
        let view = match (&camera, root_transform, ch.frame_bounds(&state.legs)) {
            _ if preview => RigView::FULL,
            (Some(camera), Some(root), Some((local_origin, radius))) => camera.rig_view(
                root.translation() + et_to_bevy_pos(local_origin),
                radius,
                body_mesh,
                &lod_settings,
            ),
            _ => RigView::FULL,
        };
        let smooth_rig = preview
            || (view.in_main_view
                && (smooth_animations || scratch.smooth_selected.contains(&entity)));
        let pose_key = character_pose_key_for_lod(
            &state.legs,
            &state.torso,
            torso_offset,
            view,
            smooth_rig,
            anim_lod,
            dead,
            anim_budget.impostor_silhouette,
        );

        // `AnglesToAxis(legsAngles, legs)`: the whole body hangs under the legs axis.
        let legs_angles_q = [
            quantize_angle_fine(legs_angles.x),
            quantize_angle_fine(legs_angles.y),
            quantize_angle_fine(legs_angles.z),
        ];
        if rig.last_legs_angles_q != Some(legs_angles_q)
            && let Ok(mut pivot) = transforms.get_mut(rig.pivot)
        {
            let legs_axis = angles_to_axis(legs_angles);
            pivot.rotation = et_axis_to_bevy_rotation(legs_axis);
            rig.last_legs_axis = legs_axis;
            rig.last_legs_angles_q = Some(legs_angles_q);
        }

        // A ragdoll moves the bones every frame, outside the pose key.
        let ragdoll_owns = state.ragdoll.owns_pose();
        let pose_changed = ragdoll_owns || rig.last_pose != Some(pose_key);
        if pose_changed {
            if ch
                .evaluate_pose_into(
                    &state.legs,
                    &state.torso,
                    torso_offset,
                    &mut scratch.pose.bone_matrices,
                )
                .is_err()
            {
                continue;
            }
            let ragdoll_live = ragdoll_owns
                && match (ch.reference_skeleton(), body_origin) {
                    (Some(skeleton), Some(origin)) => state.ragdoll.apply(
                        &RagdollPose {
                            bones: &skeleton.bones,
                            origin,
                            axis: rig.last_legs_axis,
                            frametime_ms,
                            seed: clock
                                .as_deref()
                                .and_then(|c| c.derive_seed_u32("ragdoll", state.client_num as u64))
                                .unwrap_or_else(|| {
                                    (state.client_num as u32).wrapping_mul(31) ^ now_ms as u32
                                }),
                            clip,
                        },
                        &mut scratch.pose.bone_matrices,
                    ),
                    _ => {
                        state.ragdoll.cancel();
                        false
                    }
                };
            let lod_fraction = f32::from(pose_key.lod_q) / LOD_FRACTION_STEPS;
            for rig_surface in &mut rig.surfaces {
                let Some(surface) = body_mesh.surfaces.get(rig_surface.index) else {
                    continue;
                };
                // `R_MDM` collapse pass: compute target vertex budget and skin into scratch
                // BEFORE `meshes.get_mut` so a failed skin pass never marks the GPU mesh dirty
                // and triggers a needless vertex/index buffer re-upload.
                let lod_verts = surface.lod_vertex_count(lod_fraction);
                if skin_surface_into(
                    surface,
                    &scratch.pose,
                    Some(lod_verts),
                    &mut scratch.positions,
                    &mut scratch.normals,
                )
                .is_err()
                {
                    continue;
                }
                let Some(mut mesh) = meshes.get_mut(&rig_surface.mesh) else {
                    continue;
                };
                // Rebuild the index buffer only when the continuous-LOD vertex budget moves.
                if lod_verts != rig_surface.lod_verts
                    && let Some(Indices::U32(indices)) = mesh.indices_mut()
                {
                    lod_indices_into(surface, lod_verts, indices);
                    flip_q3_triangle_winding(indices);
                    rig_surface.lod_verts = lod_verts;
                }
                update_bevy_mesh_skinned_prefix_in_place(
                    &mut mesh,
                    &scratch.positions,
                    &scratch.normals,
                );
            }
            rig.last_head_tag_base = rig
                .head_tag_idx
                .and_then(|idx| body_mesh.evaluate_tag_pose_by_index(idx, &scratch.pose));
            for (slot, tag_idx) in rig.last_gib_tags.iter_mut().zip(rig.gib_tag_indices) {
                *slot = tag_idx
                    .and_then(|idx| body_mesh.evaluate_tag_pose_by_index(idx, &scratch.pose));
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
            rig.last_pose = (!ragdoll_live).then_some(pose_key);
        }

        // Head: `CG_PositionRotatedEntityOnTag(head, body, "tag_head")` with head angles
        // relative to the torso.
        let head_rel = glam::Vec3::new(
            angle_subtract(head_angles.x, torso_angles.x),
            angle_subtract(head_angles.y, torso_angles.y),
            angle_subtract(head_angles.z, torso_angles.z),
        );
        let head_rel_q = [
            quantize_angle_fine(head_rel.x),
            quantize_angle_fine(head_rel.y),
            quantize_angle_fine(head_rel.z),
        ];
        if pose_changed || rig.last_head_rel_q != Some(head_rel_q) {
            rig.last_head_rel = head_rel;
            rig.last_head_rel_q = Some(head_rel_q);
            let head_tag = rig.last_head_tag_base.map(|tag| {
                tag.compose(&TagPose {
                    origin: glam::Vec3::ZERO,
                    axis: angles_to_axis(head_rel),
                })
            });
            for attachment in &rig.attachments {
                let tag = match attachment.kind {
                    AttachKind::Head => head_tag,
                    AttachKind::HeadAccessory => head_tag
                        .zip(rig.head_mouth)
                        .map(|(head, mouth)| head.compose(&mouth)),
                    AttachKind::Body(_) => continue,
                };
                if let (Some(tag), Ok(mut transform)) = (tag, transforms.get_mut(attachment.entity))
                {
                    transform.set_if_neq(tag_pose_to_bevy(&tag));
                }
            }
        }
    }
}
