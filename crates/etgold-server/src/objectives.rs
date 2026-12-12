//! Native-mode map objectives (`egw_objective`) and supply cabinets
//! (`misc_cabinet_health` / `misc_cabinet_supply`).
//!
//! Pure, Bevy-free state machine shared by [`crate::vehicles::NativeVehicleGameHost`]:
//!
//! - **`egw_objective`**: a generic constructible / destructible map objective. Engineers of the
//!   building team construct or rebuild it with pliers (`build_time_ms` for one engineer, more
//!   engineers are faster); the other team destroys it with dynamite (or satchels when
//!   `satchel "1"`). Each state draws its own model (`model_built` / `model_unbuilt` /
//!   `model_destroyed`, `.glb` or `.md3`). `solid_boxes` collide while it stands; the optional
//!   `solid_boxes_unbuilt` / `solid_boxes_destroyed` give the unbuilt construction site (marker
//!   crates, sandbags, plank stacks: solid in stock ET) and the wreck their own collision. The
//!   under-construction blueprint stays non-solid, as in `CG_Constructible` / `G_Constructible`.
//!   Effects: `radar_intel`, `command_post`, `vehicle_depot` and `bridge`.
//! - **`misc_cabinet_health` / `misc_cabinet_supply`**: health / ammo supply stands
//!   (`SP_misc_cabinet_*` + `trigger_heal` / `trigger_ammo`). Each is networked as an
//!   `ET_CABINET_H` / `ET_CABINET_A` entity whose `onFireStart` / `onFireEnd` carry the remaining
//!   / full pool, so clients draw the stock stand with as many packs as the charge allows
//!   (`CG_Cabinet`). `healrate` / `ammorate` (default 20 HP / 1 clip per second) and the optional
//!   `healtotal` / `ammototal` pool (unlimited by default, regenerating one point every 10 s /
//!   60 s) follow stock. `static_stand "1"` means the stand model is baked into the static world
//!   (with its own collision): only the packs are networked and the cabinet is not solid.
//!
//! Region ownership comes from the territory configstrings (`CS_TERRITORY_REGIONS_BASE..`,
//! `CS_TERRITORY_LINKS_BASE..`), so the host needs no extra channel to the territory engine.
//!
//! Everything is parsed from untrusted map data: bad values fall back to defaults with a warning,
//! and counts / sizes are capped.

mod bsp;
pub(crate) use bsp::{BspBindings, locate_trigger};
pub(crate) use parse::sanitize_model_path;
mod capture_flags;
mod carryable_ops;
mod carryables;
mod parse;
#[cfg(test)]
mod tests;
mod types;

use std::collections::HashMap;

use etgold_net::EntityState;
use glam::Vec3;

use capture_flags::parse_capture_flag;
pub use capture_flags::{
    CaptureFlag, CaptureFlagDef, DEFAULT_CAPTURE_FLAG_RADIUS, MAX_CAPTURE_FLAGS,
};
pub use carryables::{
    Carryable, CarryableDef, CarryableState, CarryableTouchResult, DEFAULT_CARRYABLE_RADIUS,
    DEFAULT_CARRYABLE_RETURN_MS, DEFAULT_DROPOFF_RADIUS, DROP_REPICKUP_COOLDOWN_MS, DeliveryResult,
    DropoffZone, DropoffZoneDef, ET_ITEM, ITEM_BLUE_FLAG, ITEM_RED_FLAG, MAX_CARRYABLES,
    MAX_DROPOFF_ZONES, MAX_EVENT_TARGETS, MAX_REQUIREMENTS, PW_BLUEFLAG, PW_REDFLAG,
    parse_objective_id_list,
};
use carryables::{parse_carryable, parse_dropoff_zone};
use parse::{parse_cabinet, parse_entity_blocks, parse_objective};
pub use types::*;
use types::{EF_FAKEBMODEL, ET_CABINET_A, ET_CABINET_H, ET_GENERAL, STATE_UNDERCONSTRUCTION};

use crate::interest::EntityTeam;

/// Runtime state of every `egw_objective`, cabinet, `egw_carryable`, and `egw_dropoff_zone` on
/// the current map.
#[derive(Debug, Clone, Default)]
pub struct MapObjectives {
    pub(crate) bsp: bsp::BspBindings,
    objectives: Vec<Objective>,
    by_id: HashMap<String, usize>,
    cabinets: Vec<Cabinet>,
    carryables: Vec<Carryable>,
    carryable_by_id: HashMap<String, usize>,
    dropoff_zones: Vec<DropoffZone>,
    dropoff_by_id: HashMap<String, usize>,
    capture_flags: Vec<CaptureFlag>,
    capture_flag_by_id: HashMap<String, usize>,
    regions: RegionView,
    /// Distinct model paths.
    models: Vec<String>,
    /// `CS_MODELS` index of each entry of `models` (`0` = not registered).
    model_cs: Vec<i32>,
    /// Solid colliders changed since the last [`Self::take_collision_dirty`].
    collision_dirty: bool,
    /// Effect gates changed since the last [`Self::take_effects_dirty`].
    effects_dirty: bool,
    events: Vec<ObjectiveEvent>,
}

impl MapObjectives {
    /// Parse every `egw_objective` and cabinet in `entity_string`.
    #[must_use]
    pub fn from_entity_string(entity_string: &str) -> Self {
        Self::from_blocks(parse_entity_blocks(entity_string))
    }

    fn from_blocks(blocks: Vec<HashMap<String, String>>) -> Self {
        let mut out = Self::default();
        for ent in blocks {
            let Some(classname) = ent.get("classname").map(|s| s.trim()) else {
                continue;
            };
            if classname.eq_ignore_ascii_case("egw_objective") {
                if out.objectives.len() >= MAX_OBJECTIVES {
                    tracing::warn!("too many egw_objective entities; extra ones ignored");
                    continue;
                }
                let Some(def) = parse_objective(&ent) else {
                    continue;
                };
                if out.by_id.contains_key(&def.id) {
                    tracing::warn!(objective = %def.id, "duplicate objective_id; skipped");
                    continue;
                }
                let (state, built_for) = match def.kind {
                    ObjectiveKind::Destructible => (ObjectiveState::Built, EntityTeam::Neutral),
                    ObjectiveKind::Constructible
                        if parse::parse_bool(
                            ent.get("start_built"),
                            false,
                            "start_built",
                            &def.id,
                        ) =>
                    {
                        (
                            ObjectiveState::Built,
                            out.resolve_team(def.team, def.region_id.as_deref()),
                        )
                    }
                    ObjectiveKind::Constructible => (ObjectiveState::Unbuilt, EntityTeam::Neutral),
                };
                out.by_id.insert(def.id.clone(), out.objectives.len());
                out.objectives.push(Objective {
                    def,
                    state,
                    progress: 0.0,
                    built_for,
                    base_entity: None,
                    built_entity: None,
                    collider_entities: Vec::new(),
                    model_indices: [0; 3],
                    last_work_ms: i32::MIN / 2,
                    last_build_notice_ms: i32::MIN / 2,
                });
            } else if classname.eq_ignore_ascii_case("misc_cabinet_health")
                || classname.eq_ignore_ascii_case("misc_cabinet_supply")
            {
                if out.cabinets.len() >= MAX_CABINETS {
                    tracing::warn!("too many cabinets; extra ones ignored");
                    continue;
                }
                let health = classname.eq_ignore_ascii_case("misc_cabinet_health");
                if let Some(cab) = parse_cabinet(&ent, health) {
                    out.cabinets.push(cab);
                }
            } else if classname.eq_ignore_ascii_case("egw_carryable") {
                if out.carryables.len() >= MAX_CARRYABLES {
                    tracing::warn!("too many egw_carryable entities; extra ones ignored");
                    continue;
                }
                let Some(def) = parse_carryable(&ent) else {
                    continue;
                };
                if out.carryable_by_id.contains_key(&def.id) {
                    tracing::warn!(objective = %def.id, "duplicate egw_carryable id; skipped");
                    continue;
                }
                let origin = def.origin;
                out.carryable_by_id
                    .insert(def.id.clone(), out.carryables.len());
                out.carryables.push(Carryable {
                    def,
                    state: CarryableState::AtHome,
                    last_carrier_pos: origin,
                    captured_by: None,
                    entity: None,
                    model_slot: 0,
                });
            } else if classname.eq_ignore_ascii_case("egw_dropoff_zone") {
                if out.dropoff_zones.len() >= MAX_DROPOFF_ZONES {
                    tracing::warn!("too many egw_dropoff_zone entities; extra ones ignored");
                    continue;
                }
                let Some(def) = parse_dropoff_zone(&ent) else {
                    continue;
                };
                if out.dropoff_by_id.contains_key(&def.id) {
                    tracing::warn!(objective = %def.id, "duplicate egw_dropoff_zone id; skipped");
                    continue;
                }
                out.dropoff_by_id
                    .insert(def.id.clone(), out.dropoff_zones.len());
                out.dropoff_zones.push(DropoffZone {
                    def,
                    delivered: 0,
                    completed_by: None,
                });
            } else if classname.eq_ignore_ascii_case("egw_capture_flag")
                || classname.eq_ignore_ascii_case("team_WOLF_checkpoint")
            {
                if out.capture_flags.len() >= MAX_CAPTURE_FLAGS {
                    tracing::warn!("too many capture flags; extra ones ignored");
                    continue;
                }
                let Some(def) = parse_capture_flag(&ent) else {
                    continue;
                };
                if out.capture_flag_by_id.contains_key(&def.id) {
                    tracing::warn!(flag = %def.id, "duplicate capture flag id; skipped");
                    continue;
                }
                let owner = def.initial_team;
                out.capture_flag_by_id
                    .insert(def.id.clone(), out.capture_flags.len());
                out.capture_flags.push(CaptureFlag {
                    def,
                    owner,
                    locked: false,
                    entity: None,
                    model_indices: [0; 3],
                });
            }
        }
        out.assign_slots();
        out.collision_dirty = true;
        out.effects_dirty = true;
        out
    }

    /// Allocate entity numbers and `CS_MODELS` indices.
    fn assign_slots(&mut self) {
        let mut next_ent = OBJECTIVE_ENTITY_BASE;
        let mut models: Vec<String> = Vec::new();
        let model_index = |path: &str, models: &mut Vec<String>| -> i32 {
            if path.is_empty() {
                return 0;
            }
            if let Some(i) = models.iter().position(|m| m.eq_ignore_ascii_case(path)) {
                return i as i32 + 1;
            }
            models.push(path.to_owned());
            models.len() as i32
        };
        for o in &mut self.objectives {
            let colliders = [
                ObjectiveState::Built,
                ObjectiveState::Unbuilt,
                ObjectiveState::Destroyed,
            ]
            .map(|s| o.def.boxes_for(s).len())
            .into_iter()
            .max()
            .unwrap_or(0) as i32;
            let needed = 2 + colliders;
            if next_ent + needed > OBJECTIVE_ENTITY_END {
                tracing::warn!(
                    objective = %o.def.id,
                    "out of objective entity slots; objective is logic-only"
                );
                continue;
            }
            o.base_entity = Some(next_ent);
            o.built_entity = Some(next_ent + 1);
            o.collider_entities = (0..colliders).map(|i| next_ent + 2 + i).collect();
            next_ent += needed;
            o.model_indices = [
                model_index(&o.def.model_built, &mut models),
                model_index(&o.def.model_unbuilt, &mut models),
                model_index(&o.def.model_destroyed, &mut models),
            ];
        }
        for c in &mut self.cabinets {
            if next_ent >= OBJECTIVE_ENTITY_END {
                tracing::warn!("out of objective entity slots; remaining cabinets are invisible");
                break;
            }
            c.entity = Some(next_ent);
            next_ent += 1;
        }
        for c in &mut self.carryables {
            c.model_slot = model_index(&c.def.model, &mut models);
            if next_ent >= OBJECTIVE_ENTITY_END {
                tracing::warn!(
                    objective = %c.def.id,
                    "out of objective entity slots; remaining carryables are invisible"
                );
                continue;
            }
            c.entity = Some(next_ent);
            next_ent += 1;
        }
        for f in &mut self.capture_flags {
            f.model_indices = [
                model_index(&f.def.model_axis, &mut models),
                model_index(&f.def.model_allies, &mut models),
                model_index(&f.def.model_neutral, &mut models),
            ];
            if next_ent >= OBJECTIVE_ENTITY_END {
                tracing::warn!(
                    flag = %f.def.id,
                    "out of objective entity slots; remaining capture flags are logic-only"
                );
                continue;
            }
            f.entity = Some(next_ent);
            next_ent += 1;
        }
        self.models = models;
    }

    /// Distinct model paths the host registers in `CS_MODELS` (`G_ModelIndex`).
    #[must_use]
    pub fn model_paths(&self) -> &[String] {
        &self.models
    }

    /// `CS_MODELS` index of every [`Self::model_paths`] entry (`0` = not registered).
    pub fn set_model_cs_indices(&mut self, indices: Vec<i32>) {
        self.model_cs = indices;
    }

    /// `CS_MODELS` index of a model slot from [`Objective::model_indices`].
    fn model_cs(&self, slot: i32) -> i32 {
        usize::try_from(slot - 1)
            .ok()
            .and_then(|i| self.model_cs.get(i).copied())
            .unwrap_or(0)
    }

    /// `true` when the objective is built / intact. Unknown ids are always operational.
    #[must_use]
    pub fn is_operational(&self, objective_id: &str) -> bool {
        self.by_id
            .get(objective_id)
            .and_then(|&i| self.objectives.get(i))
            .is_none_or(Objective::is_built)
    }

    /// All objectives.
    #[must_use]
    pub fn objectives(&self) -> &[Objective] {
        &self.objectives
    }

    /// Objective by id.
    #[must_use]
    pub fn get(&self, objective_id: &str) -> Option<&Objective> {
        self.by_id
            .get(objective_id)
            .and_then(|&i| self.objectives.get(i))
    }

    /// All cabinets.
    #[must_use]
    pub fn cabinets(&self) -> &[Cabinet] {
        &self.cabinets
    }

    /// `true` when `cabinet` belongs to a territory region currently cut off from HQ supply.
    #[must_use]
    pub fn cabinet_cut_off(&self, cabinet: &Cabinet) -> bool {
        cabinet
            .region_id
            .as_deref()
            .and_then(|id| self.regions.by_id(id))
            .is_some_and(|(_, r)| r.cut_off)
    }

    /// Take up to `amount` from cabinet `index`'s pool (`self->health -= ..` in `heal_touch` /
    /// `ammo_touch`); returns how much was taken. Unlimited cabinets always give `amount`.
    pub fn draw_cabinet(&mut self, index: usize, amount: i32) -> i32 {
        let Some(c) = self.cabinets.get_mut(index) else {
            return 0;
        };
        let amount = amount.max(0);
        if c.infinite() {
            return amount;
        }
        let taken = amount.min(c.stock.max(0));
        c.stock -= taken;
        taken
    }

    /// `trigger_heal_think` / `trigger_ammo_think`: every `HEALTH_REGENTIME` / `AMMO_REGENTIME`
    /// a finite pool regains one point, up to its total.
    pub fn regen_cabinets(&mut self, now_ms: i32) {
        for c in &mut self.cabinets {
            if c.infinite() || now_ms < c.next_regen_ms {
                continue;
            }
            let period = if c.health {
                HEALTH_REGEN_MS
            } else {
                AMMO_REGEN_MS
            };
            c.next_regen_ms = now_ms.saturating_add(period);
            if c.stock < c.total {
                c.stock += 1;
            }
        }
    }

    /// Decoded territory regions.
    #[must_use]
    pub fn regions(&self) -> &RegionView {
        &self.regions
    }

    /// `true` when the map has no objectives, cabinets, carryables, dropoff zones, or capture
    /// flags.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.objectives.is_empty()
            && self.cabinets.is_empty()
            && self.carryables.is_empty()
            && self.dropoff_zones.is_empty()
            && self.capture_flags.is_empty()
    }

    /// Resolve a team rule.
    #[must_use]
    pub fn resolve_team(&self, rule: ObjectiveTeamRule, region_id: Option<&str>) -> EntityTeam {
        match rule {
            ObjectiveTeamRule::Fixed(t) => t,
            ObjectiveTeamRule::RegionOwner => region_id
                .and_then(|id| self.regions.owner_of(id))
                .unwrap_or(EntityTeam::Neutral),
        }
    }

    /// Team that builds / repairs objective `index` right now.
    #[must_use]
    pub fn builder_team(&self, index: usize) -> EntityTeam {
        self.objectives.get(index).map_or(EntityTeam::Neutral, |o| {
            self.resolve_team(o.def.team, o.def.region_id.as_deref())
        })
    }

    /// `true` when `team` may destroy objective `index` with explosives now.
    #[must_use]
    pub fn can_destroy(&self, index: usize, team: EntityTeam, satchel: bool) -> bool {
        let Some(o) = self.objectives.get(index) else {
            return false;
        };
        if !self.objective_unlocked(index)
            || !o.is_built()
            || team == EntityTeam::Neutral
            || (satchel && !o.def.satchel)
        {
            return false;
        }
        if o.def.kind == ObjectiveKind::Constructible && !o.def.rebuildable {
            return false;
        }
        let builder = self.builder_team(index);
        builder == EntityTeam::Neutral || builder.is_enemy_of(team)
    }

    /// `true` when `team`'s engineers may work on objective `index` now.
    #[must_use]
    pub fn can_build(&self, index: usize, team: EntityTeam) -> bool {
        let Some(o) = self.objectives.get(index) else {
            return false;
        };
        if !self.objective_unlocked(index)
            || o.is_built()
            || team == EntityTeam::Neutral
            || self.builder_team(index) != team
        {
            return false;
        }
        match o.state {
            ObjectiveState::Destroyed => o.def.rebuildable,
            _ => true,
        }
    }

    /// Nearest objective (index) for which `pred` holds and `pos` is in reach.
    #[must_use]
    pub fn nearest_in_reach(&self, pos: Vec3, pred: impl Fn(usize) -> bool) -> Option<usize> {
        self.objectives
            .iter()
            .enumerate()
            .filter(|(i, o)| o.def.in_reach(pos) && pred(*i))
            .min_by(|a, b| {
                a.1.def
                    .distance_to(pos)
                    .total_cmp(&b.1.def.distance_to(pos))
            })
            .map(|(i, _)| i)
    }

    /// Engineer charge (ms of `classWeaponTime`) that `dt_ms` of one engineer's work on
    /// objective `index` costs: `ReadyToConstruct` charges `chargebarreq * engineerChargeTime /
    /// (duration / FRAMETIME)` per 50 ms build tick, i.e. `chargebarreq` full bars per build.
    #[must_use]
    pub fn build_charge_cost_ms(&self, index: usize, charge_time_ms: i32, dt_ms: i32) -> f32 {
        self.objectives.get(index).map_or(0.0, |o| {
            o.def.charge_bar_req * charge_time_ms.max(0) as f32 * dt_ms.max(0) as f32
                / o.def.build_time_ms.max(1) as f32
        })
    }

    /// Add `dt_ms` of one engineer's work by `team` on objective `index` (`TryConstructing`).
    /// Players standing in the footprint never stall it: the host crushes them on
    /// [`BuildOutcome::Completed`].
    pub fn contribute_build(
        &mut self,
        index: usize,
        team: EntityTeam,
        dt_ms: i32,
        now_ms: i32,
    ) -> Option<BuildOutcome> {
        if !self.can_build(index, team) || dt_ms <= 0 {
            return None;
        }
        let o = &mut self.objectives[index];
        let started = o.progress <= 0.0;
        let step = dt_ms as f32 / o.def.build_time_ms.max(1) as f32;
        let next = (o.progress + step).min(1.0);
        o.last_work_ms = now_ms;
        if started && now_ms.saturating_sub(o.last_build_notice_ms) >= 30_000 {
            o.last_build_notice_ms = now_ms;
            self.events
                .push(ObjectiveEvent::ConstructionStarted { index, team });
        }
        let o = &mut self.objectives[index];
        if next >= 1.0 {
            let rebuilt = o.state == ObjectiveState::Destroyed;
            o.state = ObjectiveState::Built;
            o.progress = 0.0;
            o.built_for = team;
            self.collision_dirty = true;
            self.effects_dirty = true;
            self.events.push(ObjectiveEvent::Built {
                index,
                team,
                rebuilt,
            });
            return Some(BuildOutcome::Completed);
        }
        if started {
            // The blueprint appears.
            self.collision_dirty = true;
        }
        o.progress = next;
        Some(BuildOutcome::Progress(next))
    }

    /// `func_constructible_underconstructionthink`: every partly built objective nobody worked
    /// on for [`CONSTRUCT_PREDECAY_TIME_MS`] insta-decays to nothing (the blueprint goes away).
    /// Returns the decayed objectives (the host plays `EV_BUILDDECAYED_SOUND` there).
    pub fn decay_stale(&mut self, now_ms: i32) -> Vec<usize> {
        let mut decayed = Vec::new();
        for index in 0..self.objectives.len() {
            let o = &self.objectives[index];
            if !o.under_construction()
                || now_ms.saturating_sub(o.last_work_ms) < CONSTRUCT_PREDECAY_TIME_MS
            {
                continue;
            }
            let team = self.builder_team(index);
            self.objectives[index].progress = 0.0;
            self.collision_dirty = true;
            self.events.push(ObjectiveEvent::Decayed { index, team });
            decayed.push(index);
        }
        decayed
    }

    /// Destroy objective `index` (explosives by `by`).
    pub fn destroy(&mut self, index: usize, by: EntityTeam) -> bool {
        let Some(o) = self.objectives.get_mut(index) else {
            return false;
        };
        if !o.is_built() {
            return false;
        }
        o.state = match o.def.kind {
            ObjectiveKind::Destructible => ObjectiveState::Destroyed,
            ObjectiveKind::Constructible => ObjectiveState::Unbuilt,
        };
        o.progress = 0.0;
        o.built_for = EntityTeam::Neutral;
        self.collision_dirty = true;
        self.effects_dirty = true;
        self.events.push(ObjectiveEvent::Destroyed { index, by });
        true
    }

    /// Apply an explosion of `kind` by `team` at `pos`; returns the destroyed objectives.
    pub fn apply_blast(&mut self, pos: Vec3, team: EntityTeam, satchel: bool) -> Vec<usize> {
        let targets: Vec<usize> = (0..self.objectives.len())
            .filter(|&i| self.objectives[i].def.in_reach(pos) && self.can_destroy(i, team, satchel))
            .collect();
        targets
            .into_iter()
            .filter(|&i| self.destroy(i, team))
            .collect()
    }

    /// Re-read territory ownership. Region-owned constructibles built for a team that lost the
    /// region are dismantled; partial progress for the old owner is dropped.
    pub fn refresh_regions(&mut self, get_cs: impl FnMut(u16) -> String) -> bool {
        if !self.regions.refresh(get_cs) {
            return false;
        }
        self.effects_dirty = true;
        for i in 0..self.objectives.len() {
            let builder = self.builder_team(i);
            let o = &mut self.objectives[i];
            if o.def.team != ObjectiveTeamRule::RegionOwner {
                continue;
            }
            if o.def.kind == ObjectiveKind::Constructible
                && o.is_built()
                && o.built_for != EntityTeam::Neutral
                && o.built_for != builder
            {
                let team = o.built_for;
                o.state = ObjectiveState::Unbuilt;
                o.built_for = EntityTeam::Neutral;
                o.progress = 0.0;
                self.collision_dirty = true;
                self.events
                    .push(ObjectiveEvent::Abandoned { index: i, team });
            } else if o.progress > 0.0 && builder == EntityTeam::Neutral {
                o.progress = 0.0;
                self.collision_dirty = true;
            }
        }
        true
    }

    /// Drain pending events.
    pub fn drain_events(&mut self) -> Vec<ObjectiveEvent> {
        std::mem::take(&mut self.events)
    }

    /// `true` (once) when colliders or visuals need re-linking.
    pub fn take_collision_dirty(&mut self) -> bool {
        std::mem::take(&mut self.collision_dirty)
    }

    /// `true` (once) when effect gates may have changed.
    pub fn take_effects_dirty(&mut self) -> bool {
        std::mem::take(&mut self.effects_dirty)
    }

    /// Forward-spawn gates of `command_post` regions: `(region_id, open)`; `open` when the
    /// command post is built for the current region owner.
    #[must_use]
    pub fn command_post_gates(&self) -> Vec<(String, bool)> {
        let mut gates: Vec<(String, bool)> = Vec::new();
        for o in &self.objectives {
            if o.def.effect != ObjectiveEffect::CommandPost {
                continue;
            }
            let Some(region) = o.def.region_id.as_deref() else {
                continue;
            };
            let owner = self.regions.owner_of(region).unwrap_or(EntityTeam::Neutral);
            let open = o.is_built() && owner != EntityTeam::Neutral && o.built_for == owner;
            if let Some(g) = gates.iter_mut().find(|(id, _)| id == region) {
                g.1 |= open;
            } else {
                gates.push((region.to_owned(), open));
            }
        }
        gates
    }

    /// Networked render + collider entity states.
    #[must_use]
    pub fn entity_states(&self) -> Vec<(EntityState, Vec3, Vec3)> {
        let mut out = Vec::new();
        for o in &self.objectives {
            let angles = Vec3::new(0.0, o.def.yaw_deg, 0.0);
            let base = |number: i32, modelindex: i32| {
                let mut es = EntityState {
                    number,
                    e_type: ET_GENERAL,
                    modelindex,
                    ..Default::default()
                };
                es.pos.tr_base = o.def.origin;
                es.apos.tr_base = angles;
                es.origin = o.def.origin;
                es.angles = angles;
                es
            };
            // Interest bounds of the render entities: the solid boxes of every state, else the
            // reach radius.
            let (vis_mins, vis_maxs) = o
                .def
                .solid_boxes
                .iter()
                .chain(&o.def.solid_boxes_unbuilt)
                .chain(&o.def.solid_boxes_destroyed)
                .copied()
                .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
                .map_or_else(
                    || (Vec3::splat(-o.def.radius), Vec3::splat(o.def.radius)),
                    |(lo, hi)| {
                        let r = lo.truncate().length().max(hi.truncate().length());
                        (Vec3::new(-r, -r, lo.z), Vec3::new(r, r, hi.z))
                    },
                );
            let [built_model, unbuilt_model, destroyed_model] =
                o.model_indices.map(|m| self.model_cs(m));
            // Base stage: unbuilt / destroyed model.
            if let Some(num) = o.base_entity {
                let model = match o.state {
                    ObjectiveState::Built => 0,
                    ObjectiveState::Unbuilt => unbuilt_model,
                    ObjectiveState::Destroyed => destroyed_model,
                };
                if model > 0 {
                    out.push((base(num, model), vis_mins, vis_maxs));
                }
            }
            // Built stage (blueprint while under construction).
            if let Some(num) = o.built_entity
                && built_model > 0
                && (o.is_built() || o.under_construction())
            {
                let mut es = base(num, built_model);
                if !o.is_built() {
                    es.powerups = STATE_UNDERCONSTRUCTION;
                }
                out.push((es, vis_mins, vis_maxs));
            }
            // Colliders of the drawn base / built model; the blueprint is never solid.
            for (&num, &(mins, maxs)) in o.collider_entities.iter().zip(o.active_boxes()) {
                let mut es = base(num, 0);
                es.e_flags = EF_FAKEBMODEL;
                es.solid = encode_box_solid(mins, maxs);
                es.origin2 = mins;
                es.angles2 = maxs;
                es.density = ORIENTED_FAKEBMODEL_DENSITY;
                out.push((es, mins, maxs));
            }
        }
        // `SP_misc_cabinet_*` stands: `CG_Cabinet` draws `onFireStart / onFireEnd` of the packs.
        // A cabinet whose region is cut off from HQ supply renders empty shelves (`0`) to match
        // `tick_cabinets`.
        for c in &self.cabinets {
            let Some(number) = c.entity else {
                continue;
            };
            let cut_off = self.cabinet_cut_off(c);
            let angles = Vec3::new(0.0, c.yaw_deg, 0.0);
            let mut es = EntityState {
                number,
                e_type: if c.health { ET_CABINET_H } else { ET_CABINET_A },
                on_fire_start: if cut_off { 0 } else { c.stock },
                on_fire_end: c.total,
                ..Default::default()
            };
            es.pos.tr_base = c.origin;
            es.apos.tr_base = angles;
            es.origin = c.origin;
            es.angles = angles;
            if c.static_stand {
                es.density = NATIVE_CABINET_STATIC_STAND_DENSITY;
            } else {
                es.solid = encode_box_solid(CABINET_MINS, CABINET_MAXS);
            }
            out.push((es, CABINET_MINS, CABINET_MAXS));
        }
        // Unlocked `egw_carryable` items sitting at home or dropped in the world: networked as
        // `ET_ITEM` (`ITEM_RED_FLAG` / `ITEM_BLUE_FLAG`) with optional `CS_MODELS` override in
        // `modelindex2`.
        let item_mins = Vec3::splat(-16.0);
        let item_maxs = Vec3::splat(16.0);
        for (idx, c) in self.carryables.iter().enumerate() {
            let Some(number) = c.entity else {
                continue;
            };
            if !self.carryable_unlocked(idx)
                || !matches!(
                    c.state,
                    CarryableState::AtHome | CarryableState::Dropped { .. }
                )
            {
                continue;
            }
            let origin = c.world_origin();
            let angles = Vec3::new(0.0, c.def.yaw_deg, 0.0);
            let mut es = EntityState {
                number,
                e_type: ET_ITEM,
                modelindex: c.def.wire_item_index(),
                modelindex2: self.model_cs(c.model_slot),
                origin,
                angles,
                ..Default::default()
            };
            es.pos.tr_base = origin;
            es.apos.tr_base = angles;
            out.push((es, item_mins, item_maxs));
        }
        // CG_Trap uses teamNum 1 to select flagpole animation. The frame encodes ownership.
        let flag_mins = Vec3::new(-24.0, -24.0, 0.0);
        let flag_maxs = Vec3::new(24.0, 24.0, 128.0);
        for f in &self.capture_flags {
            let Some(number) = f.entity else {
                continue;
            };
            let modelindex = self.model_cs(f.active_model_slot());
            if modelindex <= 0 {
                continue;
            }
            let angles = Vec3::new(0.0, f.def.yaw_deg, 0.0);
            let mut es = EntityState {
                number,
                e_type: ET_GENERAL,
                modelindex,
                origin: f.def.origin,
                angles,
                ..Default::default()
            };
            if self
                .models
                .get((f.active_model_slot() - 1) as usize)
                .is_some_and(|path| path.eq_ignore_ascii_case(capture_flags::STOCK_POLE))
            {
                es.e_type = 18; // ET_TRAP
                es.team_num = 1;
                es.frame = match f.owner {
                    EntityTeam::Axis => 3,
                    EntityTeam::Allies => 4,
                    EntityTeam::Neutral => 0,
                };
            }
            es.pos.tr_base = f.def.origin;
            es.apos.tr_base = angles;
            out.push((es, flag_mins, flag_maxs));
        }
        out
    }

    /// Engineer bot targets: every objective that some team can build or destroy now.
    #[must_use]
    pub fn bot_targets(&self) -> Vec<BotMapObjective> {
        (0..self.objectives.len())
            .filter_map(|i| {
                let builder = self.builder_team(i);
                let buildable_by = if self.can_build(i, builder) {
                    builder
                } else {
                    EntityTeam::Neutral
                };
                let destroyable_by = [
                    self.can_destroy(i, EntityTeam::Axis, false),
                    self.can_destroy(i, EntityTeam::Allies, false),
                ];
                (buildable_by != EntityTeam::Neutral || destroyable_by.contains(&true)).then(|| {
                    let def = &self.objectives[i].def;
                    BotMapObjective {
                        pos: def.origin,
                        radius: def.radius,
                        yaw_deg: def.yaw_deg,
                        solid_boxes: def.solid_boxes.clone(),
                        buildable_by,
                        destroyable_by,
                    }
                })
            })
            .collect()
    }

    /// Live state of every `effect "bridge"` objective for dynamic navmesh gating.
    #[must_use]
    pub fn bot_dynamic_bridges(&self) -> Vec<BotDynamicBridge> {
        self.objectives
            .iter()
            .filter(|o| o.def.effect == ObjectiveEffect::Bridge && !o.def.solid_boxes.is_empty())
            .map(|o| BotDynamicBridge {
                origin: o.def.origin,
                yaw_deg: o.def.yaw_deg,
                solid_boxes: o.def.solid_boxes.clone(),
                built: o.state == ObjectiveState::Built,
            })
            .collect()
    }

    /// Unlocked, non-locked `egw_capture_flag` forward spawns bots can contest or defend.
    #[must_use]
    pub fn bot_capture_flags(&self) -> Vec<BotCaptureFlag> {
        self.capture_flags
            .iter()
            .enumerate()
            .filter(|&(i, f)| !f.locked && self.capture_flag_unlocked(i))
            .map(|(_, f)| BotCaptureFlag {
                id: f.def.id.clone(),
                pos: f.def.origin,
                radius: f.def.radius,
                owner: f.owner,
            })
            .collect()
    }

    /// Unlocked, uncaptured `egw_carryable` items paired with an unlocked, incomplete matching
    /// `egw_dropoff_zone` for carry/deliver/return bot AI.
    #[must_use]
    pub fn bot_carryable_tasks(&self) -> Vec<BotCarryableTask> {
        self.carryables
            .iter()
            .enumerate()
            .filter(|&(i, c)| !c.is_captured() && self.carryable_unlocked(i))
            .filter_map(|(_, c)| {
                let team_for_match = c
                    .carrier()
                    .map(|(_, t)| t)
                    .or(c.def.team)
                    .unwrap_or(EntityTeam::Allies);
                let zone = self
                    .dropoff_zones
                    .iter()
                    .enumerate()
                    .filter(|&(zi, z)| !z.is_complete() && self.dropoff_unlocked(zi))
                    .map(|(_, z)| z)
                    .find(|z| {
                        z.accepts(&c.def, team_for_match)
                            || (c.def.team.is_none()
                                && (z.accepts(&c.def, EntityTeam::Axis)
                                    || z.accepts(&c.def, EntityTeam::Allies)))
                    })?;
                let (carrier_client_num, carrier_team) = match c.carrier() {
                    Some((cid, team)) => (Some(cid), Some(team)),
                    None => (None, None),
                };
                Some(BotCarryableTask {
                    id: c.def.id.clone(),
                    carryable_id: c.def.carryable_id.clone(),
                    pos: c.world_origin(),
                    carrier_client_num,
                    carrier_team,
                    dropped: matches!(c.state, CarryableState::Dropped { .. }),
                    allowed_team: c.def.team.or(zone.def.team),
                    dropoff_id: zone.def.id.clone(),
                    dropoff_pos: zone.def.origin,
                })
            })
            .collect()
    }
}

/// Live bot-visible snapshot of one unlocked `egw_capture_flag` forward spawn.
#[derive(Debug, Clone, PartialEq)]
pub struct BotCaptureFlag {
    pub id: String,
    pub pos: Vec3,
    pub radius: f32,
    pub owner: EntityTeam,
}

/// Live bot-visible snapshot of one active `egw_carryable` and its target `egw_dropoff_zone`.
#[derive(Debug, Clone, PartialEq)]
pub struct BotCarryableTask {
    pub id: String,
    pub carryable_id: String,
    pub pos: Vec3,
    pub carrier_client_num: Option<i32>,
    pub carrier_team: Option<EntityTeam>,
    pub dropped: bool,
    pub allowed_team: Option<EntityTeam>,
    pub dropoff_id: String,
    pub dropoff_pos: Vec3,
}

/// Live state of one constructible/destructible bridge objective used to toggle baked navmesh
/// bridge deck polygons in [`crate::bots::DynamicNavState`].
#[derive(Debug, Clone, PartialEq)]
pub struct BotDynamicBridge {
    /// Bridge objective origin in Z-up world coordinates.
    pub origin: Vec3,
    /// Bridge yaw angle in degrees.
    pub yaw_deg: f32,
    /// Local-space solid boxes of the intact bridge span.
    pub solid_boxes: Vec<(Vec3, Vec3)>,
    /// `true` when the bridge span is currently standing and passable.
    pub built: bool,
}

impl BotDynamicBridge {
    /// Conservative world-space AABB enclosing all solid boxes of this bridge.
    #[must_use]
    pub fn world_aabb(&self) -> Option<(Vec3, Vec3)> {
        if self.solid_boxes.is_empty() {
            return None;
        }
        let (s, c) = self.yaw_deg.to_radians().sin_cos();
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for &(mins, maxs) in &self.solid_boxes {
            for corner in 0..8 {
                let p = Vec3::new(
                    if corner & 1 == 0 { mins.x } else { maxs.x },
                    if corner & 2 == 0 { mins.y } else { maxs.y },
                    if corner & 4 == 0 { mins.z } else { maxs.z },
                );
                let w = self.origin + Vec3::new(p.x * c - p.y * s, p.x * s + p.y * c, p.z);
                lo = lo.min(w);
                hi = hi.max(w);
            }
        }
        (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }

    /// Returns `true` when a navmesh polygon with bounds `[poly_mins, poly_maxs]` and centroid
    /// `poly_center` rests on this bridge's deck span (not on the riverbed or abutment stubs).
    #[must_use]
    pub fn overlaps_deck_poly(&self, poly_mins: Vec3, poly_maxs: Vec3, poly_center: Vec3) -> bool {
        let (s, c) = self.yaw_deg.to_radians().sin_cos();
        let p_center = (poly_mins + poly_maxs) * 0.5;
        let p_half = ((poly_maxs - poly_mins) * 0.5).max(Vec3::ZERO);
        let ax = glam::Vec2::new(c, s);
        let ay = glam::Vec2::new(-s, c);

        for &(bmins, bmaxs) in &self.solid_boxes {
            let deck_top_z = self.origin.z + bmaxs.z;
            if (poly_center.z - deck_top_z).abs() > 28.0 {
                continue;
            }
            let bcenter_local = (bmins + bmaxs) * 0.5;
            // Slightly inset along the span's local X so permanent abutment stubs touching the
            // ends stay open for engineers repairing a destroyed bridge.
            let bhalf_x = ((bmaxs.x - bmins.x) * 0.5 - 4.0).max(1.0);
            let bhalf_y = ((bmaxs.y - bmins.y) * 0.5).max(1.0);
            let bcenter = self.origin
                + Vec3::new(
                    bcenter_local.x * c - bcenter_local.y * s,
                    bcenter_local.x * s + bcenter_local.y * c,
                    bcenter_local.z,
                );
            let d = glam::Vec2::new(bcenter.x - p_center.x, bcenter.y - p_center.y);
            let axes = [glam::Vec2::X, glam::Vec2::Y, ax, ay];
            let separated = axes.iter().any(|&axis| {
                let ra = p_half.x * axis.x.abs() + p_half.y * axis.y.abs();
                let rb = bhalf_x * ax.dot(axis).abs() + bhalf_y * ay.dot(axis).abs();
                d.dot(axis).abs() > ra + rb
            });
            if !separated {
                return true;
            }
        }
        false
    }
}

/// Map objective work available to engineer bots.
#[derive(Debug, Clone, PartialEq)]
pub struct BotMapObjective {
    /// Objective origin (center / reference point).
    pub pos: Vec3,
    /// Interaction radius (matches [`ObjectiveDef::radius`]).
    pub radius: f32,
    /// Yaw angle in degrees (matches [`ObjectiveDef::yaw_deg`]).
    pub yaw_deg: f32,
    /// Local-space solid boxes used by [`ObjectiveDef::distance_to`] / [`ObjectiveDef::in_reach`].
    pub solid_boxes: Vec<(Vec3, Vec3)>,
    /// Team whose engineers can build / rebuild it right now (`Neutral` = nobody).
    pub buildable_by: EntityTeam,
    /// `[Axis, Allies]`: the team can destroy it with dynamite right now.
    pub destroyable_by: [bool; 2],
}

impl BotMapObjective {
    /// Distance from `pos` to this objective's origin or closest solid-box surface (matches
    /// [`ObjectiveDef::distance_to`]).
    #[must_use]
    pub fn distance_to(&self, pos: Vec3) -> f32 {
        self.closest_point(pos).distance(pos)
    }

    /// `true` when `pos` is within the server's interaction radius for this objective.
    #[must_use]
    pub fn in_reach(&self, pos: Vec3) -> bool {
        pos.is_finite() && self.distance_to(pos) <= self.radius
    }

    /// Closest point on this objective (origin or rotated solid box surface) to `pos`, in world
    /// space. Used so engineers approach the nearest abutment/edge of wide objectives (bridges,
    /// command posts) instead of walking into the middle of a river or solid stack.
    #[must_use]
    pub fn closest_point(&self, pos: Vec3) -> Vec3 {
        let mut best_pt = self.pos;
        let mut best_dist_sq = pos.distance_squared(self.pos);
        if self.solid_boxes.is_empty() {
            return best_pt;
        }
        let (s, c) = self.yaw_deg.to_radians().sin_cos();
        let rel = pos - self.pos;
        let local = Vec3::new(rel.x * c + rel.y * s, -rel.x * s + rel.y * c, rel.z);
        for &(mins, maxs) in &self.solid_boxes {
            let closest_local = local.clamp(mins, maxs);
            let dist_sq = closest_local.distance_squared(local);
            if dist_sq < best_dist_sq {
                best_dist_sq = dist_sq;
                best_pt = self.pos
                    + Vec3::new(
                        closest_local.x * c - closest_local.y * s,
                        closest_local.x * s + closest_local.y * c,
                        closest_local.z,
                    );
            }
        }
        best_pt
    }
}

/// Pack `(mins, maxs)` into `entityState_t.solid` (the axial fallback; ETGold clients use the
/// exact oriented box from `origin2` / `angles2`).
fn encode_box_solid(mins: Vec3, maxs: Vec3) -> i32 {
    let half = mins
        .x
        .abs()
        .min(maxs.x.abs())
        .min(mins.y.abs())
        .min(maxs.y.abs());
    let x = (half as i32).clamp(1, 255);
    let zd = ((-mins.z) as i32).clamp(1, 255);
    let zu = ((maxs.z + 32.0) as i32).clamp(1, 255);
    (zu << 16) | (zd << 8) | x
}
