//! [`SpawnVfxEvent`] consumer: routes combat events into pooled bursts, tracers, brass, gibs,
//! smoke and companion combat lights.

mod combat;
mod impacts;

pub(super) use combat::tracer_kinematics;

use bevy_hanabi::{
    EffectAsset, EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};

use super::pools::*;
use super::water::{
    UnderwaterBlast, emit_boat_wake_spray, emit_bullet_water_splash, emit_underwater_explosion,
    emit_water_blast_plume, emit_water_splash,
};
use super::*;
use crate::bridge::ClientGameSession;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::fog::MapCollision;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::visual_lab::{VisualLabConfig, VisualLabRuntimeAssets};
use crate::vfx::gore::GoreSettings;
use crate::vfx::lights::{ActiveCombatLight, CombatLightPool, SpawnCombatLightEvent};
use crate::vfx::particle_lighting::{
    LitParticleEmitter, LitParticleKind, ParticleSunInput, compute_particle_light_tint,
};
use crate::vfx::smoke::ActiveSmokePlume;
use crate::vfx::soft_particles::{SoftDepthParticle, SoftParticleDepth};
use crate::vfx::sorted_smoke::{SortedSmokeEmitter, SortedSmokePool};

/// Context for pushing one-shot sorted smoke bursts directly into [`SortedSmokePool`] without
/// spawning an intermediate ECS emitter entity.
pub(super) struct SmokeBurstCtx<'a> {
    pub(super) pool: Option<&'a mut SortedSmokePool>,
    pub(super) clip: Option<&'a etgold_physics::ClipMap>,
    pub(super) bsp: Option<&'a etgold_bsp::BspMap>,
    pub(super) sun: Option<ParticleSunInput>,
    pub(super) combat_lights: &'a [ActiveCombatLight],
    pub(super) particle_lighting: bool,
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
    (
        visual_lab,
        visual_lab_runtime,
        render_settings,
        loaded_map,
        soft_depth,
        time,
        clock,
        modfx,
        combat_lights,
    ): (
        Option<Res<VisualLabConfig>>,
        Option<Res<VisualLabRuntimeAssets>>,
        Option<Res<RenderSettings>>,
        Option<Res<LoadedMapAssets>>,
        Option<Res<SoftParticleDepth>>,
        Option<Res<Time>>,
        Option<Res<crate::render::PresentationClock>>,
        Option<Res<crate::vfx::modfx::ModFx>>,
        Option<Res<CombatLightPool>>,
    ),
    (session, mut smoke_pool, mut bubble_pool_res): (
        Option<Res<ClientGameSession>>,
        Option<ResMut<SortedSmokePool>>,
        Option<ResMut<UnderwaterBubblePool>>,
    ),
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
    (mut pooled_tracers, mut pooled_shells, mut pooled_debris, mut pooled_bubbles): (
        TracerPoolQuery<'_, '_>,
        ShellPoolQuery<'_, '_>,
        DebrisPoolQuery<'_, '_>,
        BubblePoolQuery<'_, '_>,
    ),
) {
    let state = &mut *state;
    let connected = session
        .as_deref()
        .is_some_and(ClientGameSession::is_connected);
    let epoch_reset =
        crate::render::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    let bubble_pool = bubble_pool_res
        .as_deref_mut()
        .unwrap_or(&mut state.local_bubbles);
    if state.reset.poll(loaded_map.as_deref(), connected) || epoch_reset {
        for entity in state
            .bursts
            .drain_entities()
            .into_iter()
            .chain(state.tracers.drain_entities())
            .chain(state.shells.drain_entities())
            .chain(state.debris.drain_entities())
            .chain(bubble_pool.drain_entities())
            .chain(state.rings.drain_all())
        {
            commands.entity(entity).try_despawn();
        }
        if let Some(smoke_pool) = smoke_pool.as_deref_mut()
            && smoke_pool.needs_reset_or_seed(loaded_map.as_deref(), connected, clock.as_deref())
        {
            smoke_pool.sync_reset_and_seed(loaded_map.as_deref(), connected, clock.as_deref());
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

    if let Some(smoke_pool) = smoke_pool.as_deref_mut()
        && smoke_pool.needs_reset_or_seed(loaded_map.as_deref(), connected, clock.as_deref())
    {
        smoke_pool.sync_reset_and_seed(loaded_map.as_deref(), connected, clock.as_deref());
    }

    let tracer_pool = &mut state.tracers;
    let shell_pool = &mut state.shells;
    let rings = &mut state.rings;
    state.spawned_tracers_this_run.clear();
    state.spawned_shells_this_run.clear();
    state.spawned_debris_this_run.clear();
    state.spawned_bubbles_this_run.clear();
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
    // Real scene-depth soft fading on every quality once the depth copy exists.
    let depth_material = soft_depth
        .as_deref()
        .filter(|_| eff_vl.soft_particles)
        .and_then(SoftParticleDepth::material);
    let mut debris_count = pooled_debris.iter().count()
        + pooled_shells
            .iter()
            .filter(|(_, _, _, _, _, debris, _)| debris.is_some())
            .count();
    let mut debris = DebrisEmitter {
        pool: &mut state.debris,
        spawned_this_run: &mut state.spawned_debris_this_run,
        query: &mut pooled_debris,
        count: &mut debris_count,
    };
    let mut bubbles = BubbleEmitter {
        pool: bubble_pool,
        spawned_this_run: &mut state.spawned_bubbles_this_run,
        query: &mut pooled_bubbles,
    };
    let mut smoke_ctx = SmokeBurstCtx {
        pool: smoke_pool.as_deref_mut(),
        clip: collision.as_deref().and_then(|c| c.clip.as_deref()),
        bsp: loaded_map.as_deref().and_then(|m| m.bsp.as_deref()),
        sun: ParticleSunInput::from_runtime(visual_lab_runtime.as_deref()),
        combat_lights: combat_lights
            .as_deref()
            .map_or(&[], CombatLightPool::active_lights),
        particle_lighting: eff_vl.particle_lighting,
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

    // A mod `on gib { suppress blood }` binding hides the gib's own blood too: the gore cloud,
    // droplet spray, chunk blood trails and landing marks, not just `BloodPuff`s.
    let blood_suppressed = |pos: Vec3| {
        modfx
            .as_deref()
            .is_some_and(|m| m.suppresses(etgold_cgame::etgfx::StockEffect::Blood, pos))
    };
    for event in events.read() {
        // A server `.etgfx` binding that fired here hides this stock effect.
        if modfx.as_deref().is_some_and(|m| m.suppresses_vfx(event)) {
            continue;
        }
        match event {
            SpawnVfxEvent::Explosion {
                pos,
                normal,
                radius,
                kind,
                surface,
            } => combat::spawn_explosion(
                &mut commands,
                &mut bursts,
                &mut smoke_ctx,
                rings,
                presets,
                *quality,
                depth_material.as_ref(),
                &mut light_writer,
                decor_seq,
                &mut debris,
                *pos,
                *normal,
                *radius,
                *kind,
                *surface,
            ),
            SpawnVfxEvent::UnderwaterExplosion {
                pos,
                radius,
                kind,
                surface_y,
            } => emit_underwater_explosion(
                &mut commands,
                &mut bursts,
                &mut smoke_ctx,
                &mut bubbles,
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
            } => combat::spawn_muzzle_flash(
                &mut commands,
                bursts.now_secs,
                &mut smoke_ctx,
                rings,
                depth_material.as_ref(),
                &mut light_writer,
                live_muzzle,
                weapons.as_deref_mut(),
                vfs.as_deref(),
                collision.as_deref(),
                cvars.as_deref(),
                *pos,
                *dir,
                *weapon_id,
                *follow_local_muzzle,
            ),
            SpawnVfxEvent::ToolSparks { pos, normal } => {
                impacts::spawn_tool_sparks(&mut commands, &mut bursts, presets, *pos, *normal);
            }
            SpawnVfxEvent::MeleeImpact {
                pos,
                normal,
                surface,
            } => impacts::spawn_melee_impact(
                &mut commands,
                &mut bursts,
                presets,
                *pos,
                *normal,
                *surface,
            ),
            SpawnVfxEvent::ImpactSparks {
                pos,
                normal,
                surface,
            } => impacts::spawn_impact_sparks(
                &mut commands,
                &mut bursts,
                presets,
                *quality,
                gore,
                eff_vl.combat_debris,
                &mut debris,
                *pos,
                *normal,
                *surface,
            ),
            SpawnVfxEvent::BloodPuff { pos, normal, scale } => impacts::spawn_blood_puff(
                &mut commands,
                &mut bursts,
                presets,
                *quality,
                gore,
                *pos,
                *normal,
                *scale,
            ),
            SpawnVfxEvent::GibBloodCloud { pos, normal, scale } => impacts::spawn_gib_blood_cloud(
                &mut commands,
                &mut bursts,
                presets,
                *quality,
                gore,
                *pos,
                *normal,
                *scale,
            ),
            SpawnVfxEvent::GibBurst { pos, normal, scale } => impacts::spawn_gib_burst(
                &mut commands,
                &mut bursts,
                rings,
                presets,
                gore,
                gib_cache,
                &gib_rigs,
                !blood_suppressed(*pos),
                *pos,
                *normal,
                *scale,
            ),
            SpawnVfxEvent::PlayerGibs { chunks, on_fire } => impacts::spawn_player_gibs(
                &mut commands,
                &mut bursts,
                rings,
                presets,
                gore,
                gib_cache,
                blood_suppressed,
                chunks,
                *on_fire,
            ),
            SpawnVfxEvent::MortarFlash { pos, normal, scale } => combat::spawn_mortar_flash(
                &mut commands,
                &mut bursts,
                presets,
                depth_material.as_ref(),
                &mut light_writer,
                *pos,
                *normal,
                *scale,
            ),
            SpawnVfxEvent::FlamethrowerJet {
                pos,
                dir,
                follow_local_muzzle,
            } => combat::spawn_flamethrower_jet(
                &mut commands,
                &mut bursts,
                presets,
                *quality,
                depth_material.as_ref(),
                &mut light_writer,
                live_muzzle,
                *pos,
                *dir,
                *follow_local_muzzle,
            ),
            SpawnVfxEvent::ShellCasing { pos, vel, model } => combat::spawn_shell_casing(
                &mut commands,
                shell_pool,
                spawned_shells_this_run,
                &mut pooled_shells,
                presets,
                brass_cache,
                brass_vfs_id,
                gore,
                eff_vl.combat_debris,
                debris.count,
                *pos,
                *vel,
                *model,
            ),
            SpawnVfxEvent::SmokePlume {
                pos,
                radius,
                duration_sec,
                kind,
            } => combat::spawn_smoke_plume(
                &mut commands,
                rings,
                presets,
                *quality,
                loaded_map.as_deref(),
                depth_material.as_ref(),
                *pos,
                *radius,
                *duration_sec,
                *kind,
            ),
            SpawnVfxEvent::Tracer {
                start,
                end,
                color,
                local_muzzle_hand,
            } => combat::spawn_tracer(
                &mut commands,
                tracer_pool,
                spawned_tracers_this_run,
                &mut pooled_tracers,
                &mut presets.tracer_materials,
                &presets.tracer_mesh,
                &mut materials,
                gore,
                *start,
                *end,
                *color,
                *local_muzzle_hand,
            ),
            SpawnVfxEvent::SmokePuff {
                pos,
                drift,
                radius,
                color,
                duration_sec,
            } => combat::spawn_smoke_puff(
                &mut commands,
                &mut smoke_ctx,
                rings,
                *quality,
                depth_material.is_some(),
                *pos,
                *drift,
                *radius,
                *color,
                *duration_sec,
            ),
            SpawnVfxEvent::Debris {
                pos,
                normal,
                color,
                scale,
            } => combat::spawn_debris(
                &mut commands,
                &mut smoke_ctx,
                rings,
                presets,
                *quality,
                depth_material.is_some(),
                *pos,
                *normal,
                *color,
                *scale,
            ),
            SpawnVfxEvent::BubbleTrail { start, end } => {
                impacts::spawn_bubble_trail(&mut commands, &mut bursts, presets, *start, *end);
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
                &mut bubbles,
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
                &mut bubbles,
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
            } => impacts::spawn_water_drips_event(
                &mut commands,
                rings,
                presets,
                *quality,
                *pos,
                *vel,
                *follow,
                *offset,
                *duration_sec,
                *rate,
            ),
            SpawnVfxEvent::BoatWakeSpray {
                pos,
                vel,
                outward,
                intensity,
            } => emit_boat_wake_spray(
                &mut commands,
                &mut bursts,
                presets,
                *pos,
                *vel,
                *outward,
                *intensity,
            ),
            // Presentation-only hook for `.etgfx` bindings (`vfx::modfx`); stock ET draws nothing.
            SpawnVfxEvent::ItemPickup { .. } => {}
        }
    }
}

/// Pooled bursts for a non-flesh bullet impact on `surface` (`(archetype, effect, base count)`).
fn impact_bursts(
    presets: &VfxEffectPresets,
    surface: ImpactSurface,
) -> [Option<(BurstArchetype, Handle<EffectAsset>, f32)>; 2] {
    let fx = &presets.fx;
    let dust = |n: f32| Some((BurstArchetype::ImpactDust, fx.impact_dust.clone(), n));
    match surface {
        ImpactSurface::Metal => [
            Some((
                BurstArchetype::ImpactSparks,
                presets.impact_sparks.clone(),
                28.0,
            )),
            dust(4.0),
        ],
        ImpactSurface::Stone | ImpactSurface::Flesh => [dust(10.0), None],
        ImpactSurface::Wood => [
            Some((BurstArchetype::ImpactWood, fx.impact_wood.clone(), 10.0)),
            dust(4.0),
        ],
        ImpactSurface::Dirt => [
            Some((BurstArchetype::ImpactDirt, fx.impact_dirt.clone(), 12.0)),
            dust(6.0),
        ],
        ImpactSurface::Snow => [
            Some((BurstArchetype::ImpactSnow, fx.impact_snow.clone(), 12.0)),
            None,
        ],
        ImpactSurface::Glass => [
            Some((BurstArchetype::ImpactGlass, fx.impact_glass.clone(), 14.0)),
            None,
        ],
        ImpactSurface::Carpet => [dust(6.0), None],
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

/// Emits a one-shot depth-sorted smoke burst directly into [`SortedSmokePool`] (sampling
/// lightgrid/combat lighting once at spawn), avoiding per-shot/explosion ECS entity churn.
/// Falls back to spawning a capped entity only when [`SortedSmokePool`] is absent in minimal tests.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_sorted_smoke_burst(
    commands: &mut Commands,
    smoke_ctx: &mut SmokeBurstCtx<'_>,
    ring: &mut VfxEntityRing,
    emitter: SortedSmokeEmitter,
    transform: Transform,
    soft_depth: bool,
    remaining_sec: f32,
    lit_kind: LitParticleKind,
) {
    if let Some(pool) = smoke_ctx.pool.as_deref_mut() {
        let light_rgb = if smoke_ctx.particle_lighting {
            compute_particle_light_tint(
                transform.translation,
                lit_kind,
                smoke_ctx.bsp,
                smoke_ctx.sun,
                smoke_ctx.combat_lights,
            )
        } else {
            Vec3::ONE
        };
        pool.emit_one_shot_burst(emitter, transform, light_rgb, smoke_ctx.clip);
        return;
    }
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

/// Surface-matched 3D impact debris (wood splinters, stone chips, snow) for a non-flesh bullet
/// impact, pooled in place up to [`MAX_EXP_COMBAT_DEBRIS`].
fn spawn_impact_chips(
    commands: &mut Commands,
    presets: &VfxEffectPresets,
    surface: ImpactSurface,
    pos: Vec3,
    up: Vec3,
    debris: &mut DebrisEmitter<'_, '_, '_>,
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
        let a = (i as f32) * std::f32::consts::TAU / (chips as f32) + pos.x * 0.1;
        let spread = (tangent * a.cos() + bitangent * a.sin()) * (55.0 + i as f32 * 18.0);
        debris.emit(
            commands,
            DebrisShot {
                mesh: mesh.clone(),
                material: mat.clone(),
                transform: Transform::from_translation(pos + up * 1.5),
                velocity: up * (95.0 + i as f32 * 24.0) + spread,
                angular_velocity: Vec3::new(11.0, 8.0 + i as f32 * 2.0, 14.0),
                bounces_remaining: 2,
                lifetime_sec: 1.1,
            },
        );
    }
}
