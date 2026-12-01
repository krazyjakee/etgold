//! `CG_MovePlane` airstrike planes, including the client-side fly-out after the server frees them.

use bevy::prelude::*;
use etgold_bsp::BspMap;

use super::LiveEntity;
use super::anim::FrameAnim;
use super::anim::VertexModelInstance;
use super::assets::LiveVisualRef;
use super::model_rotation;
use super::sync::FrameView;
use super::sync::SyncedEntity;
use super::sync::VisualExtras;
use crate::render::bsp_loader::PvsCluster;
use crate::render::et_to_bevy_pos;
use crate::render::model_fade::ModelFade;
use crate::render::models::et_scale_to_bevy;
use etgold_cgame::Team as CgTeam;
use std::collections::HashMap;

/// ET:Legacy default `airstrikePlane_axis` / `airstrikePlane_allies` worldspawn models.
const AIRSTRIKE_PLANE_MODELS: [&str; 2] = [
    "models/mapobjects/etl_plane/junker88.md3",
    "models/mapobjects/etl_plane/b-25.md3",
];
/// `NUM_FRAME_PROPELLER` / `TIME_FRAME_PROPELLER` of the airstrike plane.
pub(super) const PROPELLER_FRAMES: i32 = 10;
pub(super) const PROPELLER_FRAME_MS: i32 = 1000 / PROPELLER_FRAMES;
/// Airstrike plane fade-in (ms) from its first appearance, so it emerges from the sky haze
/// rather than popping in overhead (the server only spawns it 250 ms before the first bomb).
pub(super) const AIRSTRIKE_FADE_IN_MS: i32 = 800;
/// Seconds an airstrike plane keeps flying after the server frees it (5 s after its last bomb).
pub(super) const AIRSTRIKE_FLYOUT_SECS: f32 = 14.0;
/// Seconds over which the departing plane throttles up and pulls into its climb.
const AIRSTRIKE_FLYOUT_RAMP_SECS: f32 = 4.0;
/// Extra speed (fraction of the bombing-run speed) once the fly-out ramp completes.
const AIRSTRIKE_FLYOUT_SPEEDUP: f32 = 0.3;
/// Climb rate (fraction of the bombing-run speed, ~11 degrees) once the ramp completes.
const AIRSTRIKE_FLYOUT_CLIMB: f32 = 0.2;
/// Fly-out time after which the plane fades out into the distance.
pub(super) const AIRSTRIKE_FLYOUT_FADE_SECS: f32 = 9.0;
/// `CG_MovePlane` model and `airstrikePlaneScale_*` of the airstrike plane (`axis` team), from
/// the map's worldspawn overrides (`airstrikePlane_axis` / `airstrikePlane_allies`).
pub(super) fn airstrike_plane(bsp: Option<&BspMap>, axis: bool) -> (&str, glam::Vec3) {
    let (model_key, scale_key, default) = if axis {
        (
            "airstrikePlane_axis",
            "airstrikePlaneScale_axis",
            AIRSTRIKE_PLANE_MODELS[0],
        )
    } else {
        (
            "airstrikePlane_allies",
            "airstrikePlaneScale_allies",
            AIRSTRIKE_PLANE_MODELS[1],
        )
    };
    let world = bsp.and_then(BspMap::worldspawn);
    let model = world
        .and_then(|w| w.get(model_key))
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(default);
    let scale = world
        .and_then(|w| w.get(scale_key))
        .map(|v| {
            let mut it = v
                .split_whitespace()
                .map(|c| c.parse::<f32>().unwrap_or(0.0));
            glam::Vec3::new(
                it.next().unwrap_or(0.0),
                it.next().unwrap_or(0.0),
                it.next().unwrap_or(0.0),
            )
        })
        .unwrap_or(glam::Vec3::ZERO);
    (model, scale)
}

/// Last drawn pose of an airstrike plane (`ET_AIRSTRIKE_PLANE`, `TR_LINEAR`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct AirstrikeFlight {
    /// `cg.time` the plane was first drawn.
    pub(super) first_seen_ms: i32,
    /// `cg.time` of the last drawn pose.
    pub(super) last_ms: i32,
    /// Last drawn ET origin.
    pub(super) origin: glam::Vec3,
    /// `pos.trDelta` (ET units / s).
    pub(super) velocity: glam::Vec3,
    /// Last drawn ET angles.
    pub(super) angles: glam::Vec3,
    /// Bevy scale (`airstrikePlaneScale_*`).
    pub(super) scale: Vec3,
    /// Propeller animation.
    pub(super) anim: FrameAnim,
}

/// A freed airstrike plane continuing its run client-side.
#[derive(Debug, Clone, Copy)]
pub(super) struct AirstrikeFlyout {
    pub(super) entity: Entity,
    pub(super) flight: AirstrikeFlight,
}

/// `CG_MovePlane` draws `time >= 0`. ETGold also draws the `time == -1` pre-roll between the
/// plane's spawn and its first bomb on its exact `TR_LINEAR` path; `-2` and below stay hidden
/// (older ET:Legacy "sky box is totally wrong, don't draw the plane").
pub(super) const fn airstrike_plane_drawn(time: i32) -> bool {
    time >= -1
}

/// Opacity of a plane `since_ms` after it first appeared (smoothstep from 0 to 1).
pub(super) fn airstrike_fade_in_alpha(since_ms: i32) -> f32 {
    let x = (since_ms as f32 / AIRSTRIKE_FADE_IN_MS as f32).clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// ET `(origin, angles, opacity)` of a freed plane `t` seconds into its fly-out: it keeps its
/// heading, throttles up and climbs away, then fades out. `None` once it is gone.
pub(super) fn airstrike_flyout_pose(
    f: &AirstrikeFlight,
    t: f32,
) -> Option<(glam::Vec3, glam::Vec3, f32)> {
    let speed = f.velocity.length();
    if !(t.is_finite() && t < AIRSTRIKE_FLYOUT_SECS && speed.is_finite() && speed >= 1.0) {
        return None;
    }
    let t = t.max(0.0);
    let ramp_t = AIRSTRIKE_FLYOUT_RAMP_SECS;
    // `ramp(t) = min(t / R, 1)` and its integral, so position and attitude stay continuous.
    let ramp = (t / ramp_t).min(1.0);
    let ramp_int = if t < ramp_t {
        t * t / (2.0 * ramp_t)
    } else {
        ramp_t / 2.0 + (t - ramp_t)
    };
    let dir = f.velocity / speed;
    let along = speed * (t + AIRSTRIKE_FLYOUT_SPEEDUP * ramp_int);
    let up = speed * AIRSTRIKE_FLYOUT_CLIMB * ramp_int;
    let origin = f.origin + dir * along + glam::Vec3::Z * up;
    // Nose up is negative pitch.
    let pitch = -(AIRSTRIKE_FLYOUT_CLIMB * ramp)
        .atan2(1.0 + AIRSTRIKE_FLYOUT_SPEEDUP * ramp)
        .to_degrees();
    let angles = glam::Vec3::new(f.angles.x + pitch, f.angles.y, f.angles.z);
    let fade = ((t - AIRSTRIKE_FLYOUT_FADE_SECS)
        / (AIRSTRIKE_FLYOUT_SECS - AIRSTRIKE_FLYOUT_FADE_SECS))
        .clamp(0.0, 1.0);
    let alpha = 1.0 - fade * fade * (3.0 - 2.0 * fade);
    Some((origin, angles, alpha))
}

/// `CG_MovePlane`: the plane model with its propeller loop and fade-in; records its flight for
/// the fly-out once the server frees it.
pub(super) fn airstrike_visual<'a>(
    view: &FrameView<'a>,
    e: &SyncedEntity<'_>,
    planes: &mut HashMap<i32, AirstrikeFlight>,
    x: &mut VisualExtras,
) -> Option<(LiveVisualRef<'a>, Quat)> {
    let state = e.state;
    // `CG_MovePlane`: removable, and hidden while `time < 0` (ETGold: except the pre-roll, see
    // `airstrike_plane_drawn`).
    if !view.draw_airstrike_planes || state.is_some_and(|s| !airstrike_plane_drawn(s.time)) {
        return None;
    }
    let axis = e.ent.is_some_and(|e| e.team_num == CgTeam::Axis as i32);
    let (path, plane_scale) = airstrike_plane(view.bsp, axis);
    if plane_scale != glam::Vec3::ZERO {
        x.scale = et_scale_to_bevy(plane_scale);
    }
    let anim = FrameAnim::Loop {
        first: 0,
        count: PROPELLER_FRAMES,
        frame_ms: PROPELLER_FRAME_MS,
        offset: state.map_or(0, |s| s.frame),
        stop_at_end: false,
        hold_last: false,
        restart_token: 0,
    };
    x.frame_anim = Some(anim);
    let now = view.cg_time_ms;
    let first_seen_ms = planes.get(&e.num).map_or(now, |f| f.first_seen_ms);
    planes.insert(
        e.num,
        AirstrikeFlight {
            first_seen_ms,
            last_ms: now,
            origin: e.origin,
            velocity: state.map_or(glam::Vec3::ZERO, |s| s.pos.tr_delta),
            angles: e.angles_deg,
            scale: x.scale,
            anim,
        },
    );
    x.fade = Some(airstrike_fade_in_alpha(now.wrapping_sub(first_seen_ms)));
    Some((LiveVisualRef::model(path), model_rotation(e.angles_deg)))
}

/// Flies the planes the server freed along [`airstrike_flyout_pose`], despawning them once
/// gone.
pub(super) fn fly_out_airstrike_planes(
    commands: &mut Commands,
    flyouts: &mut Vec<AirstrikeFlyout>,
    transforms: &mut Query<(&mut Transform, &mut PvsCluster), With<LiveEntity>>,
    vertex: &mut Query<(&mut VertexModelInstance, &InheritedVisibility)>,
    meshes: &mut Assets<Mesh>,
    now_ms: i32,
    draw: bool,
) {
    flyouts.retain(|flyout| {
        let f = &flyout.flight;
        let t = now_ms.wrapping_sub(f.last_ms) as f32 / 1000.0;
        let pose = airstrike_flyout_pose(f, t).filter(|_| draw);
        let Some((origin, angles, alpha)) = pose else {
            commands.entity(flyout.entity).try_despawn();
            return false;
        };
        let Ok((mut tf, mut pvs)) = transforms.get_mut(flyout.entity) else {
            commands.entity(flyout.entity).try_despawn();
            return false;
        };
        tf.set_if_neq(
            Transform::from_translation(et_to_bevy_pos(origin))
                .with_rotation(model_rotation(angles))
                .with_scale(f.scale),
        );
        commands.entity(flyout.entity).insert(ModelFade(alpha));
        // It leaves the clustered world: never PVS-cull it (depth still occludes it).
        if !pvs.clusters.is_empty() {
            *pvs = PvsCluster::from_clusters(Vec::new());
        }
        if let Ok((mut inst, visible)) = vertex.get_mut(flyout.entity)
            && visible.get()
        {
            inst.animate(f.anim, now_ms, meshes);
        }
        true
    });
}
