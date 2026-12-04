//! Continuous per-entity VFX driven by the interpolated snapshot every frame (ET:Legacy
//! `CG_AddCEntity` effects that have no event):
//!
//! - `ET_MISSILE` `WP_SMOKE_BOMB` (`effect1Time` = current cloud radius): Covert Ops smoke
//!   (`CG_RenderSmokeGrenadeSmoke`) with a matching tactical [`ActiveSmokePlume`];
//! - `WP_SMOKE_MARKER` canisters: red (Axis) / blue (Allies) marker smoke (`CG_PyroSmokeTrail`);
//! - rockets, mortar shells, `ET_FLAMEBARREL` and `ET_RAMJET`: flight smoke / fire trails
//!   (`CG_RocketTrail`), bubbles under water (`CG_BubbleTrail`), rocket dlights
//!   (`missileDlight`; the dynamite fuse light lives in `bridge::world`);
//! - `ET_SMOKER` / `ET_FIRE_COLUMN_SMOKE` (`CG_Smoker` / `CG_ParticleSmoke`), `EF_SMOKING`
//!   puffs and `EF_SMOKINGBLACK` burning-wreck smoke ([`SmokeKind::BurningTank`]);
//! - `ET_FLAMETHROWER_CHUNK` fireballs and lingering surface fire with scorch marks, the
//!   continuous `EF_FIRING` flamethrower stream, and burning players
//!   (`onFireStart <= cg.time < onFireEnd`), all lit by flamethrower dlights
//!   (`cg_flamethrower.c`: radius 320, `1.0 0.6 0.2`).

mod desires;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use bevy_hanabi::{
    EffectAsset, EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};
use etgold_cgame::bg_public::{ET_MISSILE, ET_PLAYER};
use etgold_cgame::{CGameModule, InterpolatedEntity};
use etgold_net::TrajectoryType;
use etgold_physics::ClipMap;
use etgold_physics::contents::{MASK_SHOT, MASK_WATER};

pub use desires::{
    EntityFxKind, FxDesire, entity_fx_desires, local_player_entity_from_ps, missile_dlight_spec,
};
use desires::{SMOKER_MAX_LIFE_SECS, WP_LANDMINE, point_contents};

use crate::bridge::ClientGameSession;
use crate::bridge::world::ET_FLAMETHROWER_CHUNK;
use crate::render::bsp_loader::{LoadedMapAssets, MapVfsResource};
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::fog::MapCollision;
use crate::render::weapons::{MuzzleAnchors, WP_FLAMETHROWER, WeaponAssetCache};
use crate::vfx::arty_flight::{ArtyFlights, ShellView};
use crate::vfx::decals::{DecalKind, SpawnDecalEvent};
use crate::vfx::effects::tint_value;
use crate::vfx::lights::SpawnCombatLightEvent;
use crate::vfx::particles::{EphemeralVfx, SmokeKind, VfxEffectPresets, VfxQuality};
use crate::vfx::pyro_smoke::pyro_streak;
use crate::vfx::smoke::{
    ActiveSmokePlume, COVERT_SMOKE_DEFAULT_RADIUS, COVERT_SMOKE_FADE_OUT_SEC, smoke_pvs_cluster,
    spawn_smoke_plume_with,
};
use crate::vfx::sorted_smoke::SortedSmokeEmitter;

/// Flamethrower stream reach (`FLAME_START_SPEED * FLAME_LIFETIME` order of magnitude).
const FLAME_RANGE: f32 = 640.0;
/// Flamethrower stream particle speed (units / second).
const FLAME_SPEED: f32 = 600.0;
/// Seconds between dlight refreshes of a continuous source.
const LIGHT_REFRESH_SEC: f32 = 0.1;

/// Tracked emitter of one `(entity number, kind)`.
#[derive(Component, Debug, Clone, Copy)]
pub struct EntityFx {
    pub entity_num: i32,
    pub kind: EntityFxKind,
}

#[derive(Debug, Clone, Copy)]
struct Tracked {
    entity: Entity,
    next_light_secs: f64,
    next_linger_secs: f64,
}

/// Per-system state of [`sync_entity_fx_system`].
#[derive(Default)]
pub struct EntityFxState {
    tracked: HashMap<(i32, EntityFxKind), Tracked>,
    /// Flame chunks that already left a lingering fire / scorch mark.
    lingered: HashSet<i32>,
    /// First `cg.time` each triggered `WP_LANDMINE` (`effect1Time == 2`) started its 1 s warning
    /// smoke burst (`cent->miscTime` in `CG_PyroSmokeTrail`).
    landmine_triggered_ms: HashMap<i32, i32>,
    /// Next dlight refresh time (seconds) for `.weap`-lit missiles without an active particle
    /// trail emitter.
    standalone_lights: HashMap<i32, f64>,
    wanted: HashMap<(i32, EntityFxKind), FxDesire>,
    chunk_numbers: HashSet<i32>,
    seen_landmines: HashSet<i32>,
    seen_standalone_lights: HashSet<i32>,
    gone: Vec<(i32, EntityFxKind)>,
    desires: Vec<FxDesire>,
}

fn effect_for(presets: &VfxEffectPresets, kind: EntityFxKind) -> Option<Handle<EffectAsset>> {
    let fx = &presets.fx;
    Some(match kind {
        EntityFxKind::CovertSmoke
        | EntityFxKind::BurningWreck
        | EntityFxKind::Smoker
        | EntityFxKind::MarkerSmoke
        | EntityFxKind::Smoking
        | EntityFxKind::BodySmoke
        | EntityFxKind::RocketTrail => return None,
        EntityFxKind::BarrelFire | EntityFxKind::FlameChunk | EntityFxKind::BodyFire => {
            fx.fire.clone()
        }
        EntityFxKind::FlameStream => fx.flame_stream.clone(),
        EntityFxKind::Bubbles => fx.bubbles.clone(),
    })
}

/// Properties declared by the effect `d.kind` uses (see `vfx::effects`).
fn desire_properties(d: &FxDesire, stream_life: f32) -> EffectProperties {
    let props: Vec<(String, bevy_hanabi::Value)> = match d.kind {
        EntityFxKind::Smoker => vec![
            ("tint".to_owned(), tint_value(d.tint).into()),
            (
                "size_range".to_owned(),
                Vec2::new(d.size, d.size_end).into(),
            ),
            ("drift".to_owned(), d.dir.into()),
            ("spread".to_owned(), d.spread.into()),
            ("life".to_owned(), d.life.into()),
            ("fade".to_owned(), d.fade.into()),
        ],
        EntityFxKind::MarkerSmoke => vec![
            ("tint".to_owned(), tint_value(d.tint).into()),
            ("size".to_owned(), d.size.into()),
            ("drift".to_owned(), d.dir.into()),
            ("life".to_owned(), d.life.into()),
            ("streak".to_owned(), Vec3::ZERO.into()),
        ],
        EntityFxKind::Smoking | EntityFxKind::BodySmoke => vec![
            ("tint".to_owned(), tint_value(d.tint).into()),
            ("size".to_owned(), d.size.into()),
            ("drift".to_owned(), d.dir.into()),
            ("life".to_owned(), d.life.into()),
        ],
        EntityFxKind::BarrelFire | EntityFxKind::FlameChunk | EntityFxKind::BodyFire => vec![
            ("size".to_owned(), d.size.into()),
            ("drift".to_owned(), d.dir.into()),
        ],
        EntityFxKind::FlameStream => vec![
            ("speed".to_owned(), FLAME_SPEED.into()),
            ("life".to_owned(), stream_life.into()),
        ],
        EntityFxKind::CovertSmoke
        | EntityFxKind::BurningWreck
        | EntityFxKind::RocketTrail
        | EntityFxKind::Bubbles => Vec::new(),
    };
    EffectProperties::default().with_properties(props)
}

/// Distance the flamethrower stream travels before hitting the world (Z-up trace).
fn flame_reach(
    clip: Option<&ClipMap>,
    start: Vec3,
    dir: Vec3,
) -> (f32, Option<(glam::Vec3, glam::Vec3)>) {
    let Some(clip) = clip else {
        return (FLAME_RANGE, None);
    };
    let s = bevy_to_et_pos(start);
    let e = bevy_to_et_pos(start + dir.normalize_or(Vec3::Z) * FLAME_RANGE);
    let tr = clip.box_trace(s, e, glam::Vec3::ZERO, glam::Vec3::ZERO, 0, MASK_SHOT);
    if tr.fraction < 1.0 && !tr.start_solid {
        (
            FLAME_RANGE * tr.fraction,
            Some((tr.end_pos, tr.plane_normal)),
        )
    } else {
        (FLAME_RANGE, None)
    }
}

/// `Update`: spawns, moves and retires the continuous per-entity effects.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn sync_entity_fx_system(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    (session, frame): (
        Option<Res<ClientGameSession>>,
        Option<Res<crate::bridge::net_loop::LiveFrame>>,
    ),
    presets: Option<Res<VfxEffectPresets>>,
    quality: Res<VfxQuality>,
    collision: Option<Res<MapCollision>>,
    anchors: Option<Res<MuzzleAnchors>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    (mut weapons, vfs): (
        Option<ResMut<WeaponAssetCache>>,
        Option<Res<MapVfsResource>>,
    ),
    mut lights: MessageWriter<SpawnCombatLightEvent>,
    mut decals: MessageWriter<SpawnDecalEvent>,
    mut emitters: Query<(
        &mut Transform,
        Option<&mut EffectSpawner>,
        Option<&mut EffectProperties>,
        Option<&mut ActiveSmokePlume>,
        Option<&mut SortedSmokeEmitter>,
    )>,
    lingering_fires: Query<(), With<LingeringFire>>,
    flights: Option<Res<ArtyFlights>>,
    (mut state, mut last_clock_epoch): (Local<EntityFxState>, Local<u64>),
) {
    let state = &mut *state;
    let mut lingering_count = lingering_fires.iter().count();
    let now = crate::render::PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time);
    let epoch_reset =
        crate::render::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    if epoch_reset {
        for (_, t) in state.tracked.drain() {
            commands.entity(t.entity).try_despawn();
        }
        state.lingered.clear();
        state.landmine_triggered_ms.clear();
        state.standalone_lights.clear();
        state.wanted.clear();
        state.chunk_numbers.clear();
        state.seen_landmines.clear();
        state.seen_standalone_lights.clear();
        state.gone.clear();
        state.desires.clear();
    }
    let connected = session
        .as_deref()
        .is_some_and(ClientGameSession::is_connected);
    let synthetic_active = frame.as_deref().is_some_and(|f| f.active);
    let (Some(session), Some(presets), true) = (
        session.as_deref(),
        presets.as_deref(),
        connected || synthetic_active,
    ) else {
        for (_, t) in state.tracked.drain() {
            commands.entity(t.entity).try_despawn();
        }
        state.lingered.clear();
        state.landmine_triggered_ms.clear();
        state.standalone_lights.clear();
        state.wanted.clear();
        state.chunk_numbers.clear();
        state.seen_landmines.clear();
        state.seen_standalone_lights.clear();
        state.gone.clear();
        state.desires.clear();
        return;
    };
    if let (Some(cache), Some(vfs)) = (weapons.as_deref_mut(), vfs.as_deref()) {
        cache.sync_vfs(&vfs.vfs);
    }
    let clip = collision.as_deref().and_then(|c| c.clip.as_deref());
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let cg_time = if connected {
        session.cgame.interpolator.cg_time()
    } else {
        frame.as_deref().map_or(0, |f| f.cg_time_ms)
    };
    let density = quality.particle_density_scale();

    let ps = session.cgame.prediction.predicted_player_state();
    let snap_ps = session
        .cgame
        .interpolator
        .snap()
        .map_or(ps, |s| &s.player_state);
    let local_third_person = session.cgame.view.rendering_third_person(snap_ps);
    let flame_ammo_idx = etgold_physics::weapon_entry(WP_FLAMETHROWER).ammo_index as usize;
    let local_flame_loaded = ps
        .ammoclip
        .get(flame_ammo_idx)
        .is_some_and(|&clip_ammo| clip_ammo > 0);
    // `cg.predictedPlayerEntity` as a pseudo entity, so the local player's own flamethrower
    // stream, pilot light and third-person burning are drawn too (omitted on offline synthetic
    // `--scene` frames where client 0 is a free-cam viewer, #43).
    let local = local_player_entity_from_ps(ps, cg_time);
    let local_iter = connected.then_some((true, &local)).into_iter();
    state.wanted.clear();
    state.chunk_numbers.clear();
    state.seen_landmines.clear();
    state.seen_standalone_lights.clear();
    state.gone.clear();
    for (is_local, ent) in session
        .cgame
        .interpolated_entities()
        .iter()
        .map(|e| (false, e))
        .chain(local_iter)
    {
        // Incoming artillery: trail and light follow the shell's visual arc (`vfx::arty_flight`).
        let bent;
        let ent = match flights
            .as_deref()
            .map(|f| f.view_entity(ent, cg_time as f32))
        {
            Some(ShellView::Arc { pos, vel }) => {
                bent = InterpolatedEntity {
                    origin: pos,
                    velocity: vel,
                    ..ent.clone()
                };
                &bent
            }
            Some(ShellView::Pending) => continue,
            _ => ent,
        };
        if ent.e_type == ET_FLAMETHROWER_CHUNK {
            state.chunk_numbers.insert(ent.number);
        }
        let weap_assets = if ent.e_type == ET_MISSILE
            && let (Some(cache), Some(vfs)) = (weapons.as_deref_mut(), vfs.as_deref())
        {
            Some(cache.weapon(&vfs.vfs, ent.weapon))
        } else {
            None
        };
        let weap_file = weap_assets.as_deref().map(|w| &w.file);
        let landmine_trigger_ms = if ent.e_type == ET_MISSILE && ent.weapon == WP_LANDMINE {
            if ent.state.effect1_time == 2 {
                state.seen_landmines.insert(ent.number);
                let trigger = state
                    .landmine_triggered_ms
                    .entry(ent.number)
                    .or_insert(cg_time);
                if cg_time < *trigger {
                    *trigger = cg_time;
                }
                Some(*trigger)
            } else {
                state.landmine_triggered_ms.remove(&ent.number);
                None
            }
        } else {
            None
        };
        state.desires.clear();
        entity_fx_desires(
            ent,
            cg_time,
            clip,
            weap_file,
            landmine_trigger_ms,
            is_local.then_some(local_flame_loaded),
            &mut state.desires,
        );
        let has_emitted_light = state.desires.iter().any(|d| d.light.is_some());
        for mut d in state.desires.drain(..) {
            if is_local
                && !local_third_person
                && matches!(d.kind, EntityFxKind::BodyFire | EntityFxKind::BodySmoke)
            {
                continue;
            }
            let nozzle_fx = d.kind == EntityFxKind::FlameStream
                || (ent.e_type == ET_PLAYER && d.kind == EntityFxKind::FlameChunk);
            if nozzle_fx
                && let Some((p, dir)) = anchors.as_deref().and_then(|a| a.anchor(ent.number))
            {
                if point_contents(clip, bevy_to_et_pos(p)) & MASK_WATER != 0 {
                    continue;
                }
                d.pos = p;
                if d.kind == EntityFxKind::FlameStream {
                    d.dir = dir;
                }
            }
            state.wanted.insert((ent.number, d.kind), d);
        }
        // `.weap`-configured `missileDlight` when the missile emitted no trail desire carrying it.
        if ent.e_type == ET_MISSILE
            && !has_emitted_light
            && (weap_file.is_some() || ent.state.pos.tr_type != TrajectoryType::Stationary)
            && let Some((kind, color, intensity, range)) =
                missile_dlight_spec(ent.weapon, weap_file)
        {
            state.seen_standalone_lights.insert(ent.number);
            let next_light = state.standalone_lights.entry(ent.number).or_insert(now);
            if now >= *next_light {
                *next_light = now + f64::from(LIGHT_REFRESH_SEC);
                lights.write(SpawnCombatLightEvent {
                    pos: et_to_bevy_pos(ent.origin),
                    color,
                    intensity,
                    range,
                    duration_sec: LIGHT_REFRESH_SEC * 1.6,
                    kind,
                });
            }
        }
        // Lingering surface fire + scorch where a flame chunk comes to rest against the world.
        if ent.e_type == ET_FLAMETHROWER_CHUNK
            && !state.lingered.contains(&ent.number)
            && let Some(clip) = clip
        {
            let step = ent.velocity * 0.05;
            let tr = clip.box_trace(
                ent.origin,
                ent.origin + step + step.normalize_or_zero() * 8.0,
                glam::Vec3::ZERO,
                glam::Vec3::ZERO,
                0,
                MASK_SHOT,
            );
            if (tr.fraction < 1.0 && !tr.start_solid) || ent.velocity.length_squared() < 400.0 {
                state.lingered.insert(ent.number);
                let normal = if tr.fraction < 1.0 {
                    tr.plane_normal
                } else {
                    glam::Vec3::Z
                };
                if lingering_count < MAX_LINGERING_FIRE {
                    lingering_count += 1;
                    spawn_lingering_fire(
                        &mut commands,
                        presets,
                        et_to_bevy_pos(tr.end_pos),
                        density,
                    );
                }
                decals.write(SpawnDecalEvent {
                    pos: et_to_bevy_pos(tr.end_pos),
                    normal: et_to_bevy_pos(normal),
                    radius: 14.0,
                    kind: DecalKind::ScorchMark,
                    rotation: None,
                });
            }
        }
    }
    state.lingered.retain(|n| state.chunk_numbers.contains(n));
    state
        .landmine_triggered_ms
        .retain(|n, _| state.seen_landmines.contains(n));
    state
        .standalone_lights
        .retain(|n, _| state.seen_standalone_lights.contains(n));

    // Retire effects whose source vanished: emission stops, puffs in flight finish.
    state.gone.extend(
        state
            .tracked
            .keys()
            .filter(|k| !state.wanted.contains_key(k))
            .copied(),
    );
    for key in state.gone.drain(..) {
        let Some(t) = state.tracked.remove(&key) else {
            continue;
        };
        if let Ok((_, spawner, _, plume, sorted_smoke)) = emitters.get_mut(t.entity) {
            if let Some(mut plume) = plume {
                // `effect1Time == -1` / despawned canister: let the cloud dissipate.
                plume.duration_sec =
                    (plume.elapsed_sec + COVERT_SMOKE_FADE_OUT_SEC).min(plume.duration_sec);
                continue;
            }
            if let Some(mut spawner) = spawner {
                spawner.active = false;
            }
            if let Some(mut smoke) = sorted_smoke {
                smoke.active = false;
            }
            commands.entity(t.entity).try_insert(EphemeralVfx {
                remaining_sec: retirement_secs(key.1),
            });
        } else {
            commands.entity(t.entity).try_despawn();
        }
    }

    for (key, d) in state.wanted.drain() {
        let (stream_life, hit) = if d.kind == EntityFxKind::FlameStream {
            let (reach, hit) = flame_reach(clip, d.pos, d.dir);
            ((reach / FLAME_SPEED).max(0.12), hit)
        } else {
            (1.0, None)
        };
        let rotation = if d.kind == EntityFxKind::FlameStream {
            Quat::from_rotation_arc(Vec3::Z, d.dir.normalize_or(Vec3::Z))
        } else {
            Quat::IDENTITY
        };
        let tracked = state.tracked.get(&key).copied();
        match tracked.and_then(|t| emitters.get_mut(t.entity).ok().map(|q| (t, q))) {
            Some((_, (mut tf, spawner, props, plume, sorted_smoke))) => {
                let prev_pos = tf.translation;
                if tf.translation != d.pos || tf.rotation != rotation {
                    tf.translation = d.pos;
                    tf.rotation = rotation;
                }
                let has_plume = plume.is_some();
                if let Some(mut plume) = plume {
                    plume.center = d.pos;
                    if d.radius > 0.0 {
                        plume.occlusion_radius = d.radius;
                        tf.scale =
                            Vec3::splat((d.radius / COVERT_SMOKE_DEFAULT_RADIUS).clamp(0.25, 4.0));
                    }
                    // Keep the cloud alive (and emitting) while the canister reports smoke.
                    plume.duration_sec = plume.elapsed_sec + COVERT_SMOKE_FADE_OUT_SEC + 0.5;
                }
                if let Some(mut smoke) = sorted_smoke {
                    // Plume-driven smoke (`CovertSmoke`, `BurningWreck`) has `d.rate == 0.0`;
                    // its rate is set by `smoke_fairness_spec` at spawn and its `active` flag is
                    // driven by `smoke::tick_smoke_plumes`, so never disable it here.
                    if !has_plume {
                        let next_rate = (d.rate * density).max(0.0);
                        if d.rate > 0.0 && (smoke.rate - next_rate).abs() > 1e-3 {
                            smoke.rate = next_rate;
                        }
                        let should_emit = d.rate > 0.0;
                        if smoke.active != should_emit {
                            smoke.active = should_emit;
                        }
                    }
                    if d.kind == EntityFxKind::MarkerSmoke {
                        // Spread this frame's puffs back along the path the emitter just flew.
                        smoke.streak = pyro_streak(prev_pos, d.pos);
                    }
                    if matches!(
                        d.kind,
                        EntityFxKind::MarkerSmoke
                            | EntityFxKind::Smoker
                            | EntityFxKind::Smoking
                            | EntityFxKind::BodySmoke
                    ) {
                        smoke.drift = d.dir;
                    }
                }
                if let Some(mut spawner) = spawner {
                    let rate = SpawnerSettings::rate((d.rate * density).max(0.0).into());
                    if d.rate > 0.0 && spawner.settings != rate {
                        spawner.settings = rate;
                    }
                    if !spawner.active && d.rate > 0.0 {
                        spawner.active = true;
                    }
                }
                if let Some(mut props) = props {
                    if d.kind == EntityFxKind::MarkerSmoke {
                        // Spread this frame's puffs back along the path the emitter just flew.
                        let streak = pyro_streak(prev_pos, d.pos);
                        props = EffectProperties::set_if_changed(props, "streak", streak.into());
                    }
                    match d.kind {
                        EntityFxKind::FlameStream => {
                            let _ =
                                EffectProperties::set_if_changed(props, "life", stream_life.into());
                        }
                        EntityFxKind::BarrelFire
                        | EntityFxKind::FlameChunk
                        | EntityFxKind::BodyFire
                        | EntityFxKind::MarkerSmoke
                        | EntityFxKind::Smoker
                        | EntityFxKind::Smoking
                        | EntityFxKind::BodySmoke => {
                            let _ = EffectProperties::set_if_changed(props, "drift", d.dir.into());
                        }
                        _ => {}
                    }
                }
            }
            None => {
                if let Some(old) = tracked {
                    commands.entity(old.entity).try_despawn();
                }
                let entity = match d.kind {
                    EntityFxKind::CovertSmoke | EntityFxKind::BurningWreck => {
                        let (kind, radius) = if d.kind == EntityFxKind::CovertSmoke {
                            (SmokeKind::CovertSmoke, d.radius)
                        } else {
                            (SmokeKind::BurningTank, 0.0)
                        };
                        let e = spawn_smoke_plume_with(
                            &mut commands,
                            presets,
                            *quality,
                            d.pos,
                            radius,
                            COVERT_SMOKE_FADE_OUT_SEC + 0.5,
                            kind,
                            smoke_pvs_cluster(bsp, d.pos, radius, kind),
                            None,
                        );
                        commands.entity(e).insert(EntityFx {
                            entity_num: key.0,
                            kind: d.kind,
                        });
                        e
                    }
                    EntityFxKind::MarkerSmoke
                    | EntityFxKind::Smoker
                    | EntityFxKind::Smoking
                    | EntityFxKind::BodySmoke
                    | EntityFxKind::RocketTrail => {
                        if state.tracked.len() >= MAX_TRACKED_ENTITY_FX {
                            continue;
                        }
                        let rate = (d.rate * density).max(1.0);
                        let emitter = match d.kind {
                            EntityFxKind::MarkerSmoke => SortedSmokeEmitter::pyro_smoke(
                                rate,
                                tint_value(d.tint),
                                d.size,
                                d.dir,
                                d.life,
                            ),
                            EntityFxKind::Smoker => SortedSmokeEmitter::smoker(
                                rate,
                                tint_value(d.tint),
                                d.size,
                                d.size_end,
                                d.dir,
                                d.spread,
                                d.life,
                                d.fade,
                            ),
                            EntityFxKind::Smoking | EntityFxKind::BodySmoke => {
                                SortedSmokeEmitter::smoke_column(
                                    rate,
                                    tint_value(d.tint),
                                    d.size,
                                    d.dir,
                                    d.life,
                                )
                            }
                            EntityFxKind::RocketTrail => SortedSmokeEmitter::rocket_trail(rate),
                            _ => unreachable!(),
                        };
                        commands
                            .spawn((
                                emitter,
                                Transform::from_translation(d.pos).with_rotation(rotation),
                                Visibility::Inherited,
                                EntityFx {
                                    entity_num: key.0,
                                    kind: d.kind,
                                },
                            ))
                            .id()
                    }
                    _ => {
                        if state.tracked.len() >= MAX_TRACKED_ENTITY_FX {
                            continue;
                        }
                        let Some(handle) = effect_for(presets, d.kind) else {
                            continue;
                        };
                        let mut ec = commands.spawn((
                            ParticleEffect::new(handle),
                            EffectSpawner::new(&SpawnerSettings::rate(
                                (d.rate * density).max(1.0).into(),
                            )),
                            desire_properties(&d, stream_life),
                            Transform::from_translation(d.pos).with_rotation(rotation),
                            EntityFx {
                                entity_num: key.0,
                                kind: d.kind,
                            },
                        ));
                        let sprite = match d.kind {
                            EntityFxKind::BarrelFire
                            | EntityFxKind::FlameChunk
                            | EntityFxKind::BodyFire
                            | EntityFxKind::FlameStream => Some(presets.sprites.flame_fire.clone()),
                            _ => None,
                        };
                        if let Some(sprite) = sprite {
                            ec.insert(EffectMaterial {
                                images: vec![sprite],
                            });
                        }
                        ec.id()
                    }
                };
                state.tracked.insert(
                    key,
                    Tracked {
                        entity,
                        next_light_secs: now,
                        next_linger_secs: now,
                    },
                );
            }
        }

        let Some(t) = state.tracked.get_mut(&key) else {
            continue;
        };
        // Flamethrower stream: fire clings where the jet meets the world.
        if let Some((hit_pos, hit_normal)) = hit
            && now >= t.next_linger_secs
        {
            t.next_linger_secs = now + 0.3;
            if lingering_count < MAX_LINGERING_FIRE {
                lingering_count += 1;
                spawn_lingering_fire(&mut commands, presets, et_to_bevy_pos(hit_pos), density);
            }
            decals.write(SpawnDecalEvent {
                pos: et_to_bevy_pos(hit_pos),
                normal: et_to_bevy_pos(hit_normal),
                radius: 16.0,
                kind: DecalKind::ScorchMark,
                rotation: None,
            });
        }
        if let Some((kind, color, intensity, range)) = d.light
            && now >= t.next_light_secs
        {
            t.next_light_secs = now + f64::from(LIGHT_REFRESH_SEC);
            let pos = if d.kind == EntityFxKind::FlameStream {
                d.pos + d.dir.normalize_or(Vec3::Z) * (stream_life * FLAME_SPEED * 0.5)
            } else {
                d.pos
            };
            lights.write(SpawnCombatLightEvent {
                pos,
                color,
                intensity,
                range,
                duration_sec: LIGHT_REFRESH_SEC * 1.6,
                kind,
            });
        }
    }
}

/// Maximum concurrent tracked [`EntityFx`] emitters (bounds flamethrower chunk spam).
const MAX_TRACKED_ENTITY_FX: usize = 48;
/// Maximum concurrent lingering surface-fire emitters (`spawn_lingering_fire`).
const MAX_LINGERING_FIRE: usize = 16;

/// Retirement duration for each [`EntityFxKind`] once its source entity vanishes (matches max
/// particle lifetime rather than lingering for 8 seconds).
const fn retirement_secs(kind: EntityFxKind) -> f32 {
    match kind {
        EntityFxKind::FlameChunk | EntityFxKind::BodyFire | EntityFxKind::BarrelFire => 0.65,
        EntityFxKind::FlameStream => 1.2,
        EntityFxKind::BurningWreck => 1.5,
        EntityFxKind::Bubbles => 1.2,
        EntityFxKind::RocketTrail => 1.0,
        EntityFxKind::Smoker => SMOKER_MAX_LIFE_SECS,
        // Pyro puffs live up to 7.6 s; a falling shell's trail must outlive the shell.
        EntityFxKind::MarkerSmoke => 8.0,
        EntityFxKind::Smoking | EntityFxKind::BodySmoke | EntityFxKind::CovertSmoke => 3.5,
    }
}

/// Marker on lingering surface-fire emitters spawned by [`spawn_lingering_fire`].
#[derive(Component, Debug, Clone, Copy)]
pub struct LingeringFire;

/// Short-lived fire burning on a surface (a flame chunk or the stream hitting the world).
fn spawn_lingering_fire(
    commands: &mut Commands,
    presets: &VfxEffectPresets,
    pos: Vec3,
    density: f32,
) {
    commands.spawn((
        LingeringFire,
        ParticleEffect::new(presets.fx.fire.clone()),
        EffectMaterial {
            images: vec![presets.sprites.flame_fire.clone()],
        },
        EffectSpawner::new(&SpawnerSettings::rate((24.0 * density).max(4.0).into())),
        EffectProperties::default().with_properties([
            ("size".to_owned(), 16.0_f32.into()),
            ("drift".to_owned(), Vec3::ZERO.into()),
        ]),
        Transform::from_translation(pos + Vec3::Y * 4.0),
        EphemeralVfx { remaining_sec: 1.2 },
    ));
}
