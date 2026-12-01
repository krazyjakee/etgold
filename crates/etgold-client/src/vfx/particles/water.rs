//! Bodies breaking the water surface: splash crowns, rebound jets and entrained bubbles on the
//! way in, drips running off a body on the way out.

use bevy_hanabi::{EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings};

use super::pools::{BurstArchetype, BurstEmitter};
use super::*;
use crate::bridge::ClientGameSession;
use crate::render::coords::et_to_bevy_pos;
use crate::vfx::particle_lighting::{LitParticleEmitter, LitParticleKind, PARTICLE_LIGHT_PROP};
use etgold_cgame::CGameModule;

/// Keeps a continuous emitter riding player entity `entity_num` (`offset` from its origin, Bevy
/// space) while it lives, e.g. the drips of a body that just left the water.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct FollowPlayerVfx {
    pub entity_num: i32,
    pub offset: Vec3,
}

/// Share of the body's own velocity its drips leave with.
const DRIP_INHERIT_VELOCITY: f32 = 0.85;

/// Vertical stretch of the drip emitter volume (a standing body is taller than it is wide).
const DRIP_VOLUME_STRETCH: f32 = 1.7;

/// `drift` property of a drip emitter for a body moving at `vel` (Bevy space), undoing the
/// emitter's vertical stretch so the drips leave at the body's real speed.
fn drip_drift(vel: Vec3) -> Vec3 {
    if !vel.is_finite() {
        return Vec3::ZERO;
    }
    let v = vel.clamp_length_max(600.0) * DRIP_INHERIT_VELOCITY;
    Vec3::new(v.x, v.y / DRIP_VOLUME_STRETCH, v.z)
}

/// [`SpawnVfxEvent::WaterSplash`]: a crown of droplets and mist where a body broke the surface
/// at `pos`, plus a rebound jet and entrained bubbles on hard entries.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_water_splash(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    presets: &VfxEffectPresets,
    decor_seq: &mut u32,
    pos: Vec3,
    vel: Vec3,
    intensity: f32,
    (exit, around_viewer): (bool, bool),
) {
    if !pos.is_finite() {
        return;
    }
    let k = if intensity.is_finite() {
        intensity.clamp(0.1, 2.0)
    } else {
        0.5
    };
    // The crown leans the way the body is travelling (more so on the way out,
    // when the body drags the water along with it).
    let travel = if vel.is_finite() {
        Vec3::new(vel.x, 0.0, vel.z)
    } else {
        Vec3::ZERO
    };
    let lean = (travel / 700.0).clamp_length_max(if exit { 0.55 } else { 0.4 });
    let rot = Quat::from_rotation_arc(Vec3::Y, (Vec3::Y + lean).normalize_or(Vec3::Y));
    let surface = Transform::from_translation(pos + Vec3::Y);
    let (spray_count, spray_scale, mist_count) = if exit {
        (8.0 + 14.0 * k, 0.4 + 0.3 * k, 1.0 + 3.0 * k)
    } else {
        (16.0 + 44.0 * k, 0.55 + 0.5 * k, 2.0 + 5.0 * k)
    };
    bursts.emit(
        commands,
        BurstArchetype::WaterSpray,
        presets.fx.water_spray.clone(),
        spray_count,
        256,
        surface
            .with_rotation(rot)
            .with_scale(Vec3::splat(spray_scale)),
    );
    bursts.emit(
        commands,
        BurstArchetype::WaterMist,
        presets.fx.water_mist.clone(),
        mist_count,
        64,
        surface.with_scale(Vec3::splat(0.6 + 0.5 * k)),
    );
    if exit {
        return;
    }
    // Hard entries close the cavity behind the body: a jet rebounds straight up.
    if k >= 0.75 && !around_viewer {
        bursts.emit(
            commands,
            BurstArchetype::WaterColumn,
            presets.fx.water_column.clone(),
            4.0 + 9.0 * k,
            96,
            surface.with_scale(Vec3::splat(0.5 + 0.45 * k)),
        );
    }
    // Air dragged under with the body rises back as bubbles; they pop at the
    // surface (and at once where the water is too shallow to hold them).
    if k >= 0.5 {
        let bubbles = scaled_burst_count(3.0 + 7.0 * k, bursts.quality, 24) as u32;
        for _ in 0..bubbles {
            *decor_seq = decor_seq.wrapping_add(1);
            let (h1, h2, h3) = hash3(*decor_seq);
            let angle = h1 * std::f32::consts::TAU;
            let ring = (3.0 + 13.0 * h2) * (0.6 + 0.4 * k);
            let depth = 6.0 + h3 * (12.0 + 26.0 * k);
            let at = pos + Vec3::new(angle.cos() * ring, -depth, angle.sin() * ring);
            spawn_bubble(
                commands,
                presets,
                at,
                0.35 + 0.6 * h2,
                UnderwaterBubble {
                    rise_speed: 26.0 + 26.0 * h1,
                    wobble_phase: angle,
                    wobble_amp: 5.0 + 5.0 * h3,
                },
                0.7 + 0.9 * h2,
            );
        }
    }
}

/// A [`SpawnVfxEvent::WaterDrips`] emitter.
pub(super) struct WaterDrips {
    pub(super) at: Vec3,
    pub(super) vel: Vec3,
    pub(super) follow: Option<FollowPlayerVfx>,
    pub(super) duration_sec: f32,
    pub(super) rate: f32,
}

/// Spawns a drip emitter shedding `rate` drips per second for `duration_sec`; `None` for a
/// non-finite position.
pub(super) fn spawn_water_drips(
    commands: &mut Commands,
    presets: &VfxEffectPresets,
    quality: VfxQuality,
    drips: WaterDrips,
) -> Option<Entity> {
    if !drips.at.is_finite() {
        return None;
    }
    let duration = if drips.duration_sec.is_finite() {
        drips.duration_sec.clamp(0.2, 4.0)
    } else {
        1.0
    };
    let rate = if drips.rate.is_finite() {
        drips.rate.clamp(2.0, 60.0)
    } else {
        20.0
    };
    let props = EffectProperties::default().with_properties([
        ("drift".to_owned(), drip_drift(drips.vel).into()),
        (PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into()),
    ]);
    // One cycle shedding the whole count evenly over `duration`.
    let spawner = SpawnerSettings::new(
        scaled_burst_count(rate * duration, quality, 128).into(),
        duration.into(),
        duration.into(),
        1,
    );
    let mut ec = commands.spawn((
        ParticleEffect::new(presets.fx.water_drips.clone()),
        EffectSpawner::new(&spawner),
        props,
        Transform::from_translation(drips.at).with_scale(Vec3::new(1.0, DRIP_VOLUME_STRETCH, 1.0)),
        EphemeralVfx {
            remaining_sec: duration + 0.7,
        },
        LitParticleEmitter::new(LitParticleKind::DustOrDebris),
    ));
    if let Some(follow) = drips.follow {
        ec.insert(follow);
    }
    Some(ec.id())
}

/// Moves [`FollowPlayerVfx`] emitters with the player they ride (the predicted local player or
/// an interpolated remote one) and hands their drips the player's current velocity. An emitter
/// whose player left the snapshot stays where it was.
pub fn follow_player_vfx_system(
    session: Option<Res<ClientGameSession>>,
    mut followers: Query<(
        &FollowPlayerVfx,
        &mut Transform,
        Option<&mut EffectProperties>,
    )>,
) {
    if followers.is_empty() {
        return;
    }
    let Some(session) = session.as_deref() else {
        return;
    };
    let ps = session.cgame.prediction.predicted_player_state();
    let entities = session.cgame.interpolated_entities();
    for (follow, mut tf, props) in &mut followers {
        let (origin, velocity) = if follow.entity_num == ps.client_num {
            (ps.origin, ps.velocity)
        } else if let Some(ent) = entities.iter().find(|e| e.number == follow.entity_num) {
            (ent.origin, ent.velocity)
        } else {
            continue;
        };
        let pos = et_to_bevy_pos(origin) + follow.offset;
        if !pos.is_finite() {
            continue;
        }
        if tf.translation != pos {
            tf.translation = pos;
        }
        if let Some(props) = props {
            let drift = drip_drift(et_to_bevy_pos(velocity));
            let _ = EffectProperties::set_if_changed(props, "drift", drift.into());
        }
    }
}
