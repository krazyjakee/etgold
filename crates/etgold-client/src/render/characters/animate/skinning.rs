mod stages;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::camera::primitives::Frustum;
use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_models::animscript::ANIMFL_REVERSED;
use etgold_models::{CharacterAnimations, LerpFrame, SkeletonPose, angles_to_axis};

use super::attachments::{
    PLAYER_IMPOSTOR_HEIGHT, PLAYER_IMPOSTOR_WIDTH, player_impostor_color,
    resolve_native_tier_settings, should_disable_rig_shadows, should_use_player_impostor,
    update_head_attachments,
};
use super::pose_eval::{PoseEvalJob, PoseJobBuffers, evaluate_pose_jobs};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::hardware_profile::HardwareProfileState;
use crate::render::PresentationClock;
use crate::render::characters::budget::{
    CharacterAnimLod, CharacterAnimLodBudget, LOD_FRACTION_STEPS, MAX_SMOOTH_ANIM_CHARACTERS,
    MainCameraView, RigView, SMOOTH_ANIM_MAX_DIST, cadence_allows_reskin,
    character_pose_key_for_lod, frozen_silhouette_pose_key, quantize_transform_angle,
    select_nearest_entities,
};
use crate::render::characters::gpu_skin::{MdmBonePaletteAtlas, MdmSkinnedMaterial};
use crate::render::characters::locomotion::PlayerClips;
use crate::render::characters::seated_pose::seated_legs_anim;
use crate::render::characters::{
    CharacterAnimState, CharacterPreview, CharacterRig, DEFAULT_SWING_SPEED, EF_DEAD, EF_HEADSHOT,
    RigSurfaceMode, rig_mesh,
};
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::egw_world::build_impostor_quad_mesh;
use crate::render::gamemodels::ModelLodSettings;
use crate::render::models::et_axis_to_bevy_rotation;
use crate::render::multiview::MultiviewCamera;
use crate::render::presets::RenderSettings;
use crate::render::ragdoll::{
    RAGDOLL_CVAR, RagdollFrame, RagdollQuality, max_active_ragdolls_for_tier,
    ragdoll_max_distance_for_tier, ragdoll_quality_for_distance,
};
use crate::render::sky::SkyPortalCamera;
use crate::render::visual_lab::CachedEffectiveVisualLab;
use crate::ui::CvarStore;

/// Reusable scratch buffers for zero-allocation skeletal pose evaluation, CPU skinning, and
/// `Low`-tier distant player impostor billboard management.
pub struct CharacterSkinScratch {
    pub(super) pose: SkeletonPose,
    pub(super) positions: Vec<glam::Vec3>,
    pub(super) normals: Vec<glam::Vec3>,
    pub(super) lod_indices: Vec<u32>,
    pose_jobs: Vec<PoseEvalJob>,
    /// Recycled heap buffers for [`PoseEvalJob`] across frames (capped at 64 entries).
    pose_job_pool: Vec<PoseJobBuffers>,
    /// `(cg.time, sub_ms)` of the previous live frame (`cg.frametime` source with sub-ms
    /// precision).
    pub(super) last_cg_time: Option<(i32, f32)>,
    /// Reusable near-field smooth-animation candidate buffer.
    smooth_candidates: Vec<(Entity, f32)>,
    /// Winning closest visible near-field rig entities (at most [`MAX_SMOOTH_ANIM_CHARACTERS`]).
    smooth_selected: Vec<Entity>,
    /// Reusable visible ragdoll candidate buffer `(entity, distance_sq)`.
    ragdoll_candidates: Vec<(Entity, f32)>,
    /// Winning nearest visible ragdoll entities within the active tier cap.
    ragdoll_selected: Vec<Entity>,
    /// Shared upright billboard quad mesh for distant `Low`-tier player impostors.
    impostor_quad_mesh: Option<Handle<Mesh>>,
    /// Shared Axis silhouette material for distant player impostors.
    impostor_mat_axis: Option<Handle<StandardMaterial>>,
    /// Shared Allies silhouette material for distant player impostors.
    impostor_mat_allies: Option<Handle<StandardMaterial>>,
    /// Shared neutral silhouette material for distant player impostors.
    impostor_mat_neutral: Option<Handle<StandardMaterial>>,
    /// Map from rig root entity -> `(impostor_child_entity, cached_team)`.
    pub(super) impostor_entities: HashMap<Entity, (Entity, i32)>,
    /// Rig root entities currently displaying their impostor quad with `rig.pivot` hidden.
    pub(super) impostor_active: HashSet<Entity>,
    /// Monotonic frame counter driving periodic dead GPU bone-palette slot reclamation.
    frame_counter: u64,
}

impl Default for CharacterSkinScratch {
    fn default() -> Self {
        Self {
            pose: SkeletonPose {
                bone_matrices: Vec::new(),
            },
            positions: Vec::new(),
            normals: Vec::new(),
            lod_indices: Vec::new(),
            pose_jobs: Vec::new(),
            pose_job_pool: Vec::new(),
            last_cg_time: None,
            smooth_candidates: Vec::new(),
            smooth_selected: Vec::new(),
            ragdoll_candidates: Vec::new(),
            ragdoll_selected: Vec::new(),
            impostor_quad_mesh: None,
            impostor_mat_axis: None,
            impostor_mat_allies: None,
            impostor_mat_neutral: None,
            impostor_entities: HashMap::new(),
            impostor_active: HashSet::new(),
            frame_counter: 0,
        }
    }
}

impl CharacterSkinScratch {
    fn recycle_pose_job(&mut self, job: PoseEvalJob) {
        if self.pose_job_pool.len() < 64 {
            self.pose_job_pool.push(job.into_buffers());
        }
    }

    pub(super) fn impostor_mesh_and_material(
        &mut self,
        team: i32,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
    ) -> (Handle<Mesh>, Handle<StandardMaterial>) {
        let mesh = self
            .impostor_quad_mesh
            .get_or_insert_with(|| {
                meshes.add(build_impostor_quad_mesh(
                    PLAYER_IMPOSTOR_WIDTH,
                    PLAYER_IMPOSTOR_HEIGHT,
                ))
            })
            .clone();
        let make_mat = |t: i32, mats: &mut Assets<StandardMaterial>| {
            mats.add(StandardMaterial {
                base_color: player_impostor_color(t),
                perceptual_roughness: 0.9,
                cull_mode: None,
                double_sided: true,
                ..default()
            })
        };
        let mat = match team {
            1 => self
                .impostor_mat_axis
                .get_or_insert_with(|| make_mat(1, materials))
                .clone(),
            2 => self
                .impostor_mat_allies
                .get_or_insert_with(|| make_mat(2, materials))
                .clone(),
            _ => self
                .impostor_mat_neutral
                .get_or_insert_with(|| make_mat(0, materials))
                .clone(),
        };
        (mesh, mat)
    }
}

/// Advance animations, skin meshes and place attachments for every visible [`CharacterRig`].
///
/// Pose evaluation, CPU skinning and the mesh re-upload only run when the rig's
/// [`crate::render::characters::budget::CharacterPoseKey`] changes **and** its phase-staggered
/// time-based cadence window has elapsed (~60 / 30 / 15 / 10 Hz by distance/visibility tier). By
/// default, up to [`MAX_SMOOTH_ANIM_CHARACTERS`] closest visible near-field characters within
/// [`SMOOTH_ANIM_MAX_DIST`] use continuous sub-frame `backlerp` interpolation, while non-smooth
/// rigs use time-gated staggered intervals and coarser torso/leg quantization. Enabling Visual Lab
/// `r_expSmoothAnimations` lifts the distance and count cap for all visible main-view rigs.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn animate_characters_system(
    (time, clock): (Res<Time>, Option<Res<PresentationClock>>),
    frame: Option<Res<LiveFrame>>,
    cvars: Option<Res<CvarStore>>,
    (lod_settings, hw_profile, render_settings): (
        Option<Res<ModelLodSettings>>,
        Option<Res<HardwareProfileState>>,
        Option<Res<RenderSettings>>,
    ),
    cached_vl: Option<Res<CachedEffectiveVisualLab>>,
    session: Option<Res<ClientGameSession>>,
    (mut commands, mut meshes, mut materials, images, mut mdm_materials, mut bone_atlas): (
        Commands,
        ResMut<Assets<Mesh>>,
        Option<ResMut<Assets<StandardMaterial>>>,
        Option<ResMut<Assets<Image>>>,
        Option<ResMut<Assets<MdmSkinnedMaterial>>>,
        Option<ResMut<MdmBonePaletteAtlas>>,
    ),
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
    mut mesh_handles: Query<&mut Mesh3d, Without<CharacterRig>>,
    mut scratch: Local<CharacterSkinScratch>,
) {
    let scratch = &mut *scratch;
    // `cg.time` / `cg.frametime` with sub-millisecond fractional carry: live and demo bodies
    // follow the cgame clock (pause and `timescale` included); only cgame-less previews run on
    // the wall clock.
    let (now_ms, now_sub_ms, frametime_ms) =
        stages::resolve_anim_clock(frame.as_deref(), clock.as_deref(), &time, scratch);
    let swing_speed = cvars
        .as_deref()
        .and_then(|c| c.0.get_f32("cg_swingSpeed"))
        .unwrap_or(DEFAULT_SWING_SPEED);
    let lod_settings = lod_settings.as_deref().copied().unwrap_or_default();
    let native_tier =
        resolve_native_tier_settings(hw_profile.as_deref(), render_settings.as_deref());
    let anim_budget = CharacterAnimLodBudget {
        throttle_distance: native_tier.char_anim_throttle_distance,
        freeze_distance: native_tier.char_anim_freeze_distance,
        max_smooth_characters: native_tier.max_smooth_anim_characters,
        impostor_silhouette: native_tier.player_impostors_enabled,
    };
    let smooth_animations = cached_vl.as_deref().is_some_and(|c| c.0.smooth_animations);
    let camera = cameras.iter().next().map(MainCameraView::new);
    let ragdoll_enabled = cvars
        .as_deref()
        .and_then(|c| c.0.get_bool(RAGDOLL_CVAR))
        .unwrap_or(true);
    let clip = session.as_deref().and_then(|s| s.link.clipmap.as_deref());

    // Select up to `smooth_max_count` closest visible near-field rigs within `smooth_max_dist`
    // for continuous sub-frame skinning by default (scaled per hardware tier). When Visual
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
            if scratch.impostor_active.contains(&entity) || rig.unseen(&view_vis) {
                continue;
            }
            let (Some(root), Some((local_origin, radius))) =
                (root_transform, rig.character.frame_bounds(&state.legs))
            else {
                continue;
            };
            let center = root.translation() + et_to_bevy_pos(local_origin);
            let world_dist = (center - cam.position).length();
            let eff_dist = cam.effective_distance(world_dist);
            let eff_dist_sq = eff_dist * eff_dist;
            if eff_dist_sq <= smooth_max_dist * smooth_max_dist && cam.in_frustum(center, radius) {
                scratch.smooth_candidates.push((entity, eff_dist_sq));
            }
        }
        select_nearest_entities(
            &mut scratch.smooth_candidates,
            smooth_max_dist,
            smooth_max_count,
            &mut scratch.smooth_selected,
        );
    }

    // Distance- and frustum-gated concurrent ragdoll cap scaled per hardware tier:
    // at most `ragdoll_max_count` nearest visible bodies may launch or stay active; distant or
    // excess deaths fall back cleanly to animated death without bypassing
    // `CharacterAnimLod::Frozen`.
    let ragdoll_max_count = max_active_ragdolls_for_tier(native_tier.tier);
    let ragdoll_max_dist =
        ragdoll_max_distance_for_tier(native_tier.tier).min(anim_budget.freeze_distance);
    scratch.ragdoll_selected.clear();
    if ragdoll_enabled && ragdoll_max_count > 0 && ragdoll_max_dist > 0.0 {
        scratch.ragdoll_candidates.clear();
        let ragdoll_max_dist_sq = ragdoll_max_dist * ragdoll_max_dist;
        for (entity, state, rig, inh_vis, root_transform, root_local, preview) in rigs.iter() {
            if preview
                || state.corpse
                || root_local.is_none()
                || inh_vis.is_some_and(|v| !v.get())
                || scratch.impostor_active.contains(&entity)
                || rig.unseen(&view_vis)
            {
                continue;
            }
            let dead = state.e_flags & EF_DEAD != 0;
            if !state
                .ragdoll
                .eligible_for_budget(dead, state.on_ground, state.velocity)
            {
                continue;
            }
            let dist_sq = if let Some(cam) = &camera {
                let Some(root) = root_transform else {
                    continue;
                };
                let (center, radius) = rig.character.frame_bounds(&state.legs).map_or(
                    (root.translation(), 48.0),
                    |(local_origin, radius)| {
                        (root.translation() + et_to_bevy_pos(local_origin), radius)
                    },
                );
                let d2 = (center - cam.position).length_squared();
                if d2 > ragdoll_max_dist_sq || !cam.in_frustum(center, radius) {
                    continue;
                }
                d2
            } else {
                0.0
            };
            scratch.ragdoll_candidates.push((entity, dist_sq));
        }
        select_nearest_entities(
            &mut scratch.ragdoll_candidates,
            ragdoll_max_dist,
            ragdoll_max_count,
            &mut scratch.ragdoll_selected,
        );
    }

    scratch.pose_jobs.clear();
    let now_ms_f64 = f64::from(now_ms) + f64::from(now_sub_ms);

    for (entity, mut state, mut rig, inh_vis, root_transform, root_local, preview) in &mut rigs {
        // Bind shared GPU skinning materials and allocate a bone-palette row slot on frame 0
        // before any visibility or cadence early-outs so the rig renders skinned immediately.
        stages::bind_gpu_skinning_slot(
            entity,
            &mut rig,
            &mut bone_atlas,
            &mut mdm_materials,
            &mut commands,
        );

        if inh_vis.is_some_and(|v| !v.get()) {
            continue;
        }
        let is_impostor_active = scratch.impostor_active.contains(&entity);
        let dead = state.e_flags & EF_DEAD != 0;

        // Distance-based animation LOD cutoff (compensated for optical zoom so scoped targets
        // animate cleanly): beyond `freeze_distance`, freeze idle/impostor skeletal evaluation —
        // and on `HardwareTier::Low` / `Software`, swap the heavy skeletal child hierarchy for a
        // lightweight team-colored upright billboard quad at the exact networked player origin
        // (never culled for fairness).
        let (cam_dist, eff_dist) = match (&camera, root_transform) {
            (Some(cam), Some(root)) => {
                let d = (root.translation() - cam.position).length();
                (Some(d), Some(cam.effective_distance(d)))
            }
            _ => (None, None),
        };
        let anim_lod = if preview || smooth_animations {
            CharacterAnimLod::Full
        } else if let Some(dist) = eff_dist {
            anim_budget.classify_distance(dist)
        } else {
            CharacterAnimLod::Full
        };
        let ragdoll_allowed = ragdoll_enabled
            && anim_lod != CharacterAnimLod::Frozen
            && scratch.ragdoll_selected.contains(&entity);
        if anim_lod == CharacterAnimLod::Frozen && state.ragdoll.owns_pose() {
            state.ragdoll.cancel();
        }
        // Skip characters no view (main camera or shadow cascade) sees after their initial pose
        // has been evaluated at least once (never skip active impostors whose `pivot` is hidden).
        if !is_impostor_active && !preview && rig.unseen(&view_vis) {
            tracing::trace!(
                target: "etgold::stride", client = state.client_num, now_ms,
                "No visible body surface"
            );
            if !ragdoll_allowed && state.ragdoll.owns_pose() {
                state.ragdoll.cancel();
            }
            continue;
        }

        // Resolve even an active billboard's clips so starting a run restores the skeletal
        // rig. Native hosts without animation data need smoothed velocity for clip selection.
        state.update_smoothed_velocity(frametime_ms);
        let ch = &*rig.character;
        let clips = PlayerClips::resolve(&state, &ch.animations, ch.script.as_ref());
        let pose_anim_lod = anim_lod.for_locomotion(dead, clips.idle);
        let use_impostor = should_use_player_impostor(
            pose_anim_lod,
            anim_budget.impostor_silhouette,
            preview,
            smooth_animations,
            state.ragdoll.owns_pose(),
        ) && materials.is_some();
        tracing::trace!(
            target: "etgold::stride", client = state.client_num, now_ms, native = state.native_player,
            ground = ?state.on_ground, seated = state.vehicle_seated, flags = state.e_flags,
            speed = state.smoothed_velocity.truncate().length(), server_legs = state.legs_anim,
            origin = ?root_local.map(|t| bevy_to_et_pos(t.translation)),
            legs = clips.legs, clip = ?ch.animations.get(clips.legs).map(|a| &a.name),
            distance = ?eff_dist, lod = ?pose_anim_lod, use_impostor, "Selected body animation"
        );
        if use_impostor {
            stages::sync_player_impostor(
                entity,
                &state,
                &rig,
                camera.as_ref(),
                root_transform,
                dead,
                scratch,
                &mut meshes,
                &mut materials,
                &mut transforms,
                &mut visibilities,
                &mut commands,
            );
            continue;
        }
        if is_impostor_active {
            stages::restore_rig_from_impostor(entity, &rig, scratch, &mut visibilities);
        }

        let state = &mut *state;
        let rig = &mut *rig;
        let ch = &*rig.character;
        let anims = &ch.animations;

        // Distant frozen character rigs skip CSM shadow cascade draws.
        let disable_shadows = should_disable_rig_shadows(anim_lod, preview);
        if rig.shadow_disabled != disable_shadows {
            for surface in &rig.surfaces {
                if disable_shadows {
                    commands.entity(surface.entity).insert(NotShadowCaster);
                } else {
                    commands.entity(surface.entity).remove::<NotShadowCaster>();
                }
            }
            rig.shadow_disabled = disable_shadows;
        }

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

        // A distant skeletal rig must finish falling before freezing its death pose.
        let pose_anim_lod = if pose_anim_lod == CharacterAnimLod::Frozen
            && dead
            && !(dead_part_settled(anims, &state.legs, clips.legs)
                && dead_part_settled(anims, &state.torso, clips.torso))
        {
            CharacterAnimLod::Throttled
        } else {
            pose_anim_lod
        };

        if pose_anim_lod == CharacterAnimLod::Frozen && !state.ragdoll.owns_pose() {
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
        let ragdoll_quality = if anim_lod == CharacterAnimLod::Throttled {
            RagdollQuality::Coarse
        } else {
            cam_dist.map_or(RagdollQuality::Full, ragdoll_quality_for_distance)
        };
        let ragdoll_plan = state.ragdoll.begin_frame(&RagdollFrame {
            enabled: ragdoll_allowed && !preview && !state.corpse && body_origin.is_some(),
            dead,
            on_ground: state.on_ground,
            velocity: state.velocity,
            origin: body_origin.unwrap_or(glam::Vec3::ZERO),
            now_ms,
            frametime_ms,
            quality: ragdoll_quality,
        });
        let (legs_angles, torso_offset, head_angles, torso_angles) =
            stages::advance_rig_angles_and_anims(
                state,
                ch,
                clips,
                swing_speed,
                frametime_ms,
                now_ms,
                now_sub_ms,
                ragdoll_plan.hand_back,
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
        let cadence_tier = view.cadence_tier(smooth_rig, pose_anim_lod);
        let pose_key = character_pose_key_for_lod(
            &state.legs,
            &state.torso,
            torso_offset,
            view,
            smooth_rig,
            pose_anim_lod,
            dead,
            anim_budget.impostor_silhouette,
        );

        // `AnglesToAxis(legsAngles, legs)`: the whole body hangs under the legs axis.
        let legs_angles_q = [
            quantize_transform_angle(legs_angles.x, cadence_tier),
            quantize_transform_angle(legs_angles.y, cadence_tier),
            quantize_transform_angle(legs_angles.z, cadence_tier),
        ];
        if rig.last_legs_angles_q != Some(legs_angles_q)
            && let Ok(mut pivot) = transforms.get_mut(rig.pivot)
        {
            let legs_axis = angles_to_axis(legs_angles);
            pivot.rotation = et_axis_to_bevy_rotation(legs_axis);
            rig.last_legs_axis = legs_axis;
            rig.last_legs_angles_q = Some(legs_angles_q);
        }

        // A ragdoll moves the bones outside the pose key, throttled to ~30 Hz when distant or
        // settling so it does not force full pose re-evaluations every high-FPS frame.
        let stagger_slot = if state.client_num >= 0 {
            state.client_num as u32
        } else {
            entity.index_u32()
        };
        let ragdoll_owns = state.ragdoll.owns_pose();
        let ragdoll_dirty = state.ragdoll.needs_reskin();
        let key_changed = !ragdoll_owns && rig.last_pose != Some(pose_key);
        let cadence_ready = rig.last_pose.is_none()
            || pose_anim_lod == CharacterAnimLod::Frozen
            || cadence_allows_reskin(
                rig.last_skin_cadence,
                now_ms_f64,
                cadence_tier,
                stagger_slot,
                dead,
            );
        let pose_changed = ragdoll_dirty || (key_changed && cadence_ready);
        if pose_changed {
            let lod_fraction = f32::from(pose_key.lod_q) / LOD_FRACTION_STEPS;
            let mut bufs = scratch.pose_job_pool.pop().unwrap_or_default();
            bufs.cpu_surface_indices.clear();
            bufs.bone_matrices.clear();
            if !ragdoll_owns {
                bufs.cpu_surface_indices
                    .extend(rig.surfaces.iter().filter_map(|s| match s.mode {
                        RigSurfaceMode::Cpu { .. } => Some(s.index),
                        RigSurfaceMode::Gpu { .. } => None,
                    }));
            }
            scratch.pose_jobs.push(PoseEvalJob {
                entity,
                character: Arc::clone(&rig.character),
                undressed: rig.undressed,
                legs: state.legs.clone(),
                torso: state.torso.clone(),
                torso_offset,
                seated: seated_legs_anim(state, anims).is_some(),
                lod_fraction,
                pose_key,
                cadence_tier,
                stagger_slot,
                dead,
                ragdoll_owns,
                ragdoll_quality,
                body_origin,
                head_angles,
                torso_angles,
                cpu_surface_indices: bufs.cpu_surface_indices,
                bone_matrices: bufs.bone_matrices,
                cpu_surfaces: bufs.cpu_surfaces,
                cpu_surface_pool: bufs.cpu_surface_pool,
                ok: false,
            });
        } else {
            update_head_attachments(
                rig,
                head_angles,
                torso_angles,
                cadence_tier,
                false,
                &mut transforms,
            );
        }
    }

    // Phase 2: evaluate all dirty `.mdx` bone hierarchies (and any CPU-fallback skinning) in
    // parallel across worker threads.
    evaluate_pose_jobs(&mut scratch.pose_jobs);

    // Phase 3: write GPU bone palettes (zero `Assets<Mesh>::get_mut`) or CPU fallback meshes,
    // swap discrete LOD handles, and update skeletal tag attachments.
    let mut pose_jobs = std::mem::take(&mut scratch.pose_jobs);
    for mut job in pose_jobs.drain(..) {
        if tracing::enabled!(target: "etgold::stride", tracing::Level::TRACE)
            && let Ok((_, state, rig, _, _, _, _)) = rigs.get(job.entity)
        {
            let foot = rig
                .character
                .reference_skeleton()
                .and_then(|skel| skel.find_bone("Bip01 L Foot"))
                .and_then(|idx| job.bone_matrices.get(idx))
                .map(|bone| bone.w_axis.truncate());
            tracing::trace!(
                target: "etgold::stride", client = state.client_num, now_ms, ok = job.ok,
                frame = job.legs.frame, model = job.legs.frame_model, gpu_slot = ?rig.gpu_slot,
                ?foot, "Evaluated body pose"
            );
        }
        if job.ok
            && let Ok((_, mut state, mut rig, _, _, _, _)) = rigs.get_mut(job.entity)
        {
            stages::apply_pose_job_to_rig(
                &mut job,
                &mut state,
                &mut rig,
                now_ms,
                now_ms_f64,
                frametime_ms,
                clock.as_deref(),
                clip,
                scratch,
                &mut bone_atlas,
                &mut meshes,
                &mut transforms,
                &mut mesh_handles,
            );
        }
        scratch.recycle_pose_job(job);
    }
    scratch.pose_jobs = pose_jobs;

    // Reclaim dead GPU bone-palette slots periodically (every 30 frames) instead of allocating a
    // scratch Vec every frame; actual 1.64 MB image upload is coalesced once per frame inside
    // `sync_mdm_skinned_lightgrid_system` (which runs right after in `PostUpdate`), eliminating
    // duplicate 1.64 MB copies and `Assets<Image>` mutation churn.
    scratch.frame_counter = scratch.frame_counter.wrapping_add(1);
    let should_reclaim = scratch.frame_counter.is_multiple_of(30);
    if should_reclaim
        && bone_atlas
            .as_deref()
            .is_some_and(|a| a.active_slot_count() > 0)
        && let Some(atlas) = bone_atlas.as_deref_mut()
    {
        atlas.reclaim_dead_slots(|root| rigs.contains(root));
    }
    let _ = &images;

    if !scratch.impostor_entities.is_empty() {
        scratch
            .impostor_entities
            .retain(|root, _| rigs.contains(*root));
        scratch.impostor_active.retain(|root| rigs.contains(*root));
    }
}

/// Returns `true` once a dead body part's [`LerpFrame`] has finished transitioning into
/// `expected_anim` and settled on a lying-down frame (the final frame for a non-looping `death_*`
/// clip, or any in-clip frame for a looping `wounded_idle` / `fallen` clip).
fn dead_part_settled(anims: &CharacterAnimations, lerp: &LerpFrame, expected_anim: i32) -> bool {
    let Some(anim) = anims.get(expected_anim) else {
        return true;
    };
    if anim.num_frames <= 0 {
        return true;
    }
    if lerp.animation.is_none()
        || lerp.animation_number != expected_anim
        || lerp.old_animation_number != expected_anim
    {
        return false;
    }
    if anim.calc_loop_frames() == 0 {
        let last = if anim.flags & ANIMFL_REVERSED != 0 {
            anim.first_frame
        } else {
            anim.first_frame + anim.num_frames - 1
        };
        lerp.frame == last && lerp.old_frame == last
    } else {
        let range = anim.first_frame..(anim.first_frame + anim.num_frames);
        range.contains(&lerp.frame) && range.contains(&lerp.old_frame)
    }
}
