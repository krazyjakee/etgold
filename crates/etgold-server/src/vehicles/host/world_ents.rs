//! Authored `.egw` world entities on the Native host:
//! `target_speaker` (`ET_SPEAKER`), `trigger_hurt`, `target_location`, `func_door` /
//! `func_door_rotating` (with `G_MoverPush`, team/key locks, `HINT_DOOR*`), `func_explosive`,
//! `func_static`, trigger graph (`trigger_multiple`, `trigger_once`, `trigger_push`,
//! `target_relay`, `target_delay`), and `misc_commandmap_marker` (`CS_OID_*` / `ET_OID_TRIGGER`),
//! plus the HUD polish that rides on them (`ET_GAMEMANAGER` landmine counts, `HINT_REVIVE`, and
//! explosion `EV_SHAKE`).

mod movers;
mod parse;
mod scenario;
#[cfg(test)]
mod tests;
mod triggers;

use etgold_net::protocol::{ET_FIRE_COLUMN_SMOKE, NATIVE_FIRE_AREA};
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

use self::movers::Door;
use self::parse::{
    DelayDef, HURT_ONCE, HURT_SILENT, HURT_SLOW, HURT_START_OFF, HurtDef, LocationDef, RelayDef,
    SPEAKER_GLOBAL, SPEAKER_LOOPED_ON, SPEAKER_NO_PVS, SpeakerDef, parse_world_entities,
};
use self::triggers::{
    CommandMapMarker, Explosive, PendingDelay, PushTrigger, StaticBrush, TriggerVolume,
    alloc_oid_slot, shader_index,
};
use super::NativeVehicleGameHost;
use crate::game_abi::GameEngineBridge;
use crate::interest::{EntityTeam, TrackedEntity};
use crate::vehicles::combat::DamageCause;
use crate::vehicles::ordnance::{
    EV_GENERAL_SOUND, MAX_LANDMINES_PER_TEAM, OrdnanceKind, WP_ARTY, temp_event_state,
};
use crate::vehicles::{HINT_NONE, aabb_overlaps, ray_aabb_distance};

pub(in crate::vehicles) const ET_MOVER: i32 = 4;
pub(in crate::vehicles) const ET_SPEAKER: i32 = 7;
pub(in crate::vehicles) const ET_OID_TRIGGER: i32 = 12;
pub(in crate::vehicles) const ET_EXPLOSIVE: i32 = 14;
/// `ET_GAMEMANAGER` (`script_multiplayer`, broadcast team landmine counts).
pub(in crate::vehicles) const ET_GAMEMANAGER: i32 = 49;
/// `SOLID_BMODEL` (`0xffffff` inline brush submodel sentinel).
const SOLID_BMODEL: i32 = 0x00ff_ffff;
/// `EV_SHAKE` (`onFireStart` = shake radius).
pub(in crate::vehicles) const EV_SHAKE: i32 = 118;
pub(in crate::vehicles) const MOD_TRIGGER_HURT: i32 = 35;
const HINT_DOOR: i32 = 4;
const HINT_DOOR_ROTATING: i32 = 5;
const HINT_DOOR_LOCKED: i32 = 6;
const HINT_DOOR_ROTATING_LOCKED: i32 = 7;
pub(in crate::vehicles) const HINT_REVIVE: i32 = 40;
/// `CH_REVIVE_DIST`: the revive hint shows within syringe reach of the eye.
const CH_REVIVE_DIST: f32 = 64.0;

/// `CS_SOUNDS` (`CS_MODELS + MAX_MODELS`).
const CS_SOUNDS: u16 = 320;
const MAX_SOUNDS: u16 = 256;
/// `CS_SHADERS` (`CS_SOUNDS + MAX_SOUNDS`).
const CS_SHADERS: u16 = 576;
const MAX_SHADERS: u16 = 32;
const CS_OID_TRIGGERS: u16 = 769;
const MAX_OID_TRIGGERS: usize = 18;
/// `CS_OID_DATA` (`CS_OID_TRIGGERS + MAX_OID_TRIGGERS`).
const CS_OID_DATA: u16 = CS_OID_TRIGGERS + MAX_OID_TRIGGERS as u16;
/// ET:Legacy `GAMESOUND_MAX`: `G_SoundIndex` offsets `CS_SOUNDS` slots by the cached game sounds.
const GAMESOUND_MAX: i32 = 14;
/// `FRAMETIME`: `hurt_touch` re-arms one server frame later (`SLOW`: one second).
const FRAMETIME_MS: i32 = 100;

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
    fire_entity: Option<i32>,
    mins: Vec3,
    maxs: Vec3,
    noise_index: i32,
    /// `self->touch != NULL`.
    active: bool,
    /// `self->timestamp`: no damage before this level time.
    timestamp: i32,
}

#[derive(Debug, Clone)]
struct GameModelState {
    state: EntityState,
    gate: Option<crate::objectives::ConstructionGate>,
}

/// Runtime state of the authored `.egw` world entities.
#[derive(Debug, Clone, Default)]
pub(in crate::vehicles) struct WorldEntState {
    scenario: Option<scenario::Scenario>,
    rules: scenario::Rules,
    speakers: Vec<Speaker>,
    hurts: Vec<HurtTrigger>,
    locations: Vec<LocationDef>,
    doors: Vec<Door>,
    explosives: Vec<Explosive>,
    statics: Vec<StaticBrush>,
    models: Vec<GameModelState>,
    triggers: Vec<TriggerVolume>,
    pushers: Vec<PushTrigger>,
    relays: Vec<RelayDef>,
    delays: Vec<DelayDef>,
    pending_delays: Vec<PendingDelay>,
    markers: Vec<CommandMapMarker>,
    /// `level.gameManager` entity slot.
    game_manager: Option<i32>,
    /// Reusable sorted client snapshot shared across door/trigger/hurt passes per frame.
    clients_scratch: Vec<i32>,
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

fn skin_index(engine: &mut dyn GameEngineBridge, path: &str) -> i32 {
    const CS_SKINS: u16 = 609;
    for i in 1..64 {
        let current = engine.get_configstring(CS_SKINS + i);
        if current.is_empty() {
            engine.set_configstring(CS_SKINS + i, path);
            return i32::from(i);
        }
        if current.eq_ignore_ascii_case(path) {
            return i32::from(i);
        }
    }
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
    /// (`SP_script_multiplayer`). Must run after the ordnance entity pool and objectives init.
    pub(in crate::vehicles) fn world_ents_init(
        &mut self,
        entity_string: &str,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        self.world_ents_shutdown(engine);

        let world = engine.collision_world();
        let parsed = parse_world_entities(
            entity_string,
            world.num_inline_models(),
            &self.objectives.bsp,
        );
        let hurt_bounds: Vec<Option<(Vec3, Vec3)>> = parsed
            .hurts
            .iter()
            .map(|h| world.inline_model_bounds(h.model))
            .collect();
        let door_bounds: Vec<Option<(Vec3, Vec3)>> = parsed
            .doors
            .iter()
            .map(|d| world.inline_model_bounds(d.model))
            .collect();
        let explosive_bounds: Vec<Option<(Vec3, Vec3)>> = parsed
            .explosives
            .iter()
            .map(|e| world.inline_model_bounds(e.model))
            .collect();
        let static_bounds: Vec<Option<(Vec3, Vec3)>> = parsed
            .statics
            .iter()
            .map(|s| world.inline_model_bounds(s.model))
            .collect();
        let trigger_bounds: Vec<Option<(Vec3, Vec3)>> = parsed
            .triggers
            .iter()
            .map(|t| world.inline_model_bounds(t.model))
            .collect();
        let pusher_bounds: Vec<Option<(Vec3, Vec3)>> = parsed
            .pushers
            .iter()
            .map(|p| world.inline_model_bounds(p.model))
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
            let noise_index = if def.fire && def.sound == parse::HURT_DEFAULT_SOUND {
                0 // Avoid the default barbed-wire scrape in a fire.
            } else {
                sound_index(engine, &def.sound)
            };
            let fire_entity = if def.fire {
                let slot = self.ordnance.pool.alloc(level_time);
                if slot.is_none() {
                    tracing::warn!("out of entity slots for a fire volume");
                }
                slot
            } else {
                None
            };
            let active = def.spawnflags & HURT_START_OFF == 0;
            self.world_ents.hurts.push(HurtTrigger {
                def,
                fire_entity,
                mins: mins.min(maxs),
                maxs: mins.max(maxs),
                noise_index,
                active,
                timestamp: 0,
            });
        }

        for (def, bounds) in parsed.doors.into_iter().zip(door_bounds) {
            let Some((mins, maxs)) = bounds.filter(|(lo, hi)| lo.is_finite() && hi.is_finite())
            else {
                continue;
            };
            let Some(entity_num) = self.ordnance.pool.alloc(level_time) else {
                tracing::warn!("out of entity slots; remaining doors ignored");
                break;
            };
            let door = Door::new(entity_num, def, mins, maxs);
            engine.link_entity(door.to_linked_entity());
            self.world_ents.doors.push(door);
        }

        for (def, bounds) in parsed.explosives.into_iter().zip(explosive_bounds) {
            let Some((mins, maxs)) = bounds.filter(|(lo, hi)| lo.is_finite() && hi.is_finite())
            else {
                continue;
            };
            let Some(entity_num) = self.ordnance.pool.alloc(level_time) else {
                tracing::warn!("out of entity slots; remaining func_explosives ignored");
                break;
            };
            let exp = Explosive::new(entity_num, def, mins, maxs);
            self.world_ents.explosives.push(exp);
        }

        for (def, bounds) in parsed.statics.into_iter().zip(static_bounds) {
            let Some((mins, maxs)) = bounds.filter(|(lo, hi)| lo.is_finite() && hi.is_finite())
            else {
                continue;
            };
            let Some(entity_num) = self.ordnance.pool.alloc(level_time) else {
                tracing::warn!("out of entity slots; remaining func_statics ignored");
                break;
            };
            let sb = StaticBrush::new(entity_num, def, mins, maxs);
            self.world_ents.statics.push(sb);
        }

        for (def, bounds) in parsed.triggers.into_iter().zip(trigger_bounds) {
            let Some((mins, maxs)) = bounds.filter(|(lo, hi)| lo.is_finite() && hi.is_finite())
            else {
                continue;
            };
            self.world_ents.triggers.push(TriggerVolume {
                def,
                mins: mins.min(maxs),
                maxs: mins.max(maxs),
                next_fire_ms: 0,
                spent: false,
            });
        }

        for (def, bounds) in parsed.pushers.into_iter().zip(pusher_bounds) {
            let Some((mins, maxs)) = bounds.filter(|(lo, hi)| lo.is_finite() && hi.is_finite())
            else {
                continue;
            };
            self.world_ents
                .pushers
                .push(PushTrigger::new(def, mins, maxs));
        }

        for model in parsed.models {
            let modelindex = Self::register_model_index(engine, &model.path);
            if modelindex == 0 {
                continue;
            }
            let Some(number) = self.ordnance.pool.alloc(level_time) else {
                break;
            };
            let state = EntityState {
                number,
                e_type: 19, // ET_GAMEMODEL
                modelindex,
                modelindex2: model
                    .skin
                    .as_deref()
                    .map_or(0, |path| skin_index(engine, path)),
                origin: model.origin,
                pos: stationary(model.origin),
                angles: model.angles,
                apos: stationary(model.angles),
                angles2: model.scale,
                torso_anim: model.frames,
                weapon: if model.frames > 0 { 50 } else { 0 },
                ..Default::default()
            };
            self.world_ents.models.push(GameModelState {
                state,
                gate: model.gate,
            });
        }
        self.world_ents.relays = parsed.relays;
        self.world_ents.delays = parsed.delays;
        self.world_ents.locations = parsed.locations;

        let mut next_oid = self.objectives.objectives().len();
        for def in parsed.markers {
            let Some(oid_slot) = alloc_oid_slot(engine, next_oid) else {
                tracing::warn!("CS_OID_* full; remaining misc_commandmap_markers ignored");
                break;
            };
            next_oid = usize::from(oid_slot) + 1;
            let Some(entity_num) = self.ordnance.pool.alloc(level_time) else {
                tracing::warn!("out of entity slots; remaining misc_commandmap_markers ignored");
                break;
            };
            let cix = def
                .custom_image_axis
                .as_deref()
                .and_then(|p| shader_index(engine, p));
            let cia = def
                .custom_image_allies
                .as_deref()
                .and_then(|p| shader_index(engine, p));
            let marker = CommandMapMarker::new(def, entity_num, oid_slot, cix, cia);
            self.world_ents.markers.push(marker);
        }

        self.world_ents.scenario_init(entity_string, engine);
        self.sync_world_ent_links_and_markers(engine);

        tracing::info!(
            speakers = self.world_ents.speakers.len(),
            hurt_triggers = self.world_ents.hurts.len(),
            locations = self.world_ents.locations.len(),
            doors = self.world_ents.doors.len(),
            explosives = self.world_ents.explosives.len(),
            statics = self.world_ents.statics.len(),
            triggers = self.world_ents.triggers.len(),
            pushers = self.world_ents.pushers.len(),
            relays = self.world_ents.relays.len(),
            delays = self.world_ents.delays.len(),
            markers = self.world_ents.markers.len(),
            "native world entities spawned"
        );
    }

    /// Unlink all world-entity brush colliders and clear published command-map marker OID slots.
    pub(in crate::vehicles) fn world_ents_shutdown(&mut self, engine: &mut dyn GameEngineBridge) {
        for door in &self.world_ents.doors {
            engine.unlink_entity(door.entity_num);
        }
        for exp in &self.world_ents.explosives {
            engine.unlink_entity(exp.entity_num);
        }
        for sb in &self.world_ents.statics {
            engine.unlink_entity(sb.entity_num);
        }
        for marker in &self.world_ents.markers {
            engine.set_configstring(CS_OID_TRIGGERS + marker.oid_slot, "");
            engine.set_configstring(CS_OID_DATA + marker.oid_slot, "");
        }
        self.world_ents.scenario_clear(engine);
        self.world_ents = WorldEntState::default();
    }

    /// Per-frame world entity logic: doors + `G_MoverPush`, trigger volumes (`trigger_multiple`,
    /// `trigger_once`, `trigger_push`, `trigger_hurt`), `target_delay` queue, and collider / OID
    /// sync.
    pub(in crate::vehicles) fn world_ents_frame(
        &mut self,
        now: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        let needs_clients = self.world_ents.rules.active()
            || !self.world_ents.doors.is_empty()
            || !self.world_ents.triggers.is_empty()
            || !self.world_ents.pushers.is_empty()
            || !self.world_ents.hurts.is_empty();
        let mut clients = std::mem::take(&mut self.world_ents.clients_scratch);
        clients.clear();
        if needs_clients && !self.players.is_empty() {
            clients.extend(self.players.keys().copied());
            clients.sort_unstable();
        }
        self.step_holds(now, &clients, engine);
        if self.world_ents.scenario.is_some() {
            self.scenario_step(now, &clients, engine);
        } else if !self.world_ents.doors.is_empty() {
            self.step_doors_and_push(now, &clients, engine, &[]);
        }
        self.world_ents.publish_scene(engine);
        if !self.world_ents.pending_delays.is_empty()
            || !self.world_ents.triggers.is_empty()
            || !self.world_ents.pushers.is_empty()
        {
            self.step_triggers_and_delays(now, &clients, engine.collision_world());
        }
        if !self.world_ents.hurts.is_empty() && !clients.is_empty() {
            self.step_hurt_triggers(now, &clients, engine.collision_world());
        }
        clients.clear();
        self.world_ents.clients_scratch = clients;
        self.sync_world_ent_links_and_markers(engine);
    }

    /// Fire named world-entity targets from an objective or carryable transition (#201), then
    /// flush any dirty brush colliders or command-map marker OID slots on the same frame.
    pub(in crate::vehicles) fn fire_objective_targets(
        &mut self,
        targets: &[String],
        activator: Option<i32>,
        now: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        if targets.is_empty() {
            return;
        }
        for target in targets {
            self.fire_target(target, activator, now, engine.collision_world());
        }
        self.sync_world_ent_links_and_markers(engine);
    }

    fn step_hurt_triggers(&mut self, now: i32, clients: &[i32], world: &dyn CollisionWorld) {
        if self.world_ents.hurts.is_empty() || clients.is_empty() {
            return;
        }
        for idx in 0..self.world_ents.hurts.len() {
            for &client in clients {
                let Some(hurt) = self.world_ents.hurts.get(idx) else {
                    break;
                };
                if !hurt.active || hurt.timestamp > now {
                    break;
                }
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
            let es = temp_event_state(0, origin, EV_GENERAL_SOUND, noise);
            let _ = self.ordnance.spawn_temp_event(es, now);
        }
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
    /// `onFireStart = splashDamage * 4`.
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

    /// Placed landmines of `team` counted against `team_maxLandmines`.
    fn team_landmines_placed(&self, team: EntityTeam) -> usize {
        self.ordnance
            .live
            .iter()
            .filter(|o| o.spec.kind == OrdnanceKind::Landmine && o.team == team)
            .count()
    }

    /// Snapshot entity states for all active world entities.
    pub(in crate::vehicles) fn world_ent_states(&self) -> Vec<EntityState> {
        self.world_ent_tracked()
            .into_iter()
            .map(|t| t.state)
            .collect()
    }

    /// [`Self::world_ent_states`] with their interest flags.
    pub(in crate::vehicles) fn world_ent_tracked(&self) -> Vec<TrackedEntity> {
        let mut out = Vec::new();
        self.append_world_ent_tracked(&mut out);
        out
    }

    /// Append world entity tracked records directly into `out` without an intermediate `Vec`.
    pub(in crate::vehicles) fn append_world_ent_tracked(&self, out: &mut Vec<TrackedEntity>) {
        let cap = self.world_ents.speakers.len()
            + self.world_ents.hurts.len()
            + self.world_ents.doors.len()
            + self.world_ents.explosives.len()
            + self.world_ents.statics.len()
            + self.world_ents.models.len()
            + self.world_ents.markers.len()
            + 1;
        out.reserve(cap);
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
        // Publish the same live state used by hurt_touch, including for late joiners.
        for hurt in &self.world_ents.hurts {
            let Some(number) = hurt.fire_entity.filter(|_| hurt.active) else {
                continue;
            };
            let size = hurt.maxs - hurt.mins;
            let origin = hurt.mins + size * Vec3::new(0.5, 0.5, 0.0);
            if !size.is_finite() || !origin.is_finite() {
                continue;
            }
            let es = EntityState {
                number,
                e_type: ET_FIRE_COLUMN_SMOKE,
                effect1_time: NATIVE_FIRE_AREA,
                pos: stationary(origin),
                origin,
                origin2: size,
                ..Default::default()
            };
            out.push(
                TrackedEntity::new(
                    es,
                    EntityTeam::Neutral,
                    false,
                    hurt.mins - origin,
                    hurt.maxs - origin,
                )
                .with_broadcast(),
            );
        }
        for (idx, d) in self.world_ents.doors.iter().enumerate() {
            let es = d.to_entity_state();
            let mut tracked =
                TrackedEntity::new(es, EntityTeam::Neutral, false, d.mins, d.maxs).with_broadcast();
            tracked.full_rate = self
                .world_ents
                .scenario
                .as_ref()
                .is_some_and(|s| s.is_train(idx));
            out.push(tracked);
        }
        for e in &self.world_ents.explosives {
            if !e.is_solid_and_drawn() {
                continue;
            }
            let es = e.to_entity_state();
            out.push(
                TrackedEntity::new(es, EntityTeam::Neutral, false, e.mins, e.maxs).with_broadcast(),
            );
        }
        for model in &self.world_ents.models {
            if model
                .gate
                .as_ref()
                .is_none_or(|gate| gate.visible(&self.objectives))
            {
                // Keep objective parts (including fixed supports) in the same
                // interest set as their brush hulls, regardless of origin offsets.
                let mut part = TrackedEntity::new(
                    model.state,
                    EntityTeam::Neutral,
                    false,
                    Vec3::splat(-64.),
                    Vec3::splat(64.),
                )
                .with_broadcast();
                // Distant props normally enter snapshots on staggered ticks.
                // A flag and its support should become eligible together.
                part.full_rate = true;
                out.push(part);
            }
        }
        for sb in &self.world_ents.statics {
            if !sb.visible {
                continue;
            }
            let es = sb.to_entity_state();
            out.push(
                TrackedEntity::new(es, EntityTeam::Neutral, false, sb.mins, sb.maxs)
                    .with_broadcast(),
            );
        }
        for m in &self.world_ents.markers {
            if !m.active {
                continue;
            }
            let es = m.to_entity_state();
            out.push(
                TrackedEntity::new(es, m.def.team, false, Vec3::ZERO, Vec3::ZERO).with_broadcast(),
            );
        }
    }
}
