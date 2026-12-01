//! Camera hard-cut detection and competitive motion-blur clamping for TAA / motion vectors.

use std::collections::HashMap;

use bevy::anti_alias::taa::TemporalAntiAliasing;
use bevy::core_pipeline::prepass::PreviousViewData;
use bevy::math::Affine3A;
use bevy::post_process::motion_blur::MotionBlur;
use bevy::prelude::*;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::ZoomOverlayState;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;
use crate::render::visual_lab::{
    CachedEffectiveVisualLab, EffectiveVisualLab, VisualLabAaMode, VisualLabConfig,
};

/// Single-frame displacement threshold (Quake units; 1:1 with Bevy world units) above which a
/// camera or dynamic entity is treated as a teleport/hard cut so temporal history and per-object
/// motion vectors reset to zero velocity.
pub const TELEPORT_RESET_DISTANCE_UNITS: f32 = 128.0;

/// Horizontal FOV threshold (degrees) below which a perspective view is treated as zoomed/scoped
/// for competitive motion-blur suppression. W:ET sniper / binocular zoom caps at `40°`,
/// while Bevy's default `PerspectiveProjection` (`45°`, aspect `1.0`) remains un-suppressed.
const SCOPED_FOV_X_THRESHOLD_DEG: f32 = 44.5;

/// Single-frame vertical FOV change (radians, `15°`) treated as an instant scope/zoom cut.
const FOV_CUT_THRESHOLD_RAD: f32 = 15.0 * std::f32::consts::PI / 180.0;

/// `persistant[PERS_SPAWN_COUNT]` index in W:ET `playerState_t` (increments on every respawn).
const PERS_SPAWN_COUNT: usize = 4;

/// Maximum per-frame angular smear arc (radians, ~`2.6°`) allowed under motion blur so high-speed
/// competitive flick turns never blur the viewport unreadable.
const MOTION_BLUR_MAX_ARC_RAD: f32 = 0.045;

/// Angular speed knee (rad/s, ~`460°/s`) above which motion blur shutter angle smoothly
/// attenuates.
const MOTION_BLUR_FLICK_RAD_PER_SEC: f32 = 8.0;

/// Minimum angular-speed attenuation factor when flicking above [`MOTION_BLUR_FLICK_RAD_PER_SEC`].
const MOTION_BLUR_MIN_FLICK_SCALE: f32 = 0.15;

/// Returns `true` when any Visual Lab feature requires the camera `MotionVectorPrepass` and
/// per-object motion vector history tracking.
#[must_use]
pub fn motion_vectors_needed(eff: &EffectiveVisualLab) -> bool {
    eff.motion_vectors
        || eff.aa_mode == VisualLabAaMode::Taa
        || (eff.motion_blur.is_finite() && eff.motion_blur > 0.001)
}

/// Returns `true` when every matrix column and translation element of `affine` is finite.
#[must_use]
pub fn affine_is_finite(affine: &Affine3A) -> bool {
    affine.matrix3.x_axis.is_finite()
        && affine.matrix3.y_axis.is_finite()
        && affine.matrix3.z_axis.is_finite()
        && affine.translation.is_finite()
}

/// Returns `true` when the camera is in a zoomed sniper scope or binocular view.
#[must_use]
fn is_camera_zoomed(zoom: Option<&ZoomOverlayState>, projection: Option<&Projection>) -> bool {
    if zoom.is_some_and(|z| z.scoped || z.binoculars) {
        return true;
    }
    let Some(Projection::Perspective(perspective)) = projection else {
        return false;
    };
    if !perspective.fov.is_finite() || perspective.fov <= 0.0 {
        return false;
    }
    let fov_x = if perspective.aspect_ratio.is_finite() && perspective.aspect_ratio > 0.0 {
        2.0 * ((perspective.fov * 0.5).tan() * perspective.aspect_ratio).atan()
    } else {
        perspective.fov
    };
    fov_x < SCOPED_FOV_X_THRESHOLD_DEG.to_radians()
}

/// Computes the effective [`MotionBlur::shutter_angle`] for the frame, suppressing blur
/// completely during scoped/binocular views or hard cuts and clamping extreme angular flick turns
/// for competitive readability.
#[must_use]
pub fn effective_motion_blur_shutter(
    scale: f32,
    scoped_or_zoomed: bool,
    hard_cut: bool,
    delta_angle_rad: f32,
    dt_secs: f32,
) -> f32 {
    if !scale.is_finite() || scale <= 0.001 || scoped_or_zoomed || hard_cut {
        return 0.0;
    }
    let base_shutter = scale.clamp(0.0, 1.0) * 0.5;
    if !delta_angle_rad.is_finite() {
        return 0.0;
    }
    let angle = delta_angle_rad.abs();
    let arc_shutter = if angle > 1e-4 && angle * base_shutter > MOTION_BLUR_MAX_ARC_RAD {
        MOTION_BLUR_MAX_ARC_RAD / angle
    } else {
        base_shutter
    };
    let vel_shutter = if dt_secs.is_finite() && dt_secs > 1e-4 {
        let omega = angle / dt_secs;
        if omega > MOTION_BLUR_FLICK_RAD_PER_SEC {
            let vel_scale =
                (MOTION_BLUR_FLICK_RAD_PER_SEC / omega).clamp(MOTION_BLUR_MIN_FLICK_SCALE, 1.0);
            base_shutter * vel_scale
        } else {
            base_shutter
        }
    } else {
        base_shutter
    };
    arc_shutter.min(vel_shutter).clamp(0.0, base_shutter)
}

/// Compact snapshot of live playerstate cut-trigger fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlayerCutSnapshot {
    teleport_bit: i32,
    client_num: i32,
    pm_type: i32,
    team: i32,
    spawn_count: i32,
}

/// Last finite camera pose & zoom state used to detect single-frame hard cuts and flick speeds.
#[derive(Debug, Clone, Copy)]
struct PrevCameraPose {
    translation: Vec3,
    rotation: Quat,
    fov_y: Option<f32>,
    zoomed: bool,
}

/// Per-frame temporal camera history tracked by [`sync_camera_motion_history_system`].
#[derive(Debug, Default)]
pub struct CameraMotionHistoryState {
    initialized: bool,
    last_bsp: Option<usize>,
    last_map_name: Option<String>,
    last_live_active: bool,
    last_ps: Option<PlayerCutSnapshot>,
    cameras: HashMap<Entity, PrevCameraPose>,
}

/// `PostUpdate` (after `TransformSystems::Propagate` and `CameraUpdateSystems`):
/// detects camera hard cuts (map changes, `> 128` Quake-unit jumps, `EF_TELEPORT_BIT`, respawns,
/// spectator follow-target switches, scope/FOV cuts, non-finite transforms) to reset
/// [`TemporalAntiAliasing`] history and snap [`PreviousViewData`], and enforces competitive
/// [`MotionBlur`] readability (suppressing blur on scoped/binocular views & cut frames and
/// clamping extreme angular flick turns).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn sync_camera_motion_history_system(
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    (live_frame, session, zoom, time): (
        Option<Res<LiveFrame>>,
        Option<Res<ClientGameSession>>,
        Option<Res<ZoomOverlayState>>,
        Option<Res<Time>>,
    ),
    mut cameras: Query<
        (
            Entity,
            &GlobalTransform,
            Option<&Camera>,
            Option<&Projection>,
            Option<&mut TemporalAntiAliasing>,
            Option<&mut MotionBlur>,
            Option<&mut PreviousViewData>,
        ),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut history: Local<CameraMotionHistoryState>,
) {
    let history = &mut *history;
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    if !motion_vectors_needed(&eff) {
        if history.initialized || !history.cameras.is_empty() {
            *history = CameraMotionHistoryState::default();
        }
        return;
    }

    let bsp_ptr = loaded_map
        .bsp
        .as_ref()
        .map(|b| std::sync::Arc::as_ptr(b) as usize);
    let map_changed = history.initialized
        && (history.last_bsp != bsp_ptr || history.last_map_name != loaded_map.map_name);
    history.last_bsp = bsp_ptr;
    if history.last_map_name != loaded_map.map_name {
        history.last_map_name = loaded_map.map_name.clone();
    }

    let live_active = live_frame.as_deref().is_some_and(|f| f.active);
    let current_ps = if live_active {
        session.as_deref().map(|s| {
            let ps = s.cgame.prediction.predicted_player_state();
            PlayerCutSnapshot {
                teleport_bit: ps.e_flags & etgold_cgame::EF_TELEPORT_BIT,
                client_num: ps.client_num,
                pm_type: ps.pm_type,
                team: i32::from(ps.persistant[etgold_physics::PERS_TEAM]),
                spawn_count: i32::from(ps.persistant[PERS_SPAWN_COUNT]),
            }
        })
    } else {
        None
    };
    let live_cut = history.initialized
        && (history.last_live_active != live_active
            || matches!(
                (history.last_ps, current_ps),
                (Some(prev), Some(curr)) if prev != curr
            ));
    history.last_live_active = live_active;
    history.last_ps = current_ps;
    let global_cut = map_changed || live_cut;

    let dt = time.as_deref().map_or(0.0, Time::delta_secs);
    for (cam_entity, gt, camera_opt, projection, mut taa_opt, mut mb_opt, mut prev_view_opt) in
        &mut cameras
    {
        let affine = gt.affine();
        let finite = affine_is_finite(&affine);
        let (cur_rot, cur_pos) = if finite {
            let (_, rot_raw, pos) = gt.to_scale_rotation_translation();
            let rot = if rot_raw.is_finite() && rot_raw.length_squared() > 1e-6 {
                rot_raw.normalize()
            } else {
                Quat::IDENTITY
            };
            (rot, pos)
        } else {
            (Quat::IDENTITY, Vec3::ZERO)
        };
        let cur_fov_y = match projection {
            Some(Projection::Perspective(p)) if p.fov.is_finite() => Some(p.fov),
            _ => None,
        };
        let cur_zoomed = is_camera_zoomed(zoom.as_deref(), projection);

        let prev = history.cameras.get(&cam_entity).copied();
        let (local_cut, delta_angle) = if !finite {
            (true, 0.0)
        } else if let Some(prev) = prev {
            let jump_sq = cur_pos.distance_squared(prev.translation);
            let dist_cut = !jump_sq.is_finite()
                || jump_sq > TELEPORT_RESET_DISTANCE_UNITS * TELEPORT_RESET_DISTANCE_UNITS;
            let fov_cut = match (prev.fov_y, cur_fov_y) {
                (Some(a), Some(b)) => (a - b).abs() > FOV_CUT_THRESHOLD_RAD,
                _ => false,
            };
            let zoom_cut = prev.zoomed != cur_zoomed;
            let angle = prev.rotation.angle_between(cur_rot);
            (
                dist_cut || fov_cut || zoom_cut,
                if angle.is_finite() { angle } else { 0.0 },
            )
        } else {
            (false, 0.0)
        };
        let hard_cut = global_cut || local_cut;

        if finite {
            history.cameras.insert(
                cam_entity,
                PrevCameraPose {
                    translation: cur_pos,
                    rotation: cur_rot,
                    fov_y: cur_fov_y,
                    zoomed: cur_zoomed,
                },
            );
        } else {
            history.cameras.remove(&cam_entity);
        }

        if hard_cut {
            if let Some(taa) = taa_opt.as_deref_mut()
                && !taa.reset
            {
                taa.reset = true;
            }
            if finite
                && let Some(prev_view) = prev_view_opt.as_deref_mut()
                && let Some(cam) = camera_opt
            {
                let clip_from_view = cam.clip_from_view();
                let view_from_world = Mat4::from(affine.inverse());
                let view_from_clip = clip_from_view.inverse();
                if view_from_world.is_finite()
                    && clip_from_view.is_finite()
                    && view_from_clip.is_finite()
                {
                    *prev_view = PreviousViewData {
                        view_from_world,
                        clip_from_world: clip_from_view * view_from_world,
                        unjittered_clip_from_world: clip_from_view * view_from_world,
                        clip_from_view,
                        world_from_clip: Mat4::from(affine) * view_from_clip,
                        view_from_clip,
                    };
                }
            }
        }

        if let Some(mb) = mb_opt.as_deref_mut() {
            let target_shutter = effective_motion_blur_shutter(
                eff.motion_blur,
                cur_zoomed,
                hard_cut,
                delta_angle,
                dt,
            );
            if (mb.shutter_angle - target_shutter).abs() > 1e-5 {
                mb.shutter_angle = target_shutter;
            }
        }
    }

    if history.cameras.len() > 4 {
        history.cameras.retain(|e, _| cameras.contains(*e));
    }
    history.initialized = true;
}
