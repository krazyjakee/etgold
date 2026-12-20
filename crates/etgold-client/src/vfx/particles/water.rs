//! Water surface and underwater combat VFX: player entry/exit crowns, drips and bubbles,
//! bullet water plumes and spray, underwater explosions (quenched flame + rising bubble column),
//! and towering surface water geysers above submerged blasts.

use bevy_hanabi::{
    EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};

use super::pools::{BubbleEmitter, BurstArchetype, BurstEmitter, TransientVfxRings};
use super::spawn::{SmokeBurstCtx, spawn_sorted_smoke_burst, spawn_tinted_burst};
use super::*;
use crate::bridge::ClientGameSession;
use crate::render::coords::et_to_bevy_pos;
use crate::vfx::effects::tint_value;
use crate::vfx::lights::{CombatLightKind, EXPLOSION_DECAY_SEC, SpawnCombatLightEvent};
use crate::vfx::particle_lighting::{LitParticleEmitter, LitParticleKind, PARTICLE_LIGHT_PROP};
use crate::vfx::sorted_smoke::SortedSmokeEmitter;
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
    bubble_emitter: &mut BubbleEmitter<'_, '_, '_>,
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
            bubble_emitter.emit(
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

/// [`SpawnVfxEvent::WaterBulletSplash`]: crisp vertical Worthington water plume, directional
/// droplet crown, fine spray mist and tiny entrained entry bubbles where a bullet pierces water.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_bullet_water_splash(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    bubble_emitter: &mut BubbleEmitter<'_, '_, '_>,
    presets: &VfxEffectPresets,
    decor_seq: &mut u32,
    pos: Vec3,
    normal: Vec3,
    dir: Vec3,
    scale: f32,
) {
    if !pos.is_finite() {
        return;
    }
    let s = if scale.is_finite() {
        scale.clamp(0.35, 2.5)
    } else {
        1.0
    };
    let up = if normal.is_finite() {
        normal.normalize_or(Vec3::Y)
    } else {
        Vec3::Y
    };
    // Glancing shots kick spray forward along the water surface; steep shots pop straight up.
    let travel = if dir.is_finite() {
        dir.normalize_or_zero()
    } else {
        Vec3::ZERO
    };
    let tangent = travel - up * travel.dot(up);
    let plume_rot = Quat::from_rotation_arc(Vec3::Y, (up + tangent * 0.32).normalize_or(up));
    let crown_rot = Quat::from_rotation_arc(Vec3::Y, (up + tangent * 0.45).normalize_or(up));
    let surface = Transform::from_translation(pos + up * 0.75);

    bursts.emit(
        commands,
        BurstArchetype::WaterBulletPlume,
        presets.fx.water_bullet_plume.clone(),
        11.0 * s,
        96,
        surface
            .with_rotation(plume_rot)
            .with_scale(Vec3::splat(0.72 + 0.34 * s)),
    );
    bursts.emit(
        commands,
        BurstArchetype::WaterSpray,
        presets.fx.water_spray.clone(),
        16.0 * s,
        256,
        surface
            .with_rotation(crown_rot)
            .with_scale(Vec3::splat(0.32 + 0.16 * s)),
    );
    bursts.emit(
        commands,
        BurstArchetype::WaterMist,
        presets.fx.water_mist.clone(),
        2.0 + 1.5 * s,
        64,
        surface.with_scale(Vec3::splat(0.32 + 0.16 * s)),
    );

    // A few tiny bubbles dragged under right at the entry cavity (pop at once if too shallow).
    let bubbles = scaled_burst_count(2.0 + 1.5 * s, bursts.quality, 6) as u32;
    let right = if up.y.abs() < 0.9 {
        up.cross(Vec3::Y).normalize_or(Vec3::X)
    } else {
        up.cross(Vec3::X).normalize_or(Vec3::Z)
    };
    let forward = up.cross(right).normalize_or(Vec3::Z);
    for _ in 0..bubbles {
        *decor_seq = decor_seq.wrapping_add(1);
        let (h1, h2, h3) = hash3(*decor_seq);
        let angle = h1 * std::f32::consts::TAU;
        let ring = (1.5 + 4.5 * h2) * s.min(1.5);
        let depth = 4.0 + h3 * 10.0;
        let at = pos + (right * angle.cos() + forward * angle.sin()) * ring - up * depth;
        bubble_emitter.emit(
            commands,
            presets,
            at,
            0.22 + 0.28 * h2,
            UnderwaterBubble {
                rise_speed: 24.0 + 22.0 * h1,
                wobble_phase: angle,
                wobble_amp: 3.5 + 3.5 * h3,
            },
            0.55 + 0.55 * h2,
        );
    }
}

/// [`SpawnVfxEvent::WaterBlastPlume`]: towering vertical water geyser, wide droplet crown, central
/// rebound column and hanging sea-spray mist erupting on the surface above an underwater blast.
pub(super) fn emit_water_blast_plume(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    presets: &VfxEffectPresets,
    pos: Vec3,
    normal: Vec3,
    intensity: f32,
) {
    if !pos.is_finite() {
        return;
    }
    let k = if intensity.is_finite() {
        intensity.clamp(0.35, 2.6)
    } else {
        1.0
    };
    let up = if normal.is_finite() {
        normal.normalize_or(Vec3::Y)
    } else {
        Vec3::Y
    };
    let surface = Transform::from_translation(pos + up * 1.5)
        .with_rotation(Quat::from_rotation_arc(Vec3::Y, up));

    bursts.emit(
        commands,
        BurstArchetype::WaterBlastPlume,
        presets.fx.water_blast_plume.clone(),
        26.0 + 30.0 * k,
        192,
        surface.with_scale(Vec3::splat(0.62 + 0.38 * k)),
    );
    bursts.emit(
        commands,
        BurstArchetype::WaterSpray,
        presets.fx.water_spray.clone(),
        36.0 + 44.0 * k,
        256,
        surface.with_scale(Vec3::splat(0.85 + 0.52 * k)),
    );
    bursts.emit(
        commands,
        BurstArchetype::WaterColumn,
        presets.fx.water_column.clone(),
        8.0 + 10.0 * k,
        96,
        surface.with_scale(Vec3::splat(0.68 + 0.38 * k)),
    );
    bursts.emit(
        commands,
        BurstArchetype::WaterMist,
        presets.fx.water_mist.clone(),
        6.0 + 8.0 * k,
        64,
        surface.with_scale(Vec3::splat(1.15 + 0.72 * k)),
    );
}

/// [`SpawnVfxEvent::BoatWakeSpray`]: crisp directional sea spray and fine mist kicked outward
/// off a moving boat's bow cheeks or stern propeller wash.
pub(super) fn emit_boat_wake_spray(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    presets: &VfxEffectPresets,
    pos: Vec3,
    vel: Vec3,
    outward: Vec3,
    intensity: f32,
) {
    if !pos.is_finite() {
        return;
    }
    let k = if intensity.is_finite() {
        intensity.clamp(0.1, 1.5)
    } else {
        0.4
    };
    let out_dir = if outward.is_finite() {
        Vec3::new(outward.x, 0.0, outward.z).normalize_or_zero()
    } else {
        Vec3::ZERO
    };
    let travel = if vel.is_finite() {
        Vec3::new(vel.x, 0.0, vel.z)
    } else {
        Vec3::ZERO
    };
    // Lean droplets outward away from the hull cheek and slightly aft with boat motion so spray
    // arcs cleanly into the air without blowing back across the cockpit.
    let lean = (out_dir * (0.55 + 0.25 * k) + (travel / 900.0).clamp_length_max(0.28))
        .clamp_length_max(0.85);
    let spray_rot = Quat::from_rotation_arc(Vec3::Y, (Vec3::Y + lean).normalize_or(Vec3::Y));
    let surface = Transform::from_translation(pos + Vec3::Y * 1.5);

    bursts.emit(
        commands,
        BurstArchetype::WaterSpray,
        presets.fx.water_spray.clone(),
        3.5 + 7.5 * k,
        256,
        surface
            .with_rotation(spray_rot)
            .with_scale(Vec3::splat(0.28 + 0.26 * k)),
    );
    bursts.emit(
        commands,
        BurstArchetype::WaterMist,
        presets.fx.water_mist.clone(),
        1.0 + 2.0 * k,
        64,
        surface.with_scale(Vec3::splat(0.40 + 0.34 * k)),
    );
}

/// Parameters for [`emit_underwater_explosion`].
pub(super) struct UnderwaterBlast {
    pub(super) pos: Vec3,
    pub(super) radius: f32,
    pub(super) kind: ExplosionKind,
    pub(super) surface_y: Option<f32>,
}

/// [`SpawnVfxEvent::UnderwaterExplosion`]: brief quenched flame flash, pale-aqua cavitation
/// shockwave, dense rising GPU bubble plume, frothy ocean foam cloud, wobbling 3D bubbles that
/// rise and pop at the surface, and a water-filtered blast light.
#[allow(clippy::too_many_arguments)]
pub(super) fn emit_underwater_explosion(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    smoke_ctx: &mut SmokeBurstCtx<'_>,
    bubble_emitter: &mut BubbleEmitter<'_, '_, '_>,
    rings: &mut TransientVfxRings,
    presets: &VfxEffectPresets,
    eff_quality: VfxQuality,
    depth_material: Option<&EffectMaterial>,
    light_writer: &mut MessageWriter<SpawnCombatLightEvent>,
    decor_seq: &mut u32,
    blast: UnderwaterBlast,
) {
    if !blast.pos.is_finite() {
        return;
    }
    let radius = if blast.radius.is_finite() {
        blast.radius.clamp(32.0, 1024.0)
    } else {
        128.0
    };
    let kind_scale = blast.kind.scale_factor();
    let scale = (radius / 128.0).clamp(0.45, 3.0) * kind_scale;
    let surface_y = blast.surface_y.filter(|sy| sy.is_finite());
    let depth = surface_y.map(|sy| (sy - blast.pos.y).max(0.0));
    let submersion = depth.map_or(1.0, |d| (d / 48.0).clamp(0.0, 1.0));

    // Brief quenched flash + depth-sorted core cavity & pale-aqua cavitation shockwave ring
    // (routed through `SortedSmokePool` so underwater blasts never suffer unsorted Hanabi flicker).
    let flash_scale = scale * (0.62 - 0.22 * submersion);
    bursts.emit_with(
        commands,
        BurstArchetype::ExplosionFlash,
        if depth_material.is_some() {
            presets.explosion_flash_soft_depth.clone()
        } else {
            presets.explosion_flash.clone()
        },
        1.0,
        16,
        Transform::from_translation(blast.pos).with_scale(Vec3::splat(flash_scale)),
        depth_material,
        None,
    );
    *decor_seq = decor_seq.wrapping_add(1);
    let (staged_water, staged_life) = crate::vfx::explosions::build_underwater_blast_particles(
        blast.pos,
        scale,
        submersion,
        eff_quality,
        depth_material.is_some(),
        *decor_seq,
    );
    if !staged_water.is_empty() {
        spawn_sorted_smoke_burst(
            commands,
            smoke_ctx,
            &mut rings.tinted,
            SortedSmokeEmitter::staged_burst(staged_water),
            Transform::from_translation(blast.pos),
            depth_material.is_some(),
            staged_life,
            LitParticleKind::DustOrDebris,
        );
    }

    // Dense turbulent rising bubble plume clamped to the waterline depth so bubbles do not rise
    // out into the air above shallow water.
    let bubble_life_scale = depth.map_or(1.15, |d| ((d + 16.0) / 145.0).clamp(0.24, 1.45));
    let bubble_count = scaled_burst_count(105.0 + 75.0 * kind_scale, bursts.quality, 384);
    let bubble_props = EffectProperties::default().with_properties([
        ("life".to_owned(), bubble_life_scale.into()),
        (PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into()),
    ]);
    spawn_tinted_burst(
        commands,
        &mut rings.tinted,
        presets.fx.underwater_blast_bubbles.clone(),
        None,
        None,
        bubble_count,
        Transform::from_translation(blast.pos)
            .with_scale(Vec3::splat((0.72 + 0.32 * scale).clamp(0.65, 1.8))),
        bubble_props,
        3.0 * bubble_life_scale + 0.2,
        Some(LitParticleKind::DustOrDebris),
    );

    // Volumetric frothy ocean bubble/foam cloud rising through the water column.
    let foam_life = depth.map_or(2.2, |d| ((d + 18.0) / 52.0).clamp(0.6, 2.6));
    let foam_count = scaled_burst_count(14.0 + 8.0 * kind_scale, bursts.quality, 48).round() as u32;
    spawn_sorted_smoke_burst(
        commands,
        smoke_ctx,
        &mut rings.tinted,
        SortedSmokeEmitter::smoke_puff_burst(
            foam_count,
            tint_value(Color::srgba(0.76, 0.91, 0.96, 0.44)),
            (24.0 * scale).clamp(14.0, 96.0),
            Vec3::Y * 46.0,
            foam_life,
        ),
        Transform::from_translation(blast.pos),
        depth_material.is_some(),
        foam_life * 1.25 + 0.1,
        LitParticleKind::DustOrDebris,
    );

    // Large 3D wobbling bubbles that rise through the water and pop cleanly at the surface.
    let mesh_bubbles = scaled_burst_count(20.0 + 16.0 * kind_scale, bursts.quality, 48) as u32;
    let spread = scale.min(1.8);
    let max_y = surface_y.map(|sy| sy - 3.0);
    for _ in 0..mesh_bubbles {
        *decor_seq = decor_seq.wrapping_add(1);
        let (h1, h2, h3) = hash3(*decor_seq);
        let angle = h1 * std::f32::consts::TAU;
        let ring = (6.0 + 32.0 * h2) * spread;
        let mut y = blast.pos.y + (-10.0 + 28.0 * h3) * spread.min(1.3);
        if let Some(cap_y) = max_y {
            y = y.min(cap_y);
        }
        let at = Vec3::new(
            blast.pos.x + angle.cos() * ring,
            y,
            blast.pos.z + angle.sin() * ring,
        );
        bubble_emitter.emit(
            commands,
            presets,
            at,
            0.45 + 1.25 * h2,
            UnderwaterBubble {
                rise_speed: 36.0 + 44.0 * h1,
                wobble_phase: angle,
                wobble_amp: 6.5 + 8.5 * h3,
            },
            1.8 + 1.8 * h2,
        );
    }

    // Water-filtered flash: blends the warm detonation core toward cool cyan-white absorption.
    let base = blast.kind.light_color().to_linear();
    let water_tint = LinearRgba::rgb(0.38, 0.78, 0.92);
    let mix = 0.25 + 0.22 * submersion;
    let light_color = Color::LinearRgba(LinearRgba::rgb(
        base.red * (1.0 - mix) + water_tint.red * mix,
        base.green * (1.0 - mix) + water_tint.green * mix,
        base.blue * (1.0 - mix) + water_tint.blue * mix,
    ));
    light_writer.write(SpawnCombatLightEvent {
        pos: blast.pos + Vec3::new(0.0, 8.0, 0.0),
        color: light_color,
        intensity: blast.kind.light_intensity() * (0.88 - 0.22 * submersion),
        range: blast.kind.light_range().max(radius * 1.8),
        duration_sec: EXPLOSION_DECAY_SEC * 0.78,
        kind: CombatLightKind::Explosion,
    });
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
        EffectMaterial {
            images: vec![presets.sprites.water_droplet.clone()],
        },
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
        } else if let Ok(idx) = entities.binary_search_by_key(&follow.entity_num, |e| e.number) {
            let ent = &entities[idx];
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
