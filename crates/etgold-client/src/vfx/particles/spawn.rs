//! Combat VFX event dispatch (`handle_spawn_vfx_events`) and muzzle/impact/gib spawn helpers.

use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::prelude::*;
use bevy_hanabi::{
    EffectAsset, EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};

use super::pools::{
    BurstArchetype, PooledBurstQuery, ShellPoolQuery, TracerPoolQuery, emit_pooled_burst,
    emit_pooled_shell_casing, emit_pooled_tracer, track_capped,
};
use super::{
    EphemeralVfx, ExpCombatDebris, ExplosionKind, GibBloodTrail, GibChunk, ImpactSurface,
    LocalMuzzleFollow, MAX_EXP_COMBAT_DEBRIS, PlayerGibChunk, PooledShellCasing,
    ShellCasingPhysics, SpawnVfxEvent, TransientVfxRings, VfxEffectPresets, VfxEntityRing,
    VfxQuality, VfxSpawnState, WorldBounce, scaled_burst_count,
};
use crate::bridge::ClientGameSession;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::bevy_to_et_pos;
use crate::render::fog::MapCollision;
use crate::render::presets::RenderSettings;
use crate::render::visual_lab::{CachedEffectiveVisualLab, VisualLabConfig};
use crate::vfx::effects::{EffectLibrary, tint_value};
use crate::vfx::gore::GoreSettings;
use crate::vfx::lights::{
    CombatLightKind, EXPLOSION_DECAY_SEC, FLAMETHROWER_DECAY_SEC, MUZZLE_FLASH_DECAY_SEC,
    SpawnCombatLightEvent,
};
use crate::vfx::particle_lighting::{LitParticleEmitter, LitParticleKind, PARTICLE_LIGHT_PROP};
use crate::vfx::resolve_effective_visual_lab;
use crate::vfx::smoke::{ActiveSmokePlume, smoke_pvs_cluster, spawn_smoke_plume_with};
use crate::vfx::soft_particles::{SoftDepthParticle, SoftParticleDepth};
use crate::vfx::sprites::VfxSpriteTextures;

/// `CG_AddPlayerWeapon` `shouldDrawMuzzleFlash` (`cg_weapons.c:1356`):
/// `cg_muzzleFlash 0` hides all muzzle flashes, `1` (default) draws in both 1P and 3P, and
/// `2` hides only the local player's first-person flash.
#[must_use]
pub const fn should_draw_muzzle_flash(cg_muzzle_flash: i32, is_self_first_person: bool) -> bool {
    cg_muzzle_flash != 0 && !(cg_muzzle_flash == 2 && is_self_first_person)
}

/// `CG_AddPlayerWeapon` `shouldDrawMuzzleFlashDlight` (`cg_weapons.c:1357`):
/// `cg_muzzleFlashDlight 0` (default) follows `cg_muzzleFlash`, `1` disables all muzzle flash
/// dlights, `2` forces them on, and `3` disables only the local first-person muzzle dlight.
#[must_use]
pub const fn should_draw_muzzle_flash_dlight(
    cg_muzzle_flash: i32,
    cg_muzzle_flash_dlight: i32,
    is_self_first_person: bool,
) -> bool {
    let flash = should_draw_muzzle_flash(cg_muzzle_flash, is_self_first_person);
    (flash && cg_muzzle_flash_dlight == 0)
        || (cg_muzzle_flash_dlight > 1 && !(cg_muzzle_flash_dlight == 3 && is_self_first_person))
}

/// Whether `weap` defines a muzzle flash model for the active perspective (`cg_weapons.c:2567`:
/// weapons without `flashModel` emit neither flash sprites nor muzzle dlights).
#[must_use]
pub fn weapon_has_flash_model(weap: &etgold_models::WeaponFile, is_first_person: bool) -> bool {
    if is_first_person {
        weap.first_person.flash_model.is_some()
    } else {
        weap.third_person.flash_model.is_some()
    }
}

/// Converts a finite, non-zero `.weap` `flashDlightColor` RGB triple into a Bevy [`Color`];
/// returns `None` for zero RGB (`[0, 0, 0]`) or non-finite values.
#[must_use]
fn sanitize_flash_dlight_rgb(rgb: [f32; 3]) -> Option<Color> {
    let [r, g, b] = rgb;
    if !r.is_finite() || !g.is_finite() || !b.is_finite() || (r <= 0.0 && g <= 0.0 && b <= 0.0) {
        return None;
    }
    Some(Color::srgb(
        r.clamp(0.0, 1.0),
        g.clamp(0.0, 1.0),
        b.clamp(0.0, 1.0),
    ))
}

/// Resolves the muzzle flash dynamic light [`Color`] for `weap` (`cg_weapons.c:2557-2642`):
/// returns `None` when the weapon has no `flashModel` for the perspective, when the muzzle is
/// underwater (`MASK_WATER`), when `cg_muzzleFlash` / `cg_muzzleFlashDlight` disables the light,
/// or when `flashDlightColor` is unset or zero RGB.
#[must_use]
pub fn muzzle_flash_dlight_color(
    weap: &etgold_models::WeaponFile,
    is_first_person: bool,
    cg_muzzle_flash: i32,
    cg_muzzle_flash_dlight: i32,
    underwater: bool,
) -> Option<Color> {
    if !weapon_has_flash_model(weap, is_first_person) || underwater {
        return None;
    }
    if !should_draw_muzzle_flash_dlight(cg_muzzle_flash, cg_muzzle_flash_dlight, is_first_person) {
        return None;
    }
    weap.flash_dlight_color.and_then(sanitize_flash_dlight_rgb)
}

/// Consumes [`SpawnVfxEvent`] messages and spawns Hanabi effects, tracers, shell casings,
/// smoke plumes, and companion combat lights.
///
/// Burst emitters, tracers, and shell casings are pooled in place to eliminate per-shot entity
/// and archetype churn; gib chunks, smoke plumes, and tinted bursts stay in fixed-cap
/// rings. Every pool and ring is cleared on map change or disconnect.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn handle_spawn_vfx_events(
    mut commands: Commands,
    mut events: MessageReader<SpawnVfxEvent>,
    quality: Res<VfxQuality>,
    mut presets: Option<ResMut<VfxEffectPresets>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut light_writer: MessageWriter<SpawnCombatLightEvent>,
    gore: Option<Res<GoreSettings>>,
    (cached_vl, visual_lab, render_settings, loaded_map, soft_depth, time): (
        Option<Res<CachedEffectiveVisualLab>>,
        Option<Res<VisualLabConfig>>,
        Option<Res<RenderSettings>>,
        Option<Res<LoadedMapAssets>>,
        Option<Res<SoftParticleDepth>>,
        Option<Res<Time>>,
    ),
    session: Option<Res<ClientGameSession>>,
    mut state: Local<VfxSpawnState>,
    (mut weapons, vfs, brass_cache, anchors, collision, cvars): (
        Option<ResMut<crate::render::weapons::WeaponAssetCache>>,
        Option<Res<crate::render::bsp_loader::MapVfsResource>>,
        Option<Res<crate::vfx::fragments::BrassModelCache>>,
        Option<Res<crate::render::weapons::MuzzleAnchors>>,
        Option<Res<MapCollision>>,
        Option<Res<crate::ui::CvarStore>>,
    ),
    existing_debris: Query<(), (With<ExpCombatDebris>, Without<PooledShellCasing>)>,
    alive: Query<(), Or<(With<EphemeralVfx>, With<ActiveSmokePlume>)>>,
    gib_rigs: Query<(&crate::render::characters::CharacterRig, &GlobalTransform)>,
    mut pooled: PooledBurstQuery<'_, '_>,
    (mut pooled_tracers, mut pooled_shells): (TracerPoolQuery<'_, '_>, ShellPoolQuery<'_, '_>),
) {
    let state = &mut *state;
    let connected = session
        .as_deref()
        .is_some_and(ClientGameSession::is_connected);
    if state.reset.poll(loaded_map.as_deref(), connected) {
        for entity in state
            .bursts
            .drain_entities()
            .into_iter()
            .chain(state.tracers.drain_entities())
            .chain(state.shells.drain_entities())
            .chain(state.rings.drain_all())
        {
            commands.entity(entity).try_despawn();
        }
    }
    // Spawn commands from the previous run are applied by now, so anything missing from
    // `alive` already expired on its own.
    state.rings.retain_alive(|e| alive.contains(e));
    if events.is_empty() {
        return;
    }

    let burst_pool = &mut state.bursts;
    let tracer_pool = &mut state.tracers;
    let shell_pool = &mut state.shells;
    let rings = &mut state.rings;
    state.spawned_tracers_this_run.clear();
    state.spawned_shells_this_run.clear();
    let spawned_tracers_this_run = &mut state.spawned_tracers_this_run;
    let spawned_shells_this_run = &mut state.spawned_shells_this_run;

    let gore = gore.map(|g| *g).unwrap_or_default();
    let Some(presets) = presets.as_deref_mut() else {
        // Drain messages even before startup presets exist so nothing piles up.
        events.clear();
        return;
    };
    let eff_vl = resolve_effective_visual_lab(
        cached_vl.as_deref(),
        visual_lab.as_deref(),
        render_settings.as_deref(),
        loaded_map.as_deref(),
    );
    let eff_quality = if eff_vl.soft_particles && *quality == VfxQuality::Classic {
        VfxQuality::Enhanced
    } else {
        *quality
    };
    // Real scene-depth soft fading on every quality once the depth copy exists.
    let depth_material = soft_depth
        .as_deref()
        .filter(|_| eff_vl.soft_particles)
        .and_then(SoftParticleDepth::material);
    let mut debris_count = if eff_vl.combat_debris {
        existing_debris.iter().count()
            + pooled_shells
                .iter()
                .filter(|(_, _, _, _, pooled, debris, _)| pooled.active && debris.is_some())
                .count()
    } else {
        0
    };
    let brass_cache = brass_cache.as_deref();
    let brass_vfs_id = brass_cache.map_or(0, crate::vfx::fragments::BrassModelCache::vfs_id);
    let now_secs = time.as_deref().map_or(0.0, Time::elapsed_secs_f64);

    for event in events.read() {
        match event {
            SpawnVfxEvent::Explosion { pos, radius, kind } => {
                let scale = (*radius / 128.0).clamp(0.45, 3.0) * kind.scale_factor();
                let fireball_count = scaled_burst_count(72.0, *quality, 256);
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::ExplosionFireball,
                    if depth_material.is_some() {
                        presets.explosion_fireball_soft_depth.clone()
                    } else {
                        presets.fireball_for(eff_quality)
                    },
                    &presets.sprites,
                    depth_material.as_ref(),
                    fireball_count,
                    Transform::from_translation(*pos).with_scale(Vec3::splat(scale)),
                    None,
                    now_secs,
                );
                if *quality != VfxQuality::Classic
                    || matches!(
                        kind,
                        ExplosionKind::Dynamite
                            | ExplosionKind::Artillery
                            | ExplosionKind::Airstrike
                    )
                {
                    let ember_count = scaled_burst_count(96.0, *quality, 256);
                    emit_pooled_burst(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        BurstArchetype::ExplosionEmbers,
                        presets.explosion_embers.clone(),
                        &presets.sprites,
                        None,
                        ember_count,
                        Transform::from_translation(*pos).with_scale(Vec3::splat(scale)),
                        None,
                        now_secs,
                    );
                }
                // Layered blast stages (`CG_MissileHitWall` impact particles): heavy ordnance
                // throws a dusty shockwave ring, a dirt geyser and a lingering dark smoke
                // column; grenades get a lighter smoke / dirt kick outside Classic.
                if kind.is_major() || *quality != VfxQuality::Classic {
                    let weight = if kind.is_major() { 1.0 } else { 0.45 };
                    let tf = Transform::from_translation(*pos).with_scale(Vec3::splat(scale));
                    let mut stages = vec![
                        (
                            BurstArchetype::BlastSmoke,
                            if depth_material.is_some() {
                                presets.fx.blast_smoke_soft_depth.clone()
                            } else {
                                presets.fx.blast_smoke.clone()
                            },
                            depth_material.as_ref(),
                            scaled_burst_count(24.0 * weight, *quality, 64),
                        ),
                        (
                            BurstArchetype::BlastDirt,
                            presets.fx.blast_dirt.clone(),
                            None,
                            scaled_burst_count(64.0 * weight, *quality, 128),
                        ),
                    ];
                    if kind.is_major() {
                        stages.push((
                            BurstArchetype::Shockwave,
                            presets.fx.shockwave.clone(),
                            None,
                            scaled_burst_count(56.0, *quality, 96),
                        ));
                    }
                    for (archetype, handle, mat, count) in stages {
                        emit_pooled_burst(
                            &mut commands,
                            burst_pool,
                            &mut pooled,
                            archetype,
                            handle,
                            &presets.sprites,
                            mat,
                            count,
                            tf,
                            None,
                            now_secs,
                        );
                    }
                }
                light_writer.write(SpawnCombatLightEvent {
                    pos: *pos + Vec3::new(0.0, 12.0, 0.0),
                    color: kind.light_color(),
                    intensity: kind.light_intensity(),
                    range: kind.light_range().max(*radius * 2.0),
                    duration_sec: EXPLOSION_DECAY_SEC,
                    kind: CombatLightKind::Explosion,
                });
            }
            SpawnVfxEvent::MuzzleFlash {
                pos,
                dir,
                weapon_id,
                follow_local_muzzle,
            } => {
                // Defense-in-depth: non-firearm tools (including `WP_PLIERS`, which only emits
                // `ToolSparks` via `vfx::routing` during an active interaction) never emit gunfire
                // flashes or dynamic muzzle lights.
                if crate::vfx::routing::is_non_firearm_weapon(*weapon_id) {
                    continue;
                }
                let cg_muzzle_flash = cvars
                    .as_deref()
                    .and_then(|c| c.0.get_i32("cg_muzzleFlash"))
                    .unwrap_or(1);
                let cg_muzzle_flash_dlight = cvars
                    .as_deref()
                    .and_then(|c| c.0.get_i32("cg_muzzleFlashDlight"))
                    .unwrap_or(0);
                // `CG_AddPlayerWeapon` (`cg_weapons.c:2557-2642`): weapons without `flashModel`
                // (silenced / flashless weapons) emit neither flash sprites nor dlights, and
                // missing / zero `flashDlightColor` never falls back to bright orange.
                let (has_flash_model, raw_dlight_color) = if *weapon_id == 0 {
                    // Mounted stationary / tank MG42 (`cg_weapons.c:1407, 1460`).
                    (true, Some([1.0, 0.6, 0.23]))
                } else if let (Some(cache), Some(vfs)) = (weapons.as_deref_mut(), vfs.as_deref()) {
                    cache.sync_vfs(&vfs.vfs);
                    let weap = cache.weapon(&vfs.vfs, i32::from(*weapon_id));
                    (
                        weapon_has_flash_model(&weap.file, *follow_local_muzzle),
                        weap.file.flash_dlight_color,
                    )
                } else {
                    let fallback =
                        crate::render::weapons::fallback_weapon_file(i32::from(*weapon_id));
                    (
                        weapon_has_flash_model(&fallback, *follow_local_muzzle),
                        fallback.flash_dlight_color,
                    )
                };
                if !has_flash_model {
                    continue;
                }
                let (spawn_pos, spawn_dir) = if *follow_local_muzzle
                    && let Some(live) = anchors
                        .as_deref()
                        .and_then(|a| a.first_person.and_then(|(c, _, _)| a.anchor(c)))
                {
                    live
                } else {
                    (*pos, *dir)
                };
                let forward = spawn_dir.normalize_or(Vec3::Z);
                if should_draw_muzzle_flash(cg_muzzle_flash, *follow_local_muzzle) {
                    let rot = Quat::from_rotation_arc(Vec3::Z, forward);
                    let flash_count = scaled_burst_count(18.0, *quality, 64);
                    emit_pooled_burst(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        BurstArchetype::MuzzleFlash,
                        presets.muzzle_flash_for(*quality),
                        &presets.sprites,
                        None,
                        flash_count,
                        Transform::from_translation(spawn_pos).with_rotation(rot),
                        Some(LocalMuzzleFollow {
                            active: *follow_local_muzzle,
                            remaining_sec: if *follow_local_muzzle { 0.15 } else { 0.0 },
                        }),
                        now_secs,
                    );
                }
                let underwater = collision
                    .as_deref()
                    .and_then(|c| c.clip.as_deref())
                    .is_some_and(|clip| {
                        clip.point_contents(bevy_to_et_pos(spawn_pos), 0)
                            & etgold_physics::contents::MASK_WATER
                            != 0
                    });
                if !underwater
                    && should_draw_muzzle_flash_dlight(
                        cg_muzzle_flash,
                        cg_muzzle_flash_dlight,
                        *follow_local_muzzle,
                    )
                    && let Some(flash_color) = raw_dlight_color.and_then(sanitize_flash_dlight_rgb)
                {
                    light_writer.write(SpawnCombatLightEvent {
                        pos: spawn_pos + forward * 8.0,
                        color: flash_color,
                        intensity: 45_000.0,
                        range: 140.0,
                        duration_sec: MUZZLE_FLASH_DECAY_SEC,
                        kind: CombatLightKind::MuzzleFlash,
                    });
                }
            }
            SpawnVfxEvent::ToolSparks { pos, normal } => {
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::ToolSparks,
                    presets.tool_sparks.clone(),
                    &presets.sprites,
                    None,
                    scaled_burst_count(7.0, *quality, 32),
                    Transform::from_translation(*pos).with_rotation(rot),
                    None,
                    now_secs,
                );
            }
            SpawnVfxEvent::MeleeImpact {
                pos,
                normal,
                surface,
            } => {
                // `melee.particle` (`CG_ParticleImpactSmokePuff` + `CG_AddBulletParticles` at
                // speed 20, count 3..8): tiny low-energy dust puff, optional delicate sparks on
                // metal, never an explosion, 3D debris burst, or dynamic light.
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                match surface {
                    ImpactSurface::Flesh => {}
                    ImpactSurface::Metal => {
                        emit_pooled_burst(
                            &mut commands,
                            burst_pool,
                            &mut pooled,
                            BurstArchetype::ToolSparks,
                            presets.tool_sparks.clone(),
                            &presets.sprites,
                            None,
                            scaled_burst_count(3.0, *quality, 16),
                            Transform::from_translation(*pos)
                                .with_rotation(rot)
                                .with_scale(Vec3::splat(0.55)),
                            None,
                            now_secs,
                        );
                        emit_pooled_burst(
                            &mut commands,
                            burst_pool,
                            &mut pooled,
                            BurstArchetype::ImpactDust,
                            presets.fx.impact_dust.clone(),
                            &presets.sprites,
                            None,
                            scaled_burst_count(2.0, *quality, 16),
                            Transform::from_translation(*pos)
                                .with_rotation(rot)
                                .with_scale(Vec3::splat(0.4)),
                            None,
                            now_secs,
                        );
                    }
                    ImpactSurface::Snow => {
                        emit_pooled_burst(
                            &mut commands,
                            burst_pool,
                            &mut pooled,
                            BurstArchetype::ImpactSnow,
                            presets.fx.impact_snow.clone(),
                            &presets.sprites,
                            None,
                            scaled_burst_count(3.0, *quality, 16),
                            Transform::from_translation(*pos)
                                .with_rotation(rot)
                                .with_scale(Vec3::splat(0.45)),
                            None,
                            now_secs,
                        );
                    }
                    ImpactSurface::Stone
                    | ImpactSurface::Dirt
                    | ImpactSurface::Wood
                    | ImpactSurface::Glass
                    | ImpactSurface::Carpet => {
                        emit_pooled_burst(
                            &mut commands,
                            burst_pool,
                            &mut pooled,
                            BurstArchetype::ImpactDust,
                            presets.fx.impact_dust.clone(),
                            &presets.sprites,
                            None,
                            scaled_burst_count(3.0, *quality, 16),
                            Transform::from_translation(*pos)
                                .with_rotation(rot)
                                .with_scale(Vec3::splat(0.45)),
                            None,
                            now_secs,
                        );
                    }
                }
            }
            SpawnVfxEvent::ImpactSparks {
                pos,
                normal,
                surface,
            } => {
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                if *surface == ImpactSurface::Flesh {
                    if !gore.blood_puff_enabled() {
                        continue;
                    }
                    let tf = Transform::from_translation(*pos).with_rotation(rot);
                    emit_pooled_burst(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        BurstArchetype::BloodPuff,
                        presets.blood_puff_for(*quality),
                        &presets.sprites,
                        None,
                        scaled_burst_count(18.0, *quality, 96),
                        tf,
                        None,
                        now_secs,
                    );
                    emit_pooled_burst(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        BurstArchetype::BloodDroplets,
                        presets.blood_droplets.clone(),
                        &presets.sprites,
                        None,
                        scaled_burst_count(22.0, *quality, 128),
                        tf,
                        None,
                        now_secs,
                    );
                    continue;
                }
                // Surface-matched impact particles (`CG_AddCommonImpact` per sound surface):
                // only metal sparks; stone puffs dust, wood splinters, dirt throws clods,
                // snow puffs white, glass shatters.
                for (archetype, handle, base) in impact_bursts(&presets.fx, presets, *surface) {
                    emit_pooled_burst(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        archetype,
                        handle,
                        &presets.sprites,
                        None,
                        scaled_burst_count(base, *quality, 96),
                        Transform::from_translation(*pos).with_rotation(rot),
                        None,
                        now_secs,
                    );
                }
                // Surface-matched 3D impact debris bursts (wood splinters, stone chips, snow).
                if eff_vl.combat_debris && debris_count < MAX_EXP_COMBAT_DEBRIS {
                    let (mesh, mat, chips) = match surface {
                        ImpactSurface::Wood => (
                            presets.debris_wood_mesh.clone(),
                            presets.debris_wood_material.clone(),
                            3usize,
                        ),
                        ImpactSurface::Snow => (
                            presets.debris_stone_mesh.clone(),
                            presets.debris_snow_material.clone(),
                            3usize,
                        ),
                        ImpactSurface::Stone
                        | ImpactSurface::Metal
                        | ImpactSurface::Glass
                        | ImpactSurface::Dirt
                        | ImpactSurface::Carpet => (
                            presets.debris_stone_mesh.clone(),
                            presets.debris_stone_material.clone(),
                            2usize,
                        ),
                        ImpactSurface::Flesh => unreachable!(),
                    };
                    let tangent = if up.y.abs() < 0.9 {
                        up.cross(Vec3::Y).normalize_or(Vec3::X)
                    } else {
                        up.cross(Vec3::X).normalize_or(Vec3::Z)
                    };
                    let bitangent = up.cross(tangent).normalize_or(Vec3::Z);
                    for i in 0..chips {
                        if debris_count >= MAX_EXP_COMBAT_DEBRIS {
                            break;
                        }
                        let a = (i as f32) * std::f32::consts::TAU / (chips as f32) + pos.x * 0.1;
                        let spread =
                            (tangent * a.cos() + bitangent * a.sin()) * (55.0 + i as f32 * 18.0);
                        let vel = up * (95.0 + i as f32 * 24.0) + spread;
                        commands.spawn((
                            Mesh3d(mesh.clone()),
                            MeshMaterial3d(mat.clone()),
                            Transform::from_translation(*pos + up * 1.5),
                            NotShadowCaster,
                            NotShadowReceiver,
                            ShellCasingPhysics {
                                velocity: vel,
                                angular_velocity: Vec3::new(11.0, 8.0 + i as f32 * 2.0, 14.0),
                            },
                            ExpCombatDebris {
                                bounces_remaining: 2,
                            },
                            EphemeralVfx { remaining_sec: 1.1 },
                        ));
                        debris_count += 1;
                    }
                }
            }
            SpawnVfxEvent::BloodPuff { pos, normal, scale } => {
                if !gore.blood_puff_enabled() {
                    continue;
                }
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                let s = scale.clamp(0.4, 2.5);
                let tf = Transform::from_translation(*pos)
                    .with_rotation(rot)
                    .with_scale(Vec3::splat(s));
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::BloodPuff,
                    presets.blood_puff_for(*quality),
                    &presets.sprites,
                    None,
                    scaled_burst_count(18.0, *quality, 96),
                    tf,
                    None,
                    now_secs,
                );
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::BloodDroplets,
                    presets.blood_droplets.clone(),
                    &presets.sprites,
                    None,
                    scaled_burst_count(22.0, *quality, 128),
                    tf,
                    None,
                    now_secs,
                );
            }
            SpawnVfxEvent::GibBurst { pos, normal, scale } => {
                if !gore.gibs_enabled() {
                    continue;
                }
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                let s = scale.clamp(0.5, 2.5);
                let tf = Transform::from_translation(*pos)
                    .with_rotation(rot)
                    .with_scale(Vec3::splat(s));
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::GibBurst,
                    presets.gib_burst_for(*quality),
                    &presets.sprites,
                    None,
                    scaled_burst_count(42.0, *quality, 192),
                    tf,
                    None,
                    now_secs,
                );
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::BloodDroplets,
                    presets.blood_droplets.clone(),
                    &presets.sprites,
                    None,
                    scaled_burst_count(48.0, *quality, 128),
                    tf,
                    None,
                    now_secs,
                );

                // `CG_GibPlayer`: the gibbed character's `.gibs` models from its body tags,
                // falling back to the stock `models/gibs/*.md3` (`.mdc`) set whenever the dead
                // player's rig is already gone or carries no `.gibs` file; `FragmentModel` keeps
                // the matte placeholder chunk only if the VFS has no gib models at all.
                let fallback_models: Vec<String> = crate::vfx::fragments::STOCK_GIB_MODELS
                    .iter()
                    .map(|p| (*p).to_owned())
                    .collect();
                let models: &[String] = nearest_gib_models(&gib_rigs, *pos)
                    .filter(|m| !m.is_empty())
                    .unwrap_or(&fallback_models);
                let mut seed = (pos.x.abs() * 13.7 + pos.z.abs() * 5.3).to_bits();
                let launched: Vec<PlayerGibChunk> = crate::vfx::fragments::launch_character_gibs(
                    models,
                    bevy_to_et_pos(*pos),
                    bevy_to_et_pos(up),
                    || crate::vfx::routing::next_roll(&mut seed),
                )
                .into_iter()
                .enumerate()
                .map(|(i, (model, p, v))| PlayerGibChunk {
                    model,
                    pos: crate::vfx::et_pos_to_bevy(p),
                    rotation: Quat::IDENTITY,
                    velocity: crate::vfx::et_dir_to_bevy(v),
                    angular_velocity: crate::vfx::fragments::gib_angular_velocity_bevy(|| {
                        let _ = crate::vfx::routing::next_roll(&mut seed);
                        seed
                    }),
                    lifetime_sec: gib_lifetime_secs(i),
                })
                .collect();
                for chunk in launched {
                    spawn_gib_chunk(&mut commands, presets, rings, &chunk, false);
                }
            }
            SpawnVfxEvent::PlayerGibs { chunks, on_fire } => {
                if !gore.gibs_enabled() {
                    continue;
                }
                for chunk in chunks {
                    spawn_gib_chunk(&mut commands, presets, rings, chunk, *on_fire);
                }
            }
            SpawnVfxEvent::FlamethrowerJet {
                pos,
                dir,
                follow_local_muzzle,
            } => {
                let (spawn_pos, spawn_dir) = if *follow_local_muzzle
                    && let Some(live) = anchors
                        .as_deref()
                        .and_then(|a| a.first_person.and_then(|(c, _, _)| a.anchor(c)))
                {
                    live
                } else {
                    (*pos, *dir)
                };
                let forward = spawn_dir.normalize_or(Vec3::Z);
                let rot = Quat::from_rotation_arc(Vec3::Z, forward);
                let count = scaled_burst_count(22.0, *quality, 128);
                emit_pooled_burst(
                    &mut commands,
                    burst_pool,
                    &mut pooled,
                    BurstArchetype::FlamethrowerJet,
                    if depth_material.is_some() {
                        presets.flamethrower_jet_soft_depth.clone()
                    } else {
                        presets.flamethrower_for(*quality)
                    },
                    &presets.sprites,
                    depth_material.as_ref(),
                    count,
                    Transform::from_translation(spawn_pos).with_rotation(rot),
                    Some(LocalMuzzleFollow {
                        active: *follow_local_muzzle,
                        remaining_sec: if *follow_local_muzzle { 0.05 } else { 0.0 },
                    }),
                    now_secs,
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
            SpawnVfxEvent::ShellCasing { pos, vel, model } => {
                let Some(brass_secs) = gore.brass_lifetime_secs() else {
                    continue;
                };
                // Spread the lifetimes like `random()` without a shared RNG.
                let roll = (pos.x.abs() * 7.31 + pos.z.abs() * 3.17).fract();
                let lifetime = model.lifetime_secs(brass_secs, roll);
                // `cg_brassTime > 0` ejects brass on every preset (Classic included).
                let brass_parts = brass_cache.and_then(|cache| cache.parts(*model));
                emit_pooled_shell_casing(
                    &mut commands,
                    shell_pool,
                    spawned_shells_this_run,
                    &mut pooled_shells,
                    presets,
                    brass_parts,
                    *pos,
                    *vel,
                    *model,
                    lifetime,
                    eff_vl.combat_debris,
                    brass_vfs_id,
                    &mut debris_count,
                );
            }
            SpawnVfxEvent::SmokePlume {
                pos,
                radius,
                duration_sec,
                kind,
            } => {
                let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
                let plume = spawn_smoke_plume_with(
                    &mut commands,
                    presets,
                    *quality,
                    *pos,
                    *radius,
                    *duration_sec,
                    *kind,
                    smoke_pvs_cluster(bsp, *pos, *radius, *kind),
                    depth_material.as_ref(),
                );
                track_capped(&mut commands, &mut rings.smoke_plumes, plume);
            }
            SpawnVfxEvent::Tracer { start, end, color } => {
                let delta = *end - *start;
                let length = delta.length();
                if length <= 1e-3 {
                    continue;
                }
                let dir = delta / length;
                // `CG_SpawnTracer`: a `cg_tracerLength` streak flying at `cg_tracerSpeed`;
                // paths too short for a streak keep the instant full-length beam.
                let (streak, flight_sec, velocity) = match gore.tracer_flight(length) {
                    Some((streak, secs)) => (streak, secs, dir * gore.tracer_speed),
                    None => (length, 0.05, Vec3::ZERO),
                };
                let midpoint = *start + dir * (streak * 0.5);
                let width = (gore.tracer_width / 0.8).max(0.05);
                let rot = Quat::from_rotation_arc(Vec3::Z, dir);
                let mat = presets
                    .tracer_materials
                    .get_or_insert(*color, &mut materials);
                let transform = Transform::from_translation(midpoint)
                    .with_rotation(rot)
                    .with_scale(Vec3::new(width, width, streak));
                emit_pooled_tracer(
                    &mut commands,
                    tracer_pool,
                    spawned_tracers_this_run,
                    &mut pooled_tracers,
                    &presets.tracer_mesh,
                    mat,
                    transform,
                    velocity,
                    flight_sec,
                );
            }
            SpawnVfxEvent::SmokePuff {
                pos,
                drift,
                radius,
                color,
                duration_sec,
            } => {
                let life = duration_sec.clamp(0.2, 10.0);
                let props = EffectProperties::default().with_properties([
                    ("tint".to_owned(), tint_value(*color).into()),
                    ("size".to_owned(), radius.clamp(2.0, 256.0).into()),
                    ("drift".to_owned(), (*drift).into()),
                    ("life".to_owned(), life.into()),
                    (PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into()),
                ]);
                spawn_tinted_burst(
                    &mut commands,
                    &mut rings.tinted,
                    if depth_material.is_some() {
                        presets.fx.smoke_puff_soft_depth.clone()
                    } else {
                        presets.fx.smoke_puff.clone()
                    },
                    Some(&presets.sprites.smoke_puff),
                    depth_material.as_ref(),
                    scaled_burst_count(6.0, *quality, 48),
                    Transform::from_translation(*pos),
                    props,
                    life * 1.25 + 0.1,
                    Some(LitParticleKind::DustOrDebris),
                );
            }
            SpawnVfxEvent::Debris {
                pos,
                normal,
                color,
                scale,
            } => {
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                let s = scale.clamp(0.5, 3.0);
                let chunks = EffectProperties::default().with_properties([
                    ("tint".to_owned(), tint_value(*color).into()),
                    (PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into()),
                ]);
                spawn_tinted_burst(
                    &mut commands,
                    &mut rings.tinted,
                    presets.fx.debris_tinted.clone(),
                    Some(&presets.sprites.ground_splash),
                    None,
                    scaled_burst_count(14.0 * s, *quality, 96),
                    Transform::from_translation(*pos).with_rotation(rot),
                    chunks,
                    1.8,
                    Some(LitParticleKind::DustOrDebris),
                );
                let dust = color.to_srgba().mix(&Srgba::new(0.7, 0.68, 0.64, 1.0), 0.5);
                let puff = EffectProperties::default().with_properties([
                    (
                        "tint".to_owned(),
                        tint_value(Color::Srgba(dust.with_alpha(0.6))).into(),
                    ),
                    ("size".to_owned(), (18.0 * s).into()),
                    ("drift".to_owned(), (up * 12.0).into()),
                    ("life".to_owned(), 1.6_f32.into()),
                    (PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into()),
                ]);
                spawn_tinted_burst(
                    &mut commands,
                    &mut rings.tinted,
                    if depth_material.is_some() {
                        presets.fx.smoke_puff_soft_depth.clone()
                    } else {
                        presets.fx.smoke_puff.clone()
                    },
                    Some(&presets.sprites.smoke_puff),
                    depth_material.as_ref(),
                    scaled_burst_count(5.0, *quality, 48),
                    Transform::from_translation(*pos),
                    puff,
                    2.2,
                    Some(LitParticleKind::DustOrDebris),
                );
            }
            SpawnVfxEvent::BubbleTrail { start, end } => {
                let delta = *end - *start;
                let steps = ((delta.length() / 48.0).ceil() as usize).clamp(1, 8);
                for i in 0..steps {
                    let t = (i as f32 + 0.5) / steps as f32;
                    emit_pooled_burst(
                        &mut commands,
                        burst_pool,
                        &mut pooled,
                        BurstArchetype::Bubbles,
                        presets.fx.bubbles.clone(),
                        &presets.sprites,
                        None,
                        scaled_burst_count(3.0, *quality, 16),
                        Transform::from_translation(*start + delta * t),
                        None,
                        now_secs,
                    );
                }
            }
        }
    }
}

/// Spawns one ballistic gib chunk (`CG_LaunchGib`) tracked by `rings.gib_chunks`.
fn spawn_gib_chunk(
    commands: &mut Commands,
    presets: &VfxEffectPresets,
    rings: &mut TransientVfxRings,
    chunk: &PlayerGibChunk,
    on_fire: bool,
) {
    let mut ec = commands.spawn((
        Mesh3d(presets.gib_chunk_mesh.clone()),
        MeshMaterial3d(presets.gib_chunk_material.clone()),
        Transform::from_translation(chunk.pos).with_rotation(chunk.rotation),
        NotShadowCaster,
        ShellCasingPhysics {
            velocity: chunk.velocity,
            angular_velocity: chunk.angular_velocity,
        },
        WorldBounce {
            bounces_remaining: 1,
            bounce_factor: 0.3,
        },
        GibChunk::default(),
        EphemeralVfx {
            remaining_sec: chunk.lifetime_sec,
        },
        crate::vfx::fragments::FragmentFade::new(crate::vfx::fragments::FRAGMENT_FADE_SECS),
        crate::vfx::fragments::FragmentModel {
            path: chunk.model.clone(),
            skin: None,
        },
    ));
    ec.with_children(|child| {
        child.spawn((
            GibBloodTrail,
            ParticleEffect::new(presets.fx.blood_trail.clone()),
            EffectMaterial {
                images: vec![presets.sprites.blood_splat.clone()],
            },
            EffectSpawner::new(&SpawnerSettings::rate(36.0.into())),
            EffectProperties::default()
                .with_properties([(PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into())]),
            LitParticleEmitter::new(LitParticleKind::DustOrDebris),
            Transform::default(),
        ));
        if on_fire {
            child.spawn((
                ParticleEffect::new(presets.fx.fire.clone()),
                EffectSpawner::new(&SpawnerSettings::rate(18.0.into())),
                EffectProperties::default().with_properties([
                    ("size".to_owned(), 10.0_f32.into()),
                    ("drift".to_owned(), Vec3::ZERO.into()),
                ]),
                Transform::default(),
            ));
        }
    });
    let entity = ec.id();
    track_capped(commands, &mut rings.gib_chunks, entity);
}

/// Gib chunk lifetime (`CG_LaunchGib`: `endTime = startTime + 20000 + crandom() * 5000`,
/// `15..=25` s), spread deterministically per chunk for non-RNG callers.
#[must_use]
pub fn gib_lifetime_secs(index: usize) -> f32 {
    15.0 + ((index * 3) % 11) as f32
}

/// `character->gibModels` of the character rig nearest to a gib burst at `pos` (Bevy space,
/// within 96 units), if its `.char` has a `.gibs` file.
fn nearest_gib_models<'a>(
    rigs: &'a Query<(&crate::render::characters::CharacterRig, &GlobalTransform)>,
    pos: Vec3,
) -> Option<&'a [String]> {
    rigs.iter()
        .map(|(rig, tf)| (rig, tf.translation().distance_squared(pos)))
        .filter(|(rig, d)| *d < 96.0 * 96.0 && !rig.character.gib_models.is_empty())
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(rig, _)| rig.character.gib_models.as_slice())
}

/// Pooled bursts for a non-flesh bullet impact on `surface` (`(archetype, effect, base count)`).
fn impact_bursts(
    fx: &EffectLibrary,
    presets: &VfxEffectPresets,
    surface: ImpactSurface,
) -> Vec<(BurstArchetype, Handle<EffectAsset>, f32)> {
    let dust = |n: f32| (BurstArchetype::ImpactDust, fx.impact_dust.clone(), n);
    match surface {
        ImpactSurface::Metal => vec![
            (
                BurstArchetype::ImpactSparks,
                presets.impact_sparks.clone(),
                28.0,
            ),
            dust(4.0),
        ],
        ImpactSurface::Stone | ImpactSurface::Flesh => vec![dust(10.0)],
        ImpactSurface::Wood => vec![
            (BurstArchetype::ImpactWood, fx.impact_wood.clone(), 10.0),
            dust(4.0),
        ],
        ImpactSurface::Dirt => vec![
            (BurstArchetype::ImpactDirt, fx.impact_dirt.clone(), 12.0),
            dust(6.0),
        ],
        ImpactSurface::Snow => vec![(BurstArchetype::ImpactSnow, fx.impact_snow.clone(), 12.0)],
        ImpactSurface::Glass => vec![(BurstArchetype::ImpactGlass, fx.impact_glass.clone(), 14.0)],
        ImpactSurface::Carpet => vec![dust(6.0)],
    }
}

/// Spawns an unpooled one-shot burst carrying per-instance [`EffectProperties`] (tint / size),
/// ring-capped by [`MAX_TINTED_BURSTS`].
#[allow(clippy::too_many_arguments)]
fn spawn_tinted_burst(
    commands: &mut Commands,
    ring: &mut VfxEntityRing,
    handle: Handle<EffectAsset>,
    sprite: Option<&Handle<Image>>,
    depth_material: Option<&EffectMaterial>,
    count: f32,
    transform: Transform,
    props: EffectProperties,
    lifetime_sec: f32,
    lit_kind: Option<LitParticleKind>,
) {
    let material = match (sprite, depth_material) {
        (Some(sprite), depth) => Some(VfxSpriteTextures::material(sprite, depth)),
        (None, Some(depth)) => Some(depth.clone()),
        (None, None) => None,
    };
    let mut ec = commands.spawn((
        ParticleEffect::new(handle),
        EffectSpawner::new(&SpawnerSettings::once(count.into())),
        props,
        transform,
        EphemeralVfx {
            remaining_sec: lifetime_sec,
        },
    ));
    if let Some(material) = material {
        ec.insert(material);
    }
    if depth_material.is_some() {
        ec.insert(SoftDepthParticle);
    }
    if let Some(kind) = lit_kind {
        ec.insert(LitParticleEmitter::new(kind));
    }
    let entity = ec.id();
    track_capped(commands, ring, entity);
}
