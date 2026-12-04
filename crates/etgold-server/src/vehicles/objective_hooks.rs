//! [`NativeVehicleGameHost`] glue for `.egw` map objectives and supply cabinets
//! ([`crate::objectives`]): collider linking, snapshot entities, engineer construction, explosive
//! destruction, announcements, cursor hints, cabinet regeneration, command-post spawn gates and
//! the `radar_intel` command-map contacts (sent in the `entnfo` of `host/team_feeds.rs`).

use std::collections::HashMap;

use etgold_net::EntityState;
use etgold_physics::bg_classes::{WP_DYNAMITE, WP_SATCHEL};
use etgold_physics::{
    CONTENTS_SOLID, CollisionWorld, ENTITYNUM_NONE, LinkedEntity, PmFlags, PmoveConfig, STAND_MAXS,
    STAND_MINS, STAT_HEALTH, bg_add_predictable_event,
};
use glam::Vec3;

use super::combat::{DamageCause, GIB_HEALTH};
use super::host::xp_stats::{SK_EXPLOSIVES_AND_CONSTRUCTION, SK_MILITARY_INTELLIGENCE};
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
    BuildOutcome, CABINET_MAXS, CABINET_MINS, MapObjectives, ObjectiveEffect, ObjectiveEvent,
    team_label,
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

    /// Per-frame upkeep: territory ownership, announcements, colliders, cabinets, spawn gates and
    /// radar.
    pub(super) fn objectives_frame(&mut self, level_time: i32, engine: &mut dyn GameEngineBridge) {
        self.objective_feedback_frame(engine);
        if self.objectives.is_empty() {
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
        for event in self.objectives.drain_events() {
            self.announce_objective_event(&event, engine);
            self.objective_event_feedback(&event, level_time, engine);
        }
        if self.objectives.take_collision_dirty() {
            self.sync_objective_colliders(engine);
        }
        self.tick_cabinets(level_time);
        self.send_spawn_gates(level_time);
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
            ObjectiveEvent::Decayed { index, team } => (
                format!("The {} construction has decayed!", name_of(index)),
                Some(team),
            ),
        };
        tracing::info!(%text, "objective event");
        let index = match *event {
            ObjectiveEvent::Built { index, .. }
            | ObjectiveEvent::Destroyed { index, .. }
            | ObjectiveEvent::Abandoned { index, .. }
            | ObjectiveEvent::ConstructionStarted { index, .. }
            | ObjectiveEvent::Decayed { index, .. } => index,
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
    /// on-foot player in range of an allowed cabinet with stock left gets up to `healrate` health
    /// (capped at max health) and `ammorate` magic-ammo clips, drawn from the cabinet's pool, with
    /// the stock `EV_ITEM_PICKUP` sound. Finite pools regenerate (`trigger_*_think`).
    fn tick_cabinets(&mut self, level_time: i32) {
        if self.objectives.cabinets().is_empty() {
            return;
        }
        self.objectives.regen_cabinets(level_time);
        if level_time < self.objective_host.next_cabinet_ms {
            return;
        }
        self.objective_host.next_cabinet_ms = level_time.saturating_add(CABINET_TICK_MS);
        let cabinets: Vec<(bool, Vec3, f32, Option<EntityTeam>, i32)> = self
            .objectives
            .cabinets()
            .iter()
            .map(|c| {
                let team = c
                    .team
                    .map(|rule| self.objectives.resolve_team(rule, c.region_id.as_deref()));
                (c.health, c.origin, c.radius, team, c.rate)
            })
            .collect();
        let mut cids: Vec<i32> = self.players.keys().copied().collect();
        cids.sort_unstable();
        for cid in cids {
            if !self.client_supplied(cid) {
                continue;
            }
            let Some((origin, team)) = self
                .players
                .get(&cid)
                .filter(|p| !p.spectator && p.health > 0 && p.seat.is_none())
                .map(|p| (p.pm_ps.origin, p.team))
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
                    .find(|&(i, &(h, at, r, cab_team, rate))| {
                        h == health
                            && rate > 0
                            && cab_team.is_none_or(|t| t == team)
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

    /// `radar_intel`: the enemy players `team` sees through an operational radar (those inside
    /// regions adjacent to its own), by client number. `host/team_feeds.rs` lists them in the
    /// team's `entnfo` next to its players and mines, so the command map keeps one entity list.
    pub(super) fn radar_contact_clients(&self, team: EntityTeam) -> Vec<i32> {
        if !self
            .objectives
            .objectives()
            .iter()
            .any(|o| o.def.effect == ObjectiveEffect::RadarIntel)
        {
            return Vec::new();
        }
        let regions = self.objectives.radar_regions(team);
        if regions.is_empty() {
            return Vec::new();
        }
        let view = self.objectives.regions();
        let mut out: Vec<i32> = self
            .players
            .iter()
            .filter(|(_, p)| {
                !p.spectator
                    && p.health > 0
                    && p.team.is_enemy_of(team)
                    && view
                        .region_at(p.pm_ps.origin)
                        .is_some_and(|r| regions.contains(&r))
            })
            .map(|(&cid, _)| cid)
            .collect();
        out.sort_unstable();
        out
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
