//! Water interaction routing: bullets crossing water (`CG_Bullet` / `CG_BubbleTrail`) and
//! players breaking the surface (`EV_WATER_TOUCH` / `_LEAVE` / `_UNDER` / `_CLEAR`).

use bevy::prelude::*;
use etgold_physics::ClipMap;
use etgold_physics::contents::{CONTENTS_WATER, MASK_WATER};

use super::{RoutedVfx, VfxRouteCtx, nearest_player};
use crate::render::coords::et_to_bevy_pos;
use crate::render::splash::{SplashStyle, WaterSplashEvent};
use crate::vfx::particles::SpawnVfxEvent;

/// Where a bullet from `start` to `end` meets water (`CG_Bullet` water check).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaterCrossing {
    /// Water surface point (Z-up), if the path crosses the surface.
    pub surface: Option<glam::Vec3>,
    /// Submerged segment for the bubble trail.
    pub bubbles: Option<(glam::Vec3, glam::Vec3)>,
    /// The impact itself is under water: no wall mark / sparks (`PS_FX_WATER`).
    pub impact_in_water: bool,
}

/// `CG_Bullet` / `CG_BubbleTrail` water handling for a shot `start -> end`.
#[must_use]
pub fn water_crossing(clip: &ClipMap, start: glam::Vec3, end: glam::Vec3) -> Option<WaterCrossing> {
    let in_start = clip.point_contents(start, 0) & CONTENTS_WATER != 0;
    let in_end = clip.point_contents(end, 0) & CONTENTS_WATER != 0;
    let surface_between = |from: glam::Vec3, to: glam::Vec3| {
        let tr = clip.box_trace(from, to, glam::Vec3::ZERO, glam::Vec3::ZERO, 0, MASK_WATER);
        (tr.fraction < 1.0).then_some(tr.end_pos)
    };
    match (in_start, in_end) {
        (true, true) => Some(WaterCrossing {
            surface: None,
            bubbles: Some((start, end)),
            impact_in_water: true,
        }),
        (true, false) => {
            let surface = surface_between(end, start);
            Some(WaterCrossing {
                surface,
                bubbles: surface.map(|s| (start, s)),
                impact_in_water: false,
            })
        }
        (false, true) => {
            let surface = surface_between(start, end);
            Some(WaterCrossing {
                surface,
                bubbles: surface.map(|s| (s, end)),
                impact_in_water: true,
            })
        }
        (false, false) => None,
    }
}

pub(super) fn splash(pos: glam::Vec3, radius: f32, duration_sec: f32) -> WaterSplashEvent {
    WaterSplashEvent {
        pos: et_to_bevy_pos(pos),
        normal: Vec3::Y,
        radius,
        duration_sec,
        color: [0.85, 0.92, 1.0, 0.8],
        style: SplashStyle::Ring,
        delay_sec: 0.0,
    }
}

/// `playerMins[2]`: the feet sit this far below a player's origin.
pub(super) const PLAYER_FEET_Z: f32 = -24.0;
/// `playerMaxs[2]`: the top of a standing player's hull above its origin.
const PLAYER_HEAD_Z: f32 = 48.0;
/// Typical eye height above a player's origin (between standing and crouched `viewheight`).
pub(super) const PLAYER_EYE_Z: f32 = 32.0;
/// `CGameVfxEvent::scale` below this on `VfxKind::WaterEnter` / `WaterExit` is the head crossing
/// the surface (`0.5`) rather than the feet (`1.0`).
const WATER_HEAD_EVENT_SCALE_MAX: f32 = 0.75;
/// Speed (units / second) at which a body hits the water with intensity `1.0`: about a running
/// jump.
const SPLASH_REFERENCE_SPEED: f32 = 420.0;

/// First water surface (Z-up) met going straight down from `top` to `bottom`; `None` when
/// `top` is already under water or the column is dry. Lava and slime do not count: they get no
/// white-water splash.
fn water_surface_in_column(
    clip: &ClipMap,
    top: glam::Vec3,
    bottom: glam::Vec3,
) -> Option<glam::Vec3> {
    let tr = clip.box_trace(
        top,
        bottom,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        CONTENTS_WATER,
    );
    (!tr.start_solid && tr.fraction < 1.0).then_some(tr.end_pos)
}

/// Water surface (Z-up) that a player at `origin` moving at `velocity` is breaking: the one
/// crossing their hull or, for a player who just stepped or jumped clear of the water, the one
/// they left behind (a short way back along their travel, or below their feet). `None` when the
/// player is completely under water or nowhere near any.
#[must_use]
pub fn player_water_surface(
    clip: &ClipMap,
    origin: glam::Vec3,
    velocity: glam::Vec3,
) -> Option<glam::Vec3> {
    let top = glam::Vec3::Z * (PLAYER_HEAD_Z + 8.0);
    let feet = glam::Vec3::Z * (PLAYER_FEET_Z - 16.0);
    if clip.point_contents(origin + top, 0) & CONTENTS_WATER != 0 {
        return None;
    }
    if let Some(surface) = water_surface_in_column(clip, origin + top, origin + feet) {
        return Some(surface);
    }
    // Walked up out of the shallows: the waterline is just behind.
    let back = glam::Vec3::new(velocity.x, velocity.y, 0.0).normalize_or_zero() * 28.0;
    if back != glam::Vec3::ZERO
        && let Some(surface) =
            water_surface_in_column(clip, origin - back + top, origin - back + feet)
    {
        return Some(surface);
    }
    // Jumped clear: the water is still below.
    water_surface_in_column(
        clip,
        origin + feet,
        origin + glam::Vec3::Z * (PLAYER_FEET_Z - 72.0),
    )
}

/// How hard a body moving at `velocity` (Z-up, units / second) breaks the surface on the way
/// in: `0.25` for wading in, about `1.0` for a running jump, up to `2.0` for a long fall.
/// Falling counts in full; running in only glances the surface.
#[must_use]
pub fn water_entry_intensity(velocity: glam::Vec3) -> f32 {
    if !velocity.is_finite() {
        return 0.25;
    }
    let falling = (-velocity.z).max(0.0);
    let running = velocity.truncate().length();
    ((falling + 0.45 * running) / SPLASH_REFERENCE_SPEED).clamp(0.25, 2.0)
}

/// How much water a body moving at `velocity` (Z-up, units / second) drags up on the way out:
/// `0.2` for walking out of the shallows up to `1.2` for leaping clear.
#[must_use]
pub fn water_exit_intensity(velocity: glam::Vec3) -> f32 {
    if !velocity.is_finite() {
        return 0.2;
    }
    let rising = velocity.z.max(0.0);
    let running = velocity.truncate().length();
    ((rising + 0.6 * running) / SPLASH_REFERENCE_SPEED).clamp(0.2, 1.2)
}

/// A soft ripple train or foam patch on the water at `surface` (Z-up).
fn surface_ripples(
    surface: glam::Vec3,
    style: SplashStyle,
    radius: f32,
    duration_sec: f32,
    alpha: f32,
    delay_sec: f32,
) -> WaterSplashEvent {
    WaterSplashEvent {
        pos: et_to_bevy_pos(surface),
        normal: Vec3::Y,
        radius,
        duration_sec,
        color: [0.9, 0.95, 1.0, alpha],
        style,
        delay_sec,
    }
}

/// Routes a player's body breaking a water surface (`VfxKind::WaterEnter` / `WaterExit`,
/// `exit` for the latter): spray sized by how fast the body is moving, ripple trains and a foam
/// patch spreading on the surface, and water running off the body once it is out.
///
/// The first-person viewer never gets particles on top of the camera: no centre jet when their
/// feet go in, nothing at all at eye level when their head crosses the surface, and no drips
/// off a body they cannot see.
pub(super) fn route_water_transition(
    routed: &mut RoutedVfx,
    ctx: &VfxRouteCtx<'_>,
    ev: &etgold_cgame::CGameVfxEvent,
    exit: bool,
) {
    let head = ev.scale < WATER_HEAD_EVENT_SCALE_MAX;
    let player = nearest_player(ctx, ev.origin).map(|e| match e {
        Some(e) => (e.number, e.velocity, false),
        None => (ctx.local.client_num, ctx.local.velocity, true),
    });
    let velocity = player.map_or(glam::Vec3::ZERO, |(_, v, _)| v);
    let own_view = player.is_some_and(|(_, _, local)| local) && ctx.local.first_person;
    let mut k = if exit {
        water_exit_intensity(velocity)
    } else {
        water_entry_intensity(velocity)
    };
    if head {
        // The feet already broke the surface; the head only disturbs it again.
        k *= 0.55;
    }

    let surface = match ctx.clip {
        Some(clip) => player_water_surface(clip, ev.origin, velocity),
        // No collision map: assume the surface is level with whatever just crossed it.
        None => Some(ev.origin + glam::Vec3::Z * if head { PLAYER_EYE_Z } else { PLAYER_FEET_Z }),
    };
    // No water surface in reach (deep under water, or the liquid is lava / slime): nothing to
    // splash.
    let Some(surface) = surface else {
        return;
    };
    if !(head && own_view) {
        routed.vfx.push(SpawnVfxEvent::WaterSplash {
            pos: et_to_bevy_pos(surface),
            vel: et_to_bevy_pos(velocity),
            intensity: k,
            exit,
            around_viewer: own_view,
        });
    }
    // Leaving drags less water about than plunging in, and the head less than the body.
    let reach = if exit { 0.7 } else { 1.0 } * if head { 0.7 } else { 1.0 };
    let radius = (34.0 + 46.0 * k) * reach;
    let duration = 1.3 + 0.7 * k;
    let ripples = |radius: f32, alpha: f32, delay: f32| {
        surface_ripples(
            surface,
            SplashStyle::Ripples,
            radius,
            duration,
            alpha,
            delay,
        )
    };
    routed.splashes.push(surface_ripples(
        surface,
        SplashStyle::Foam,
        (14.0 + 16.0 * k) * reach,
        0.9 + 0.5 * k,
        (0.26 + 0.14 * k).min(0.5) * reach,
        0.0,
    ));
    routed.splashes.push(ripples(radius, 0.45 * reach, 0.0));
    routed
        .splashes
        .push(ripples(radius * 0.8, 0.3 * reach, 0.28));
    if !exit && !head && k >= 0.9 {
        routed.splashes.push(ripples(radius * 0.65, 0.2, 0.6));
    }

    // Water keeps running off a body for a moment after it comes out.
    if exit
        && !own_view
        && let Some((entity_num, ..)) = player
    {
        let (height, duration_sec, rate) = if head {
            (PLAYER_EYE_Z - 2.0, 0.9, 16.0)
        } else {
            (4.0, 1.4 + 0.6 * k, 22.0 + 14.0 * k)
        };
        routed.vfx.push(SpawnVfxEvent::WaterDrips {
            pos: et_to_bevy_pos(ev.origin),
            vel: et_to_bevy_pos(velocity),
            follow: Some(entity_num),
            offset: Vec3::Y * height,
            duration_sec,
            rate,
        });
    }
}
