//! [`NativeVehicleGameHost`] glue for `.egw` map objectives and supply cabinets
//! ([`crate::objectives`]): collider linking, snapshot entities, engineer construction, explosive
//! destruction, announcements, cursor hints, cabinet regeneration, command-post spawn gates and
//! the `radar_intel` command-map contacts (sent in the `entnfo` of `host/team_feeds.rs`).

use std::collections::HashMap;

use etgold_net::EntityState;
use etgold_physics::bg_classes::{WP_DYNAMITE, WP_SATCHEL};
use etgold_physics::{
    CONTENTS_SOLID, CollisionWorld, ENTITYNUM_NONE, LinkedEntity, MASK_SOLID, PmFlags, PmoveConfig,
    STAND_MAXS, STAND_MINS, STAT_HEALTH, bg_add_predictable_event,
};
use glam::Vec3;

use super::combat::{DamageCause, GIB_HEALTH};
use super::host::xp_stats::{
    SK_BATTLE_SENSE, SK_EXPLOSIVES_AND_CONSTRUCTION, SK_MILITARY_INTELLIGENCE,
};
use super::objective_feedback::ObjectiveFeedbackState;
use super::ordnance::{
    EV_GENERAL_SOUND, EV_ITEM_PICKUP, ITEM_MAXS, ITEM_MINS, PackKind, temp_event_state,
};
use super::support::add_magic_ammo;
use super::{
    NativeVehicleGameHost, OrdnanceKind, PC_ENGINEER, PW_INVULNERABLE, WP_PLIERS,
    sync_pmove_weapon_state,
};
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::objectives::{
    BuildOutcome, CABINET_MAXS, CABINET_MINS, CarryableTouchResult, MapObjectives, ObjectiveEffect,
    ObjectiveEvent, PW_BLUEFLAG, PW_REDFLAG, team_label,
};

/// `HINT_DYNAMITE` (`hintType_t` = 41): dynamite target.
/// `GAMESOUND_WORLD_BUILD` ("sound/world/build.wav") for `EV_GENERAL_SOUND`.
const GAMESOUND_WORLD_BUILD: i32 = 11;
/// Length of the build sound: `constructSoundTime = level.time + 4000`.
const CONSTRUCT_SOUND_MS: i32 = 4_000;
const HINT_DYNAMITE: i32 = 41;
/// `HINT_CONSTRUCTIBLE` (`hintType_t` = 42): build a constructible objective (progress bar).
const HINT_CONSTRUCTIBLE: i32 = 42;

/// Cabinet tick period (`heal_touch` / `ammo_touch` give out `healrate` / `ammorate` once per
/// second: `self->timestamp = level.time + 1000`).
const CABINET_TICK_MS: i32 = 1_000;
/// `ITEM_HEALTH_CABINET` in `bg_itemlist`: the `EV_ITEM_PICKUP` parm of a cabinet heal.
const ITEM_HEALTH_CABINET: i32 = 4;
/// Command-post spawn gates are re-sent this often (the territory engine may be re-created).
const SPAWN_GATE_RESEND_MS: i32 = 5_000;
/// Territory ownership is re-read from the configstrings this often.
const REGION_REFRESH_MS: i32 = 200;
/// `CS_MODELS`.
const CS_MODELS: u16 = 64;
/// `MAX_MODELS`.
const MAX_MODELS: u16 = 256;
/// `MOD_CRUSH_CONSTRUCTION`: crushed by a construction finishing around you.
const MOD_CRUSH_CONSTRUCTION: i32 = 47;
/// `EV_BUILDDECAYED_SOUND`: a partial construction decayed.
const EV_BUILDDECAYED_SOUND: i32 = 120;
/// g_weapon.c `MIN_BLOCKINGWARNING_INTERVAL`: per-player rate of the "leave the construction
/// area" warning.
const MIN_BLOCKING_WARNING_INTERVAL_MS: i32 = 3_000;

/// Per-map host-side objective bookkeeping that is not part of the pure state machine.
#[derive(Debug, Clone, Default)]
pub(super) struct ObjectiveHostState {
    /// Collider entity numbers currently linked.
    linked: Vec<i32>,
    next_cabinet_ms: i32,
    next_gate_send_ms: i32,
    last_gates: Vec<(String, bool)>,
    next_region_ms: i32,
    /// `lastConstructibleBlockingWarnTime` per client.
    block_warned_ms: HashMap<i32, i32>,
    /// `client->constructSoundTime` per client: next time the build sound may play.
    construct_sound_ms: HashMap<i32, i32>,
    /// Popups, voice lines, `CS_OID_*`, command-post charge bonus and revive prints (#191).
    pub(in crate::vehicles) feedback: ObjectiveFeedbackState,
}

impl ObjectiveHostState {
    /// `pm` config for a player of `team`: `base` with the team's `level.*ChargeTime`
    /// (command-post bonus included).
    #[must_use]
    pub(in crate::vehicles) fn team_pm(&self, base: &PmoveConfig, team: EntityTeam) -> PmoveConfig {
        self.feedback.pmove_config_for(base, team)
    }
}

impl NativeVehicleGameHost {
    /// `GAME_INIT`: parse `egw_objective` / cabinets, publish model configstrings, link colliders.
    pub(super) fn objectives_init(
        &mut self,
        entity_string: &str,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        self.objectives_shutdown(engine);
        self.objectives = MapObjectives::from_entity_string(entity_string);
        self.objectives
            .resolve_dropoff_inline_bounds(|m| engine.collision_world().inline_model_bounds(m));
        self.objective_host = ObjectiveHostState {
            next_cabinet_ms: level_time,
            next_gate_send_ms: level_time,
            ..ObjectiveHostState::default()
        };
        self.objective_feedback_init(engine);
        if self.objectives.is_empty() {
            return;
        }
        let indices = self
            .objectives
            .model_paths()
            .iter()
            .map(|path| register_model(engine, path))
            .collect();
        self.objectives.set_model_cs_indices(indices);
        let _ = self
            .objectives
            .refresh_regions(|i| engine.get_configstring(i));
        self.sync_objective_colliders(engine);
        tracing::info!(
            objectives = self.objectives.objectives().len(),
            cabinets = self.objectives.cabinets().len(),
            carryables = self.objectives.carryables().len(),
            dropoff_zones = self.objectives.dropoff_zones().len(),
            "loaded map objectives"
        );
    }

    /// `GAME_SHUTDOWN`: unlink every objective collider.
    pub(super) fn objectives_shutdown(&mut self, engine: &mut dyn GameEngineBridge) {
        for num in self.objective_host.linked.drain(..) {
            engine.unlink_entity(num);
        }
    }

    /// Link the solid boxes of every objective's current state (built structure, unbuilt
    /// construction site or wreck; never the blueprint); unlink the others.
    fn sync_objective_colliders(&mut self, engine: &mut dyn GameEngineBridge) {
        for num in self.objective_host.linked.drain(..) {
            engine.unlink_entity(num);
        }
        for o in self.objectives.objectives() {
            for (&num, &(mins, maxs)) in o.collider_entities.iter().zip(o.active_boxes()) {
                let (abs_mins, abs_maxs) = o.def.box_world_aabb((mins, maxs));
                let mut linked = LinkedEntity {
                    entity_num: num,
                    origin: o.def.origin,
                    angles_deg: Vec3::new(0.0, o.def.yaw_deg, 0.0),
                    mins,
                    maxs,
                    abs_mins: abs_mins - Vec3::ONE,
                    abs_maxs: abs_maxs + Vec3::ONE,
                    contents: CONTENTS_SOLID,
                    inline_model: None,
                    owner_num: ENTITYNUM_NONE,
                    linked: true,
                };
                etgold_physics::mark_oriented_hull_entity(&mut linked);
                engine.link_entity(linked);
                self.objective_host.linked.push(num);
            }
        }
        // `SP_misc_cabinet_*`: a networked stand is a solid axial box (a stand baked into the
        // static world collides through the world instead).
        for c in self.objectives.cabinets() {
            let Some(num) = c.entity.filter(|_| !c.static_stand) else {
                continue;
            };
            engine.link_entity(LinkedEntity {
                entity_num: num,
                origin: c.origin,
                angles_deg: Vec3::ZERO,
                mins: CABINET_MINS,
                maxs: CABINET_MAXS,
                abs_mins: c.origin + CABINET_MINS - Vec3::ONE,
                abs_maxs: c.origin + CABINET_MAXS + Vec3::ONE,
                contents: CONTENTS_SOLID,
                inline_model: None,
                owner_num: ENTITYNUM_NONE,
                linked: true,
            });
            self.objective_host.linked.push(num);
        }
    }

    /// Networked objective render / collider entities `(state, mins, maxs)`.
    pub(super) fn objective_entities(&self) -> Vec<(EntityState, Vec3, Vec3)> {
        self.objectives.entity_states()
    }

    /// Per-frame upkeep: territory ownership, carryables, announcements, target hooks, colliders,
    /// cabinets, spawn gates and radar.
    pub(super) fn objectives_frame(&mut self, level_time: i32, engine: &mut dyn GameEngineBridge) {
        if self.objectives.is_empty() {
            self.objective_feedback_frame(engine);
            return;
        }
        if level_time >= self.objective_host.next_region_ms {
            self.objective_host.next_region_ms = level_time.saturating_add(REGION_REFRESH_MS);
            let _ = self
                .objectives
                .refresh_regions(|i| engine.get_configstring(i));
        }
        // `func_constructible_underconstructionthink`: idle partial builds decay with
        // `EV_BUILDDECAYED_SOUND` at the site.
        for index in self.objectives.decay_stale(level_time) {
            if let Some(origin) = self
                .objectives
                .objectives()
                .get(index)
                .map(|o| o.def.origin)
            {
                let es = temp_event_state(0, origin, EV_BUILDDECAYED_SOUND, 0);
                if self.ordnance.spawn_temp_event(es, level_time).is_none() {
                    tracing::debug!(index, "no free entity slot for a build-decayed event");
                }
            }
        }
        self.tick_carryables(level_time, engine.collision_world());
        for event in self.objectives.drain_events() {
            self.announce_objective_event(&event, engine);
            self.objective_event_feedback(&event, level_time, engine);
            self.fire_objective_event_targets(&event, level_time, engine);
        }
        if self.objectives.take_collision_dirty() {
            self.sync_objective_colliders(engine);
        }
        self.tick_cabinets(level_time);
        self.send_spawn_gates(level_time);
        self.objective_feedback_frame(engine);
    }

    /// Voluntarily drop any `egw_carryable` held by `client_num` (`dropobj` command).
    pub fn drop_carried_objective(
        &mut self,
        client_num: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        let Some((origin, team)) = self
            .players
            .get(&client_num)
            .filter(|p| !p.spectator && p.health > 0 && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO))
            .map(|p| (p.pm_ps.origin, p.team))
        else {
            return false;
        };
        if team == EntityTeam::Neutral {
            return false;
        }
        let drop_pos = ground_drop_origin(origin, world);
        if self
            .objectives
            .drop_carried_by(client_num, Some(drop_pos), level_time, true)
            .is_none()
        {
            return false;
        }
        if let Some(p) = self.players.get_mut(&client_num) {
            p.wire_ps.powerups[PW_REDFLAG] = 0;
            p.wire_ps.powerups[PW_BLUEFLAG] = 0;
        }
        true
    }

    /// Per-frame `egw_carryable` & `egw_dropoff_zone` upkeep: drop on carrier death / disconnect /
    /// team-switch, return timed-out items, handle pickup / defender-return / dropoff delivery,
    /// and keep `PW_REDFLAG` / `PW_BLUEFLAG` synced on player states.
    fn tick_carryables(&mut self, level_time: i32, world: &dyn CollisionWorld) {
        if !self.objectives.has_carryables() {
            return;
        }
        // 1. Auto-drop if the carrier died, disconnected, switched teams, or entered limbo/spec.
        let carriers: Vec<(usize, i32, EntityTeam, Vec3)> = self
            .objectives
            .carryables()
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                c.carrier()
                    .map(|(cid, team)| (i, cid, team, c.last_carrier_pos))
            })
            .collect();
        for (c_idx, cid, carried_team, fallback_pos) in carriers {
            let valid = self.players.get(&cid).filter(|p| {
                !p.spectator
                    && p.health > 0
                    && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                    && p.team == carried_team
            });
            if let Some(p) = valid {
                self.objectives.update_carrier_position(cid, p.pm_ps.origin);
            } else {
                let raw_pos = self
                    .players
                    .get(&cid)
                    .map_or(fallback_pos, |p| p.pm_ps.origin);
                let drop_pos = ground_drop_origin(raw_pos, world);
                self.objectives
                    .drop_carryable(c_idx, drop_pos, level_time, None);
                if let Some(p) = self.players.get_mut(&cid) {
                    p.wire_ps.powerups[PW_REDFLAG] = 0;
                    p.wire_ps.powerups[PW_BLUEFLAG] = 0;
                }
            }
        }

        // 2. Auto-return dropped carryables past `return_time_ms`.
        let _ = self.objectives.tick_carryable_timeouts(level_time);

        // 3. Evaluate living players for dropoff deliveries and pickup / defender return touches.
        let mut cids: Vec<i32> = self.players.keys().copied().collect();
        cids.sort_unstable();
        for cid in cids {
            let Some((origin, team, on_foot)) = self
                .players
                .get(&cid)
                .filter(|p| {
                    !p.spectator && p.health > 0 && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO)
                })
                .map(|p| (p.pm_ps.origin, p.team, p.seat.is_none()))
            else {
                continue;
            };
            if self.objectives.carried_by(cid).is_some() {
                if self
                    .objectives
                    .try_deliver_carryable(cid, team, origin)
                    .is_some()
                {
                    if let Some(p) = self.players.get_mut(&cid) {
                        p.wire_ps.powerups[PW_REDFLAG] = 0;
                        p.wire_ps.powerups[PW_BLUEFLAG] = 0;
                    }
                    self.add_skill_points(cid, SK_BATTLE_SENSE, 7.5, "securing an objective");
                }
            } else if on_foot
                && let Some(CarryableTouchResult::PickedUp {
                    powerup_slot,
                    item_index,
                    ..
                }) = self
                    .objectives
                    .try_touch_carryable(cid, team, origin, level_time)
                && let Some(p) = self.players.get_mut(&cid)
            {
                p.wire_ps.powerups[PW_REDFLAG] = 0;
                p.wire_ps.powerups[PW_BLUEFLAG] = 0;
                p.wire_ps.powerups[powerup_slot] = i32::MAX;
                bg_add_predictable_event(&mut p.pm_ps, EV_ITEM_PICKUP, item_index);
                p.push_entity_event(EV_ITEM_PICKUP, item_index);
            }
        }

        // 4. Keep `PW_REDFLAG` / `PW_BLUEFLAG` powerups synchronized across all connected players.
        let carried_slots: HashMap<i32, usize> = self
            .objectives
            .carryables()
            .iter()
            .filter_map(|c| c.carrier().map(|(cid, _)| (cid, c.def.wire_powerup_slot())))
            .collect();
        for (&cid, p) in &mut self.players {
            match carried_slots.get(&cid).copied() {
                Some(slot) => {
                    p.wire_ps.powerups[PW_REDFLAG] = if slot == PW_REDFLAG { i32::MAX } else { 0 };
                    p.wire_ps.powerups[PW_BLUEFLAG] =
                        if slot == PW_BLUEFLAG { i32::MAX } else { 0 };
                }
                None => {
                    p.wire_ps.powerups[PW_REDFLAG] = 0;
                    p.wire_ps.powerups[PW_BLUEFLAG] = 0;
                }
            }
        }
    }

    /// Fire named world-entity targets (`on_built_target`, `on_destroyed_target`, carryable and
    /// dropoff targets) through `world_ents` (#200, #201).
    fn fire_objective_event_targets(
        &mut self,
        event: &ObjectiveEvent,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        let (targets, activator) = match *event {
            ObjectiveEvent::Built { index, .. } => {
                let t = self
                    .objectives
                    .objectives()
                    .get(index)
                    .map(|o| o.def.on_built_target.clone())
                    .unwrap_or_default();
                (t, None)
            }
            ObjectiveEvent::Destroyed { index, .. } => {
                let t = self
                    .objectives
                    .objectives()
                    .get(index)
                    .map(|o| o.def.on_destroyed_target.clone())
                    .unwrap_or_default();
                (t, None)
            }
            ObjectiveEvent::CarryablePickedUp {
                index, client_num, ..
            } => {
                let t = self
                    .objectives
                    .carryables()
                    .get(index)
                    .map(|c| c.def.on_pickup_target.clone())
                    .unwrap_or_default();
                (t, Some(client_num))
            }
            ObjectiveEvent::CarryableDropped {
                index, client_num, ..
            } => {
                let t = self
                    .objectives
                    .carryables()
                    .get(index)
                    .map(|c| c.def.on_drop_target.clone())
                    .unwrap_or_default();
                (t, Some(client_num))
            }
            ObjectiveEvent::CarryableReturned { index, .. } => {
                let t = self
                    .objectives
                    .carryables()
                    .get(index)
                    .map(|c| c.def.on_return_target.clone())
                    .unwrap_or_default();
                (t, None)
            }
            ObjectiveEvent::CarryableCaptured {
                carryable_index,
                zone_index,
                client_num,
                ..
            } => {
                let mut t = self
                    .objectives
                    .carryables()
                    .get(carryable_index)
                    .map(|c| c.def.on_capture_target.clone())
                    .unwrap_or_default();
                if let Some(z) = self.objectives.dropoff_zones().get(zone_index) {
                    t.extend(z.def.on_deliver_target.iter().cloned());
                }
                (t, Some(client_num))
            }
            ObjectiveEvent::DropoffCompleted { zone_index, .. } => {
                let t = self
                    .objectives
                    .dropoff_zones()
                    .get(zone_index)
                    .map(|z| z.def.on_complete_target.clone())
                    .unwrap_or_default();
                (t, None)
            }
            ObjectiveEvent::Abandoned { .. }
            | ObjectiveEvent::ConstructionStarted { .. }
            | ObjectiveEvent::Decayed { .. } => return,
        };
        if !targets.is_empty() {
            self.fire_objective_targets(&targets, activator, level_time, engine);
        }
    }

    fn announce_objective_event(&self, event: &ObjectiveEvent, engine: &mut dyn GameEngineBridge) {
        let objectives = self.objectives.objectives();
        let carryables = self.objectives.carryables();
        let dropoffs = self.objectives.dropoff_zones();
        let name_of = |i: usize| {
            objectives
                .get(i)
                .map_or("objective", |o| o.def.name.as_str())
        };
        let carry_name_of = |i: usize| {
            carryables
                .get(i)
                .map_or("objective", |c| c.def.name.as_str())
        };
        let effect_of = |i: usize| objectives.get(i).map(|o| o.def.effect);
        let (text, team_only, cpm_all, loud, color) = match *event {
            ObjectiveEvent::Built {
                index,
                team,
                rebuilt,
            } => {
                let msg = objectives
                    .get(index)
                    .and_then(|o| o.def.announce_built.clone())
                    .unwrap_or_else(|| {
                        let verb = if rebuilt { "repaired" } else { "built" };
                        format!(
                            "The {} have {verb} the {}!",
                            team_label(team),
                            name_of(index)
                        )
                    });
                (
                    msg,
                    None,
                    false,
                    effect_of(index) == Some(ObjectiveEffect::Bridge),
                    "^2",
                )
            }
            ObjectiveEvent::Destroyed { index, by } => {
                let msg = objectives
                    .get(index)
                    .and_then(|o| o.def.announce_destroyed.clone())
                    .unwrap_or_else(|| {
                        format!(
                            "The {} has been destroyed by the {}!",
                            name_of(index),
                            team_label(by)
                        )
                    });
                (
                    msg,
                    None,
                    false,
                    effect_of(index) == Some(ObjectiveEffect::Bridge),
                    "^1",
                )
            }
            ObjectiveEvent::Abandoned { index, team } => (
                format!(
                    "The {} {} has been abandoned!",
                    team_label(team),
                    name_of(index)
                ),
                None,
                false,
                effect_of(index) == Some(ObjectiveEffect::Bridge),
                "^1",
            ),
            ObjectiveEvent::ConstructionStarted { index, team } => {
                let msg = objectives
                    .get(index)
                    .and_then(|o| o.def.announce_construction_started.clone())
                    .unwrap_or_else(|| {
                        format!("Engineers are constructing the {}!", name_of(index))
                    });
                (msg, Some(team), false, false, "^2")
            }
            ObjectiveEvent::Decayed { index, team } => (
                format!("The {} construction has decayed!", name_of(index)),
                Some(team),
                false,
                false,
                "^2",
            ),
            ObjectiveEvent::CarryablePickedUp {
                index,
                team,
                from_home,
                ..
            } => {
                let msg = if from_home {
                    carryables
                        .get(index)
                        .and_then(|c| c.def.announce_stolen.clone())
                        .unwrap_or_else(|| {
                            format!(
                                "The {} have stolen the {}!",
                                team_label(team),
                                carry_name_of(index)
                            )
                        })
                } else {
                    format!(
                        "The {} have picked up the {}!",
                        team_label(team),
                        carry_name_of(index)
                    )
                };
                (msg, None, true, false, "^3")
            }
            ObjectiveEvent::CarryableDropped { index, .. } => {
                let msg = carryables
                    .get(index)
                    .and_then(|c| c.def.announce_dropped.clone())
                    .unwrap_or_else(|| format!("The {} has been dropped!", carry_name_of(index)));
                (msg, None, true, false, "^3")
            }
            ObjectiveEvent::CarryableReturned { index, .. } => {
                let msg = carryables
                    .get(index)
                    .and_then(|c| c.def.announce_returned.clone())
                    .unwrap_or_else(|| format!("The {} has been returned!", carry_name_of(index)));
                (msg, None, true, false, "^2")
            }
            ObjectiveEvent::CarryableCaptured {
                carryable_index,
                team,
                delivered,
                required,
                ..
            } => {
                let msg = carryables
                    .get(carryable_index)
                    .and_then(|c| c.def.announce_secured.clone())
                    .unwrap_or_else(|| {
                        if required > 1 {
                            format!(
                                "The {} have secured the {}! ({delivered}/{required})",
                                team_label(team),
                                carry_name_of(carryable_index)
                            )
                        } else {
                            format!(
                                "The {} have secured the {}!",
                                team_label(team),
                                carry_name_of(carryable_index)
                            )
                        }
                    });
                (msg, None, true, false, "^2")
            }
            ObjectiveEvent::DropoffCompleted { zone_index, .. } => {
                let Some(custom) = dropoffs
                    .get(zone_index)
                    .and_then(|z| z.def.announce_complete.clone())
                else {
                    return;
                };
                (custom, None, true, true, "^2")
            }
        };
        tracing::info!(%text, "objective event");
        if let Some(team) = team_only {
            for (&cid, p) in &self.players {
                if !p.spectator && p.team == team {
                    engine.send_server_command(cid, &format!("cpm \"{text}\""));
                }
            }
            return;
        }
        if !matches!(*event, ObjectiveEvent::CarryableDropped { .. }) {
            engine.send_server_command(-1, &format!("cp \"{color}{text}\""));
        }
        if cpm_all {
            engine.send_server_command(-1, &format!("cpm \"{color}{text}\""));
        }
        engine.send_server_command(-1, &format!("print \"{text}\\n\""));
        if loud {
            // Bridges and completed dropoffs change the map: also a banner print for everybody.
            engine.send_server_command(-1, &format!("bp \"{color}{text}\""));
        }
    }

    /// Clients inside objective `index`'s built footprint (`HandleEntsThatBlockConstructible`):
    /// living players, plus wounded bodies when `include_wounded` (ET treats those as corpses).
    fn construction_blockers(&self, index: usize, include_wounded: bool) -> Vec<i32> {
        let Some(o) = self.objectives.objectives().get(index) else {
            return Vec::new();
        };
        if o.def.solid_boxes.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<i32> = self
            .players
            .iter()
            .filter(|(_, p)| {
                let present = p.health > 0
                    || (include_wounded
                        && p.health > GIB_HEALTH
                        && !p.pm_ps.pm_flags.contains(PmFlags::LIMBO));
                if p.spectator || p.seat.is_some() || !present {
                    return false;
                }
                let (mins, maxs) = if p.pm_ps.maxs.z > p.pm_ps.mins.z {
                    (p.pm_ps.mins, p.pm_ps.maxs)
                } else {
                    (STAND_MINS, STAND_MAXS)
                };
                o.def
                    .overlaps_aabb(p.pm_ps.origin + mins, p.pm_ps.origin + maxs)
            })
            .map(|(&cid, _)| cid)
            .collect();
        out.sort_unstable();
        out
    }

    /// `ReadyToConstruct` (g_active.c): pay `cost_ms` of `client_num`'s engineer charge bar
    /// (`classWeaponTime`, first clamped to at most one full bar). When the bar cannot pay
    /// (`classWeaponTime` would pass `now_ms`) nothing is charged and `false` is returned.
    pub(super) fn ready_to_construct(
        &mut self,
        client_num: i32,
        cost_ms: f32,
        now_ms: i32,
    ) -> bool {
        let Some(team) = self.players.get(&client_num).map(|p| p.team) else {
            return false;
        };
        // `level.engineerChargeTime[team]` (command-post bonus included).
        let charge = self.team_charge_times(team).engineer;
        let Some(p) = self.players.get_mut(&client_num) else {
            return false;
        };
        let mut weapon_time = p.pm_ps.class_weapon_time;
        if weapon_time.saturating_add(charge) < now_ms {
            weapon_time = now_ms.saturating_sub(charge);
        }
        let cost = if cost_ms.is_finite() {
            f64::from(cost_ms.max(0.0))
        } else {
            0.0
        };
        // `int += float`: the sum is truncated back to whole milliseconds.
        let next = (f64::from(weapon_time) + cost).min(f64::from(i32::MAX)) as i32;
        if next > now_ms {
            return false;
        }
        p.pm_ps.class_weapon_time = next;
        p.wire_ps.class_weapon_time = next;
        true
    }

    /// Engineer pliers held for `dt_ms` on the nearest buildable objective (`TryConstructing`):
    /// each tick is paid from the charge bar, players in the footprint are warned while it goes
    /// up and crushed when it completes.
    pub(super) fn objectives_pliers(
        &mut self,
        client_num: i32,
        dt_ms: i32,
        now_ms: i32,
        world: &dyn CollisionWorld,
    ) {
        let Some((origin, team)) = self
            .players
            .get(&client_num)
            .filter(|p| {
                !p.spectator && p.health > 0 && p.seat.is_none() && p.player_class == PC_ENGINEER
            })
            .map(|p| (p.pm_ps.origin, p.team))
        else {
            return;
        };
        let objectives = &self.objectives;
        let Some(index) = objectives.nearest_in_reach(origin, |i| objectives.can_build(i, team))
        else {
            return;
        };
        let cost_ms = self.objectives.build_charge_cost_ms(
            index,
            self.team_charge_times(team).engineer,
            dt_ms,
        );
        if !self.ready_to_construct(client_num, cost_ms, now_ms) {
            return;
        }
        match self.objectives.contribute_build(index, team, dt_ms, now_ms) {
            Some(BuildOutcome::Completed) => {
                self.crush_construction_blockers(index, client_num, now_ms, world);
                self.add_skill_points(
                    client_num,
                    SK_EXPLOSIVES_AND_CONSTRUCTION,
                    7.5,
                    "constructing an objective",
                );
            }
            Some(BuildOutcome::Progress(_)) => self.warn_construction_blockers(index, now_ms),
            None => return,
        }
        // `Weapon_Engineer`: the build sound plays as a player event at most every 4 s (its length).
        let next = self
            .objective_host
            .construct_sound_ms
            .entry(client_num)
            .or_insert(0);
        if *next == 0 || now_ms > *next {
            *next = now_ms.saturating_add(CONSTRUCT_SOUND_MS);
            if let Some(p) = self.players.get_mut(&client_num) {
                p.add_client_event(EV_GENERAL_SOUND, GAMESOUND_WORLD_BUILD);
            }
        }
    }

    /// `HandleEntsThatBlockConstructible` while building: players standing in the footprint
    /// get a centre-print warning, at most every `MIN_BLOCKINGWARNING_INTERVAL` each.
    fn warn_construction_blockers(&mut self, index: usize, now_ms: i32) {
        for cid in self.construction_blockers(index, false) {
            let last = self
                .objective_host
                .block_warned_ms
                .get(&cid)
                .copied()
                .unwrap_or(i32::MIN / 2);
            if now_ms.saturating_sub(last) < MIN_BLOCKING_WARNING_INTERVAL_MS {
                continue;
            }
            self.objective_host.block_warned_ms.insert(cid, now_ms);
            self.ordnance.notify(
                cid,
                "cp \"Warning, leave the construction area...\" 1".to_owned(),
            );
        }
    }

    /// `HandleEntsThatBlockConstructible` on completion: players and wounded bodies in the
    /// footprint take `GIB_DAMAGE(health)` of `MOD_CRUSH_CONSTRUCTION` from the builder with
    /// `DAMAGE_NO_PROTECTION` (spawn shield and team ignored), and the charges, grenades and
    /// packs lying there are removed.
    fn crush_construction_blockers(
        &mut self,
        index: usize,
        builder: i32,
        now_ms: i32,
        world: &dyn CollisionWorld,
    ) {
        for cid in self.construction_blockers(index, true) {
            let Some(health) = self.players.get_mut(&cid).map(|p| {
                p.wire_ps.powerups[PW_INVULNERABLE] = 0;
                p.health
            }) else {
                continue;
            };
            let damage = health.saturating_sub(GIB_HEALTH).saturating_add(1);
            self.damage_player(
                cid,
                builder,
                damage,
                DamageCause::new(MOD_CRUSH_CONSTRUCTION, WP_PLIERS),
                None,
                now_ms,
                world,
            );
        }
        let Some(def) = self.objectives.objectives().get(index).map(|o| &o.def) else {
            return;
        };
        if def.solid_boxes.is_empty() {
            return;
        }
        let mut lost_satchels = Vec::new();
        let ordnance = &mut self.ordnance;
        let pool = &mut ordnance.pool;
        ordnance.live.retain(|o| {
            let (mins, maxs) = o.spec.kind.bounds();
            let inside = def.overlaps_aabb(o.origin + mins, o.origin + maxs);
            if inside {
                pool.free(o.entity_num, now_ms);
                if o.spec.kind == OrdnanceKind::Satchel {
                    lost_satchels.push(o.owner);
                }
            }
            !inside
        });
        ordnance.packs.retain(|pack| {
            let inside = def.overlaps_aabb(pack.origin + ITEM_MINS, pack.origin + ITEM_MAXS);
            if inside {
                pool.free(pack.entity_num, now_ms);
            }
            !inside
        });
        for owner in lost_satchels {
            self.reset_satchel_detonator(owner);
        }
    }

    /// Objective cursor hint for `client_num` (`HINT_CONSTRUCTIBLE` with build progress, or
    /// `HINT_DYNAMITE` near an enemy objective while holding explosives).
    pub(super) fn objective_cursor_hint(&self, client_num: i32) -> Option<(i32, i32)> {
        if self.objectives.objectives().is_empty() {
            return None;
        }
        let p = self.players.get(&client_num)?;
        if p.spectator || p.health <= 0 || p.seat.is_some() {
            return None;
        }
        let origin = p.pm_ps.origin;
        let weapon = p.wire_ps.weapon;
        let objectives = &self.objectives;
        if p.player_class == PC_ENGINEER
            && weapon == WP_PLIERS
            && let Some(i) =
                objectives.nearest_in_reach(origin, |i| objectives.can_build(i, p.team))
        {
            let progress = objectives.objectives()[i].progress;
            let val = (progress * 255.0).round().clamp(1.0, 255.0) as i32;
            return Some((HINT_CONSTRUCTIBLE, val));
        }
        let satchel = weapon == WP_SATCHEL;
        if (weapon == WP_DYNAMITE || satchel)
            && objectives
                .nearest_in_reach(origin, |i| objectives.can_destroy(i, p.team, satchel))
                .is_some()
        {
            return Some((HINT_DYNAMITE, 255));
        }
        None
    }

    /// Explosion of `kind` by `attacker` (`team`) at `pos`: dynamite (and satchels where allowed)
    /// destroy enemy objectives in reach and award construction/covert XP.
    pub(super) fn objectives_blast(
        &mut self,
        attacker: i32,
        kind: OrdnanceKind,
        team: EntityTeam,
        pos: Vec3,
    ) {
        let satchel = match kind {
            OrdnanceKind::Dynamite => false,
            OrdnanceKind::Satchel => true,
            _ => return,
        };
        let destroyed = self.objectives.apply_blast(pos, team, satchel);
        if !destroyed.is_empty() {
            let skill = if satchel {
                SK_MILITARY_INTELLIGENCE
            } else {
                SK_EXPLOSIVES_AND_CONSTRUCTION
            };
            self.add_skill_points(
                attacker,
                skill,
                7.5 * destroyed.len() as f32,
                "destroying an objective",
            );
        }
    }

    /// Dynamite being armed by `team` at `pos`: `Err(message)` near a friendly objective, else
    /// the name of the enemy objective it threatens (if any).
    pub(super) fn objectives_arm_check(
        &self,
        team: EntityTeam,
        pos: Vec3,
    ) -> Result<Option<String>, String> {
        let objectives = &self.objectives;
        if objectives
            .nearest_in_reach(pos, |i| {
                objectives.objectives()[i].is_built() && objectives.builder_team(i) == team
            })
            .is_some()
        {
            return Err("cp \"You cannot arm dynamite near a friendly objective!\"".to_owned());
        }
        Ok(objectives
            .nearest_in_reach(pos, |i| objectives.can_destroy(i, team, false))
            .map(|i| objectives.objectives()[i].def.name.clone()))
    }

    /// Name of a standing objective within reach of `pos` (dynamite defused there).
    pub(super) fn objective_name_near(&self, pos: Vec3) -> Option<String> {
        let objectives = &self.objectives;
        objectives
            .nearest_in_reach(pos, |i| objectives.objectives()[i].is_built())
            .map(|i| objectives.objectives()[i].def.name.clone())
    }

    /// Health / ammo cabinets (`heal_touch` / `ammo_touch`, once per second): every living,
    /// on-foot player in range of a stocked cabinet (not in a cut-off territory region) gets up to
    /// `healrate` health (capped at max health) and `ammorate` magic-ammo clips, drawn from the
    /// cabinet's pool, with the stock `EV_ITEM_PICKUP` sound. Matches stock W:ET where any living
    /// player touching a stocked stand can draw from it (including neutral/contested sectors).
    /// Finite pools regenerate (`trigger_*_think`).
    fn tick_cabinets(&mut self, level_time: i32) {
        if self.objectives.cabinets().is_empty() {
            return;
        }
        self.objectives.regen_cabinets(level_time);
        if level_time < self.objective_host.next_cabinet_ms {
            return;
        }
        self.objective_host.next_cabinet_ms = level_time.saturating_add(CABINET_TICK_MS);
        let cabinets: Vec<(bool, Vec3, f32, bool, i32)> = self
            .objectives
            .cabinets()
            .iter()
            .map(|c| {
                let cut_off = self.objectives.cabinet_cut_off(c);
                (c.health, c.origin, c.radius, cut_off, c.rate)
            })
            .collect();
        let mut cids: Vec<i32> = self.players.keys().copied().collect();
        cids.sort_unstable();
        for cid in cids {
            let Some(origin) = self
                .players
                .get(&cid)
                .filter(|p| !p.spectator && p.health > 0 && p.seat.is_none())
                .map(|p| p.pm_ps.origin)
            else {
                continue;
            };
            // First cabinet of the kind in range that can still give (`touchClients`): any health
            // left, or a full `ammorate` of ammo (`ammo_touch` gives only whole `ammorate`s).
            let objectives = &self.objectives;
            let pick = |health: bool| {
                cabinets
                    .iter()
                    .enumerate()
                    .find(|&(i, &(h, at, r, cut_off, rate))| {
                        h == health
                            && !cut_off
                            && rate > 0
                            && at.distance_squared(origin) <= r * r
                            && objectives.cabinets()[i].available() >= if h { 1 } else { rate }
                    })
                    .map(|(i, c)| (i, c.4))
            };
            let (heal_cab, ammo_cab) = (pick(true), pick(false));
            let Some(p) = self.players.get_mut(&cid) else {
                continue;
            };
            let mut changed = false;
            if let Some((index, rate)) = heal_cab
                && p.health < p.max_health
            {
                let heal = self
                    .objectives
                    .draw_cabinet(index, (p.max_health - p.health).min(rate));
                if heal > 0 {
                    p.health = (p.health + heal).min(p.max_health);
                    p.pm_ps.stats[STAT_HEALTH] = p.health;
                    bg_add_predictable_event(&mut p.pm_ps, EV_ITEM_PICKUP, ITEM_HEALTH_CABINET);
                    p.push_entity_event(EV_ITEM_PICKUP, ITEM_HEALTH_CABINET);
                    changed = true;
                }
            }
            // `ammo_touch`: `AddMagicAmmo(ent, ammorate)`, charged to the pool if anything was
            // added.
            if let Some((index, rate)) = ammo_cab {
                let mut added = false;
                for _ in 0..rate {
                    added |= add_magic_ammo(&mut p.pm_ps, p.team, p.player_class);
                }
                if added {
                    self.objectives.draw_cabinet(index, rate);
                    let parm = PackKind::Ammo.item_index();
                    bg_add_predictable_event(&mut p.pm_ps, EV_ITEM_PICKUP, parm);
                    p.push_entity_event(EV_ITEM_PICKUP, parm);
                    changed = true;
                }
            }
            if changed {
                sync_pmove_weapon_state(&p.pm_ps, &mut p.wire_ps, p.health);
            }
        }
    }

    /// Queue `spawn_gate:<region>:<0|1>` territory events for `command_post` regions.
    fn send_spawn_gates(&mut self, level_time: i32) {
        // No territory engine to gate (it would queue the events forever).
        if self.objectives.regions().is_empty() {
            return;
        }
        let dirty = self.objectives.take_effects_dirty();
        let gates = if dirty || level_time >= self.objective_host.next_gate_send_ms {
            self.objectives.command_post_gates()
        } else {
            return;
        };
        let resend = level_time >= self.objective_host.next_gate_send_ms;
        if !resend && gates == self.objective_host.last_gates {
            return;
        }
        for (region, open) in &gates {
            self.pending_territory_events
                .push(format!("spawn_gate:{region}:{}", u8::from(*open)));
        }
        self.objective_host.last_gates = gates;
        self.objective_host.next_gate_send_ms = level_time.saturating_add(SPAWN_GATE_RESEND_MS);
    }
}

/// Drop a carryable onto the floor below `origin` (`MASK_SOLID`), keeping `origin` if already
/// inside solid or over a void.
fn ground_drop_origin(origin: Vec3, world: &dyn CollisionWorld) -> Vec3 {
    if !origin.is_finite() {
        return Vec3::ZERO;
    }
    let end = origin - Vec3::new(0.0, 0.0, 128.0);
    let tr = world.box_trace(
        origin,
        end,
        Vec3::new(-16.0, -16.0, 0.0),
        Vec3::new(16.0, 16.0, 32.0),
        ENTITYNUM_NONE,
        MASK_SOLID,
    );
    if !tr.start_solid && !tr.all_solid && tr.fraction < 1.0 && tr.end_pos.is_finite() {
        tr.end_pos
    } else {
        origin
    }
}

/// `G_ModelIndex`: the `CS_MODELS` slot holding `path`, registering it in the first free slot.
fn register_model(engine: &mut dyn GameEngineBridge, path: &str) -> i32 {
    for i in 1..MAX_MODELS {
        let cs = engine.get_configstring(CS_MODELS + i);
        let cs = cs.trim();
        if cs.is_empty() {
            engine.set_configstring(CS_MODELS + i, path);
            return i32::from(i);
        }
        if cs.eq_ignore_ascii_case(path) {
            return i32::from(i);
        }
    }
    tracing::warn!(path, "CS_MODELS full; objective model not registered");
    0
}

impl NativeVehicleGameHost {
    /// Overlay the objective cursor hint when nothing else claimed the crosshair.
    pub(super) fn apply_objective_cursor_hint(&mut self, client_num: i32) {
        let Some((hint, val)) = self.objective_cursor_hint(client_num) else {
            return;
        };
        if let Some(p) = self.players.get_mut(&client_num)
            && p.wire_ps.server_cursor_hint == 0
        {
            p.wire_ps.server_cursor_hint = hint;
            p.wire_ps.server_cursor_hint_val = val;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use etgold_bsp::{
        EGW_FORMAT_VERSION, EgwBrushPlane, EgwCollisionBrush, EgwInlineModel, EgwManifest,
        EgwSunLight,
    };
    use etgold_net::{PlayerState, UserCmd};
    use etgold_physics::egw_collision::EgwCollisionWorld;
    use etgold_physics::{PmovePlayerState, TraceResult};

    use super::*;
    use crate::game_abi::GameHost;
    use crate::objectives::{CarryableState, ET_ITEM, ITEM_RED_FLAG};
    use crate::vehicles::player::NativePlayer;

    struct HookTestBridge {
        world: EgwCollisionWorld,
        configstrings: HashMap<u16, String>,
        commands: Vec<(i32, String)>,
    }

    impl HookTestBridge {
        fn new(world: EgwCollisionWorld) -> Self {
            Self {
                world,
                configstrings: HashMap::new(),
                commands: Vec::new(),
            }
        }
    }

    impl GameEngineBridge for HookTestBridge {
        fn print(&mut self, _text: &str) {}
        fn error(&mut self, _text: &str) {}
        fn milliseconds(&self) -> i32 {
            0
        }
        fn cvar_set(&mut self, _name: &str, _value: &str) {}
        fn cvar_integer(&self, _name: &str) -> i32 {
            0
        }
        fn cvar_string(&self, _name: &str) -> String {
            String::new()
        }
        fn argc(&self) -> usize {
            0
        }
        fn argv(&self, _index: usize) -> String {
            String::new()
        }
        fn send_console_command(&mut self, _exec_when: i32, _text: &str) {}
        fn drop_client(&mut self, _client_num: i32, _reason: &str) {}
        fn send_server_command(&mut self, client_num: i32, text: &str) {
            self.commands.push((client_num, text.to_owned()));
        }
        fn set_configstring(&mut self, index: u16, value: &str) {
            self.configstrings.insert(index, value.to_owned());
        }
        fn get_configstring(&self, index: u16) -> String {
            self.configstrings.get(&index).cloned().unwrap_or_default()
        }
        fn get_userinfo(&self, _client_num: i32) -> String {
            String::new()
        }
        fn set_userinfo(&mut self, _client_num: i32, _value: &str) {}
        fn get_serverinfo(&self) -> String {
            String::new()
        }
        fn trace(
            &self,
            start: Vec3,
            end: Vec3,
            mins: Vec3,
            maxs: Vec3,
            pass_entity_num: i32,
            content_mask: u32,
            capsule: bool,
        ) -> TraceResult {
            self.world.trace_world_and_entities(
                start,
                end,
                mins,
                maxs,
                pass_entity_num,
                content_mask,
                capsule,
            )
        }
        fn point_contents(&self, point: Vec3, pass_entity_num: i32) -> u32 {
            self.world
                .point_contents_world_and_entities(point, pass_entity_num)
        }
        fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
            self.world.in_pvs(p1, p2)
        }
        fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
            self.world.in_pvs_ignore_portals(p1, p2)
        }
        fn adjust_area_portal_state(&mut self, _area1: i32, _area2: i32, _open: bool) {}
        fn areas_connected(&self, area1: i32, area2: i32) -> bool {
            self.world.areas_connected(area1, area2)
        }
        fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
            self.world.entities_in_box(mins, maxs, max_count)
        }
        fn get_usercmd(&self, _client_num: i32) -> UserCmd {
            UserCmd::default()
        }
        fn next_entity_token(&mut self) -> Option<String> {
            None
        }
        fn fs_get_file_list(&self, _dir: &str, _ext: &str) -> Vec<String> {
            Vec::new()
        }
        fn fs_open_read(&mut self, _path: &str) -> Option<(i32, i32)> {
            None
        }
        fn fs_read(&mut self, _handle: i32, _len: usize) -> Vec<u8> {
            Vec::new()
        }
        fn fs_close(&mut self, _handle: i32) {}
        fn link_entity(&mut self, entity: LinkedEntity) {
            self.world.link_entity(entity);
        }
        fn unlink_entity(&mut self, entity_num: i32) {
            self.world.unlink_entity(entity_num);
        }
        fn collision_world(&self) -> &dyn CollisionWorld {
            &self.world
        }
        fn fatal_error(&self) -> Option<&str> {
            None
        }
    }

    fn box_brush(mins: [f32; 3], maxs: [f32; 3]) -> EgwCollisionBrush {
        EgwCollisionBrush {
            mins,
            maxs,
            contents: CONTENTS_SOLID,
            planes: vec![
                EgwBrushPlane {
                    normal: [1.0, 0.0, 0.0],
                    dist: maxs[0],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [-1.0, 0.0, 0.0],
                    dist: -mins[0],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 1.0, 0.0],
                    dist: maxs[1],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, -1.0, 0.0],
                    dist: -mins[1],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 0.0, 1.0],
                    dist: maxs[2],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 0.0, -1.0],
                    dist: -mins[2],
                    surface_flags: 0,
                },
            ],
        }
    }

    fn inline_box_model(mins: [f32; 3], maxs: [f32; 3]) -> EgwInlineModel {
        EgwInlineModel {
            mins,
            maxs,
            brushes: vec![box_brush(mins, maxs)],
        }
    }

    fn world_with_inline(
        entity_string: &str,
        inline_models: Vec<EgwInlineModel>,
    ) -> EgwCollisionWorld {
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "objective_hooks_test".to_owned(),
            world_mins: [-2048.0; 3],
            world_maxs: [2048.0; 3],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: entity_string.to_owned(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: vec![box_brush([-2048.0, -2048.0, -64.0], [2048.0, 2048.0, 0.0])],
            inline_models,
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };
        EgwCollisionWorld::from_manifest(&manifest, Vec::new())
    }

    fn spawn_player(host: &mut NativeVehicleGameHost, cid: i32, team: EntityTeam, origin: Vec3) {
        let pm_ps = PmovePlayerState {
            origin,
            ..Default::default()
        };
        let wire_ps = PlayerState {
            client_num: cid,
            origin,
            team_num: i32::from(team.wire_id()),
            ..Default::default()
        };
        let mut p = NativePlayer::new(pm_ps, wire_ps, team, 1_000, Vec3::ZERO);
        p.health = 100;
        p.spectator = false;
        host.players.insert(cid, p);
    }

    #[test]
    fn objective_on_built_and_on_destroyed_fire_world_ent_doors_and_relays() {
        let ents = r#"
{ "classname" "worldspawn" }
{ "classname" "egw_objective" "objective_id" "gate" "objective_name" "Main Gate"
  "origin" "0 0 24" "kind" "destructible" "team" "axis" "rebuildable" "0"
  "on_destroyed_target" "gate_relay"
  "announce_destroyed" "Custom breach announcement!" }
{ "classname" "egw_objective" "objective_id" "bridge" "objective_name" "Bridge"
  "origin" "400 0 24" "kind" "constructible" "team" "allies" "build_time_ms" "1000"
  "requires_objectives" "gate"
  "on_built_target" "bridge_wall" }
{ "classname" "target_relay" "targetname" "gate_relay" "target" "vault_door" }
{ "classname" "func_door" "targetname" "vault_door" "model" "*1"
  "angle" "0" "speed" "200" "locked" "1" }
{ "classname" "func_static" "targetname" "bridge_wall" "model" "*2" "spawnflags" "1" }
"#;
        let inline = vec![
            inline_box_model([100.0, -32.0, 0.0], [164.0, 32.0, 96.0]),
            inline_box_model([300.0, -32.0, 0.0], [364.0, 32.0, 96.0]),
        ];
        let mut bridge = HookTestBridge::new(world_with_inline(ents, inline));
        let mut host = NativeVehicleGameHost::new();
        host.init(1_000, 1, false, &mut bridge).expect("host init");

        // Initially: locked door sits closed at origin 0, START_INVIS func_static is hidden.
        let door_before = host
            .world_ent_states()
            .into_iter()
            .find(|e| e.modelindex == 1)
            .expect("door state");
        assert_eq!(door_before.pos.tr_base, Vec3::ZERO);
        assert!(
            !host.world_ent_states().iter().any(|e| e.modelindex == 2),
            "START_INVIS func_static starts hidden"
        );

        // Blow gate -> on_destroyed_target fires gate_relay -> vault_door starts opening!
        assert!(host.objectives.destroy(0, EntityTeam::Allies));
        host.run_frame(1_100, &mut bridge).expect("frame 1");
        assert!(
            bridge
                .commands
                .iter()
                .any(|(_, cmd)| cmd.contains("Custom breach announcement!")),
            "custom announce_destroyed must be broadcast"
        );
        // Step another frame so the door advances along its linear move trajectory.
        host.run_frame(1_200, &mut bridge).expect("frame 2");
        let door_after = host
            .world_ent_states()
            .into_iter()
            .find(|e| e.modelindex == 1)
            .expect("door state");
        assert!(
            door_after.origin.x > 0.0 || door_after.pos.tr_delta.x > 0.0,
            "locked door should open when targeted via on_destroyed_target -> target_relay"
        );

        // Build bridge -> on_built_target toggles START_INVIS func_static visible & solid.
        assert_eq!(
            host.objectives
                .contribute_build(1, EntityTeam::Allies, 1_000, 1_250),
            Some(BuildOutcome::Completed)
        );
        host.run_frame(1_300, &mut bridge).expect("frame 3");
        assert!(
            host.world_ent_states().iter().any(|e| e.modelindex == 2),
            "on_built_target must reveal START_INVIS func_static"
        );
    }

    #[test]
    fn carryable_host_flow_pickup_death_drop_return_and_dropoff_targets() {
        let ents = r#"
{ "classname" "worldspawn" }
{ "classname" "egw_carryable" "objective_id" "gold" "objective_name" "Gold Crate"
  "team" "allies" "origin" "100 0 24" "radius" "48" "return_secs" "15"
  "respawn_on_capture" "1"
  "on_pickup_target" "pickup_marker"
  "on_return_target" "return_marker"
  "on_capture_target" "capture_marker" }
{ "classname" "egw_dropoff_zone" "objective_id" "truck" "objective_name" "Truck"
  "carryable_id" "gold" "team" "allies" "count_target" "2"
  "origin" "600 0 24" "radius" "96"
  "on_complete_target" "finish_wall"
  "announce_complete" "All gold crates loaded!" }
{ "classname" "func_static" "targetname" "pickup_marker" "model" "*1" "spawnflags" "1" }
{ "classname" "func_static" "targetname" "return_marker" "model" "*2" "spawnflags" "1" }
{ "classname" "func_static" "targetname" "capture_marker" "model" "*3" "spawnflags" "1" }
{ "classname" "func_static" "targetname" "finish_wall" "model" "*4" "spawnflags" "1" }
"#;
        let inline = (0..4)
            .map(|i| {
                inline_box_model(
                    [900.0 + i as f32 * 80.0, -16.0, 0.0],
                    [932.0 + i as f32 * 80.0, 16.0, 64.0],
                )
            })
            .collect();
        let mut bridge = HookTestBridge::new(world_with_inline(ents, inline));
        let mut host = NativeVehicleGameHost::new();
        host.init(1_000, 1, false, &mut bridge).expect("host init");

        // Carryable starts visible as ET_ITEM at home.
        assert!(
            host.objective_entities()
                .iter()
                .any(|(es, ..)| es.e_type == ET_ITEM && es.modelindex == ITEM_RED_FLAG)
        );

        // Allies player 0 touches carryable -> picks it up, gets PW_REDFLAG, fires pickup_marker.
        spawn_player(
            &mut host,
            0,
            EntityTeam::Allies,
            Vec3::new(100.0, 0.0, 24.0),
        );
        spawn_player(&mut host, 1, EntityTeam::Axis, Vec3::new(300.0, 0.0, 24.0));
        host.run_frame(1_100, &mut bridge).expect("pickup frame");
        assert_eq!(host.players[&0].wire_ps.powerups[PW_REDFLAG], i32::MAX);
        assert!(host.world_ent_states().iter().any(|e| e.modelindex == 1));
        assert!(
            !host
                .objective_entities()
                .iter()
                .any(|(es, ..)| es.e_type == ET_ITEM)
        );

        // Carrier moves to x=300 and dies -> auto-drops on next frame, clears PW_REDFLAG.
        host.players.get_mut(&0).expect("p0").pm_ps.origin = Vec3::new(300.0, 0.0, 24.0);
        host.players.get_mut(&0).expect("p0").health = 0;
        host.run_frame(1_200, &mut bridge).expect("drop frame");
        assert_eq!(host.players[&0].wire_ps.powerups[PW_REDFLAG], 0);
        // Axis player 1 standing at x=300 immediately returns it on the same tick!
        assert_eq!(
            host.objectives.carryables()[0].state,
            CarryableState::AtHome
        );
        assert!(host.world_ent_states().iter().any(|e| e.modelindex == 2));

        // Revive Allies player 0 and complete 2 deliveries to finish dropoff zone.
        host.players.get_mut(&1).expect("p1").pm_ps.origin = Vec3::new(-500.0, 0.0, 24.0);
        for delivery in 0..2 {
            let t = 2_000 + delivery * 200;
            let p0 = host.players.get_mut(&0).expect("p0");
            p0.health = 100;
            p0.pm_ps.origin = Vec3::new(100.0, 0.0, 24.0);
            host.run_frame(t, &mut bridge).expect("pickup");
            assert_eq!(host.players[&0].wire_ps.powerups[PW_REDFLAG], i32::MAX);

            host.players.get_mut(&0).expect("p0").pm_ps.origin = Vec3::new(600.0, 0.0, 24.0);
            host.run_frame(t + 50, &mut bridge).expect("deliver");
            assert_eq!(host.players[&0].wire_ps.powerups[PW_REDFLAG], 0);
        }

        assert!(host.objectives.is_objective_complete("truck"));
        assert!(host.world_ent_states().iter().any(|e| e.modelindex == 4));
        assert!(
            bridge
                .commands
                .iter()
                .any(|(_, cmd)| cmd.contains("All gold crates loaded!"))
        );
    }
}
