//! Combat VFX event handlers: explosions, muzzle flashes, flamethrower jets, shell casings,
//! smoke plumes/puffs, tracers, and debris.

use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::prelude::*;
use bevy_hanabi::{EffectMaterial, EffectProperties};

use super::super::pools::{
    BurstArchetype, BurstEmitter, ShellCasingPool, ShellPoolQuery, ShellShot, TracerPool,
    TracerPoolQuery, TracerShot, TransientVfxRings, emit_pooled_shell_casing, emit_pooled_tracer,
    track_capped,
};
use super::super::{
    BrassModel, EphemeralVfx, ExpCombatDebris, ExplosionKind, ImpactSurface, LocalMuzzleFollow,
    MAX_EXP_COMBAT_DEBRIS, ShellCasingPhysics, SmokeKind, TracerMaterialCache, VfxEffectPresets,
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
use crate::vfx::explosions::{
    build_staged_explosion_particles, profile_for, surface_basis, surface_palette,
};
use crate::vfx::fragments::BrassModelCache;
use crate::vfx::gore::GoreSettings;
use crate::vfx::lights::{
    CombatLightKind, FLAMETHROWER_DECAY_SEC, MUZZLE_FLASH_DECAY_SEC, MUZZLE_FLASH_DLIGHT_RANGE,
    SpawnCombatLightEvent,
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
    depth_material: Option<&EffectMaterial>,
    light_writer: &mut MessageWriter<SpawnCombatLightEvent>,
    decor_seq: &mut u32,
    debris_count: &mut usize,
    pos: Vec3,
    normal: Vec3,
    radius: f32,
    kind: ExplosionKind,
    surface: ImpactSurface,
) {
    if !pos.is_finite() {
        return;
    }
    *decor_seq = decor_seq.wrapping_add(1);
    let seq = *decor_seq;
    let profile = profile_for(kind);
    let palette = surface_palette(surface);
    let radius = if radius.is_finite() {
        radius.clamp(32.0, 1024.0)
    } else {
        128.0
    };
    let radius_scale = (radius / 128.0).clamp(0.55, 2.2);
    let (up, tangent, bitangent) = surface_basis(normal);
    let rot = Quat::from_rotation_arc(Vec3::Y, up);

    // 1. Order-independent additive HDR ignition flash (0–90 ms).
    if profile.flash_scale > 0.0 {
        let flash_scale = profile.flash_scale * radius_scale;
        let flash_tf = Transform::from_translation(pos + up * (10.0 * radius_scale))
            .with_scale(Vec3::splat(flash_scale));
        bursts.emit_with(
            commands,
            BurstArchetype::ExplosionFlash,
            if depth_material.is_some() {
                presets.explosion_flash_soft_depth.clone()
            } else {
                presets.explosion_flash.clone()
            },
            2.0,
            16,
            flash_tf,
            depth_material,
            None,
        );
    }

    // 2. Subtle fast additive air-condensation / concussion shockwave pulse.
    if profile.pressure_ring_scale > 0.0 && quality != VfxQuality::Classic {
        let ring_scale = profile.pressure_ring_scale * radius_scale;
        let ring_tf = Transform::from_translation(pos + up * (14.0 * radius_scale))
            .with_scale(Vec3::splat(ring_scale));
        bursts.emit(
            commands,
            BurstArchetype::ExplosionPressureRing,
            presets.explosion_pressure_ring.clone(),
            1.0,
            8,
            ring_tf,
        );
    }

    // 3. Back-to-front depth-sorted volumetric core: hero fireball lobes (`Explosion02HD` 5x5),
    //    internal flame tongues, velocity-stretched vertical dirt/rubble spears, surface-hugging
    //    dust shockwave skirt, and buoyant dark charcoal smoke column.
    let (staged, lifetime_sec) = build_staged_explosion_particles(
        pos,
        up,
        radius,
        kind,
        surface,
        quality,
        depth_material.is_some(),
        seq,
    );
    if !staged.is_empty() {
        spawn_sorted_smoke_burst(
            commands,
            &mut rings.tinted,
            SortedSmokeEmitter::staged_burst(staged),
            Transform::from_translation(pos),
            depth_material.is_some(),
            lifetime_sec,
            LitParticleKind::ExplosionSmoke,
        );
    }

    // 4. Order-independent additive shrapnel / glowing embers aligned to the struck surface.
    let ember_count = profile.embers_count * palette.spark_mult;
    if ember_count >= 1.0 && (quality != VfxQuality::Classic || kind.is_major()) {
        let ember_tf = Transform::from_translation(pos + up * 4.0)
            .with_rotation(rot)
            .with_scale(Vec3::splat(profile.embers_scale * radius_scale.sqrt()));
        bursts.emit(
            commands,
            BurstArchetype::ExplosionEmbers,
            presets.explosion_embers.clone(),
            ember_count,
            256,
            ember_tf,
        );
    }

    // 5. Fast dark ballistic soil / masonry clods ejected along the impact normal.
    if profile.clods_count >= 1.0 && (kind.is_major() || quality != VfxQuality::Classic) {
        let dirt_tf = Transform::from_translation(pos + up * 3.0)
            .with_rotation(rot)
            .with_scale(Vec3::splat(
                (0.75 + 0.35 * kind.scale_factor()) * radius_scale.sqrt(),
            ));
        bursts.emit(
            commands,
            BurstArchetype::BlastDirt,
            presets.fx.blast_dirt.clone(),
            profile.clods_count,
            128,
            dirt_tf,
        );
    }

    // 6. Solid 3D tumbling rock / masonry / wood debris chunks on non-Classic blasts (capped).
    if profile.mesh_chunks > 0 && quality != VfxQuality::Classic {
        let (mesh, mat) = match surface {
            ImpactSurface::Wood => (&presets.debris_wood_mesh, &presets.debris_wood_material),
            ImpactSurface::Snow => (&presets.debris_stone_mesh, &presets.debris_snow_material),
            _ => (&presets.debris_stone_mesh, &presets.debris_stone_material),
        };
        let chunk_n = usize::from(profile.mesh_chunks);
        let speed_base = (190.0 + 90.0 * kind.scale_factor()) * radius_scale.sqrt();
        for i in 0..chunk_n {
            if *debris_count >= MAX_EXP_COMBAT_DEBRIS {
                break;
            }
            let a = (i as f32) * 2.399_963_2 + (seq as f32) * 0.73;
            let spread = (tangent * a.cos() + bitangent * a.sin()) * (0.28 + 0.14 * (i % 3) as f32);
            let launch =
                (up + spread).normalize_or(up) * (speed_base * (0.75 + 0.12 * (i % 4) as f32));
            let chunk_scale = (0.9 + 0.45 * kind.scale_factor()) * (0.75 + 0.2 * (i % 3) as f32);
            commands.spawn((
                Mesh3d(mesh.clone()),
                MeshMaterial3d(mat.clone()),
                Transform::from_translation(pos + up * 6.0).with_scale(Vec3::splat(chunk_scale)),
                NotShadowCaster,
                NotShadowReceiver,
                ShellCasingPhysics {
                    velocity: launch,
                    angular_velocity: Vec3::new(9.0 + i as f32 * 2.1, 7.0, 12.0 - i as f32 * 1.4),
                },
                ExpCombatDebris {
                    bounces_remaining: 2,
                },
                EphemeralVfx {
                    remaining_sec: 1.4 + 0.25 * (i % 3) as f32,
                },
            ));
            *debris_count += 1;
        }
    }

    // 7. Dynamic combat flash light illuminating surrounding walls & terrain.
    light_writer.write(SpawnCombatLightEvent {
        pos: pos + up * (18.0 * radius_scale),
        color: kind.light_color(),
        intensity: kind.light_intensity(),
        range: kind.light_range().max(radius * 2.2),
        duration_sec: kind.light_duration_sec(),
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

/// Standalone map mortar / cannon muzzle flash (`EV_MORTAREFX`, `density & 2`,
/// `cg_weapons.c:4629`): additive HDR blast flare + 320-unit white dlight.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_mortar_flash(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    presets: &VfxEffectPresets,
    depth_material: Option<&EffectMaterial>,
    light_writer: &mut MessageWriter<SpawnCombatLightEvent>,
    pos: Vec3,
    normal: Vec3,
    scale: f32,
) {
    if !pos.is_finite() {
        return;
    }
    let up = normal.normalize_or(Vec3::Y);
    let flash_scale = (scale.clamp(0.5, 3.0)) * 0.55;
    bursts.emit_with(
        commands,
        BurstArchetype::ExplosionFlash,
        if depth_material.is_some() {
            presets.explosion_flash_soft_depth.clone()
        } else {
            presets.explosion_flash.clone()
        },
        2.0,
        16,
        Transform::from_translation(pos + up * 8.0).with_scale(Vec3::splat(flash_scale)),
        depth_material,
        None,
    );
    light_writer.write(SpawnCombatLightEvent {
        pos: pos + up * 12.0,
        color: Color::WHITE,
        intensity: 150_000.0,
        range: MUZZLE_FLASH_DLIGHT_RANGE,
        duration_sec: 0.12,
        kind: CombatLightKind::MuzzleFlash,
    });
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
        10.0,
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

/// Computes the initial `(transform, velocity, flight_sec)` of a tracer streak from `start` to
/// `end` (Bevy space) under `gore` (`cg_tracerLength` / `cg_tracerSpeed` / `cg_tracerWidth`).
#[must_use]
pub(in super::super) fn tracer_kinematics(
    start: Vec3,
    end: Vec3,
    gore: GoreSettings,
) -> Option<(Transform, Vec3, f32)> {
    let delta = end - start;
    let length = delta.length();
    if length <= 1e-3 {
        return None;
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
    let transform = Transform::from_translation(midpoint)
        .with_rotation(Quat::from_rotation_arc(Vec3::Z, dir))
        .with_scale(Vec3::new(width, width, streak));
    Some((transform, velocity, flight_sec))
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
    local_muzzle_hand: Option<bool>,
) {
    let Some((transform, velocity, flight_sec)) = tracer_kinematics(start, end, gore) else {
        return;
    };
    let shot = TracerShot {
        material: tracer_materials.get_or_insert(color, materials),
        transform,
        velocity,
        flight_sec,
        snap_local_muzzle: local_muzzle_hand.map(|left_hand| (end, left_hand)),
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
