//! [`SpawnVfxEvent`] consumer: routes combat events into pooled bursts, tracers, brass, gibs,
//! smoke and companion combat lights.

use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy_hanabi::{
    EffectAsset, EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};

use super::gibs::{
    GIB_SPRAY_SCALE, emit_gore_spray, launch_gib_burst_chunks, nearest_gib_models, spawn_gib_chunk,
};
use super::pools::*;
use super::water::{
    UnderwaterBlast, WaterDrips, emit_bullet_water_splash, emit_underwater_explosion,
    emit_water_blast_plume, emit_water_splash, spawn_water_drips,
};
use super::*;
use crate::bridge::ClientGameSession;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::{bevy_to_et_normal, bevy_to_et_pos, et_to_bevy_pos};
use crate::render::fog::MapCollision;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::visual_lab::VisualLabConfig;
use crate::vfx::effects::tint_value;
use crate::vfx::gore::GoreSettings;
use crate::vfx::lights::{
    CombatLightKind, EXPLOSION_DECAY_SEC, FLAMETHROWER_DECAY_SEC, MUZZLE_FLASH_DECAY_SEC,
    MUZZLE_FLASH_DLIGHT_RANGE, SpawnCombatLightEvent,
};
use crate::vfx::particle_lighting::{LitParticleEmitter, LitParticleKind, PARTICLE_LIGHT_PROP};
use crate::vfx::smoke::{ActiveSmokePlume, smoke_pvs_cluster, spawn_smoke_plume_with};
use crate::vfx::soft_particles::{SoftDepthParticle, SoftParticleDepth};
use crate::vfx::sorted_smoke::SortedSmokeEmitter;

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
    (visual_lab, render_settings, loaded_map, soft_depth, time, clock, modfx): (
        Option<Res<VisualLabConfig>>,
        Option<Res<RenderSettings>>,
        Option<Res<LoadedMapAssets>>,
        Option<Res<SoftParticleDepth>>,
        Option<Res<Time>>,
        Option<Res<crate::render::PresentationClock>>,
        Option<Res<crate::vfx::modfx::ModFx>>,
    ),
    session: Option<Res<ClientGameSession>>,
    (mut state, mut last_clock_epoch): (Local<VfxSpawnState>, Local<u64>),
    (mut weapons, vfs, brass_cache, gib_cache, anchors, collision, cvars): (
        Option<ResMut<crate::render::weapons::WeaponAssetCache>>,
        Option<Res<crate::render::bsp_loader::MapVfsResource>>,
        Option<Res<crate::vfx::fragments::BrassModelCache>>,
        Option<Res<crate::vfx::fragments::GibModelCache>>,
        Option<Res<crate::render::weapons::MuzzleAnchors>>,
        Option<Res<MapCollision>>,
        Option<Res<crate::ui::CvarStore>>,
    ),
    existing_debris: Query<(), (With<ExpCombatDebris>, Without<PooledShellCasing>)>,
    alive: Query<
        (),
        Or<(
            With<EphemeralVfx>,
            With<ActiveSmokePlume>,
            With<GibBloodTrail>,
        )>,
    >,
    gib_rigs: Query<(&crate::render::characters::CharacterRig, &GlobalTransform)>,
    mut pooled: PooledBurstQuery<'_, '_>,
    (mut pooled_tracers, mut pooled_shells): (TracerPoolQuery<'_, '_>, ShellPoolQuery<'_, '_>),
) {
    let state = &mut *state;
    let connected = session
        .as_deref()
        .is_some_and(ClientGameSession::is_connected);
    let epoch_reset =
        crate::render::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    if state.reset.poll(loaded_map.as_deref(), connected) || epoch_reset {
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
        if epoch_reset {
            state.decor_seq = clock
                .as_deref()
                .and_then(|c| c.derive_seed_u32("vfx_decor", 0))
                .unwrap_or(0);
        }
    }
    // Spawn commands from the previous run are applied by now, so anything missing from
    // `alive` already expired on its own.
    state.rings.retain_alive(|e| alive.contains(e));
    if events.is_empty() {
        return;
    }

    let tracer_pool = &mut state.tracers;
    let shell_pool = &mut state.shells;
    let rings = &mut state.rings;
    state.spawned_tracers_this_run.clear();
    state.spawned_shells_this_run.clear();
    let spawned_tracers_this_run = &mut state.spawned_tracers_this_run;
    let spawned_shells_this_run = &mut state.spawned_shells_this_run;
    let decor_seq = &mut state.decor_seq;

    let gore = gore.map(|g| *g).unwrap_or_default();
    let Some(presets) = presets.as_deref_mut() else {
        // Drain messages even before startup presets exist so nothing piles up.
        events.clear();
        return;
    };
    let preset = render_settings
        .as_deref()
        .map_or(VisualPreset::EtGold, |s| s.preset);
    let map_name = loaded_map.as_deref().and_then(|m| m.map_name.as_deref());
    let eff_vl = visual_lab
        .as_deref()
        .map(|cfg| cfg.effective(preset, map_name))
        .unwrap_or_default();
    let eff_quality = if eff_vl.soft_particles && *quality == VfxQuality::Classic {
        VfxQuality::Enhanced
    } else {
        *quality
    };
    // `#200`: real scene-depth soft fading on every quality once the depth copy exists.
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
    let gib_cache = gib_cache.as_deref();
    let brass_vfs_id = brass_cache.map_or(0, crate::vfx::fragments::BrassModelCache::vfs_id);
    let live_muzzle = live_first_person_muzzle(anchors.as_deref());
    let mut bursts = BurstEmitter {
        pool: &mut state.bursts,
        query: &mut pooled,
        sprites: &presets.sprites,
        quality: *quality,
        now_secs: match (clock.as_deref(), time.as_deref()) {
            (Some(c), _) if c.is_deterministic() => c.elapsed_secs_f64(),
            (_, Some(t)) => t.elapsed_secs_f64(),
            _ => 0.0,
        },
    };

    // A mod `on gib { suppress blood }` binding hides the gib's own blood too (#34): the gore
    // cloud, droplet spray, chunk blood trails and landing marks, not just `BloodPuff`s.
    let blood_suppressed = |pos: Vec3| {
        modfx
            .as_deref()
            .is_some_and(|m| m.suppresses(etgold_cgame::etgfx::StockEffect::Blood, pos))
    };
    for event in events.read() {
        // A server `.etgfx` binding that fired here hides this stock effect (#32).
        if modfx.as_deref().is_some_and(|m| m.suppresses_vfx(event)) {
            continue;
        }
        match event {
            SpawnVfxEvent::Explosion { pos, radius, kind } => {
                let scale = (*radius / 128.0).clamp(0.45, 3.0) * kind.scale_factor();
                let tf = Transform::from_translation(*pos).with_scale(Vec3::splat(scale));
                bursts.emit_with(
                    &mut commands,
                    BurstArchetype::ExplosionFireball,
                    if depth_material.is_some() {
                        presets.explosion_fireball_soft_depth.clone()
                    } else {
                        presets.fireball_for(eff_quality)
                    },
                    72.0,
                    256,
                    tf,
                    depth_material.as_ref(),
                    None,
                );
                if *quality != VfxQuality::Classic
                    || matches!(
                        kind,
                        ExplosionKind::Dynamite
                            | ExplosionKind::Artillery
                            | ExplosionKind::Airstrike
                    )
                {
                    bursts.emit(
                        &mut commands,
                        BurstArchetype::ExplosionEmbers,
                        presets.explosion_embers.clone(),
                        96.0,
                        256,
                        tf,
                    );
                }
                // Layered blast stages (`CG_MissileHitWall` impact particles): heavy ordnance
                // throws a dusty shockwave ring, a dirt geyser and a lingering dark smoke
                // column; grenades get a lighter smoke / dirt kick outside Classic.
                if kind.is_major() || *quality != VfxQuality::Classic {
                    let weight = if kind.is_major() { 1.0 } else { 0.45 };
                    let blast_count =
                        scaled_burst_count(24.0 * weight, *quality, 64).round() as u32;
                    spawn_sorted_smoke_burst(
                        &mut commands,
                        &mut rings.tinted,
                        SortedSmokeEmitter::blast_smoke_burst(blast_count),
                        tf,
                        depth_material.is_some(),
                        4.8,
                        LitParticleKind::ExplosionSmoke,
                    );
                    bursts.emit(
                        &mut commands,
                        BurstArchetype::BlastDirt,
                        presets.fx.blast_dirt.clone(),
                        64.0 * weight,
                        128,
                        tf,
                    );
                    if kind.is_major() {
                        bursts.emit(
                            &mut commands,
                            BurstArchetype::Shockwave,
                            presets.fx.shockwave.clone(),
                            56.0,
                            96,
                            tf,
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
            SpawnVfxEvent::UnderwaterExplosion {
                pos,
                radius,
                kind,
                surface_y,
            } => emit_underwater_explosion(
                &mut commands,
                &mut bursts,
                rings,
                presets,
                eff_quality,
                depth_material.as_ref(),
                &mut light_writer,
                decor_seq,
                UnderwaterBlast {
                    pos: *pos,
                    radius: *radius,
                    kind: *kind,
                    surface_y: *surface_y,
                },
            ),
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
                let (spawn_pos, spawn_dir) = live_muzzle
                    .filter(|_| *follow_local_muzzle)
                    .unwrap_or((*pos, *dir));
                let forward = spawn_dir.normalize_or(Vec3::Z);
                let clip = collision.as_deref().and_then(|c| c.clip.as_deref());
                let muzzle_et = bevy_to_et_pos(spawn_pos);
                let underwater = clip.is_some_and(|c| {
                    c.point_contents(muzzle_et, 0) & etgold_physics::contents::MASK_WATER != 0
                });

                // ET:Legacy barrel smoke puffs (`cg_weapons.c:2519-2553`): Sten / MP34, deployed
                // mortar, and Panzerfaust / Bazooka emit light muzzle smoke even when flashless.
                if !underwater
                    && should_draw_muzzle_flash(cg_muzzle_flash, *follow_local_muzzle)
                    && let Some((alpha, radius, duration_sec)) =
                        barrel_smoke_puff_spec(*weapon_id, *follow_local_muzzle)
                {
                    spawn_sorted_smoke_burst(
                        &mut commands,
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

                // `CG_AddPlayerWeapon` (`cg_weapons.c:2557-2642`): weapons without `flashModel`
                // (silenced / flashless weapons) emit neither flash models nor dlights, and
                // missing / zero `flashDlightColor` never falls back to bright orange. The flame
                // itself is rendered by the authentic 3D `*_flash.mdc` model in `render::viewmodel`,
                // `render::weapons::held`, `bridge::world::mounted`, and `render::vehicles`.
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
                if let Some(flash_color) = muzzle_flash_dlight_color(
                    has_flash_model,
                    raw_dlight_color,
                    *follow_local_muzzle,
                    (cg_muzzle_flash, cg_muzzle_flash_dlight),
                    underwater,
                ) {
                    let dlight_et = resolve_muzzle_dlight_origin_et(
                        clip,
                        muzzle_et,
                        bevy_to_et_normal(forward),
                    );
                    let now_ms = (bursts.now_secs * 1000.0) as i32;
                    let jitter = crate::render::weapons::muzzle_flash_dlight_jitter(
                        now_ms,
                        i32::from(*weapon_id),
                    );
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
            SpawnVfxEvent::ToolSparks { pos, normal } => {
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                bursts.emit(
                    &mut commands,
                    BurstArchetype::ToolSparks,
                    presets.tool_sparks.clone(),
                    7.0,
                    32,
                    Transform::from_translation(*pos).with_rotation(rot),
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
                        bursts.emit(
                            &mut commands,
                            BurstArchetype::ToolSparks,
                            presets.tool_sparks.clone(),
                            3.0,
                            16,
                            Transform::from_translation(*pos)
                                .with_rotation(rot)
                                .with_scale(Vec3::splat(0.55)),
                        );
                        bursts.emit(
                            &mut commands,
                            BurstArchetype::ImpactDust,
                            presets.fx.impact_dust.clone(),
                            2.0,
                            16,
                            Transform::from_translation(*pos)
                                .with_rotation(rot)
                                .with_scale(Vec3::splat(0.4)),
                        );
                    }
                    ImpactSurface::Snow => {
                        bursts.emit(
                            &mut commands,
                            BurstArchetype::ImpactSnow,
                            presets.fx.impact_snow.clone(),
                            3.0,
                            16,
                            Transform::from_translation(*pos)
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
                            &mut commands,
                            BurstArchetype::ImpactDust,
                            presets.fx.impact_dust.clone(),
                            3.0,
                            16,
                            Transform::from_translation(*pos)
                                .with_rotation(rot)
                                .with_scale(Vec3::splat(0.45)),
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
                    bursts.emit(
                        &mut commands,
                        BurstArchetype::BloodPuff,
                        presets.blood_puff_for(*quality),
                        18.0,
                        96,
                        tf,
                    );
                    bursts.emit(
                        &mut commands,
                        BurstArchetype::BloodDroplets,
                        presets.blood_droplets.clone(),
                        22.0,
                        128,
                        tf,
                    );
                    continue;
                }
                // Surface-matched impact particles (`CG_AddCommonImpact` per sound surface):
                // only metal sparks; stone puffs dust, wood splinters, dirt throws clods,
                // snow puffs white, glass shatters.
                for (archetype, handle, base) in impact_bursts(presets, *surface) {
                    bursts.emit(
                        &mut commands,
                        archetype,
                        handle,
                        base,
                        96,
                        Transform::from_translation(*pos).with_rotation(rot),
                    );
                }
                if eff_vl.combat_debris {
                    let count = &mut debris_count;
                    spawn_impact_chips(&mut commands, presets, *surface, *pos, up, count);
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
                bursts.emit(
                    &mut commands,
                    BurstArchetype::BloodPuff,
                    presets.blood_puff_for(*quality),
                    18.0,
                    96,
                    tf,
                );
                bursts.emit(
                    &mut commands,
                    BurstArchetype::BloodDroplets,
                    presets.blood_droplets.clone(),
                    22.0,
                    128,
                    tf,
                );
            }
            SpawnVfxEvent::GibBloodCloud { pos, normal, scale } => {
                if !gore.blood_puff_enabled() {
                    continue;
                }
                let up = normal.normalize_or(Vec3::Y);
                let rot = Quat::from_rotation_arc(Vec3::Y, up);
                let s = scale.clamp(0.4, 2.5);
                let tf = Transform::from_translation(*pos)
                    .with_rotation(rot)
                    .with_scale(Vec3::splat(s));
                bursts.emit(
                    &mut commands,
                    BurstArchetype::GibJunctionBlood,
                    presets.gib_junction_blood_for(*quality),
                    18.0,
                    96,
                    tf,
                );
                bursts.emit(
                    &mut commands,
                    BurstArchetype::GibDroplets,
                    presets.gib_droplets.clone(),
                    22.0,
                    128,
                    tf,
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
                let bleeds = !blood_suppressed(*pos);
                if bleeds {
                    emit_gore_spray(&mut commands, &mut bursts, presets, tf);
                }
                let models = nearest_gib_models(&gib_rigs, *pos);
                for chunk in launch_gib_burst_chunks(models, *pos, up) {
                    spawn_gib_chunk(
                        &mut commands,
                        presets,
                        rings,
                        gib_cache,
                        &chunk,
                        false,
                        bleeds,
                    );
                }
            }
            SpawnVfxEvent::PlayerGibs { chunks, on_fire } => {
                if !gore.gibs_enabled() {
                    continue;
                }
                // A thick cloud of blood and arterial spray bursting out of the body's centre,
                // thrown along the average chunk flight direction.
                let n = chunks.len() as f32;
                let center = chunks.iter().map(|c| c.pos).sum::<Vec3>() / n.max(1.0);
                let bleeds = !blood_suppressed(center);
                if bleeds && !chunks.is_empty() {
                    let up =
                        (chunks.iter().map(|c| c.velocity).sum::<Vec3>() / n).normalize_or(Vec3::Y);
                    let tf = Transform::from_translation(center)
                        .with_rotation(Quat::from_rotation_arc(Vec3::Y, up))
                        .with_scale(Vec3::splat(GIB_SPRAY_SCALE));
                    emit_gore_spray(&mut commands, &mut bursts, presets, tf);
                }
                for chunk in chunks {
                    spawn_gib_chunk(
                        &mut commands,
                        presets,
                        rings,
                        gib_cache,
                        chunk,
                        *on_fire,
                        bleeds,
                    );
                }
            }
            SpawnVfxEvent::FlamethrowerJet {
                pos,
                dir,
                follow_local_muzzle,
            } => {
                let (spawn_pos, spawn_dir) = live_muzzle
                    .filter(|_| *follow_local_muzzle)
                    .unwrap_or((*pos, *dir));
                let forward = spawn_dir.normalize_or(Vec3::Z);
                bursts.emit_with(
                    &mut commands,
                    BurstArchetype::FlamethrowerJet,
                    if depth_material.is_some() {
                        presets.flamethrower_jet_soft_depth.clone()
                    } else {
                        presets.flamethrower_for(*quality)
                    },
                    22.0,
                    128,
                    muzzle_transform(spawn_pos, spawn_dir),
                    depth_material.as_ref(),
                    Some(LocalMuzzleFollow {
                        active: *follow_local_muzzle,
                        remaining_sec: if *follow_local_muzzle { 0.05 } else { 0.0 },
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
                    ShellShot {
                        pos: *pos,
                        vel: *vel,
                        model: *model,
                        lifetime,
                        combat_debris: eff_vl.combat_debris,
                    },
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
                let shot = TracerShot {
                    material: presets
                        .tracer_materials
                        .get_or_insert(*color, &mut materials),
                    transform: Transform::from_translation(midpoint)
                        .with_rotation(Quat::from_rotation_arc(Vec3::Z, dir))
                        .with_scale(Vec3::new(width, width, streak)),
                    velocity,
                    flight_sec,
                };
                emit_pooled_tracer(
                    &mut commands,
                    tracer_pool,
                    spawned_tracers_this_run,
                    &mut pooled_tracers,
                    &presets.tracer_mesh,
                    shot,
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
                let count = scaled_burst_count(6.0, *quality, 48).round() as u32;
                spawn_sorted_smoke_burst(
                    &mut commands,
                    &mut rings.tinted,
                    SortedSmokeEmitter::smoke_puff_burst(
                        count,
                        tint_value(*color),
                        radius.clamp(2.0, 256.0),
                        *drift,
                        life,
                    ),
                    Transform::from_translation(*pos),
                    depth_material.is_some(),
                    life * 1.25 + 0.1,
                    LitParticleKind::DustOrDebris,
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
                let count = scaled_burst_count(5.0, *quality, 48).round() as u32;
                spawn_sorted_smoke_burst(
                    &mut commands,
                    &mut rings.tinted,
                    SortedSmokeEmitter::smoke_puff_burst(
                        count,
                        tint_value(Color::Srgba(dust.with_alpha(0.6))),
                        18.0 * s,
                        up * 12.0,
                        1.6,
                    ),
                    Transform::from_translation(*pos),
                    depth_material.is_some(),
                    2.2,
                    LitParticleKind::DustOrDebris,
                );
            }
            SpawnVfxEvent::BubbleTrail { start, end } => {
                let delta = *end - *start;
                let steps = ((delta.length() / 48.0).ceil() as usize).clamp(1, 8);
                for i in 0..steps {
                    let t = (i as f32 + 0.5) / steps as f32;
                    bursts.emit(
                        &mut commands,
                        BurstArchetype::Bubbles,
                        presets.fx.bubbles.clone(),
                        3.0,
                        16,
                        Transform::from_translation(*start + delta * t),
                    );
                }
            }
            SpawnVfxEvent::WaterSplash {
                pos,
                vel,
                intensity,
                exit,
                around_viewer,
            } => emit_water_splash(
                &mut commands,
                &mut bursts,
                presets,
                decor_seq,
                *pos,
                *vel,
                *intensity,
                (*exit, *around_viewer),
            ),
            SpawnVfxEvent::WaterBulletSplash {
                pos,
                normal,
                dir,
                scale,
            } => emit_bullet_water_splash(
                &mut commands,
                &mut bursts,
                presets,
                decor_seq,
                *pos,
                *normal,
                *dir,
                *scale,
            ),
            SpawnVfxEvent::WaterBlastPlume {
                pos,
                normal,
                intensity,
            } => emit_water_blast_plume(
                &mut commands,
                &mut bursts,
                presets,
                *pos,
                *normal,
                *intensity,
            ),
            SpawnVfxEvent::WaterDrips {
                pos,
                vel,
                follow,
                offset,
                duration_sec,
                rate,
            } => {
                let drips = WaterDrips {
                    at: *pos + *offset,
                    vel: *vel,
                    follow: follow.map(|entity_num| FollowPlayerVfx {
                        entity_num,
                        offset: *offset,
                    }),
                    duration_sec: *duration_sec,
                    rate: *rate,
                };
                if let Some(entity) = spawn_water_drips(&mut commands, presets, *quality, drips) {
                    track_capped(&mut commands, &mut rings.tinted, entity);
                }
            }
            // Presentation-only hook for `.etgfx` bindings (`vfx::modfx`); stock ET draws nothing.
            SpawnVfxEvent::ItemPickup { .. } => {}
        }
    }
}

/// Pooled bursts for a non-flesh bullet impact on `surface` (`(archetype, effect, base count)`).
fn impact_bursts(
    presets: &VfxEffectPresets,
    surface: ImpactSurface,
) -> Vec<(BurstArchetype, Handle<EffectAsset>, f32)> {
    let fx = &presets.fx;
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
pub(super) fn spawn_tinted_burst(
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
    let material = effect_material(sprite, depth_material);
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

/// Spawns a one-shot depth-sorted smoke burst tracked by `ring`.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_sorted_smoke_burst(
    commands: &mut Commands,
    ring: &mut VfxEntityRing,
    emitter: SortedSmokeEmitter,
    transform: Transform,
    soft_depth: bool,
    remaining_sec: f32,
    lit_kind: LitParticleKind,
) {
    let mut ec = commands.spawn((
        emitter,
        transform,
        Visibility::Inherited,
        EphemeralVfx { remaining_sec },
        LitParticleEmitter::new(lit_kind),
    ));
    if soft_depth {
        ec.insert(SoftDepthParticle);
    }
    let entity = ec.id();
    track_capped(commands, ring, entity);
}

/// `#200` surface-matched 3D impact debris (wood splinters, stone chips, snow) for a non-flesh
/// bullet impact, ring-capped by [`MAX_EXP_COMBAT_DEBRIS`].
fn spawn_impact_chips(
    commands: &mut Commands,
    presets: &VfxEffectPresets,
    surface: ImpactSurface,
    pos: Vec3,
    up: Vec3,
    debris_count: &mut usize,
) {
    let (mesh, mat, chips) = match surface {
        ImpactSurface::Wood => (&presets.debris_wood_mesh, &presets.debris_wood_material, 3),
        ImpactSurface::Snow => (&presets.debris_stone_mesh, &presets.debris_snow_material, 3),
        _ => (
            &presets.debris_stone_mesh,
            &presets.debris_stone_material,
            2,
        ),
    };
    let tangent = if up.y.abs() < 0.9 {
        up.cross(Vec3::Y).normalize_or(Vec3::X)
    } else {
        up.cross(Vec3::X).normalize_or(Vec3::Z)
    };
    let bitangent = up.cross(tangent).normalize_or(Vec3::Z);
    for i in 0..chips {
        if *debris_count >= MAX_EXP_COMBAT_DEBRIS {
            break;
        }
        let a = (i as f32) * std::f32::consts::TAU / (chips as f32) + pos.x * 0.1;
        let spread = (tangent * a.cos() + bitangent * a.sin()) * (55.0 + i as f32 * 18.0);
        commands.spawn((
            Mesh3d(mesh.clone()),
            MeshMaterial3d(mat.clone()),
            Transform::from_translation(pos + up * 1.5),
            NotShadowCaster,
            NotShadowReceiver,
            ShellCasingPhysics {
                velocity: up * (95.0 + i as f32 * 24.0) + spread,
                angular_velocity: Vec3::new(11.0, 8.0 + i as f32 * 2.0, 14.0),
            },
            ExpCombatDebris {
                bounces_remaining: 2,
            },
            EphemeralVfx { remaining_sec: 1.1 },
        ));
        *debris_count += 1;
    }
}
