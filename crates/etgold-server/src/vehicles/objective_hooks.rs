//! [`NativeVehicleGameHost`] glue for `.egw` map objectives and supply cabinets
//! ([`crate::objectives`]): collider linking, snapshot entities, engineer construction, explosive
//! destruction, announcements, cursor hints, cabinet regeneration, command-post spawn gates and
//! the `radar_intel` command-map feed.

use etgold_net::EntityState;
use etgold_physics::bg_classes::{WP_DYNAMITE, WP_SATCHEL};
use etgold_physics::{
    CONTENTS_SOLID, ENTITYNUM_NONE, LinkedEntity, STAND_MAXS, STAND_MINS, STAT_HEALTH,
};
use glam::Vec3;

use super::support::add_magic_ammo;
use super::{
    NativeVehicleGameHost, OrdnanceKind, PC_ENGINEER, WP_PLIERS, clamp_i16, sync_pmove_weapon_state,
};
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::objectives::{BuildOutcome, MapObjectives, ObjectiveEffect, ObjectiveEvent, team_label};

/// `HINT_DYNAMITE` (`hintType_t` = 41): dynamite target.
const HINT_DYNAMITE: i32 = 41;
/// `HINT_CONSTRUCTIBLE` (`hintType_t` = 42): build a constructible objective (progress bar).
const HINT_CONSTRUCTIBLE: i32 = 42;

/// Cabinet tick period.
const CABINET_TICK_MS: i32 = 1_000;
/// Health a health cabinet restores per tick (g_trigger.c:SP_trigger_heal `healrate` default
/// 20 per second, capped at `STAT_MAX_HEALTH` in `heal_touch`).
const CABINET_HEALTH_PER_TICK: i32 = 20;
/// Ammo cabinets hand out one `BG_AddMagicAmmo` every this many ticks (g_trigger.c:
/// SP_trigger_ammo `ammorate` default 1 clip per second in `ammo_touch`).
const CABINET_AMMO_EVERY_TICKS: u32 = 1;
/// Command-post spawn gates are re-sent this often (the territory engine may be re-created).
const SPAWN_GATE_RESEND_MS: i32 = 5_000;
/// `radar_intel` command-map refresh period.
const RADAR_UPDATE_MS: i32 = 2_000;
/// Territory ownership is re-read from the configstrings this often.
const REGION_REFRESH_MS: i32 = 200;
/// `CS_MODELS`.
const CS_MODELS: u16 = 64;
/// `MAX_MODELS`.
const MAX_MODELS: u16 = 256;
/// `map_entity_type::NATIVE_RADAR_CONTACT`: an enemy player revealed by `radar_intel`.
const ME_RADAR_CONTACT: i32 = 64;
/// Keep an `entnfo` below `MAX_STRING_CHARS`.
const MAX_ENTNFO_CHARS: usize = 960;

/// Per-map host-side objective bookkeeping that is not part of the pure state machine.
#[derive(Debug, Clone, Default)]
pub(super) struct ObjectiveHostState {
    /// Collider entity numbers currently linked.
    linked: Vec<i32>,
    next_cabinet_ms: i32,
    cabinet_ticks: u32,
    next_gate_send_ms: i32,
    last_gates: Vec<(String, bool)>,
    next_radar_ms: i32,
    next_region_ms: i32,
    /// `[Axis, Allies]`: an `entnfo` with radar contacts was sent last time.
    radar_was_active: [bool; 2],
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
        self.objective_host = ObjectiveHostState {
            next_cabinet_ms: level_time,
            next_gate_send_ms: level_time,
            next_radar_ms: level_time,
            ..ObjectiveHostState::default()
        };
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
    }

    /// Networked objective render / collider entities `(state, mins, maxs)`.
    pub(super) fn objective_entities(&self) -> Vec<(EntityState, Vec3, Vec3)> {
        self.objectives.entity_states()
    }

    /// Per-frame upkeep: territory ownership, announcements, colliders, cabinets, spawn gates and
    /// radar.
    pub(super) fn objectives_frame(&mut self, level_time: i32, engine: &mut dyn GameEngineBridge) {
        if self.objectives.is_empty() {
            return;
        }
        if level_time >= self.objective_host.next_region_ms {
            self.objective_host.next_region_ms = level_time.saturating_add(REGION_REFRESH_MS);
            let _ = self
                .objectives
                .refresh_regions(|i| engine.get_configstring(i));
        }
        for event in self.objectives.drain_events() {
            self.announce_objective_event(&event, engine);
        }
        if self.objectives.take_collision_dirty() {
            self.sync_objective_colliders(engine);
        }
        self.tick_cabinets(level_time);
        self.send_spawn_gates(level_time);
        self.send_radar_contacts(level_time, engine);
    }

    fn announce_objective_event(&self, event: &ObjectiveEvent, engine: &mut dyn GameEngineBridge) {
        let objectives = self.objectives.objectives();
        let name_of = |i: usize| {
            objectives
                .get(i)
                .map_or("objective", |o| o.def.name.as_str())
        };
        let effect_of = |i: usize| objectives.get(i).map(|o| o.def.effect);
        let (text, team_only) = match *event {
            ObjectiveEvent::Built {
                index,
                team,
                rebuilt,
            } => {
                let verb = if rebuilt { "repaired" } else { "built" };
                (
                    format!(
                        "The {} have {verb} the {}!",
                        team_label(team),
                        name_of(index)
                    ),
                    None,
                )
            }
            ObjectiveEvent::Destroyed { index, by } => (
                format!(
                    "The {} has been destroyed by the {}!",
                    name_of(index),
                    team_label(by)
                ),
                None,
            ),
            ObjectiveEvent::Abandoned { index, team } => (
                format!(
                    "The {} {} has been abandoned!",
                    team_label(team),
                    name_of(index)
                ),
                None,
            ),
            ObjectiveEvent::ConstructionStarted { index, team } => (
                format!("Engineers are constructing the {}!", name_of(index)),
                Some(team),
            ),
        };
        tracing::info!(%text, "objective event");
        let index = match *event {
            ObjectiveEvent::Built { index, .. }
            | ObjectiveEvent::Destroyed { index, .. }
            | ObjectiveEvent::Abandoned { index, .. }
            | ObjectiveEvent::ConstructionStarted { index, .. } => index,
        };
        if let Some(team) = team_only {
            for (&cid, p) in &self.players {
                if !p.spectator && p.team == team {
                    engine.send_server_command(cid, &format!("cpm \"{text}\""));
                }
            }
            return;
        }
        let loud = effect_of(index) == Some(ObjectiveEffect::Bridge);
        let color = match *event {
            ObjectiveEvent::Destroyed { .. } | ObjectiveEvent::Abandoned { .. } => "^1",
            _ => "^2",
        };
        engine.send_server_command(-1, &format!("cp \"{color}{text}\""));
        engine.send_server_command(-1, &format!("print \"{text}\\n\""));
        if loud {
            // Bridges change the map: also a banner print for everybody.
            engine.send_server_command(-1, &format!("bp \"{color}{text}\""));
        }
    }

    /// `true` when a living player stands inside objective `index`'s solid boxes.
    fn objective_occupied(&self, index: usize) -> bool {
        let Some(o) = self.objectives.objectives().get(index) else {
            return false;
        };
        if o.def.solid_boxes.is_empty() {
            return false;
        }
        self.players.values().any(|p| {
            !p.spectator
                && p.health > 0
                && o.def
                    .overlaps_aabb(p.pm_ps.origin + STAND_MINS, p.pm_ps.origin + STAND_MAXS)
        })
    }

    /// Engineer pliers held for `dt_ms` on the nearest buildable objective.
    pub(super) fn objectives_pliers(&mut self, client_num: i32, dt_ms: i32, now_ms: i32) {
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
        let blocked = self.objective_occupied(index);
        if let Some(BuildOutcome::Blocked) = self
            .objectives
            .contribute_build(index, team, dt_ms, now_ms, blocked)
            && self.objectives.note_blocked(index, now_ms)
        {
            let name = &self.objectives.objectives()[index].def.name;
            let text = format!("cp \"Clear the {name} to finish construction!\"");
            self.ordnance.notify(client_num, text);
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

    /// Explosion of `kind` by `team` at `pos`: dynamite (and satchels where allowed) destroy
    /// enemy objectives in reach.
    pub(super) fn objectives_blast(&mut self, kind: OrdnanceKind, team: EntityTeam, pos: Vec3) {
        let satchel = match kind {
            OrdnanceKind::Dynamite => false,
            OrdnanceKind::Satchel => true,
            _ => return,
        };
        let _ = self.objectives.apply_blast(pos, team, satchel);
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

    /// Health / ammo cabinet regeneration.
    fn tick_cabinets(&mut self, level_time: i32) {
        if self.objectives.cabinets().is_empty() || level_time < self.objective_host.next_cabinet_ms
        {
            return;
        }
        self.objective_host.next_cabinet_ms = level_time.saturating_add(CABINET_TICK_MS);
        self.objective_host.cabinet_ticks = self.objective_host.cabinet_ticks.wrapping_add(1);
        let ammo_tick = self
            .objective_host
            .cabinet_ticks
            .is_multiple_of(CABINET_AMMO_EVERY_TICKS);
        let cabinets: Vec<(bool, Vec3, f32, Option<EntityTeam>)> = self
            .objectives
            .cabinets()
            .iter()
            .map(|c| {
                let team = c
                    .team
                    .map(|rule| self.objectives.resolve_team(rule, c.region_id.as_deref()));
                (c.health, c.origin, c.radius, team)
            })
            .collect();
        let cids: Vec<i32> = self.players.keys().copied().collect();
        for cid in cids {
            if !self.client_supplied(cid) {
                continue;
            }
            let Some(p) = self.players.get_mut(&cid) else {
                continue;
            };
            if p.spectator || p.health <= 0 || p.seat.is_some() {
                continue;
            }
            let origin = p.pm_ps.origin;
            let allowed = |team: Option<EntityTeam>| team.is_none_or(|t| t == p.team);
            let near = |health: bool| {
                cabinets.iter().any(|&(h, at, r, team)| {
                    h == health && allowed(team) && at.distance_squared(origin) <= r * r
                })
            };
            let (heal, ammo) = (near(true), ammo_tick && near(false));
            let mut changed = false;
            if heal && p.health < p.max_health {
                p.health = (p.health + CABINET_HEALTH_PER_TICK).min(p.max_health);
                p.pm_ps.stats[STAT_HEALTH] = p.health;
                p.wire_ps.stats[STAT_HEALTH] = clamp_i16(p.health);
                changed = true;
            }
            if ammo && add_magic_ammo(&mut p.pm_ps, p.team, p.player_class) {
                changed = true;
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

    /// `radar_intel`: send each team with an operational radar an `entnfo` listing the enemy
    /// players inside regions adjacent to its own (ET's command-map entity feed). A team whose
    /// radar goes down gets one empty `entnfo` to clear the contacts.
    fn send_radar_contacts(&mut self, level_time: i32, engine: &mut dyn GameEngineBridge) {
        if level_time < self.objective_host.next_radar_ms {
            return;
        }
        self.objective_host.next_radar_ms = level_time.saturating_add(RADAR_UPDATE_MS);
        if !self
            .objectives
            .objectives()
            .iter()
            .any(|o| o.def.effect == ObjectiveEffect::RadarIntel)
        {
            return;
        }
        for (slot, team) in [(0usize, EntityTeam::Axis), (1usize, EntityTeam::Allies)] {
            let regions = self.objectives.radar_regions(team);
            let active = !regions.is_empty();
            if !active && !self.objective_host.radar_was_active[slot] {
                continue;
            }
            self.objective_host.radar_was_active[slot] = active;
            // Enemy entries go in the enemy team's block (`entnfo <axis> <allies> ...`).
            let mut body = String::new();
            let mut count = 0usize;
            if active {
                let view = self.objectives.regions();
                for (&cid, p) in &self.players {
                    if p.spectator || p.health <= 0 || !p.team.is_enemy_of(team) {
                        continue;
                    }
                    let pos = p.pm_ps.origin;
                    if !view.region_at(pos).is_some_and(|r| regions.contains(&r)) {
                        continue;
                    }
                    let entry = format!(
                        " {ME_RADAR_CONTACT} {} {} {} {cid}",
                        (pos.x / 128.0) as i32,
                        (pos.y / 128.0) as i32,
                        p.pm_ps.view_angles.y.round() as i32,
                    );
                    if body.len() + entry.len() > MAX_ENTNFO_CHARS {
                        break;
                    }
                    body.push_str(&entry);
                    count += 1;
                }
            }
            let cmd = if team == EntityTeam::Allies {
                format!("entnfo {count} 0{body}")
            } else {
                format!("entnfo 0 {count}{body}")
            };
            for (&cid, p) in &self.players {
                if !p.spectator && p.team == team {
                    engine.send_server_command(cid, &cmd);
                }
            }
        }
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
