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

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use bevy_hanabi::{
    EffectAsset, EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};
use etgold_cgame::{CGameModule, InterpolatedEntity};
use etgold_net::TrajectoryType;
use etgold_physics::ClipMap;
use etgold_physics::contents::{CONTENTS_WATER, MASK_SHOT};

use crate::bridge::ClientGameSession;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::bevy_to_et_pos;
use crate::render::fog::MapCollision;
use crate::render::weapons::MuzzleAnchors;
use crate::vfx::decals::{DecalKind, SpawnDecalEvent};
use crate::vfx::effects::tint_value;
use crate::vfx::lights::{CombatLightKind, SpawnCombatLightEvent};
use crate::vfx::particles::{EphemeralVfx, SmokeKind, VfxEffectPresets, VfxQuality};
use crate::vfx::smoke::{
    ActiveSmokePlume, COVERT_SMOKE_DEFAULT_RADIUS, COVERT_SMOKE_FADE_OUT_SEC, smoke_pvs_cluster,
    spawn_smoke_plume_with,
};
use crate::vfx::{et_dir_to_bevy, et_pos_to_bevy};

const ET_PLAYER: i32 = 1;
const ET_MISSILE: i32 = 3;
const ET_FLAMEBARREL: i32 = 21;
const ET_FIRE_COLUMN_SMOKE: i32 = 24;
const ET_RAMJET: i32 = 25;
const ET_FLAMETHROWER_CHUNK: i32 = 26;
const ET_CORPSE: i32 = 41;
const ET_SMOKER: i32 = 42;

const EF_DEAD: i32 = 0x0000_0001;
const EF_FIRING: i32 = 0x0000_0080;
const EF_SMOKINGBLACK: i32 = 0x0000_0800;
const EF_SMOKING: i32 = 0x0000_2000;

// Internal (ET:Legacy) `weapon_t` numbers.
const WP_PANZERFAUST: i32 = 5;
const WP_FLAMETHROWER: i32 = 6;
const WP_MAPMORTAR: i32 = 17;
const WP_SMOKE_MARKER: i32 = 22;
const WP_SMOKE_BOMB: i32 = 29;
const WP_MORTAR: i32 = 34;
const WP_MORTAR_SET: i32 = 43;
const WP_MORTAR2: i32 = 51;
const WP_MORTAR2_SET: i32 = 52;
const WP_BAZOOKA: i32 = 53;

/// `TEAM_ALLIES`.
const TEAM_ALLIES: i32 = 2;

/// `SMOKEBOMB_STARTRADIUS`: the canister only smokes once its radius grows past this.
const SMOKEBOMB_START_RADIUS: i32 = 16;
/// Fraction of the `effect1Time` sprite radius that is opaque enough to block sight.
const SMOKEBOMB_OCCLUSION_RATIO: f32 = 0.75;
/// Flamethrower stream reach (`FLAME_START_SPEED * FLAME_LIFETIME` order of magnitude).
const FLAME_RANGE: f32 = 640.0;
/// Flamethrower stream particle speed (units / second).
const FLAME_SPEED: f32 = 600.0;
/// Flamethrower / burning dlight (`cg_flamethrower.c`: radius 320, `1.0 0.603922 0.207843`).
const FLAME_LIGHT_RANGE: f32 = 320.0;
/// Seconds between dlight refreshes of a continuous source.
const LIGHT_REFRESH_SEC: f32 = 0.1;

/// Kind of continuous effect attached to an entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityFxKind {
    CovertSmoke,
    MarkerSmoke,
    RocketTrail,
    BarrelFire,
    Bubbles,
    Smoker,
    Smoking,
    BurningWreck,
    FlameChunk,
    FlameStream,
    BodyFire,
    BodySmoke,
}

/// One continuous effect an entity wants this frame (Bevy space).
#[derive(Debug, Clone, PartialEq)]
pub struct FxDesire {
    pub kind: EntityFxKind,
    pub pos: Vec3,
    /// Emission direction (jets) or drift velocity (smoke / fire).
    pub dir: Vec3,
    /// Particles per second (`0` for plume-driven smoke).
    pub rate: f32,
    pub tint: Color,
    pub size: f32,
    pub life: f32,
    /// Tactical smoke occlusion radius ([`EntityFxKind::CovertSmoke`]).
    pub radius: f32,
    pub light: Option<(CombatLightKind, Color, f32, f32)>,
}

impl FxDesire {
    fn new(kind: EntityFxKind, pos: Vec3) -> Self {
        Self {
            kind,
            pos,
            dir: Vec3::ZERO,
            rate: 0.0,
            tint: Color::WHITE,
            size: 16.0,
            life: 1.0,
            radius: 0.0,
            light: None,
        }
    }
}

fn flame_light() -> (CombatLightKind, Color, f32, f32) {
    (
        CombatLightKind::Flamethrower,
        Color::srgb(1.0, 0.604, 0.208),
        70_000.0,
        FLAME_LIGHT_RANGE,
    )
}

fn in_water(clip: Option<&ClipMap>, p: glam::Vec3) -> bool {
    clip.is_some_and(|c| c.point_contents(p, 0) & CONTENTS_WATER != 0)
}

/// `CG_EntOnFire`: `onFireStart < cg.time < onFireEnd`.
#[must_use]
pub const fn entity_on_fire(state: &etgold_net::EntityState, cg_time: i32) -> bool {
    state.on_fire_start < cg_time && cg_time < state.on_fire_end
}

/// Continuous effects `ent` wants at `cg_time` (the `CG_AddCEntity` effect dispatch), appended
/// into `out`.
pub fn entity_fx_desires(
    ent: &InterpolatedEntity,
    cg_time: i32,
    clip: Option<&ClipMap>,
    out: &mut Vec<FxDesire>,
) {
    let s = &ent.state;
    let pos = et_pos_to_bevy(ent.origin);
    let moving = s.pos.tr_type != TrajectoryType::Stationary;

    match ent.e_type {
        ET_MISSILE | ET_FLAMEBARREL | ET_RAMJET => {
            let weapon = ent.weapon;
            if ent.e_type == ET_MISSILE && weapon == WP_SMOKE_BOMB {
                if s.effect1_time > SMOKEBOMB_START_RADIUS {
                    // Sprites start 32 units above the canister (`origin2[2] += 32`).
                    let mut d = FxDesire::new(EntityFxKind::CovertSmoke, pos + Vec3::Y * 32.0);
                    d.radius = (s.effect1_time as f32 * SMOKEBOMB_OCCLUSION_RATIO).min(480.0);
                    out.push(d);
                }
            } else if ent.e_type == ET_MISSILE && weapon == WP_SMOKE_MARKER {
                // `CG_PyroSmokeTrail`: 20 puffs / s, 25-135 wide, 4.8-7.6 s, wind drift.
                let mut d = FxDesire::new(EntityFxKind::MarkerSmoke, pos);
                d.rate = 20.0;
                d.size = 80.0;
                d.life = 6.2;
                d.dir = Vec3::new(18.0, 42.0, 6.0);
                d.tint = if s.team_num == TEAM_ALLIES {
                    Color::srgba(0.75, 0.75, 1.0, 0.5)
                } else {
                    Color::srgba(1.0, 0.75, 0.75, 0.5)
                };
                out.push(d);
            } else {
                let rocket = ent.e_type != ET_MISSILE
                    || matches!(
                        weapon,
                        WP_PANZERFAUST
                            | WP_BAZOOKA
                            | WP_MORTAR
                            | WP_MORTAR_SET
                            | WP_MORTAR2
                            | WP_MORTAR2_SET
                            | WP_MAPMORTAR
                    );
                // `CG_RocketTrail` stops for stationary objects (except the ramjet).
                if rocket && (moving || ent.e_type == ET_RAMJET) {
                    if in_water(clip, ent.origin) {
                        let mut d = FxDesire::new(EntityFxKind::Bubbles, pos);
                        d.rate = 40.0;
                        out.push(d);
                    } else {
                        let mut d = FxDesire::new(EntityFxKind::RocketTrail, pos);
                        d.rate = if ent.e_type == ET_FLAMEBARREL {
                            33.0
                        } else {
                            100.0
                        };
                        if matches!(weapon, WP_PANZERFAUST | WP_BAZOOKA) && ent.e_type == ET_MISSILE
                        {
                            d.light = Some((
                                CombatLightKind::Rocket,
                                Color::srgb(1.0, 0.7, 0.5),
                                60_000.0,
                                200.0,
                            ));
                        }
                        out.push(d);
                        if ent.e_type != ET_MISSILE {
                            let mut f = FxDesire::new(EntityFxKind::BarrelFire, pos);
                            f.rate = 30.0;
                            f.size = 14.0;
                            f.light = Some(flame_light());
                            out.push(f);
                        }
                    }
                }
            }
        }
        ET_SMOKER | ET_FIRE_COLUMN_SMOKE => {
            // `CG_Smoker` / `CG_ParticleSmoke`: one puff every `constantLight` ms, living
            // `time` ms, rising from `origin` to `origin2[2]`, sized by `density` / `angles2`.
            let life = (s.time.max(200) as f32 / 1000.0).min(20.0);
            let rise = (s.origin2.z - ent.origin.z).max(32.0);
            let (start, end) = match s.density {
                1 => (8.0, 32.0),
                2 => (4.0, 8.0),
                _ if s.angles2.y > 0.0 => (s.angles2.x.max(4.0), s.angles2.y),
                _ => (16.0, 64.0),
            };
            let mut d = FxDesire::new(EntityFxKind::Smoker, pos);
            d.rate = (1000.0 / s.constant_light.max(16) as f32).min(60.0);
            d.life = life;
            d.size = end.max(start) * 1.5;
            d.dir = Vec3::Y * (rise / life);
            d.tint = if s.density == 3 {
                Color::srgba(0.35, 0.33, 0.3, 0.8)
            } else {
                Color::srgba(0.7, 0.7, 0.7, 0.7)
            };
            out.push(d);
        }
        ET_FLAMETHROWER_CHUNK => {
            let mut d = FxDesire::new(EntityFxKind::FlameChunk, pos);
            d.rate = 30.0;
            d.size = 18.0;
            d.dir = et_dir_to_bevy(ent.velocity) * 0.2;
            // Every third chunk carries the stream's dlight (the jet spawns dozens of chunks).
            if ent.number % 3 == 0 {
                d.light = Some(flame_light());
            }
            out.push(d);
        }
        _ => {}
    }

    let character = matches!(ent.e_type, ET_PLAYER | ET_CORPSE);
    if character && entity_on_fire(s, cg_time) {
        let mut fire = FxDesire::new(EntityFxKind::BodyFire, pos + Vec3::Y * 4.0);
        fire.rate = 55.0;
        fire.size = 22.0;
        fire.dir = Vec3::Y * 10.0;
        fire.light = Some(flame_light());
        out.push(fire);
        let mut smoke = FxDesire::new(EntityFxKind::BodySmoke, pos + Vec3::Y * 40.0);
        smoke.rate = 8.0;
        smoke.size = 36.0;
        smoke.life = 2.0;
        smoke.dir = Vec3::Y * 30.0;
        smoke.tint = Color::srgba(0.2, 0.19, 0.18, 0.6);
        out.push(smoke);
    }
    if ent.e_type == ET_PLAYER
        && ent.weapon == WP_FLAMETHROWER
        && ent.e_flags & EF_FIRING != 0
        && ent.e_flags & EF_DEAD == 0
    {
        let mut d = FxDesire::new(EntityFxKind::FlameStream, pos + Vec3::Y * 40.0);
        let (pitch, yaw) = (ent.angles.x.to_radians(), ent.angles.y.to_radians());
        d.dir = et_dir_to_bevy(glam::Vec3::new(
            pitch.cos() * yaw.cos(),
            pitch.cos() * yaw.sin(),
            -pitch.sin(),
        ));
        d.rate = 90.0;
        d.light = Some(flame_light());
        out.push(d);
    }
    if ent.e_flags & EF_SMOKING != 0 {
        // `EF_SMOKING`: grey puffs every 100 ms, 15-25 wide, 1.5-2 s.
        let mut d = FxDesire::new(EntityFxKind::Smoking, pos);
        d.rate = 10.0;
        d.size = 20.0;
        d.life = 1.75;
        d.dir = Vec3::Y * 14.0;
        d.tint = Color::srgba(0.75, 0.75, 0.75, 0.4);
        out.push(d);
    } else if ent.e_flags & EF_SMOKINGBLACK != 0 {
        let mut d = FxDesire::new(EntityFxKind::BurningWreck, pos);
        d.light = Some((
            CombatLightKind::BurningTank,
            Color::srgb(1.0, 0.5, 0.15),
            30_000.0,
            220.0,
        ));
        out.push(d);
    }
}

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
    wanted: HashMap<(i32, EntityFxKind), FxDesire>,
    chunk_numbers: HashSet<i32>,
    gone: Vec<(i32, EntityFxKind)>,
    desires: Vec<FxDesire>,
}

/// Local player (`cg.predictedPlayerEntity`) as a pseudo entity, so their own flamethrower
/// stream and burning are drawn too.
fn local_player_entity(session: &ClientGameSession) -> InterpolatedEntity {
    let ps = session.cgame.prediction.predicted_player_state();
    let mut state = etgold_net::EntityState {
        number: ps.client_num,
        e_type: ET_PLAYER,
        e_flags: ps.e_flags,
        weapon: ps.weapon,
        ..Default::default()
    };
    state.origin = ps.origin;
    InterpolatedEntity {
        number: ps.client_num,
        e_type: ET_PLAYER,
        e_flags: ps.e_flags,
        origin: ps.origin,
        angles: ps.viewangles,
        velocity: ps.velocity,
        inline_model_index: None,
        model_index: 0,
        weapon: ps.weapon,
        client_num: ps.client_num,
        team_num: 0,
        teleported: false,
        state,
    }
}

fn effect_for(presets: &VfxEffectPresets, kind: EntityFxKind) -> Option<Handle<EffectAsset>> {
    let fx = &presets.fx;
    Some(match kind {
        EntityFxKind::CovertSmoke | EntityFxKind::BurningWreck => return None,
        EntityFxKind::MarkerSmoke
        | EntityFxKind::Smoker
        | EntityFxKind::Smoking
        | EntityFxKind::BodySmoke => fx.smoke_column.clone(),
        EntityFxKind::RocketTrail => fx.rocket_trail.clone(),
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
        EntityFxKind::MarkerSmoke
        | EntityFxKind::Smoker
        | EntityFxKind::Smoking
        | EntityFxKind::BodySmoke => vec![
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
    time: Res<Time>,
    session: Option<Res<ClientGameSession>>,
    presets: Option<Res<VfxEffectPresets>>,
    quality: Res<VfxQuality>,
    collision: Option<Res<MapCollision>>,
    anchors: Option<Res<MuzzleAnchors>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    mut lights: MessageWriter<SpawnCombatLightEvent>,
    mut decals: MessageWriter<SpawnDecalEvent>,
    mut emitters: Query<(
        &mut Transform,
        Option<&mut EffectSpawner>,
        Option<&mut EffectProperties>,
        Option<&mut ActiveSmokePlume>,
    )>,
    lingering_fires: Query<(), With<LingeringFire>>,
    mut state: Local<EntityFxState>,
) {
    let state = &mut *state;
    let mut lingering_count = lingering_fires.iter().count();
    let now = time.elapsed_secs_f64();
    let connected = session
        .as_deref()
        .is_some_and(ClientGameSession::is_connected);
    let (Some(session), Some(presets), true) = (session.as_deref(), presets.as_deref(), connected)
    else {
        for (_, t) in state.tracked.drain() {
            commands.entity(t.entity).try_despawn();
        }
        state.lingered.clear();
        state.wanted.clear();
        state.chunk_numbers.clear();
        state.gone.clear();
        state.desires.clear();
        return;
    };
    let clip = collision.as_deref().and_then(|c| c.clip.as_deref());
    let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
    let cg_time = session.cgame.interpolator.cg_time();
    let density = quality.particle_density_scale();

    let local = local_player_entity(session);
    state.wanted.clear();
    state.chunk_numbers.clear();
    state.gone.clear();
    for ent in session
        .cgame
        .interpolated_entities()
        .iter()
        .chain(std::iter::once(&local))
    {
        if ent.e_type == ET_FLAMETHROWER_CHUNK {
            state.chunk_numbers.insert(ent.number);
        }
        state.desires.clear();
        entity_fx_desires(ent, cg_time, clip, &mut state.desires);
        for mut d in state.desires.drain(..) {
            if d.kind == EntityFxKind::FlameStream
                && let Some((p, dir)) = anchors.as_deref().and_then(|a| a.anchor(ent.number))
            {
                d.pos = p;
                d.dir = dir;
            }
            state.wanted.insert((ent.number, d.kind), d);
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
                        et_pos_to_bevy(tr.end_pos),
                        density,
                    );
                }
                decals.write(SpawnDecalEvent {
                    pos: et_pos_to_bevy(tr.end_pos),
                    normal: et_dir_to_bevy(normal),
                    radius: 14.0,
                    kind: DecalKind::ScorchMark,
                    rotation: None,
                });
            }
        }
    }
    state.lingered.retain(|n| state.chunk_numbers.contains(n));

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
        if let Ok((_, spawner, _, plume)) = emitters.get_mut(t.entity) {
            if let Some(mut plume) = plume {
                // `effect1Time == -1` / despawned canister: let the cloud dissipate.
                plume.duration_sec =
                    (plume.elapsed_sec + COVERT_SMOKE_FADE_OUT_SEC).min(plume.duration_sec);
                continue;
            }
            if let Some(mut spawner) = spawner {
                spawner.active = false;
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
            Some((_, (mut tf, spawner, props, plume))) => {
                if tf.translation != d.pos || tf.rotation != rotation {
                    tf.translation = d.pos;
                    tf.rotation = rotation;
                }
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
                if let Some(mut spawner) = spawner {
                    let rate = SpawnerSettings::rate((d.rate * density).max(0.0).into());
                    if d.rate > 0.0 && spawner.settings != rate {
                        spawner.settings = rate;
                    }
                    if !spawner.active && d.rate > 0.0 {
                        spawner.active = true;
                    }
                }
                if let Some(props) = props {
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
                        if matches!(
                            d.kind,
                            EntityFxKind::MarkerSmoke
                                | EntityFxKind::Smoker
                                | EntityFxKind::Smoking
                                | EntityFxKind::BodySmoke
                                | EntityFxKind::RocketTrail
                        ) {
                            ec.insert(EffectMaterial {
                                images: vec![presets.sprites.smoke_puff.clone()],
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
                spawn_lingering_fire(&mut commands, presets, et_pos_to_bevy(hit_pos), density);
            }
            decals.write(SpawnDecalEvent {
                pos: et_pos_to_bevy(hit_pos),
                normal: et_dir_to_bevy(hit_normal),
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

/// Maximum concurrent tracked `EntityFx` Hanabi emitters (prevents unbounded flamethrower chunk explosion).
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
        EntityFxKind::MarkerSmoke
        | EntityFxKind::Smoker
        | EntityFxKind::Smoking
        | EntityFxKind::BodySmoke
        | EntityFxKind::CovertSmoke => 3.5,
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
        EffectSpawner::new(&SpawnerSettings::rate((24.0 * density).max(4.0).into())),
        EffectProperties::default().with_properties([
            ("size".to_owned(), 16.0_f32.into()),
            ("drift".to_owned(), Vec3::ZERO.into()),
        ]),
        Transform::from_translation(pos + Vec3::Y * 4.0),
        EphemeralVfx { remaining_sec: 1.2 },
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_net::EntityState;

    fn entity(e_type: i32, weapon: i32, f: impl FnOnce(&mut EntityState)) -> InterpolatedEntity {
        let mut state = EntityState {
            e_type,
            weapon,
            ..Default::default()
        };
        f(&mut state);
        InterpolatedEntity {
            number: 77,
            e_type,
            e_flags: state.e_flags,
            origin: glam::Vec3::new(100.0, 200.0, 50.0),
            angles: glam::Vec3::ZERO,
            velocity: glam::Vec3::new(0.0, 0.0, 0.0),
            inline_model_index: None,
            model_index: 0,
            weapon,
            client_num: 0,
            team_num: state.team_num,
            teleported: false,
            state,
        }
    }

    fn kinds(d: &[FxDesire]) -> Vec<EntityFxKind> {
        d.iter().map(|d| d.kind).collect()
    }

    fn desires_for(ent: &InterpolatedEntity, cg_time: i32) -> Vec<FxDesire> {
        let mut out = Vec::new();
        entity_fx_desires(ent, cg_time, None, &mut out);
        out
    }

    #[test]
    fn smoke_bomb_grows_a_tactical_cloud_from_effect1time() {
        let idle = entity(ET_MISSILE, WP_SMOKE_BOMB, |s| s.effect1_time = 0);
        assert!(desires_for(&idle, 0).is_empty());
        let live = entity(ET_MISSILE, WP_SMOKE_BOMB, |s| s.effect1_time = 400);
        let d = desires_for(&live, 0);
        assert_eq!(kinds(&d), vec![EntityFxKind::CovertSmoke]);
        assert!((d[0].radius - 300.0).abs() < 1e-3);
        assert!(d[0].pos.y > et_pos_to_bevy(live.origin).y + 31.0);
    }

    #[test]
    fn smoke_marker_is_team_tinted() {
        let axis = entity(ET_MISSILE, WP_SMOKE_MARKER, |s| s.team_num = 1);
        let allies = entity(ET_MISSILE, WP_SMOKE_MARKER, |s| s.team_num = TEAM_ALLIES);
        let a = desires_for(&axis, 0);
        let b = desires_for(&allies, 0);
        assert_eq!(kinds(&a), vec![EntityFxKind::MarkerSmoke]);
        let (ra, rb) = (a[0].tint.to_srgba(), b[0].tint.to_srgba());
        assert!(ra.red > ra.blue, "axis marker smoke is red");
        assert!(rb.blue > rb.red, "allied marker smoke is blue");
    }

    #[test]
    fn flying_rockets_trail_smoke_and_light_but_resting_ones_do_not() {
        let flying = entity(ET_MISSILE, WP_PANZERFAUST, |s| {
            s.pos.tr_type = TrajectoryType::Linear;
        });
        let d = desires_for(&flying, 0);
        assert_eq!(kinds(&d), vec![EntityFxKind::RocketTrail]);
        assert!(matches!(d[0].light, Some((CombatLightKind::Rocket, ..))));
        let resting = entity(ET_MISSILE, WP_PANZERFAUST, |_| {});
        assert!(desires_for(&resting, 0).is_empty());
        let barrel = entity(ET_FLAMEBARREL, 0, |s| {
            s.pos.tr_type = TrajectoryType::Gravity
        });
        assert_eq!(
            kinds(&desires_for(&barrel, 0)),
            vec![EntityFxKind::RocketTrail, EntityFxKind::BarrelFire]
        );
    }

    #[test]
    fn burning_players_flamethrowers_chunks_and_smokers_emit() {
        let burning = entity(ET_PLAYER, 0, |s| {
            s.on_fire_start = 900;
            s.on_fire_end = 2000;
        });
        assert!(kinds(&desires_for(&burning, 1000)).contains(&EntityFxKind::BodyFire));
        assert!(!kinds(&desires_for(&burning, 2500)).contains(&EntityFxKind::BodyFire));

        let firing = entity(ET_PLAYER, WP_FLAMETHROWER, |s| s.e_flags = EF_FIRING);
        let d = desires_for(&firing, 0);
        assert_eq!(kinds(&d), vec![EntityFxKind::FlameStream]);
        assert!(d[0].dir.length() > 0.9, "jet follows the view direction");

        let mut chunk = entity(ET_FLAMETHROWER_CHUNK, 0, |_| {});
        chunk.number = 75;
        let d = desires_for(&chunk, 0);
        assert_eq!(kinds(&d), vec![EntityFxKind::FlameChunk]);
        assert!(matches!(
            d[0].light,
            Some((CombatLightKind::Flamethrower, ..))
        ));

        let smoker = entity(ET_SMOKER, 0, |s| {
            s.time = 4000;
            s.constant_light = 100;
            s.density = 3;
        });
        let d = desires_for(&smoker, 0);
        assert_eq!(kinds(&d), vec![EntityFxKind::Smoker]);
        assert!((d[0].rate - 10.0).abs() < 1e-3);
        assert!((d[0].life - 4.0).abs() < 1e-3);

        let wreck = entity(0, 0, |s| s.e_flags = EF_SMOKINGBLACK);
        assert_eq!(
            kinds(&desires_for(&wreck, 0)),
            vec![EntityFxKind::BurningWreck]
        );
    }
}
