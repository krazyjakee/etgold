//! Combat VFX event handlers: explosions, muzzle flashes, flamethrower jets, shell casings,
//! smoke plumes/puffs, tracers, and debris.

use bevy::prelude::*;
use bevy_hanabi::{EffectMaterial, EffectProperties};

use super::super::pools::{
    BurstArchetype, BurstEmitter, ShellCasingPool, ShellPoolQuery, ShellShot, TracerPool,
    TracerPoolQuery, TracerShot, TransientVfxRings, emit_pooled_shell_casing, emit_pooled_tracer,
    track_capped,
};
use super::super::{
    BrassModel, ExplosionKind, LocalMuzzleFollow, SmokeKind, TracerMaterialCache, VfxEffectPresets,
    VfxQuality, barrel_smoke_puff_spec, muzzle_flash_dlight_color, muzzle_transform,
    resolve_muzzle_dlight_origin_et, scaled_burst_count, should_draw_muzzle_flash,
    weapon_has_flash_model,
};
use super::{spawn_sorted_smoke_burst, spawn_tinted_burst};
use crate::render::bsp_loader::{LoadedMapAssets, MapVfsResource};
use crate::render::coords::{bevy_to_et_normal, bevy_to_et_pos, et_to_bevy_pos};
use crate::render::fog::MapCollision;
use crate::render::weapons::WeaponAssetCache;
use crate::ui::CvarStore;
use crate::vfx::effects::tint_value;
use crate::vfx::fragments::BrassModelCache;
use crate::vfx::gore::GoreSettings;
use crate::vfx::lights::{
    CombatLightKind, EXPLOSION_DECAY_SEC, FLAMETHROWER_DECAY_SEC, MUZZLE_FLASH_DECAY_SEC,
    MUZZLE_FLASH_DLIGHT_RANGE, SpawnCombatLightEvent,
};
use crate::vfx::particle_lighting::{LitParticleKind, PARTICLE_LIGHT_PROP};
use crate::vfx::smoke::{smoke_pvs_cluster, spawn_smoke_plume_with};
use crate::vfx::sorted_smoke::SortedSmokeEmitter;

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_explosion(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    rings: &mut TransientVfxRings,
    presets: &VfxEffectPresets,
    quality: VfxQuality,
    eff_quality: VfxQuality,
    depth_material: Option<&EffectMaterial>,
    light_writer: &mut MessageWriter<SpawnCombatLightEvent>,
    pos: Vec3,
    radius: f32,
    kind: ExplosionKind,
) {
    let scale = (radius / 128.0).clamp(0.45, 3.0) * kind.scale_factor();
    let tf = Transform::from_translation(pos).with_scale(Vec3::splat(scale));
    bursts.emit_with(
        commands,
        BurstArchetype::ExplosionFireball,
        if depth_material.is_some() {
            presets.explosion_fireball_soft_depth.clone()
        } else {
            presets.fireball_for(eff_quality)
        },
        72.0,
        256,
        tf,
        depth_material,
        None,
    );
    if quality != VfxQuality::Classic
        || matches!(
            kind,
            ExplosionKind::Dynamite | ExplosionKind::Artillery | ExplosionKind::Airstrike
        )
    {
        bursts.emit(
            commands,
            BurstArchetype::ExplosionEmbers,
            presets.explosion_embers.clone(),
            96.0,
            256,
            tf,
        );
    }
    // Layered blast stages (`CG_MissileHitWall` impact particles): heavy ordnance throws a dusty
    // shockwave ring, a dirt geyser and a lingering dark smoke column; grenades get a lighter
    // smoke / dirt kick outside Classic.
    if kind.is_major() || quality != VfxQuality::Classic {
        let weight = if kind.is_major() { 1.0 } else { 0.45 };
        let blast_count = scaled_burst_count(24.0 * weight, quality, 64).round() as u32;
        spawn_sorted_smoke_burst(
            commands,
            &mut rings.tinted,
            SortedSmokeEmitter::blast_smoke_burst(blast_count),
            tf,
            depth_material.is_some(),
            4.8,
            LitParticleKind::ExplosionSmoke,
        );
        bursts.emit(
            commands,
            BurstArchetype::BlastDirt,
            presets.fx.blast_dirt.clone(),
            64.0 * weight,
            128,
            tf,
        );
        if kind.is_major() {
            bursts.emit(
                commands,
                BurstArchetype::Shockwave,
                presets.fx.shockwave.clone(),
                56.0,
                96,
                tf,
            );
        }
    }
    light_writer.write(SpawnCombatLightEvent {
        pos: pos + Vec3::new(0.0, 12.0, 0.0),
        color: kind.light_color(),
        intensity: kind.light_intensity(),
        range: kind.light_range().max(radius * 2.0),
        duration_sec: EXPLOSION_DECAY_SEC,
        kind: CombatLightKind::Explosion,
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_muzzle_flash(
    commands: &mut Commands,
    now_secs: f64,
    rings: &mut TransientVfxRings,
    depth_material: Option<&EffectMaterial>,
    light_writer: &mut MessageWriter<SpawnCombatLightEvent>,
    live_muzzle: Option<(Vec3, Vec3)>,
    weapons: Option<&mut WeaponAssetCache>,
    vfs: Option<&MapVfsResource>,
    collision: Option<&MapCollision>,
    cvars: Option<&CvarStore>,
    pos: Vec3,
    dir: Vec3,
    weapon_id: u16,
    follow_local_muzzle: bool,
) {
    // Defense-in-depth: non-firearm tools (including `WP_PLIERS`, which only emits `ToolSparks`
    // via `vfx::routing` during an active interaction) never emit gunfire flashes or dynamic
    // muzzle lights.
    if crate::vfx::routing::is_non_firearm_weapon(weapon_id) {
        return;
    }
    let cg_muzzle_flash = cvars
        .and_then(|c| c.0.get_i32("cg_muzzleFlash"))
        .unwrap_or(1);
    let cg_muzzle_flash_dlight = cvars
        .and_then(|c| c.0.get_i32("cg_muzzleFlashDlight"))
        .unwrap_or(0);
    let (spawn_pos, spawn_dir) = live_muzzle
        .filter(|_| follow_local_muzzle)
        .unwrap_or((pos, dir));
    let forward = spawn_dir.normalize_or(Vec3::Z);
    let clip = collision.and_then(|c| c.clip.as_deref());
    let muzzle_et = bevy_to_et_pos(spawn_pos);
    let underwater = clip.is_some_and(|c| {
        c.point_contents(muzzle_et, 0) & etgold_physics::contents::MASK_WATER != 0
    });

    // ET:Legacy barrel smoke puffs (`cg_weapons.c:2519-2553`): Sten / MP34, deployed mortar, and
    // Panzerfaust / Bazooka emit light muzzle smoke even when flashless.
    if !underwater
        && should_draw_muzzle_flash(cg_muzzle_flash, follow_local_muzzle)
        && let Some((alpha, radius, duration_sec)) =
            barrel_smoke_puff_spec(weapon_id, follow_local_muzzle)
    {
        spawn_sorted_smoke_burst(
            commands,
            &mut rings.tinted,
            SortedSmokeEmitter::smoke_puff_burst(
                2,
                tint_value(Color::srgba(0.62, 0.62, 0.62, alpha)),
                radius,
                Vec3::new(0.0, 14.0, 0.0),
                duration_sec,
            ),
            Transform::from_translation(spawn_pos),
            depth_material.is_some(),
            duration_sec * 1.25 + 0.1,
            LitParticleKind::DustOrDebris,
        );
    }

    // `CG_AddPlayerWeapon` (`cg_weapons.c:2557-2642`): weapons without `flashModel` (silenced /
    // flashless weapons) emit neither flash models nor dlights, and missing / zero
    // `flashDlightColor` never falls back to bright orange. The flame itself is rendered by the
    // authentic 3D `*_flash.mdc` model in `render::viewmodel`, `render::weapons::held`,
    // `bridge::world::mounted`, and `render::vehicles`.
    let (has_flash_model, raw_dlight_color) = if weapon_id == 0 {
        // Mounted stationary / tank MG42 (`cg_weapons.c:1407, 1460`).
        (true, Some([1.0, 0.6, 0.23]))
    } else if let (Some(cache), Some(vfs)) = (weapons, vfs) {
        cache.sync_vfs(&vfs.vfs);
        let weap = cache.weapon(&vfs.vfs, i32::from(weapon_id));
        (
            weapon_has_flash_model(&weap.file, follow_local_muzzle),
            weap.file.flash_dlight_color,
        )
    } else {
        let fallback = crate::render::weapons::fallback_weapon_file(i32::from(weapon_id));
        (
            weapon_has_flash_model(&fallback, follow_local_muzzle),
            fallback.flash_dlight_color,
        )
    };
    if !has_flash_model {
        return;
    }
    if let Some(flash_color) = muzzle_flash_dlight_color(
        has_flash_model,
        raw_dlight_color,
        follow_local_muzzle,
        (cg_muzzle_flash, cg_muzzle_flash_dlight),
        underwater,
    ) {
        let dlight_et =
            resolve_muzzle_dlight_origin_et(clip, muzzle_et, bevy_to_et_normal(forward));
        let now_ms = (now_secs * 1000.0) as i32;
        let jitter =
            crate::render::weapons::muzzle_flash_dlight_jitter(now_ms, i32::from(weapon_id));
        light_writer.write(SpawnCombatLightEvent {
            pos: et_to_bevy_pos(dlight_et),
            color: flash_color,
            intensity: 120_000.0 * (jitter / 1.35),
            range: MUZZLE_FLASH_DLIGHT_RANGE,
            duration_sec: MUZZLE_FLASH_DECAY_SEC,
            kind: CombatLightKind::MuzzleFlash,
        });
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_flamethrower_jet(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    presets: &VfxEffectPresets,
    quality: VfxQuality,
    depth_material: Option<&EffectMaterial>,
    light_writer: &mut MessageWriter<SpawnCombatLightEvent>,
    live_muzzle: Option<(Vec3, Vec3)>,
    pos: Vec3,
    dir: Vec3,
    follow_local_muzzle: bool,
) {
    let (spawn_pos, spawn_dir) = live_muzzle
        .filter(|_| follow_local_muzzle)
        .unwrap_or((pos, dir));
    let forward = spawn_dir.normalize_or(Vec3::Z);
    bursts.emit_with(
        commands,
        BurstArchetype::FlamethrowerJet,
        if depth_material.is_some() {
            presets.flamethrower_jet_soft_depth.clone()
        } else {
            presets.flamethrower_for(quality)
        },
        22.0,
        128,
        muzzle_transform(spawn_pos, spawn_dir),
        depth_material,
        Some(LocalMuzzleFollow {
            active: follow_local_muzzle,
            remaining_sec: if follow_local_muzzle { 0.05 } else { 0.0 },
        }),
    );
    light_writer.write(SpawnCombatLightEvent {
        pos: spawn_pos + forward * 32.0,
        color: Color::srgb(1.0, 0.52, 0.14),
        intensity: 85_000.0,
        range: 200.0,
        duration_sec: FLAMETHROWER_DECAY_SEC,
        kind: CombatLightKind::Flamethrower,
    });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_shell_casing(
    commands: &mut Commands,
    shell_pool: &mut ShellCasingPool,
    spawned_shells_this_run: &mut Vec<Entity>,
    pooled_shells: &mut ShellPoolQuery<'_, '_>,
    presets: &VfxEffectPresets,
    brass_cache: Option<&BrassModelCache>,
    brass_vfs_id: usize,
    gore: GoreSettings,
    combat_debris: bool,
    debris_count: &mut usize,
    pos: Vec3,
    vel: Vec3,
    model: BrassModel,
) {
    let Some(brass_secs) = gore.brass_lifetime_secs() else {
        return;
    };
    // Spread the lifetimes like `random()` without a shared RNG.
    let roll = (pos.x.abs() * 7.31 + pos.z.abs() * 3.17).fract();
    let lifetime = model.lifetime_secs(brass_secs, roll);
    // `cg_brassTime > 0` ejects brass on every preset (Classic included).
    let brass_parts = brass_cache.and_then(|cache| cache.parts(model));
    emit_pooled_shell_casing(
        commands,
        shell_pool,
        spawned_shells_this_run,
        pooled_shells,
        presets,
        brass_parts,
        ShellShot {
            pos,
            vel,
            model,
            lifetime,
            combat_debris,
        },
        brass_vfs_id,
        debris_count,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_smoke_plume(
    commands: &mut Commands,
    rings: &mut TransientVfxRings,
    presets: &VfxEffectPresets,
    quality: VfxQuality,
    loaded_map: Option<&LoadedMapAssets>,
    depth_material: Option<&EffectMaterial>,
    pos: Vec3,
    radius: f32,
    duration_sec: f32,
    kind: SmokeKind,
) {
    let bsp = loaded_map.and_then(|m| m.bsp.as_deref());
    let plume = spawn_smoke_plume_with(
        commands,
        presets,
        quality,
        pos,
        radius,
        duration_sec,
        kind,
        smoke_pvs_cluster(bsp, pos, radius, kind),
        depth_material,
    );
    track_capped(commands, &mut rings.smoke_plumes, plume);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_tracer(
    commands: &mut Commands,
    tracer_pool: &mut TracerPool,
    spawned_tracers_this_run: &mut Vec<Entity>,
    pooled_tracers: &mut TracerPoolQuery<'_, '_>,
    tracer_materials: &mut TracerMaterialCache,
    tracer_mesh: &Handle<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    gore: GoreSettings,
    start: Vec3,
    end: Vec3,
    color: Color,
) {
    let delta = end - start;
    let length = delta.length();
    if length <= 1e-3 {
        return;
    }
    let dir = delta / length;
    // `CG_SpawnTracer`: a `cg_tracerLength` streak flying at `cg_tracerSpeed`; paths too short
    // for a streak keep the instant full-length beam.
    let (streak, flight_sec, velocity) = match gore.tracer_flight(length) {
        Some((streak, secs)) => (streak, secs, dir * gore.tracer_speed),
        None => (length, 0.05, Vec3::ZERO),
    };
    let midpoint = start + dir * (streak * 0.5);
    let width = (gore.tracer_width / 0.8).max(0.05);
    let shot = TracerShot {
        material: tracer_materials.get_or_insert(color, materials),
        transform: Transform::from_translation(midpoint)
            .with_rotation(Quat::from_rotation_arc(Vec3::Z, dir))
            .with_scale(Vec3::new(width, width, streak)),
        velocity,
        flight_sec,
    };
    emit_pooled_tracer(
        commands,
        tracer_pool,
        spawned_tracers_this_run,
        pooled_tracers,
        tracer_mesh,
        shot,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_smoke_puff(
    commands: &mut Commands,
    rings: &mut TransientVfxRings,
    quality: VfxQuality,
    soft_depth: bool,
    pos: Vec3,
    drift: Vec3,
    radius: f32,
    color: Color,
    duration_sec: f32,
) {
    let life = duration_sec.clamp(0.2, 10.0);
    let count = scaled_burst_count(6.0, quality, 48).round() as u32;
    spawn_sorted_smoke_burst(
        commands,
        &mut rings.tinted,
        SortedSmokeEmitter::smoke_puff_burst(
            count,
            tint_value(color),
            radius.clamp(2.0, 256.0),
            drift,
            life,
        ),
        Transform::from_translation(pos),
        soft_depth,
        life * 1.25 + 0.1,
        LitParticleKind::DustOrDebris,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_debris(
    commands: &mut Commands,
    rings: &mut TransientVfxRings,
    presets: &VfxEffectPresets,
    quality: VfxQuality,
    soft_depth: bool,
    pos: Vec3,
    normal: Vec3,
    color: Color,
    scale: f32,
) {
    let up = normal.normalize_or(Vec3::Y);
    let rot = Quat::from_rotation_arc(Vec3::Y, up);
    let s = scale.clamp(0.5, 3.0);
    let chunks = EffectProperties::default().with_properties([
        ("tint".to_owned(), tint_value(color).into()),
        (PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into()),
    ]);
    spawn_tinted_burst(
        commands,
        &mut rings.tinted,
        presets.fx.debris_tinted.clone(),
        Some(&presets.sprites.ground_splash),
        None,
        scaled_burst_count(14.0 * s, quality, 96),
        Transform::from_translation(pos).with_rotation(rot),
        chunks,
        1.8,
        Some(LitParticleKind::DustOrDebris),
    );
    let dust = color.to_srgba().mix(&Srgba::new(0.7, 0.68, 0.64, 1.0), 0.5);
    let count = scaled_burst_count(5.0, quality, 48).round() as u32;
    spawn_sorted_smoke_burst(
        commands,
        &mut rings.tinted,
        SortedSmokeEmitter::smoke_puff_burst(
            count,
            tint_value(Color::Srgba(dust.with_alpha(0.6))),
            18.0 * s,
            up * 12.0,
            1.6,
        ),
        Transform::from_translation(pos),
        soft_depth,
        2.2,
        LitParticleKind::DustOrDebris,
    );
}
