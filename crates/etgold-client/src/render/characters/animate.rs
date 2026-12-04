//! Per-frame character animation: lerp frames, `CG_PlayerAngles`, lean, ragdoll hand-off,
//! CPU skinning and tag placement of attachments and weapon sockets.

use std::collections::{HashMap, HashSet};

use bevy::camera::primitives::Frustum;
use bevy::light::NotShadowCaster;
use bevy::mesh::Indices;
use bevy::prelude::*;
use etgold_models::animscript::{ANIMFL_FIRINGANIM, cond, movetype};
use etgold_models::character::angle_subtract;
use etgold_models::{
    AnimConditions, LerpFrame, LerpPart, PlayerAngleInput, SkeletonPose, Swing, TagPose,
    angles_to_axis, lod_indices_into, skin_surface_into,
};

use crate::bridge::net_loop::LiveFrame;
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::egw_world::build_impostor_quad_mesh;
use crate::render::gamemodels::ModelLodSettings;
use crate::render::models::{
    et_axis_to_bevy_rotation, flip_q3_triangle_winding, tag_pose_to_bevy,
    update_bevy_mesh_skinned_prefix_in_place,
};
use crate::render::multiview::MultiviewCamera;
use crate::render::presets::{NativeTierSettings, RenderSettings};
use crate::render::ragdoll::{
    RAGDOLL_CVAR, RagdollFrame, RagdollPose, RagdollQuality, hand_back,
    max_active_ragdolls_for_tier, ragdoll_max_distance_for_tier, ragdoll_quality_for_distance,
    select_ragdoll_budget,
};
use crate::render::sky::SkyPortalCamera;
use crate::ui::CvarStore;
use etgold_cgame::bg_public::{EF_CROUCHING, EF_MOUNTEDTANK, EF_PRONE, EF_ZOOMING};

use super::budget::*;
use super::{
    AttachKind, CharacterAnimState, CharacterPreview, CharacterRig, DEFAULT_SWING_SPEED, EF_DEAD,
    EF_FIRING, EF_HEADSHOT, rig_mesh, travel_lean,
};

/// Width (Quake units) of a distant `Low`-tier player silhouette billboard quad (#54).
const PLAYER_IMPOSTOR_WIDTH: f32 = 34.0;
/// Standing height (Quake units) of a distant `Low`-tier player silhouette billboard quad (#54).
const PLAYER_IMPOSTOR_HEIGHT: f32 = 72.0;
/// Vertical offset (Bevy Y-up Quake units) placing the quad base at ET player feet (`z = -24`).
const PLAYER_IMPOSTOR_FEET_Y: f32 = -24.0;

/// Marker component attached to lightweight upright silhouette billboard quads representing
/// distant players beyond `freeze_distance` on `HardwareTier::Low` / `Software` (#54).
#[derive(Component, Debug, Clone, Copy)]
pub struct PlayerImpostorQuad;

/// Resolve active per-tier Native character animation and impostor budgets from [`RenderSettings`]
/// and [`HardwareProfileState`] at runtime (plan §6.1–§6.2, #54).
#[must_use]
pub(super) fn resolve_native_tier_settings(
    hw_profile: Option<&HardwareProfileState>,
    render_settings: Option<&RenderSettings>,
) -> NativeTierSettings {
    let tier = hw_profile.map_or(HardwareTier::High, |hp| hp.recommendation.tier);
    match render_settings {
        Some(settings) => settings.native_tier_settings(tier),
        None => NativeTierSettings::for_tier(tier),
    }
}

/// Returns `true` when a skeletal character rig's body surfaces should carry [`NotShadowCaster`]
/// so distant frozen silhouettes skip CSM shadow cascade passes (#122).
#[must_use]
pub(super) const fn should_disable_rig_shadows(anim_lod: CharacterAnimLod, preview: bool) -> bool {
    !preview && matches!(anim_lod, CharacterAnimLod::Frozen)
}

/// Returns `true` when a character should swap its heavy skeletal child hierarchy for a
/// lightweight team-colored upright billboard impostor quad (#54).
#[must_use]
pub(super) const fn should_use_player_impostor(
    anim_lod: CharacterAnimLod,
    impostors_enabled: bool,
    preview: bool,
    smooth_animations: bool,
    ragdoll_active: bool,
) -> bool {
    matches!(anim_lod, CharacterAnimLod::Frozen)
        && impostors_enabled
        && !preview
        && !smooth_animations
        && !ragdoll_active
}

/// Distinct, readable uniform silhouette tint for a distant player impostor quad (`1` = Axis,
/// `2` = Allies, other = neutral).
#[must_use]
pub(super) fn player_impostor_color(team: i32) -> Color {
    match team {
        1 => Color::srgb(0.48, 0.33, 0.30),
        2 => Color::srgb(0.30, 0.42, 0.34),
        _ => Color::srgb(0.45, 0.45, 0.45),
    }
}

/// Local child [`Transform`] orienting a player impostor billboard horizontally toward `cam_pos`
/// at the exact networked player origin (`dead` flattens the silhouette to ground height).
#[must_use]
pub(super) fn player_impostor_transform(
    root_pos: Vec3,
    root_rot: Quat,
    cam_pos: Vec3,
    dead: bool,
) -> Transform {
    let to_cam = cam_pos - root_pos;
    let horiz = Vec2::new(to_cam.x, to_cam.z);
    let world_rot = if horiz.is_finite() && horiz.length_squared() > 1e-4 {
        Quat::from_rotation_y(horiz.x.atan2(horiz.y))
    } else {
        Quat::IDENTITY
    };
    let rotation = root_rot.inverse() * world_rot;
    let scale = if dead {
        Vec3::new(1.15, 0.28, 1.0)
    } else {
        Vec3::ONE
    };
    Transform {
        translation: Vec3::new(0.0, PLAYER_IMPOSTOR_FEET_Y, 0.0),
        rotation,
        scale,
    }
}

/// Reusable scratch buffers for zero-allocation skeletal pose evaluation, CPU skinning, and
/// `Low`-tier distant player impostor billboard management.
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
    /// Reusable visible ragdoll candidate buffer `(entity, distance_sq)` (#94, #123).
    ragdoll_candidates: Vec<(Entity, f32)>,
    /// Winning nearest visible ragdoll entities within the active tier cap (#94, #123).
    ragdoll_selected: Vec<Entity>,
    /// Shared upright billboard quad mesh for distant `Low`-tier player impostors (#54).
    impostor_quad_mesh: Option<Handle<Mesh>>,
    /// Shared Axis silhouette material for distant player impostors.
    impostor_mat_axis: Option<Handle<StandardMaterial>>,
    /// Shared Allies silhouette material for distant player impostors.
    impostor_mat_allies: Option<Handle<StandardMaterial>>,
    /// Shared neutral silhouette material for distant player impostors.
    impostor_mat_neutral: Option<Handle<StandardMaterial>>,
    /// Map from rig root entity -> `(impostor_child_entity, cached_team)`.
    impostor_entities: HashMap<Entity, (Entity, i32)>,
    /// Rig root entities currently displaying their impostor quad with `rig.pivot` hidden.
    impostor_active: HashSet<Entity>,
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
            ragdoll_candidates: Vec::new(),
            ragdoll_selected: Vec::new(),
            impostor_quad_mesh: None,
            impostor_mat_axis: None,
            impostor_mat_allies: None,
            impostor_mat_neutral: None,
            impostor_entities: HashMap::new(),
            impostor_active: HashSet::new(),
        }
    }
}

impl CharacterSkinScratch {
    fn impostor_mesh_and_material(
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
/// [`CharacterPoseKey`] changes **and** its phase-staggered time-based cadence window has elapsed
/// (~60 / 30 / 15 / 10 Hz by distance/visibility tier, #92). By default, up to
/// [`MAX_SMOOTH_ANIM_CHARACTERS`] closest visible near-field characters within
/// [`SMOOTH_ANIM_MAX_DIST`] use continuous sub-frame `backlerp` interpolation
/// ([`SMOOTH_BACKLERP_STEPS`]), while non-smooth rigs use time-gated staggered intervals and
/// coarser torso/leg quantization. Enabling Visual Lab `r_expSmoothAnimations` lifts the distance
/// and count cap for all visible main-view rigs.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn animate_characters_system(
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    frame: Option<Res<LiveFrame>>,
    cvars: Option<Res<CvarStore>>,
    (lod_settings, hw_profile, render_settings): (
        Option<Res<ModelLodSettings>>,
        Option<Res<HardwareProfileState>>,
        Option<Res<RenderSettings>>,
    ),
    cached_vl: Option<Res<crate::render::visual_lab::CachedEffectiveVisualLab>>,
    session: Option<Res<crate::bridge::ClientGameSession>>,
    (mut commands, mut meshes, mut materials): (
        Commands,
        ResMut<Assets<Mesh>>,
        Option<ResMut<Assets<StandardMaterial>>>,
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
            if scratch.impostor_active.contains(&entity) || rig.unseen(&view_vis) {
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

    // Distance- and frustum-gated concurrent ragdoll cap scaled per hardware tier (#94, #123):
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
        select_ragdoll_budget(
            &mut scratch.ragdoll_candidates,
            ragdoll_max_dist,
            ragdoll_max_count,
            &mut scratch.ragdoll_selected,
        );
    }

    for (entity, mut state, mut rig, inh_vis, root_transform, root_local, preview) in &mut rigs {
        if inh_vis.is_some_and(|v| !v.get()) {
            continue;
        }
        let is_impostor_active = scratch.impostor_active.contains(&entity);
        let dead = state.e_flags & EF_DEAD != 0;

        // Distance-based animation LOD cutoff (plan §6.2, #54): beyond `freeze_distance`, freeze
        // skeletal evaluation — and on `HardwareTier::Low` / `Software`, swap the heavy skeletal
        // child hierarchy for a lightweight team-colored upright billboard quad at the exact
        // networked player origin (never culled for fairness).
        let cam_dist = match (&camera, root_transform) {
            (Some(cam), Some(root)) => Some((root.translation() - cam.position).length()),
            _ => None,
        };
        let anim_lod = if preview || smooth_animations {
            CharacterAnimLod::Full
        } else if let Some(dist) = cam_dist {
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
        let use_impostor = should_use_player_impostor(
            anim_lod,
            anim_budget.impostor_silhouette,
            preview,
            smooth_animations,
            state.ragdoll.owns_pose(),
        ) && materials.is_some();

        // Skip characters no view (main camera or shadow cascade) sees after their initial pose
        // has been evaluated at least once (never skip active impostors whose `pivot` is hidden).
        if !is_impostor_active && !use_impostor && !preview && rig.unseen(&view_vis) {
            if !ragdoll_allowed && state.ragdoll.owns_pose() {
                state.ragdoll.cancel();
            }
            continue;
        }

        if use_impostor {
            if let Ok(mut pivot_vis) = visibilities.get_mut(rig.pivot) {
                pivot_vis.set_if_neq(Visibility::Hidden);
            }
            let impostor_tf = match (&camera, root_transform) {
                (Some(cam), Some(root)) => player_impostor_transform(
                    root.translation(),
                    root.rotation(),
                    cam.position,
                    dead,
                ),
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
                        let (_, team_mat) =
                            scratch.impostor_mesh_and_material(state.team, &mut meshes, mats);
                        commands.entity(imp_ent).insert(MeshMaterial3d(team_mat));
                        scratch
                            .impostor_entities
                            .insert(entity, (imp_ent, state.team));
                    }
                } else {
                    let (quad_mesh, team_mat) =
                        scratch.impostor_mesh_and_material(state.team, &mut meshes, mats);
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
            continue;
        }
        if is_impostor_active {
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

        let state = &mut *state;
        let rig = &mut *rig;
        let ch = &*rig.character;
        let anims = &ch.animations;

        // Distant frozen character rigs skip CSM shadow cascade draws (#122).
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

        let legs_def = anims.get(state.legs_anim);
        let idle_bits = (1 << movetype::IDLE) | (1 << movetype::IDLECR);
        let idle = legs_def.is_none_or(|a| a.movetype & idle_bits != 0);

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
        let cadence_tier = view.cadence_tier(smooth_rig, anim_lod);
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
        // settling so it does not force full GPU mesh re-skins every high-FPS frame (#94, #123).
        let now_ms_f64 = f64::from(now_ms) + f64::from(now_sub_ms);
        let stagger_slot = if state.client_num >= 0 {
            state.client_num as u32
        } else {
            entity.index_u32()
        };
        let ragdoll_owns = state.ragdoll.owns_pose();
        let ragdoll_dirty = state.ragdoll.needs_reskin();
        let key_changed = !ragdoll_owns && rig.last_pose != Some(pose_key);
        let cadence_ready = rig.last_pose.is_none()
            || anim_lod == CharacterAnimLod::Frozen
            || cadence_allows_reskin(
                rig.last_skin_cadence,
                now_ms_f64,
                cadence_tier,
                stagger_slot,
                dead,
            );
        let pose_changed = ragdoll_dirty || (key_changed && cadence_ready);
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
                            quality: ragdoll_quality,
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
            rig.last_skin_cadence = (!ragdoll_live).then(|| {
                let last_bucket = staggered_cadence_bucket(now_ms_f64, cadence_tier, stagger_slot);
                SkinCadenceRecord {
                    last_time_ms: now_ms_f64,
                    last_bucket,
                    tier: cadence_tier,
                    dead,
                }
            });
        }

        // Head: `CG_PositionRotatedEntityOnTag(head, body, "tag_head")` with head angles
        // relative to the torso.
        let head_rel = glam::Vec3::new(
            angle_subtract(head_angles.x, torso_angles.x),
            angle_subtract(head_angles.y, torso_angles.y),
            angle_subtract(head_angles.z, torso_angles.z),
        );
        let head_rel_q = [
            quantize_transform_angle(head_rel.x, cadence_tier),
            quantize_transform_angle(head_rel.y, cadence_tier),
            quantize_transform_angle(head_rel.z, cadence_tier),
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

    if !scratch.impostor_entities.is_empty() {
        scratch
            .impostor_entities
            .retain(|root, _| rigs.contains(*root));
        scratch.impostor_active.retain(|root| rigs.contains(*root));
    }
}

#[cfg(test)]
mod impostor_tests {
    use super::*;
    use crate::render::presets::VisualPreset;

    fn profile_for(tier: HardwareTier) -> HardwareProfileState {
        let mut state = HardwareProfileState::default();
        state.recommendation.tier = tier;
        state
    }

    #[test]
    fn runtime_native_tier_settings_honor_preset_and_tier_budgets() {
        let high_prof = profile_for(HardwareTier::High);
        let low_prof = profile_for(HardwareTier::Low);

        let etgold = RenderSettings::with_preset(VisualPreset::EtGold);
        let classic = RenderSettings::with_preset(VisualPreset::Classic);

        let high_etgold = resolve_native_tier_settings(Some(&high_prof), Some(&etgold));
        let high_classic = resolve_native_tier_settings(Some(&high_prof), Some(&classic));
        let low_etgold = resolve_native_tier_settings(Some(&low_prof), Some(&etgold));

        assert_eq!(high_etgold.max_smooth_anim_characters, 16);
        assert!(!high_etgold.player_impostors_enabled);
        assert!(high_classic.max_smooth_anim_characters <= 8);
        assert!(low_etgold.player_impostors_enabled);
        assert_eq!(low_etgold.max_smooth_anim_characters, 6);
    }

    #[test]
    fn low_tier_selects_impostor_billboard_only_for_frozen_distant_live_players() {
        // Low tier with impostors enabled beyond freeze_distance -> billboard impostor active.
        assert!(should_use_player_impostor(
            CharacterAnimLod::Frozen,
            true,
            false,
            false,
            false
        ));
        // Mid/High tiers (`impostors_enabled == false`) keep skeletal frozen silhouette.
        assert!(!should_use_player_impostor(
            CharacterAnimLod::Frozen,
            false,
            false,
            false,
            false
        ));
        // Near/mid players, previews, smooth override, and ragdolls stay skeletal.
        assert!(!should_use_player_impostor(
            CharacterAnimLod::Throttled,
            true,
            false,
            false,
            false
        ));
        assert!(!should_use_player_impostor(
            CharacterAnimLod::Full,
            true,
            false,
            false,
            false
        ));
        assert!(!should_use_player_impostor(
            CharacterAnimLod::Frozen,
            true,
            true,
            false,
            false
        ));
        assert!(!should_use_player_impostor(
            CharacterAnimLod::Frozen,
            true,
            false,
            true,
            false
        ));
        assert!(!should_use_player_impostor(
            CharacterAnimLod::Frozen,
            true,
            false,
            false,
            true
        ));
    }

    #[test]
    fn impostor_billboard_faces_camera_horizontally_and_flattens_when_dead() {
        let standing = player_impostor_transform(
            Vec3::new(0.0, 0.0, 0.0),
            Quat::IDENTITY,
            Vec3::new(500.0, 120.0, 0.0),
            false,
        );
        assert_eq!(
            standing.translation,
            Vec3::new(0.0, PLAYER_IMPOSTOR_FEET_Y, 0.0)
        );
        assert_eq!(standing.scale, Vec3::ONE);
        // Quad normal (+Z) rotates to point along +X toward the camera horizontally.
        let normal = standing.rotation * Vec3::Z;
        assert!((normal - Vec3::X).length() < 1e-4, "normal={normal:?}");

        let dead =
            player_impostor_transform(Vec3::ZERO, Quat::IDENTITY, Vec3::new(0.0, 0.0, 500.0), true);
        assert!(dead.scale.y < 0.5);
        assert_ne!(player_impostor_color(1), player_impostor_color(2));
    }
}
