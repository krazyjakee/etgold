//! Water interaction routing: bullets crossing water (`CG_Bullet` / `CG_BubbleTrail`) and
//! players breaking the surface (`EV_WATER_TOUCH` / `_LEAVE` / `_UNDER` / `_CLEAR`).

use bevy::prelude::*;
use etgold_physics::ClipMap;
use etgold_physics::contents::{CONTENTS_SOLID, CONTENTS_WATER};

use super::{RoutedVfx, VfxRouteCtx, nearest_player};
use crate::render::coords::et_to_bevy_pos;
use crate::render::splash::{SplashStyle, WaterSplashEvent};
use crate::vfx::particles::{ExplosionKind, SpawnVfxEvent};

/// Where a bullet from `start` to `end` meets water (`CG_Bullet` / `CG_BubbleTrail` water check).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaterCrossing {
    /// Primary water surface point (Z-up), if the path crosses a water surface.
    pub surface: Option<glam::Vec3>,
    /// Outward water surface normal at [`Self::surface`] (Z-up, defaults to `+Z`).
    pub surface_normal: glam::Vec3,
    /// Secondary surface crossing `(point, normal)` when a bullet enters and exits water on its
    /// way to a dry impact (e.g. shooting across a stream or waterfall).
    pub exit_surface: Option<(glam::Vec3, glam::Vec3)>,
    /// Submerged segment for the bubble trail.
    pub bubbles: Option<(glam::Vec3, glam::Vec3)>,
    /// The impact itself is under water: no dry wall mark / sparks (`PS_FX_WATER`).
    pub impact_in_water: bool,
    /// `true` when the bullet exited water into dry air (`start` submerged, `end` dry).
    pub exiting: bool,
}

/// `CG_Bullet` / `CG_BubbleTrail` water handling for a shot `start -> end`.
///
/// Uses `CONTENTS_WATER` (ignoring lava/slime), probes slightly back from `end` so wire-snapped
/// impacts sitting on a submerged riverbed brush still count as underwater, and detects shots
/// that enter and exit water on their way to a dry wall.
#[must_use]
pub fn water_crossing(clip: &ClipMap, start: glam::Vec3, end: glam::Vec3) -> Option<WaterCrossing> {
    if !start.is_finite() || !end.is_finite() {
        return None;
    }
    let delta = end - start;
    let dist = delta.length();
    if dist < 1e-3 {
        return None;
    }
    let dir = delta / dist;
    let in_start = clip.point_contents(start, 0) & CONTENTS_WATER != 0;
    let end_probe = if dist > 4.0 {
        end - dir * 2.0
    } else {
        start.lerp(end, 0.5)
    };
    let in_end_exact = clip.point_contents(end, 0) & CONTENTS_WATER != 0;
    let in_end = in_end_exact || clip.point_contents(end_probe, 0) & CONTENTS_WATER != 0;
    let bubble_end = if in_end_exact { end } else { end_probe };
    let surface_between = |from: glam::Vec3, to: glam::Vec3| {
        let tr = clip.box_trace(
            from,
            to,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            CONTENTS_WATER,
        );
        (!tr.start_solid && tr.fraction < 1.0).then(|| {
            let normal = tr.plane_normal.normalize_or_zero();
            (
                tr.end_pos,
                if normal != glam::Vec3::ZERO {
                    normal
                } else {
                    glam::Vec3::Z
                },
            )
        })
    };
    match (in_start, in_end) {
        (true, true) => Some(WaterCrossing {
            surface: None,
            surface_normal: glam::Vec3::Z,
            exit_surface: None,
            bubbles: Some((start, bubble_end)),
            impact_in_water: true,
            exiting: false,
        }),
        (true, false) => {
            let exit = surface_between(end, start);
            Some(WaterCrossing {
                surface: exit.map(|(p, _)| p),
                surface_normal: exit.map_or(glam::Vec3::Z, |(_, n)| n),
                exit_surface: None,
                bubbles: exit.map(|(p, _)| (start, p)),
                impact_in_water: false,
                exiting: true,
            })
        }
        (false, true) => {
            let entry = surface_between(start, end);
            Some(WaterCrossing {
                surface: entry.map(|(p, _)| p),
                surface_normal: entry.map_or(glam::Vec3::Z, |(_, n)| n),
                exit_surface: None,
                bubbles: entry.map(|(p, _)| (p, bubble_end)),
                impact_in_water: true,
                exiting: false,
            })
        }
        (false, false) => {
            let (entry_pos, entry_normal) = surface_between(start, end)?;
            let exit = surface_between(end, entry_pos);
            let exit_surface = exit.filter(|(p, _)| p.distance_squared(entry_pos) > 12.0 * 12.0);
            Some(WaterCrossing {
                surface: Some(entry_pos),
                surface_normal: entry_normal,
                exit_surface,
                bubbles: exit.map(|(p, _)| (entry_pos, p)),
                impact_in_water: false,
                exiting: false,
            })
        }
    }
}

/// Returns a submerged point (Z-up) inside `CONTENTS_WATER` when an explosion at `origin`
/// (surface normal `normal`) detonated under water — including blasts snapped onto a submerged
/// riverbed or wall. Lava and slime return `None`.
#[must_use]
pub fn underwater_blast_probe(
    clip: &ClipMap,
    origin: glam::Vec3,
    normal: glam::Vec3,
) -> Option<glam::Vec3> {
    if !origin.is_finite() {
        return None;
    }
    let n = if normal.is_finite() {
        normal.normalize_or_zero()
    } else {
        glam::Vec3::ZERO
    };
    let offset = if n != glam::Vec3::ZERO {
        origin + n * 4.0
    } else {
        origin + glam::Vec3::Z * 4.0
    };
    let probes = [origin, offset, origin + glam::Vec3::Z * 4.0];
    // Prefer an open-water point clear of solid geometry so seabed/wall-snapped blasts don't
    // start inside `CONTENTS_SOLID` when tracing upward to the water surface.
    probes
        .into_iter()
        .find(|&p| {
            let c = clip.point_contents(p, 0);
            c & CONTENTS_WATER != 0 && c & CONTENTS_SOLID == 0
        })
        .or_else(|| {
            probes
                .into_iter()
                .find(|&p| clip.point_contents(p, 0) & CONTENTS_WATER != 0)
        })
}

/// Open water surface `(surface_pos, depth)` (Z-up) directly above a submerged point `origin`,
/// searching up to `max_height` units without passing through a solid ceiling. Returns `None`
/// when the column is capped by solid geometry under water or stays submerged past `max_height`.
#[must_use]
pub fn water_surface_above(
    clip: &ClipMap,
    origin: glam::Vec3,
    max_height: f32,
) -> Option<(glam::Vec3, f32)> {
    if !origin.is_finite() || !max_height.is_finite() || max_height <= 0.0 {
        return None;
    }
    let ceiling_target = origin + glam::Vec3::Z * max_height;
    let solid = clip.box_trace(
        origin,
        ceiling_target,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        CONTENTS_SOLID,
    );
    let top = if solid.start_solid {
        return None;
    } else if solid.fraction < 1.0 {
        if solid.end_pos.z <= origin.z + 2.0 {
            return None;
        }
        solid.end_pos - glam::Vec3::Z * 1.0
    } else {
        ceiling_target
    };
    if clip.point_contents(top, 0) & CONTENTS_WATER != 0 {
        return None;
    }
    let surface = water_surface_in_column(clip, top, origin)?;
    let depth = (surface.z - origin.z).max(0.0);
    Some((surface, depth))
}

/// Open water surface `(surface_pos, height)` (Z-up) directly below a dry explosion `origin`
/// within `max_dist`, provided no solid floor sits between the blast and the water.
#[must_use]
pub fn water_surface_below(
    clip: &ClipMap,
    origin: glam::Vec3,
    max_dist: f32,
) -> Option<(glam::Vec3, f32)> {
    if !origin.is_finite() || !max_dist.is_finite() || max_dist <= 0.0 {
        return None;
    }
    let bottom = origin - glam::Vec3::Z * max_dist;
    let tr = clip.box_trace(
        origin,
        bottom,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        CONTENTS_WATER | CONTENTS_SOLID,
    );
    if tr.start_solid || tr.fraction >= 1.0 || tr.contents & CONTENTS_WATER == 0 {
        return None;
    }
    let height = (origin.z - tr.end_pos.z).max(0.0);
    Some((tr.end_pos, height))
}

/// Realistic bullet / small-projectile water splash at `surface` (Z-up): vertical Worthington
/// droplet plume, directional spray crown, fine mist, entrained bubbles, and locally-lit
/// feathered foam + staggered ripple trains on the water surface.
pub fn route_bullet_water_splash(
    vfx: &mut Vec<SpawnVfxEvent>,
    splashes: &mut Vec<WaterSplashEvent>,
    surface: glam::Vec3,
    surface_normal: glam::Vec3,
    shot_dir: glam::Vec3,
    scale: f32,
) {
    let s = if scale.is_finite() {
        scale.clamp(0.35, 2.5)
    } else {
        1.0
    };
    let pos = et_to_bevy_pos(surface);
    let normal = et_to_bevy_pos(surface_normal).normalize_or(Vec3::Y);
    let dir = et_to_bevy_pos(shot_dir).normalize_or_zero();
    vfx.push(SpawnVfxEvent::WaterBulletSplash {
        pos,
        normal,
        dir,
        scale: s,
    });
    let ripple =
        |style: SplashStyle, radius: f32, duration_sec: f32, alpha: f32, delay_sec: f32| {
            WaterSplashEvent {
                pos,
                normal,
                radius,
                duration_sec,
                color: [0.9, 0.95, 1.0, alpha],
                style,
                delay_sec,
            }
        };
    splashes.push(ripple(
        SplashStyle::Foam,
        8.5 * s,
        0.6 + 0.15 * s,
        0.42,
        0.0,
    ));
    splashes.push(ripple(
        SplashStyle::Ripples,
        26.0 * s,
        1.0 + 0.2 * s,
        0.42,
        0.0,
    ));
    splashes.push(ripple(
        SplashStyle::Ripples,
        20.0 * s,
        1.1 + 0.2 * s,
        0.26,
        0.16,
    ));
}

/// Towering surface geyser, wide droplet crown, mist, churning foam boil and multi-wave
/// concentric ripple trains on the water surface (`surface`, Z-up) above an underwater or
/// near-surface explosion (`distance` is submersion depth or height above the waterline).
pub(super) fn route_blast_water_splash(
    routed: &mut RoutedVfx,
    surface: glam::Vec3,
    radius: f32,
    kind: ExplosionKind,
    distance: f32,
    submerged: bool,
) {
    let base_scale = (radius / 128.0).clamp(0.5, 2.5) * kind.scale_factor();
    let atten = if submerged {
        (1.0 - distance / (radius * 4.5).max(128.0)).clamp(0.4, 1.0)
    } else {
        (1.0 - distance / (radius * 0.5).max(32.0)).clamp(0.25, 0.85)
    };
    let intensity = (base_scale * atten * if submerged { 1.15 } else { 0.8 }).clamp(0.4, 2.5);
    let pos = et_to_bevy_pos(surface);
    routed.vfx.push(SpawnVfxEvent::WaterBlastPlume {
        pos,
        normal: Vec3::Y,
        intensity,
    });
    let foam_radius = (34.0 + 38.0 * intensity).clamp(24.0, 150.0);
    let ripple_radius = (78.0 + 68.0 * intensity).clamp(56.0, 280.0);
    let duration = 1.8 + 0.65 * intensity;
    routed.splashes.push(surface_ripples(
        surface,
        SplashStyle::Foam,
        foam_radius,
        1.7 + 0.7 * intensity,
        (0.42 + 0.12 * intensity).min(0.62),
        0.0,
    ));
    routed.splashes.push(surface_ripples(
        surface,
        SplashStyle::Ripples,
        ripple_radius,
        duration,
        0.54,
        0.0,
    ));
    routed.splashes.push(surface_ripples(
        surface,
        SplashStyle::Ripples,
        ripple_radius * 0.84,
        duration + 0.2,
        0.40,
        0.26,
    ));
    routed.splashes.push(surface_ripples(
        surface,
        SplashStyle::Ripples,
        ripple_radius * 0.68,
        duration + 0.4,
        0.28,
        0.58,
    ));
    if kind.is_major() || intensity >= 1.35 {
        routed.splashes.push(surface_ripples(
            surface,
            SplashStyle::Ripples,
            ripple_radius * 0.54,
            duration + 0.55,
            0.20,
            0.94,
        ));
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
