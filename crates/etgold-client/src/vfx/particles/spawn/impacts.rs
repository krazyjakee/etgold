//! Surface impact, gore/gib, and water VFX event handlers.

use bevy::prelude::*;

use super::super::gibs::{
    GIB_SPRAY_SCALE, emit_gore_spray, launch_gib_burst_chunks, nearest_gib_models, spawn_gib_chunk,
};
use super::super::pools::{
    BurstArchetype, BurstEmitter, DebrisEmitter, TransientVfxRings, track_capped,
};
use super::super::presets::{
    BLOOD_CHARRED_BITS_CAPACITY, BLOOD_CHARRED_BITS_COUNT, GIB_BURNT_BITS_CAPACITY,
};
use super::super::water::{WaterDrips, spawn_water_drips};
use super::super::{FollowPlayerVfx, ImpactSurface, PlayerGibChunk, VfxEffectPresets, VfxQuality};
use super::{impact_bursts, spawn_impact_chips};
use crate::render::characters::CharacterRig;
use crate::vfx::fragments::GibModelCache;
use crate::vfx::gore::GoreSettings;

pub(super) fn spawn_tool_sparks(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    presets: &VfxEffectPresets,
    pos: Vec3,
    normal: Vec3,
) {
    let up = normal.normalize_or(Vec3::Y);
    let rot = Quat::from_rotation_arc(Vec3::Y, up);
    bursts.emit(
        commands,
        BurstArchetype::ToolSparks,
        presets.tool_sparks.clone(),
        7.0,
        32,
        Transform::from_translation(pos).with_rotation(rot),
    );
}

pub(super) fn spawn_melee_impact(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    presets: &VfxEffectPresets,
    pos: Vec3,
    normal: Vec3,
    surface: ImpactSurface,
) {
    // `melee.particle` (`CG_ParticleImpactSmokePuff` + `CG_AddBulletParticles` at speed 20, count
    // 3..8): tiny low-energy dust puff, optional delicate sparks on metal, never an explosion, 3D
    // debris burst, or dynamic light.
    let up = normal.normalize_or(Vec3::Y);
    let rot = Quat::from_rotation_arc(Vec3::Y, up);
    match surface {
        ImpactSurface::Flesh => {}
        ImpactSurface::Metal => {
            bursts.emit(
                commands,
                BurstArchetype::ToolSparks,
                presets.tool_sparks.clone(),
                3.0,
                16,
                Transform::from_translation(pos)
                    .with_rotation(rot)
                    .with_scale(Vec3::splat(0.55)),
            );
            bursts.emit(
                commands,
                BurstArchetype::ImpactDust,
                presets.fx.impact_dust.clone(),
                2.0,
                16,
                Transform::from_translation(pos)
                    .with_rotation(rot)
                    .with_scale(Vec3::splat(0.4)),
            );
        }
        ImpactSurface::Snow => {
            bursts.emit(
                commands,
                BurstArchetype::ImpactSnow,
                presets.fx.impact_snow.clone(),
                3.0,
                16,
                Transform::from_translation(pos)
                    .with_rotation(rot)
                    .with_scale(Vec3::splat(0.45)),
            );
        }
        ImpactSurface::Stone
        | ImpactSurface::Dirt
        | ImpactSurface::Wood
        | ImpactSurface::Glass
        | ImpactSurface::Carpet => {
            bursts.emit(
                commands,
                BurstArchetype::ImpactDust,
                presets.fx.impact_dust.clone(),
                3.0,
                16,
                Transform::from_translation(pos)
                    .with_rotation(rot)
                    .with_scale(Vec3::splat(0.45)),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_impact_sparks(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    presets: &VfxEffectPresets,
    quality: VfxQuality,
    gore: GoreSettings,
    combat_debris: bool,
    debris: &mut DebrisEmitter<'_, '_, '_>,
    pos: Vec3,
    normal: Vec3,
    surface: ImpactSurface,
) {
    let up = normal.normalize_or(Vec3::Y);
    let rot = Quat::from_rotation_arc(Vec3::Y, up);
    if surface == ImpactSurface::Flesh {
        if !gore.blood_puff_enabled() {
            return;
        }
        let tf = Transform::from_translation(pos).with_rotation(rot);
        bursts.emit(
            commands,
            BurstArchetype::BloodPuff,
            presets.blood_puff_for(quality),
            18.0,
            96,
            tf,
        );
        bursts.emit(
            commands,
            BurstArchetype::BloodDroplets,
            presets.blood_droplets.clone(),
            22.0,
            128,
            tf,
        );
        bursts.emit(
            commands,
            BurstArchetype::BloodCharredBits,
            presets.blood_charred_bits.clone(),
            BLOOD_CHARRED_BITS_COUNT,
            BLOOD_CHARRED_BITS_CAPACITY,
            tf,
        );
        return;
    }
    // Surface-matched impact particles (`CG_AddCommonImpact` per sound surface): only metal sparks;
    // stone puffs dust, wood splinters, dirt throws clods, snow puffs white, glass shatters.
    for (archetype, handle, base) in impact_bursts(presets, surface).into_iter().flatten() {
        bursts.emit(
            commands,
            archetype,
            handle,
            base,
            96,
            Transform::from_translation(pos).with_rotation(rot),
        );
    }
    if combat_debris {
        spawn_impact_chips(commands, presets, surface, pos, up, debris);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_blood_puff(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    presets: &VfxEffectPresets,
    quality: VfxQuality,
    gore: GoreSettings,
    pos: Vec3,
    normal: Vec3,
    scale: f32,
) {
    if !gore.blood_puff_enabled() {
        return;
    }
    let up = normal.normalize_or(Vec3::Y);
    let rot = Quat::from_rotation_arc(Vec3::Y, up);
    let s = scale.clamp(0.4, 2.5);
    let tf = Transform::from_translation(pos)
        .with_rotation(rot)
        .with_scale(Vec3::splat(s));
    bursts.emit(
        commands,
        BurstArchetype::BloodPuff,
        presets.blood_puff_for(quality),
        18.0,
        96,
        tf,
    );
    bursts.emit(
        commands,
        BurstArchetype::BloodDroplets,
        presets.blood_droplets.clone(),
        22.0,
        128,
        tf,
    );
    bursts.emit(
        commands,
        BurstArchetype::BloodCharredBits,
        presets.blood_charred_bits.clone(),
        BLOOD_CHARRED_BITS_COUNT,
        BLOOD_CHARRED_BITS_CAPACITY,
        tf,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_gib_blood_cloud(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    presets: &VfxEffectPresets,
    quality: VfxQuality,
    gore: GoreSettings,
    pos: Vec3,
    normal: Vec3,
    scale: f32,
) {
    if !gore.blood_puff_enabled() {
        return;
    }
    let up = normal.normalize_or(Vec3::Y);
    let rot = Quat::from_rotation_arc(Vec3::Y, up);
    let s = scale.clamp(0.4, 2.5);
    let tf = Transform::from_translation(pos)
        .with_rotation(rot)
        .with_scale(Vec3::splat(s));
    bursts.emit(
        commands,
        BurstArchetype::GibJunctionBlood,
        presets.gib_junction_blood_for(quality),
        18.0,
        96,
        tf,
    );
    bursts.emit(
        commands,
        BurstArchetype::GibDroplets,
        presets.gib_droplets.clone(),
        22.0,
        128,
        tf,
    );
    bursts.emit(
        commands,
        BurstArchetype::GibBurntBits,
        presets.gib_burnt_bits.clone(),
        14.0,
        GIB_BURNT_BITS_CAPACITY,
        tf,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_gib_burst(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    rings: &mut TransientVfxRings,
    presets: &VfxEffectPresets,
    gore: GoreSettings,
    gib_cache: Option<&GibModelCache>,
    gib_rigs: &Query<(&CharacterRig, &GlobalTransform)>,
    bleeds: bool,
    pos: Vec3,
    normal: Vec3,
    scale: f32,
) {
    if !gore.gibs_enabled() {
        return;
    }
    let up = normal.normalize_or(Vec3::Y);
    let rot = Quat::from_rotation_arc(Vec3::Y, up);
    let s = scale.clamp(0.5, 2.5);
    let tf = Transform::from_translation(pos)
        .with_rotation(rot)
        .with_scale(Vec3::splat(s));
    if bleeds {
        emit_gore_spray(commands, bursts, presets, tf);
    }
    let models = nearest_gib_models(gib_rigs, pos);
    for chunk in launch_gib_burst_chunks(models, pos, up) {
        spawn_gib_chunk(commands, presets, rings, gib_cache, &chunk, false, bleeds);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_player_gibs(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    rings: &mut TransientVfxRings,
    presets: &VfxEffectPresets,
    gore: GoreSettings,
    gib_cache: Option<&GibModelCache>,
    blood_suppressed: impl FnOnce(Vec3) -> bool,
    chunks: &[PlayerGibChunk],
    on_fire: bool,
) {
    if !gore.gibs_enabled() {
        return;
    }
    // A thick cloud of blood and arterial spray bursting out of the body's centre, thrown along
    // the average chunk flight direction.
    let n = chunks.len() as f32;
    let center = chunks.iter().map(|c| c.pos).sum::<Vec3>() / n.max(1.0);
    let bleeds = !blood_suppressed(center);
    if bleeds && !chunks.is_empty() {
        let up = (chunks.iter().map(|c| c.velocity).sum::<Vec3>() / n).normalize_or(Vec3::Y);
        let tf = Transform::from_translation(center)
            .with_rotation(Quat::from_rotation_arc(Vec3::Y, up))
            .with_scale(Vec3::splat(GIB_SPRAY_SCALE));
        emit_gore_spray(commands, bursts, presets, tf);
    }
    for chunk in chunks {
        spawn_gib_chunk(commands, presets, rings, gib_cache, chunk, on_fire, bleeds);
    }
}

pub(super) fn spawn_bubble_trail(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    presets: &VfxEffectPresets,
    start: Vec3,
    end: Vec3,
) {
    let delta = end - start;
    let steps = ((delta.length() / 48.0).ceil() as usize).clamp(1, 8);
    for i in 0..steps {
        let t = (i as f32 + 0.5) / steps as f32;
        bursts.emit(
            commands,
            BurstArchetype::Bubbles,
            presets.fx.bubbles.clone(),
            3.0,
            16,
            Transform::from_translation(start + delta * t),
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_water_drips_event(
    commands: &mut Commands,
    rings: &mut TransientVfxRings,
    presets: &VfxEffectPresets,
    quality: VfxQuality,
    pos: Vec3,
    vel: Vec3,
    follow: Option<i32>,
    offset: Vec3,
    duration_sec: f32,
    rate: f32,
) {
    let drips = WaterDrips {
        at: pos + offset,
        vel,
        follow: follow.map(|entity_num| FollowPlayerVfx { entity_num, offset }),
        duration_sec,
        rate,
    };
    if let Some(entity) = spawn_water_drips(commands, presets, quality, drips) {
        track_capped(commands, &mut rings.tinted, entity);
    }
}
