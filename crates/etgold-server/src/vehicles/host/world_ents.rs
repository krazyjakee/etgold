//! Authored `.egw` world entities on the Native host (`native-host.md` workstream 18 tier 1, #194):
//! `target_speaker` (`ET_SPEAKER`), `trigger_hurt` and `target_location`, plus the HUD polish that
//! rides on them: the `ET_GAMEMANAGER` team landmine counts, the medic `HINT_REVIVE` cursor hint
//! and the explosion `EV_SHAKE`.
//!
//! `func_door` / `func_door_rotating` are not spawned yet: `.egw` inline brush models are
//! collision-only on the client (nothing renders them), so a moving door would be an invisible
//! wall. See the design note on [`WorldEntState`].

use etgold_net::{EntityState, Trajectory, TrajectoryType};
use etgold_physics::bg_classes::{
    PC_MEDIC, WP_BAZOOKA, WP_GPG40, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_LANDMINE, WP_M7,
    WP_MORTAR_SET, WP_MORTAR2_SET, WP_PANZERFAUST, WP_SMOKE_BOMB, WP_SMOKE_MARKER,
};
use etgold_physics::weapon::WP_DYNAMITE;
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, ENTITYNUM_WORLD, MASK_SOLID, PmFlags, STAND_MAXS, STAND_MINS,
    angle_vectors,
};
use glam::Vec3;

use super::NativeVehicleGameHost;
use crate::game_abi::GameEngineBridge;
use crate::interest::{EntityTeam, TrackedEntity};
use crate::vehicles::combat::DamageCause;
use crate::vehicles::ordnance::{
    EV_GENERAL_SOUND, MAX_LANDMINES_PER_TEAM, OrdnanceKind, WP_ARTY, temp_event_state,
};
use crate::vehicles::{
    HINT_NONE, aabb_overlaps, parse_entity_blocks, parse_vec3, ray_aabb_distance,
};

/// `ET_SPEAKER`.
pub(in crate::vehicles) const ET_SPEAKER: i32 = 7;
/// `ET_GAMEMANAGER` (`script_multiplayer`, broadcast team landmine counts).
pub(in crate::vehicles) const ET_GAMEMANAGER: i32 = 49;
/// `EV_SHAKE` (`onFireStart` = shake radius).
pub(in crate::vehicles) const EV_SHAKE: i32 = 118;
/// `MOD_TRIGGER_HURT`.
pub(in crate::vehicles) const MOD_TRIGGER_HURT: i32 = 35;
/// `HINT_REVIVE`.
pub(in crate::vehicles) const HINT_REVIVE: i32 = 40;
/// `CH_REVIVE_DIST`: the revive hint shows within syringe reach of the eye.
const CH_REVIVE_DIST: f32 = 64.0;

/// `CS_SOUNDS` (`CS_MODELS + MAX_MODELS`).
const CS_SOUNDS: u16 = 320;
/// `MAX_SOUNDS`.
const MAX_SOUNDS: u16 = 256;
/// ET:Legacy `GAMESOUND_MAX`: `G_SoundIndex` offsets `CS_SOUNDS` slots by the cached game sounds.
const GAMESOUND_MAX: i32 = 14;
/// `MAX_QPATH`.
const MAX_QPATH: usize = 64;
/// `FRAMETIME`: `hurt_touch` re-arms one server frame later (`SLOW`: one second).
const FRAMETIME_MS: i32 = 100;

/// Most `target_speaker`s spawned from one map (each takes an entity slot from the shared pool).
pub(in crate::vehicles) const MAX_SPEAKERS: usize = 64;
/// Most `trigger_hurt`s parsed from one map.
pub(in crate::vehicles) const MAX_HURT_TRIGGERS: usize = 128;
/// Most `target_location`s parsed from one map.
pub(in crate::vehicles) const MAX_LOCATIONS: usize = 256;

/// `target_speaker` spawnflags (`LOOPED_ON LOOPED_OFF GLOBAL ACTIVATOR VIS_MULTIPLE NO_PVS`).
const SPEAKER_LOOPED_ON: i32 = 1;
const SPEAKER_GLOBAL: i32 = 4;
const SPEAKER_ACTIVATOR: i32 = 8;
const SPEAKER_NO_PVS: i32 = 32;

/// `trigger_hurt` spawnflags (`START_OFF - SILENT NO_PROTECTION SLOW ONCE`).
const HURT_START_OFF: i32 = 1;
const HURT_SILENT: i32 = 4;
const HURT_SLOW: i32 = 16;
const HURT_ONCE: i32 = 32;
/// `SP_trigger_hurt` default `sound`.
const HURT_DEFAULT_SOUND: &str = "sound/player/hurt_barbwire.wav";
/// `SP_trigger_hurt`: `dmg` 0 means 5.
const HURT_DEFAULT_DAMAGE: i32 = 5;

/// `target_speaker` as authored (`SP_target_speaker`).
#[derive(Debug, Clone, PartialEq)]
pub(in crate::vehicles) struct SpeakerDef {
    pub origin: Vec3,
    pub noise: String,
    pub spawnflags: i32,
    /// `wait` seconds between auto-triggers (`s.frame = wait * 10`).
    pub wait_s: f32,
    /// `random` wait variance in seconds (`s.clientNum = random * 10`).
    pub random_s: f32,
    /// `radius` attenuation range (`s.dmgFlags`), `0` = default.
    pub radius: i32,
    /// `volume` (`s.onFireStart`), 1..=255.
    pub volume: i32,
}

/// `trigger_hurt` as authored (`SP_trigger_hurt`).
#[derive(Debug, Clone, PartialEq)]
pub(in crate::vehicles) struct HurtDef {
    /// Inline brush model (`*N`) holding the trigger volume.
    pub model: usize,
    pub damage: i32,
    pub spawnflags: i32,
    pub sound: String,
}

/// `target_location` (`message` + `origin`).
#[derive(Debug, Clone, PartialEq)]
pub(in crate::vehicles) struct LocationDef {
    pub origin: Vec3,
    pub name: String,
}

/// Every supported world entity parsed from one entity string.
#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::vehicles) struct ParsedWorldEnts {
    pub speakers: Vec<SpeakerDef>,
    pub hurts: Vec<HurtDef>,
    pub locations: Vec<LocationDef>,
}

#[derive(Debug, Clone)]
struct Speaker {
    def: SpeakerDef,
    entity_num: i32,
    /// `G_SoundIndex(noise)`.
    noise_index: i32,
    /// `s.loopSound` currently playing (`Use_Target_Speaker` toggles it).
    looping: bool,
}

#[derive(Debug, Clone)]
struct HurtTrigger {
    def: HurtDef,
    mins: Vec3,
    maxs: Vec3,
    noise_index: i32,
    /// `self->touch != NULL`.
    active: bool,
    /// `self->timestamp`: no damage before this level time.
    timestamp: i32,
}

/// Runtime state of the authored world entities.
///
/// Design note for `func_door` / `func_door_rotating` (not spawned yet): the `.egw` compiler
/// already turns their brushes into inline models (`"model" "*N"`), and the collision world can
/// trace a linked, moved inline model (`LinkedEntity::inline_model` + `transformed_*_trace`). A
/// door therefore needs (1) an `ET_MOVER` entity with `modelindex = N`, `solid = SOLID_BMODEL` and
/// a `TR_LINEAR_STOP` (`func_door`) or angular `apos` (`func_door_rotating`) trajectory, (2)
/// `engine.link_entity` of the inline model at the evaluated pose each frame with
/// `CONTENTS_SOLID`, (3) `+activate` / touch use with `G_MoverPush` blocking (`MOD_CRUSH`, reverse
/// on block) and the `allowteams` / key checks for the locked variants, and `HINT_DOOR*` hints.
/// The blocker is the client: it never renders `.egw` inline brush models, so the door would be an
/// invisible moving wall. Render support (an inline-model mesh per `ET_MOVER`) has to land first.
#[derive(Debug, Clone, Default)]
pub(in crate::vehicles) struct WorldEntState {
    speakers: Vec<Speaker>,
    hurts: Vec<HurtTrigger>,
    locations: Vec<LocationDef>,
    /// `level.gameManager` entity slot.
    game_manager: Option<i32>,
}

fn int_key(ent: &std::collections::HashMap<String, String>, key: &str, default: i32) -> i32 {
    ent.get(key)
        .map(|v| v.trim())
        .and_then(|v| {
            v.parse::<i32>().ok().or_else(|| {
                v.parse::<f32>()
                    .ok()
                    .filter(|f| f.is_finite())
                    .map(|f| f.clamp(i32::MIN as f32, i32::MAX as f32) as i32)
            })
        })
        .unwrap_or(default)
}

fn float_key(ent: &std::collections::HashMap<String, String>, key: &str) -> f32 {
    ent.get(key)
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|f| f.is_finite())
        .unwrap_or(0.0)
}

/// A `MAX_QPATH` sound path that is safe inside a configstring, or `None`.
fn sanitize_sound_path(raw: &str) -> Option<String> {
    let path = raw.trim();
    if path.is_empty() || path.chars().any(|c| c == '"' || c.is_control()) {
        return None;
    }
    let mut end = path.len().min(MAX_QPATH - 1);
    while !path.is_char_boundary(end) {
        end -= 1;
    }
    Some(path[..end].to_owned())
}

/// Parse every `target_speaker`, `trigger_hurt` and `target_location` in `entity_string`.
/// `num_inline_models` counts `*0` (worldspawn) too; hurt triggers whose `model` is not a valid
/// inline model are dropped like ET's `InitTrigger` on a modelless entity.
pub(in crate::vehicles) fn parse_world_entities(
    entity_string: &str,
    num_inline_models: usize,
) -> ParsedWorldEnts {
    let mut out = ParsedWorldEnts::default();
    for ent in parse_entity_blocks(entity_string) {
        let Some(classname) = ent.get("classname").map(|c| c.trim().to_ascii_lowercase()) else {
            continue;
        };
        match classname.as_str() {
            "target_speaker" => {
                if out.speakers.len() >= MAX_SPEAKERS {
                    tracing::warn!("too many target_speakers; extra ones ignored");
                    continue;
                }
                let Some(origin) = ent
                    .get("origin")
                    .and_then(|o| parse_vec3(o))
                    .filter(|o| o.is_finite())
                else {
                    tracing::warn!("target_speaker without a valid origin ignored");
                    continue;
                };
                let Some(noise) = ent.get("noise").and_then(|n| sanitize_sound_path(n)) else {
                    // `SP_target_speaker`: G_Error without a noise key; degrade instead.
                    tracing::warn!(?origin, "target_speaker without a noise key ignored");
                    continue;
                };
                let mut spawnflags = int_key(&ent, "spawnflags", 0);
                // Client-relative sounds always play on the activator.
                if noise.starts_with('*') {
                    spawnflags |= SPEAKER_ACTIVATOR;
                }
                let volume = int_key(&ent, "volume", 255).clamp(0, 255);
                out.speakers.push(SpeakerDef {
                    origin,
                    noise,
                    spawnflags,
                    wait_s: float_key(&ent, "wait"),
                    random_s: float_key(&ent, "random"),
                    radius: float_key(&ent, "radius").clamp(0.0, 65_535.0) as i32,
                    volume: if volume == 0 { 255 } else { volume },
                });
            }
            "trigger_hurt" => {
                if out.hurts.len() >= MAX_HURT_TRIGGERS {
                    tracing::warn!("too many trigger_hurts; extra ones ignored");
                    continue;
                }
                let model = ent
                    .get("model")
                    .and_then(|m| m.trim().strip_prefix('*'))
                    .and_then(|n| n.parse::<usize>().ok())
                    .filter(|&n| n > 0 && n < num_inline_models);
                let Some(model) = model else {
                    tracing::warn!("trigger_hurt without a brush model ignored");
                    continue;
                };
                let damage = int_key(&ent, "dmg", 0);
                let sound = ent
                    .get("sound")
                    .and_then(|s| sanitize_sound_path(s))
                    .unwrap_or_else(|| HURT_DEFAULT_SOUND.to_owned());
                out.hurts.push(HurtDef {
                    model,
                    damage: if damage == 0 {
                        HURT_DEFAULT_DAMAGE
                    } else {
                        damage
                    },
                    spawnflags: int_key(&ent, "spawnflags", 0),
                    sound,
                });
            }
            "target_location" => {
                if out.locations.len() >= MAX_LOCATIONS {
                    continue;
                }
                let name = ent.get("message").map_or("", |m| m.trim());
                if let Some(origin) = ent.get("origin").and_then(|o| parse_vec3(o))
                    && origin.is_finite()
                    && !name.is_empty()
                {
                    out.locations.push(LocationDef {
                        origin,
                        name: name.to_owned(),
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// `G_SoundIndex`: the `CS_SOUNDS` slot holding `path` (registering it in the first free slot),
/// offset by `GAMESOUND_MAX` as ET:Legacy does. `0` when the table is full.
fn sound_index(engine: &mut dyn GameEngineBridge, path: &str) -> i32 {
    for i in 1..MAX_SOUNDS {
        let cs = engine.get_configstring(CS_SOUNDS + i);
        let cs = cs.trim();
        if cs.is_empty() {
            engine.set_configstring(CS_SOUNDS + i, path);
            return i32::from(i) + GAMESOUND_MAX;
        }
        if cs.eq_ignore_ascii_case(path) {
            return i32::from(i) + GAMESOUND_MAX;
        }
    }
    tracing::warn!(path, "CS_SOUNDS full; sound not registered");
    0
}

fn stationary(origin: Vec3) -> Trajectory {
    Trajectory {
        tr_type: TrajectoryType::Stationary,
        tr_type_raw: TrajectoryType::Stationary as i32,
        tr_base: origin,
        ..Default::default()
    }
}

/// `SP_target_speaker` entity state: `eventParm` = noise, `frame` / `clientNum` = auto-trigger
/// wait / random (tenths of a second), `loopSound` while looping, `density` = `NO_PVS`,
/// `dmgFlags` = radius, `onFireStart` = volume.
fn speaker_entity_state(
    entity_num: i32,
    def: &SpeakerDef,
    noise: i32,
    looping: bool,
) -> EntityState {
    let mut es = EntityState {
        number: entity_num,
        e_type: ET_SPEAKER,
        origin: def.origin,
        event_parm: noise,
        frame: (def.wait_s * 10.0).clamp(0.0, i32::MAX as f32) as i32,
        client_num: (def.random_s * 10.0).clamp(0.0, i32::MAX as f32) as i32,
        loop_sound: if looping { noise } else { 0 },
        density: i32::from(def.spawnflags & SPEAKER_NO_PVS != 0),
        dmg_flags: def.radius,
        on_fire_start: def.volume,
        ..Default::default()
    };
    es.pos = stationary(def.origin);
    es
}

/// `SVF_BROADCAST` for `GLOBAL` / `NO_PVS` speakers.
const fn speaker_broadcast(spawnflags: i32) -> bool {
    spawnflags & (SPEAKER_GLOBAL | SPEAKER_NO_PVS) != 0
}

/// `WEAPON_ATTRIBUT_SHAKE` (bg_misc.c weapon table): big explosives shake nearby cameras.
/// `WP_MAPMORTAR` (17) and `WP_AIRSTRIKE` (55) are listed by number.
const fn weapon_shakes(weapon: i32) -> bool {
    matches!(
        weapon,
        WP_GRENADE_LAUNCHER
            | WP_PANZERFAUST
            | WP_GRENADE_PINEAPPLE
            | WP_ARTY
            | WP_DYNAMITE
            | 17
            | WP_SMOKE_MARKER
            | WP_LANDMINE
            | WP_SMOKE_BOMB
            | WP_GPG40
            | WP_M7
            | WP_MORTAR_SET
            | WP_MORTAR2_SET
            | WP_BAZOOKA
            | 55
    )
}

/// `EV_SHAKE` radius (`onFireStart = splashDamage * 4`) of an explosion, `None` for no shake.
pub(in crate::vehicles) const fn explosion_shake_radius(
    weapon: i32,
    splash_damage: i32,
) -> Option<i32> {
    if !weapon_shakes(weapon) || splash_damage <= 0 {
        return None;
    }
    Some(splash_damage.saturating_mul(4))
}

/// `level.gameManager->s.otherEntityNum(2)`: `MAX(0, team_maxLandmines - G_CountTeamLandmines)`.
const fn landmines_left(placed: usize) -> i32 {
    MAX_LANDMINES_PER_TEAM.saturating_sub(placed) as i32
}

impl NativeVehicleGameHost {
    /// `G_SpawnEntitiesFromString` for the supported world entities, plus the `ET_GAMEMANAGER`
    /// (`SP_script_multiplayer`). Must run after the ordnance entity pool is rebuilt.
    pub(in crate::vehicles) fn world_ents_init(
        &mut self,
        entity_string: &str,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        self.world_ents = WorldEntState::default();
        let world = engine.collision_world();
        let parsed = parse_world_entities(entity_string, world.num_inline_models());
        let hurt_bounds: Vec<Option<(Vec3, Vec3)>> = parsed
            .hurts
            .iter()
            .map(|h| world.inline_model_bounds(h.model))
            .collect();

        self.world_ents.game_manager = self.ordnance.pool.alloc(level_time);
        if self.world_ents.game_manager.is_none() {
            tracing::warn!("no free entity slot for the game manager");
        }

        for def in parsed.speakers {
            let Some(entity_num) = self.ordnance.pool.alloc(level_time) else {
                tracing::warn!("out of entity slots; remaining target_speakers ignored");
                break;
            };
            let noise_index = sound_index(engine, &def.noise);
            let looping = def.spawnflags & SPEAKER_LOOPED_ON != 0;
            self.world_ents.speakers.push(Speaker {
                def,
                entity_num,
                noise_index,
                looping,
            });
        }

        for (def, bounds) in parsed.hurts.into_iter().zip(hurt_bounds) {
            let Some((mins, maxs)) = bounds.filter(|(lo, hi)| lo.is_finite() && hi.is_finite())
            else {
                continue;
            };
            let noise_index = sound_index(engine, &def.sound);
            let active = def.spawnflags & HURT_START_OFF == 0;
            self.world_ents.hurts.push(HurtTrigger {
                def,
                mins: mins.min(maxs),
                maxs: mins.max(maxs),
                noise_index,
                active,
                timestamp: 0,
            });
        }
        self.world_ents.locations = parsed.locations;

        tracing::info!(
            speakers = self.world_ents.speakers.len(),
            hurt_triggers = self.world_ents.hurts.len(),
            locations = self.world_ents.locations.len(),
            "native world entities spawned"
        );
    }

    /// Per-frame world entity logic: `G_TouchTriggers` -> `hurt_touch` for every living player.
    pub(in crate::vehicles) fn world_ents_frame(&mut self, now: i32, world: &dyn CollisionWorld) {
        if self.world_ents.hurts.is_empty() {
            return;
        }
        let mut clients: Vec<i32> = self.players.keys().copied().collect();
        clients.sort_unstable();
        for idx in 0..self.world_ents.hurts.len() {
            for &client in &clients {
                let Some(hurt) = self.world_ents.hurts.get(idx) else {
                    break;
                };
                if !hurt.active || hurt.timestamp > now {
                    break;
                }
                // `G_TouchTriggers`: dead clients and spectators don't activate triggers; vehicle
                // riders and limbo bodies have no pmove box.
                let Some((origin, mins, maxs)) = self
                    .players
                    .get(&client)
                    .filter(|p| {
                        !p.spectator
                            && p.health > 0
                            && p.seat.is_none()
                            && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                    })
                    .map(|p| {
                        let (mins, maxs) = if p.pm_ps.maxs.cmpgt(p.pm_ps.mins).all() {
                            (p.pm_ps.mins, p.pm_ps.maxs)
                        } else {
                            (STAND_MINS, STAND_MAXS)
                        };
                        (p.wire_ps.origin, mins, maxs)
                    })
                else {
                    continue;
                };
                if !origin.is_finite()
                    || !aabb_overlaps(origin + mins, origin + maxs, hurt.mins, hurt.maxs)
                {
                    continue;
                }
                // `trap_EntityContactCapsule`: position test of the player capsule in the brush.
                let tr = world.capsule_trace(origin, origin, mins, maxs, hurt.def.model, u32::MAX);
                if !(tr.start_solid || tr.all_solid) {
                    continue;
                }
                self.hurt_touch(idx, client, origin, now, world);
            }
        }
    }

    /// `hurt_touch`.
    fn hurt_touch(
        &mut self,
        idx: usize,
        client: i32,
        origin: Vec3,
        now: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some(hurt) = self.world_ents.hurts.get_mut(idx) else {
            return;
        };
        let flags = hurt.def.spawnflags;
        hurt.timestamp = now.saturating_add(if flags & HURT_SLOW != 0 {
            1_000
        } else {
            FRAMETIME_MS
        });
        if flags & HURT_ONCE != 0 {
            hurt.active = false;
        }
        let (damage, noise) = (hurt.def.damage, hurt.noise_index);
        if flags & HURT_SILENT == 0 && noise > 0 {
            // `G_Sound(other, noise_index)`.
            let es = temp_event_state(0, origin, EV_GENERAL_SOUND, noise);
            let _ = self.ordnance.spawn_temp_event(es, now);
        }
        // `NO_PROTECTION` only skips the friendly-fire checks in `G_Damage`, which world damage
        // never hits; spawn invulnerability still blocks it as in ET:Legacy.
        let cause = DamageCause::new(MOD_TRIGGER_HURT, 0);
        let _ = self.damage_player(client, ENTITYNUM_WORLD, damage, cause, None, now, world);
    }

    /// `G_CheckForCursorHints` `HINT_REVIVE`: a medic whose view ray meets a wounded (revivable)
    /// teammate within `CH_REVIVE_DIST` sees the syringe. Runs after the other hint passes and
    /// only fills an otherwise empty hint.
    pub(in crate::vehicles) fn revive_cursor_hint(
        &mut self,
        client_num: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some(medic) = self.players.get(&client_num) else {
            return;
        };
        if medic.wire_ps.server_cursor_hint != HINT_NONE
            || medic.player_class != PC_MEDIC
            || medic.spectator
            || medic.health <= 0
            || medic.seat.is_some()
        {
            return;
        }
        let eye = medic.pm_ps.origin + Vec3::new(0.0, 0.0, medic.pm_ps.view_height as f32);
        let (forward, _, _) = angle_vectors(medic.pm_ps.view_angles);
        let forward = forward.normalize_or_zero();
        if forward == Vec3::ZERO || !eye.is_finite() {
            return;
        }
        let team = medic.team;
        let reaches_body = self.players.iter().any(|(&cid, p)| {
            if cid == client_num
                || p.spectator
                || p.team != team
                || p.health > 0
                || p.respawn_at_ms <= 0
                || p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
            {
                return false;
            }
            // Same body box as `syringe_revive`.
            let o = p.wire_ps.origin;
            let Some(t) = ray_aabb_distance(
                eye,
                forward,
                o + Vec3::new(-24.0, -24.0, -32.0),
                o + Vec3::new(24.0, 24.0, 8.0),
                CH_REVIVE_DIST,
            ) else {
                return false;
            };
            let tr = world.trace_world_and_entities(
                eye,
                eye + forward * t,
                Vec3::ZERO,
                Vec3::ZERO,
                ENTITYNUM_NONE,
                MASK_SOLID,
                false,
            );
            !tr.start_solid && tr.fraction >= 1.0
        });
        if reaches_body && let Some(medic) = self.players.get_mut(&client_num) {
            medic.wire_ps.server_cursor_hint = HINT_REVIVE;
            medic.wire_ps.server_cursor_hint_val = 0;
        }
    }

    /// `G_ExplodeMissile` "give big weapons the shakey shakey": an `EV_SHAKE` temp entity with
    /// `onFireStart = splashDamage * 4`. ET limits it to clients within that radius
    /// (`G_SnapshotCallback`); here it is broadcast and the cgame ignores it beyond the radius.
    pub(in crate::vehicles) fn explosion_shake(
        &mut self,
        weapon: i32,
        splash_damage: i32,
        origin: Vec3,
        now: i32,
    ) {
        let Some(radius) = explosion_shake_radius(weapon, splash_damage) else {
            return;
        };
        let mut es = temp_event_state(0, origin, EV_SHAKE, 0);
        es.on_fire_start = radius;
        if self.ordnance.spawn_broadcast_event(es, now).is_none() {
            tracing::debug!(weapon, "no free entity slot for an explosion shake");
        }
    }

    /// Closest `target_location` name to `origin` (`CG_GetLocation` without the PVS test), for
    /// team chat / `tinfo` location tags. `None` when the map has no locations.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "consumed by tests until tinfo/chat use it")
    )]
    pub(in crate::vehicles) fn location_for(&self, origin: Vec3) -> Option<&str> {
        self.world_ents
            .locations
            .iter()
            .min_by(|a, b| {
                origin
                    .distance_squared(a.origin)
                    .total_cmp(&origin.distance_squared(b.origin))
            })
            .map(|l| l.name.as_str())
    }

    /// Placed landmines of `team` counted against `team_maxLandmines` (same rule as the
    /// placement cap in `launch_ordnance`).
    fn team_landmines_placed(&self, team: EntityTeam) -> usize {
        self.ordnance
            .live
            .iter()
            .filter(|o| o.spec.kind == OrdnanceKind::Landmine && o.team == team)
            .count()
    }

    /// `ET_GAMEMANAGER` and `ET_SPEAKER` entity states for the snapshot.
    pub(in crate::vehicles) fn world_ent_states(&self) -> Vec<EntityState> {
        self.world_ent_tracked()
            .into_iter()
            .map(|t| t.state)
            .collect()
    }

    /// [`Self::world_ent_states`] with their interest flags: the game manager and `GLOBAL` /
    /// `NO_PVS` speakers are `SVF_BROADCAST`.
    pub(in crate::vehicles) fn world_ent_tracked(&self) -> Vec<TrackedEntity> {
        let mut out = Vec::with_capacity(self.world_ents.speakers.len() + 1);
        if let Some(number) = self.world_ents.game_manager {
            let mut es = EntityState {
                number,
                e_type: ET_GAMEMANAGER,
                other_entity_num: landmines_left(self.team_landmines_placed(EntityTeam::Axis)),
                other_entity_num2: landmines_left(self.team_landmines_placed(EntityTeam::Allies)),
                ..Default::default()
            };
            es.pos = stationary(Vec3::ZERO);
            out.push(
                TrackedEntity::new(es, EntityTeam::Neutral, false, Vec3::ZERO, Vec3::ZERO)
                    .with_broadcast(),
            );
        }
        for s in &self.world_ents.speakers {
            let es = speaker_entity_state(s.entity_num, &s.def, s.noise_index, s.looping);
            let tracked =
                TrackedEntity::new(es, EntityTeam::Neutral, false, Vec3::ZERO, Vec3::ZERO);
            out.push(if speaker_broadcast(s.def.spawnflags) {
                tracked.with_broadcast()
            } else {
                tracked
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use etgold_net::PlayerState;
    use etgold_physics::PmovePlayerState;
    use etgold_physics::egw_collision::EgwCollisionWorld;

    use super::*;
    use crate::vehicles::player::NativePlayer;

    const ENTS: &str = r#"
{
"classname" "worldspawn"
}
{
"classname" "target_speaker"
"origin" "0 0 64"
"noise" "sound/world/wind.wav"
"spawnflags" "5"
"wait" "0"
"random" "0"
}
{
"classname" "target_speaker"
"origin" "10 20 30"
"noise" "sound/world/bird.wav"
"wait" "2.5"
"random" "1"
"radius" "800"
"volume" "0"
}
{
"classname" "target_speaker"
"origin" "1 2 3"
}
{
"classname" "trigger_hurt"
"dmg" "999"
"spawnflags" "12"
"model" "*1"
}
{
"classname" "trigger_hurt"
"model" "*7"
}
{
"classname" "trigger_hurt"
"spawnflags" "17"
"model" "*2"
}
{
"classname" "target_location"
"origin" "100 0 0"
"message" "Bridge"
}
{
"classname" "target_location"
"origin" "-500 0 0"
"message" "Depot"
}
{
"classname" "target_location"
"origin" "0 0 0"
}
"#;

    #[test]
    fn parses_speakers_hurts_and_locations_with_et_defaults() {
        let parsed = parse_world_entities(ENTS, 3);
        assert_eq!(
            parsed.speakers.len(),
            2,
            "a speaker without noise is dropped"
        );
        let wind = &parsed.speakers[0];
        assert_eq!(wind.noise, "sound/world/wind.wav");
        assert_eq!(wind.spawnflags, 5);
        assert_eq!(wind.volume, 255);
        let bird = &parsed.speakers[1];
        assert_eq!((bird.radius, bird.volume), (800, 255), "volume 0 means 255");

        assert_eq!(
            parsed.hurts.len(),
            2,
            "*7 is not an inline model of this world"
        );
        assert_eq!(parsed.hurts[0].damage, 999);
        assert_eq!(parsed.hurts[0].model, 1);
        assert_eq!(parsed.hurts[1].damage, HURT_DEFAULT_DAMAGE);
        assert_eq!(parsed.hurts[1].sound, HURT_DEFAULT_SOUND);

        assert_eq!(parsed.locations.len(), 2, "a location needs a message");
        assert_eq!(parsed.locations[1].name, "Depot");
    }

    #[test]
    fn activator_flag_forced_for_client_relative_noise() {
        let ents = r#"{ "classname" "target_speaker" "origin" "0 0 0" "noise" "*falling1.wav" }"#;
        let parsed = parse_world_entities(ents, 1);
        assert_eq!(
            parsed.speakers[0].spawnflags & SPEAKER_ACTIVATOR,
            SPEAKER_ACTIVATOR
        );
    }

    #[test]
    fn sound_paths_are_configstring_safe() {
        assert_eq!(sanitize_sound_path("  a.wav "), Some("a.wav".to_owned()));
        assert_eq!(sanitize_sound_path("bad\"quote.wav"), None);
        assert_eq!(sanitize_sound_path(""), None);
        let long = "x".repeat(200);
        assert_eq!(
            sanitize_sound_path(&long).map(|s| s.len()),
            Some(MAX_QPATH - 1)
        );
    }

    #[test]
    fn speaker_state_matches_sp_target_speaker() {
        let def = SpeakerDef {
            origin: Vec3::new(10.0, 20.0, 30.0),
            noise: "sound/world/bird.wav".to_owned(),
            spawnflags: SPEAKER_NO_PVS,
            wait_s: 2.5,
            random_s: 1.0,
            radius: 800,
            volume: 200,
        };
        let es = speaker_entity_state(700, &def, 17, false);
        assert_eq!(es.e_type, ET_SPEAKER);
        assert_eq!((es.event_parm, es.frame, es.client_num), (17, 25, 10));
        assert_eq!((es.loop_sound, es.density), (0, 1));
        assert_eq!((es.dmg_flags, es.on_fire_start), (800, 200));
        assert_eq!(es.pos.tr_base, def.origin);
        assert!(speaker_broadcast(def.spawnflags));
        let looping = speaker_entity_state(700, &def, 17, true);
        assert_eq!(looping.loop_sound, 17);
        assert!(!speaker_broadcast(SPEAKER_LOOPED_ON));
    }

    #[test]
    fn only_shake_weapons_with_splash_shake() {
        assert_eq!(explosion_shake_radius(WP_PANZERFAUST, 400), Some(1_600));
        assert_eq!(explosion_shake_radius(WP_DYNAMITE, 400), Some(1_600));
        assert_eq!(
            explosion_shake_radius(WP_GRENADE_LAUNCHER, 250),
            Some(1_000)
        );
        // `WP_SATCHEL` (27) has no `WEAPON_ATTRIBUT_SHAKE`.
        assert_eq!(explosion_shake_radius(27, 250), None);
        // Spotter rounds deal no splash.
        assert_eq!(explosion_shake_radius(WP_ARTY, 0), None);
    }

    #[test]
    fn game_manager_reports_full_supply_without_mines() {
        let mut host = NativeVehicleGameHost::new();
        host.world_ents.game_manager = Some(900);
        let gm = host
            .world_ent_tracked()
            .into_iter()
            .find(|t| t.state.e_type == ET_GAMEMANAGER)
            .expect("game manager");
        assert!(gm.broadcast);
        let max = MAX_LANDMINES_PER_TEAM as i32;
        assert_eq!(
            (gm.state.other_entity_num, gm.state.other_entity_num2),
            (max, max)
        );
        assert_eq!(landmines_left(MAX_LANDMINES_PER_TEAM + 3), 0);
    }

    #[test]
    fn location_for_picks_the_closest_named_location() {
        let mut host = NativeVehicleGameHost::new();
        assert_eq!(host.location_for(Vec3::ZERO), None);
        host.world_ents.locations = parse_world_entities(ENTS, 1).locations;
        assert_eq!(host.location_for(Vec3::new(60.0, 0.0, 0.0)), Some("Bridge"));
        assert_eq!(
            host.location_for(Vec3::new(-300.0, 0.0, 0.0)),
            Some("Depot")
        );
    }

    fn player(origin: Vec3, team: EntityTeam, pitch: f32) -> NativePlayer {
        let pm_ps = PmovePlayerState {
            origin,
            view_angles: Vec3::new(pitch, 0.0, 0.0),
            view_height: 40,
            ..Default::default()
        };
        let wire_ps = PlayerState {
            origin,
            ..Default::default()
        };
        NativePlayer::new(pm_ps, wire_ps, team, 0, Vec3::ZERO)
    }

    #[test]
    fn medic_gets_revive_hint_over_a_wounded_teammate_only() {
        let world = EgwCollisionWorld::empty();
        let mut host = NativeVehicleGameHost::new();
        let mut medic = player(Vec3::ZERO, EntityTeam::Axis, 45.0);
        medic.player_class = PC_MEDIC;
        host.players.insert(0, medic);
        let mut body = player(Vec3::new(48.0, 0.0, 0.0), EntityTeam::Axis, 0.0);
        body.health = 0;
        body.respawn_at_ms = 10_000;
        host.players.insert(1, body);

        host.revive_cursor_hint(0, &world);
        assert_eq!(host.players[&0].wire_ps.server_cursor_hint, HINT_REVIVE);

        // Not for an enemy body.
        host.players
            .get_mut(&0)
            .expect("medic")
            .wire_ps
            .server_cursor_hint = HINT_NONE;
        host.players.get_mut(&1).expect("body").team = EntityTeam::Allies;
        host.revive_cursor_hint(0, &world);
        assert_eq!(host.players[&0].wire_ps.server_cursor_hint, HINT_NONE);

        // Not for other classes.
        host.players.get_mut(&1).expect("body").team = EntityTeam::Axis;
        host.players.get_mut(&0).expect("medic").player_class = 0;
        host.revive_cursor_hint(0, &world);
        assert_eq!(host.players[&0].wire_ps.server_cursor_hint, HINT_NONE);
    }
}
