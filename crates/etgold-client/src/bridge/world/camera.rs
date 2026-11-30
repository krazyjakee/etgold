//! Live camera pose/FOV sync and per-object motion-vector cut-reset history.

use std::collections::{HashMap, HashSet};

use bevy::core_pipeline::prepass::PreviousViewData;
use bevy::math::Affine3A;
use bevy::pbr::PreviousGlobalTransform;
use bevy::prelude::*;
use etgold_cgame::entity_const::EF_TELEPORT_BIT;
use etgold_cgame::{CGameModule, CGameRenderEvent};

use super::classify::frame_screen_fade;
use super::lights_fade::{ScreenFadeQuery, sync_screen_fade};
use super::orientation::vertical_fov_rad;
use super::{FirstPersonViewModel, LiveBrushInstance, LiveEntity, ZoomOverlayState};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::RenderSettings;
use crate::render::visual_lab::camera::{
    TELEPORT_RESET_DISTANCE_UNITS, affine_is_finite, motion_vectors_needed,
};
use crate::render::visual_lab::{CachedEffectiveVisualLab, VisualLabConfig};
use crate::render::{
    DEFAULT_CAMERA_NEAR, FreeCamController, InlineBrushModel, SkyPortalCamera,
    et_angles_to_bevy_quat, et_to_bevy_pos,
};

/// `PostUpdate`: drives the main 3D camera from `CGameRenderEvent::CameraUpdate` while live and
/// holds the free-cam (cursor grab is owned by `input/cursor.rs`).
#[allow(clippy::type_complexity)]
pub fn sync_live_camera_system(
    frame: Res<LiveFrame>,
    mut cameras: Query<
        (
            &mut Transform,
            &mut Projection,
            Option<&mut FreeCamController>,
        ),
        (
            With<Camera3d>,
            Without<LiveEntity>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
            Without<FirstPersonViewModel>,
        ),
    >,
    mut commands: Commands,
    mut fade_overlay: ScreenFadeQuery<'_, '_>,
    mut zoom: ResMut<ZoomOverlayState>,
    mut live_camera: Local<bool>,
) {
    // `CG_DrawFlashFade`: cleared whenever no cgame runs (disconnect, map change).
    let fade_alpha = if frame.active {
        frame_screen_fade(&frame.output.render)
    } else {
        0.0
    };
    sync_screen_fade(&mut commands, &mut fade_overlay, fade_alpha);

    if !frame.active {
        if *zoom != ZoomOverlayState::default() {
            *zoom = ZoomOverlayState::default();
        }
        if *live_camera {
            for (_, mut projection, controller) in &mut cameras {
                if let Some(mut controller) = controller
                    && !controller.enabled
                {
                    controller.enabled = true;
                }
                if let Projection::Perspective(perspective) = &*projection
                    && (perspective.near - DEFAULT_CAMERA_NEAR).abs() > 1e-6
                    && let Projection::Perspective(perspective) = &mut *projection
                {
                    perspective.near = DEFAULT_CAMERA_NEAR;
                }
            }
            *live_camera = false;
        }
        return;
    }
    *live_camera = true;

    let camera = frame.output.render.iter().rev().find_map(|ev| match ev {
        CGameRenderEvent::CameraUpdate {
            origin,
            angles_deg,
            fov_x_deg,
            fov_y_deg,
            scoped,
            binoculars,
            zoom_sensitivity,
            third_person,
            ..
        } => Some((
            *origin,
            *angles_deg,
            *fov_x_deg,
            *fov_y_deg,
            ZoomOverlayState {
                scoped: *scoped,
                binoculars: *binoculars,
                third_person: *third_person,
                zoom_sensitivity: *zoom_sensitivity,
            },
        )),
        _ => None,
    });
    // `FirstPersonViewModel` visibility (third person, scopes, death, limbo, `cg_drawGun`...)
    // is owned solely by `render::viewmodel::sync_viewmodel_system`: toggling it here as well
    // flip-flopped it every frame the viewmodel is hidden.
    if let Some((.., state)) = camera
        && *zoom != state
    {
        *zoom = state;
    }
    for (mut transform, mut projection, controller) in &mut cameras {
        if let Some(mut controller) = controller
            && controller.enabled
        {
            controller.enabled = false;
        }
        let Some((origin, angles, fov_x, fov_y, _)) = camera else {
            continue;
        };
        let next_pos = et_to_bevy_pos(origin);
        let next_rot = et_angles_to_bevy_quat(angles);
        if transform.translation != next_pos || transform.rotation != next_rot {
            transform.translation = next_pos;
            transform.rotation = next_rot;
        }
        if let Projection::Perspective(perspective) = &*projection {
            let target_fov = projection_fov_y_rad(fov_x, fov_y, perspective.aspect_ratio);
            // The depth-compressed viewmodel (`render::viewmodel`) sits this close to the eye.
            let target_near = crate::render::viewmodel::LIVE_CAMERA_NEAR;
            if ((perspective.fov - target_fov).abs() > 1e-6
                || (perspective.near - target_near).abs() > 1e-6)
                && let Projection::Perspective(perspective) = &mut *projection
            {
                perspective.fov = target_fov;
                perspective.near = target_near;
            }
        }
    }
}

/// Vertical projection FOV (radians): the cgame's `refdef.fov_y`, or the conversion of
/// `fov_x` at `aspect` when `fov_y` is unusable.
#[must_use]
pub fn projection_fov_y_rad(fov_x_deg: f32, fov_y_deg: f32, aspect: f32) -> f32 {
    if fov_y_deg.is_finite() && fov_y_deg > 0.0 && fov_y_deg < 180.0 {
        fov_y_deg.to_radians()
    } else {
        vertical_fov_rad(fov_x_deg, aspect)
    }
}

/// Reusable per-frame scratch buffers for [`sync_dynamic_motion_vectors_system`].
#[derive(Default)]
pub struct DynamicMotionHistoryState {
    last_teleport_bits: HashMap<i32, i32>,
    active_nums: HashSet<i32>,
    teleported_nums: HashSet<i32>,
}

/// Sanitizes or snaps a single mesh entity's [`PreviousGlobalTransform`] to its current finite
/// [`GlobalTransform`] when newly spawned, teleported (`EF_TELEPORT_BIT`), jumped further than
/// [`TELEPORT_RESET_DISTANCE_UNITS`], or carrying a non-finite previous transform.
fn sanitize_or_snap_previous_transform(
    entity: Entity,
    gt: &GlobalTransform,
    prev_gt: Option<Mut<'_, PreviousGlobalTransform>>,
    force_snap: bool,
    commands: &mut Commands,
) {
    let cur_affine = gt.affine();
    if !affine_is_finite(&cur_affine) {
        if let Some(mut prev) = prev_gt
            && !affine_is_finite(&prev.0)
        {
            prev.0 = Affine3A::IDENTITY;
        }
        return;
    }
    match prev_gt {
        None => {
            commands
                .entity(entity)
                .try_insert(PreviousGlobalTransform(cur_affine));
        }
        Some(mut prev) => {
            let prev_finite = affine_is_finite(&prev.0);
            let jumped = if prev_finite {
                let delta_sq = Vec3::from(cur_affine.translation)
                    .distance_squared(Vec3::from(prev.0.translation));
                !delta_sq.is_finite()
                    || delta_sq > TELEPORT_RESET_DISTANCE_UNITS * TELEPORT_RESET_DISTANCE_UNITS
            } else {
                true
            };
            if (force_snap || !prev_finite || jumped) && prev.0 != cur_affine {
                prev.0 = cur_affine;
            }
        }
    }
}

/// `PostUpdate` (after `TransformSystems::Propagate` and `sync_camera_motion_history_system`):
/// maintains per-object [`PreviousGlobalTransform`] cut resets for dynamic world entities
/// (`LiveEntity` hierarchies, `InlineBrushModel` / `LiveBrushInstance` movers) and keeps
/// `FirstPersonViewModel` child meshes camera-coherent so iron sights and scopes never smear.
///
/// Bevy 0.20's `PrepassPlugin` copies last frame's `GlobalTransform` into
/// `PreviousGlobalTransform` during `PreUpdate`, so running after `TransformSystems::Propagate`
/// sees both the previous-frame transform and the freshly propagated current-frame transform
/// before `ExtractSchedule` uploads them to the render world.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn sync_dynamic_motion_vectors_system(
    mut commands: Commands,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    (live_frame, session): (Option<Res<LiveFrame>>, Option<Res<ClientGameSession>>),
    live_roots: Query<(Entity, &LiveEntity, Ref<LiveEntity>)>,
    brush_roots: Query<
        (Entity, Option<&LiveBrushInstance>, Ref<Visibility>),
        (
            Or<(With<InlineBrushModel>, With<LiveBrushInstance>)>,
            Without<LiveEntity>,
        ),
    >,
    viewmodel_roots: Query<Entity, With<FirstPersonViewModel>>,
    cameras: Query<
        (&GlobalTransform, Option<&PreviousViewData>),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    children_q: Query<&Children>,
    mut meshes: Query<(
        &GlobalTransform,
        Option<&mut PreviousGlobalTransform>,
        Has<Mesh3d>,
    )>,
    mut state: Local<DynamicMotionHistoryState>,
) {
    let state = &mut *state;
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    if !motion_vectors_needed(&eff) {
        if !state.last_teleport_bits.is_empty() {
            state.last_teleport_bits.clear();
            state.active_nums.clear();
            state.teleported_nums.clear();
        }
        return;
    }

    // Track `EF_TELEPORT_BIT` flips (and first appearance) across interpolated live entities.
    state.teleported_nums.clear();
    let live_active = live_frame.as_deref().is_some_and(|f| f.active);
    if live_active && let Some(session) = session.as_deref() {
        state.active_nums.clear();
        for ent in session.cgame.interpolated_entities() {
            let bit = ent.e_flags & EF_TELEPORT_BIT;
            state.active_nums.insert(ent.number);
            match state.last_teleport_bits.insert(ent.number, bit) {
                Some(prev_bit) if prev_bit != bit => {
                    state.teleported_nums.insert(ent.number);
                }
                None => {
                    state.teleported_nums.insert(ent.number);
                }
                _ => {}
            }
        }
        state
            .last_teleport_bits
            .retain(|num, _| state.active_nums.contains(num));
    } else if !state.last_teleport_bits.is_empty() {
        state.last_teleport_bits.clear();
    }

    // 1. Dynamic `LiveEntity` hierarchies (characters, projectiles, items, props, vehicles).
    for (root, live, live_ref) in &live_roots {
        let force_snap = live_ref.is_added() || state.teleported_nums.contains(&live.entity_num);
        if let Ok((gt, prev_gt, has_mesh)) = meshes.get_mut(root)
            && has_mesh
        {
            sanitize_or_snap_previous_transform(root, gt, prev_gt, force_snap, &mut commands);
        }
        for desc in children_q.iter_descendants(root) {
            if let Ok((gt, prev_gt, has_mesh)) = meshes.get_mut(desc)
                && has_mesh
            {
                sanitize_or_snap_previous_transform(desc, gt, prev_gt, force_snap, &mut commands);
            }
        }
    }

    // 2. Inline BSP brush movers (`ET_MOVER`, doors, elevators, tanks, constructibles).
    for (root, brush_inst, vis) in &brush_roots {
        let unhidden_or_new = vis.is_changed() && *vis != Visibility::Hidden;
        let teleported =
            brush_inst.is_some_and(|inst| state.teleported_nums.contains(&inst.entity_num));
        let force_snap = unhidden_or_new || teleported;
        if let Ok((gt, prev_gt, has_mesh)) = meshes.get_mut(root)
            && has_mesh
        {
            sanitize_or_snap_previous_transform(root, gt, prev_gt, force_snap, &mut commands);
        }
        for desc in children_q.iter_descendants(root) {
            if let Ok((gt, prev_gt, has_mesh)) = meshes.get_mut(desc)
                && has_mesh
            {
                sanitize_or_snap_previous_transform(desc, gt, prev_gt, force_snap, &mut commands);
            }
        }
    }

    // 3. `FirstPersonViewModel` child meshes: map current mesh world pose back through the
    // camera's `cam_prev * cam_cur^-1` so viewmodel screen-space velocity stays zero across
    // smooth turns, weapon switches, and hard cuts (when `PreviousViewData` was snapped).
    let vm_prev_from_cur: Option<Affine3A> =
        cameras.iter().next().and_then(|(cam_gt, prev_view)| {
            let cam_cur = cam_gt.affine();
            if !affine_is_finite(&cam_cur) {
                return None;
            }
            let prev_view = prev_view?;
            if !prev_view.view_from_world.is_finite() {
                return None;
            }
            let cam_prev_mat = prev_view.view_from_world.inverse();
            if !cam_prev_mat.is_finite() {
                return None;
            }
            let delta = Affine3A::from_mat4(cam_prev_mat) * cam_cur.inverse();
            affine_is_finite(&delta).then_some(delta)
        });
    let mut update_viewmodel_mesh = |ent: Entity| {
        if let Ok((gt, prev_gt, has_mesh)) = meshes.get_mut(ent)
            && has_mesh
        {
            let cur_affine = gt.affine();
            if !affine_is_finite(&cur_affine) {
                if let Some(mut prev) = prev_gt
                    && !affine_is_finite(&prev.0)
                {
                    prev.0 = Affine3A::IDENTITY;
                }
            } else {
                let target_prev = vm_prev_from_cur
                    .map(|delta| delta * cur_affine)
                    .filter(affine_is_finite)
                    .unwrap_or(cur_affine);
                match prev_gt {
                    Some(mut prev) => {
                        if prev.0 != target_prev {
                            prev.0 = target_prev;
                        }
                    }
                    None => {
                        commands
                            .entity(ent)
                            .try_insert(PreviousGlobalTransform(target_prev));
                    }
                }
            }
        }
    };
    for root in &viewmodel_roots {
        update_viewmodel_mesh(root);
        for desc in children_q.iter_descendants(root) {
            update_viewmodel_mesh(desc);
        }
    }
}
