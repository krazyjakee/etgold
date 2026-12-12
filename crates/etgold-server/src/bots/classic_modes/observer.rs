//! Mod-agnostic Classic `qagame` World Observer (#217).
//!
//! Reconstructs live Classic gameplay state solely from ABI-stable engine surfaces (`EntityState`,
//! `entityShared_t`, BSP inline brush model correlation `*N`, configstrings, and
//! `G_SEND_SERVER_COMMAND`), toggling [`DynamicNavState`] gates and synchronizing
//! [`ClassicMapGoals`] within 1 tick without reading mod-private `gentity_t` fields.

use std::collections::{BTreeMap, HashMap, HashSet};

use etgold_bsp::{BspEntity, EgwNavMesh, NavPolyRef, parse_vec3};
use etgold_net::EntityState;
use etgold_physics::{CONTENTS_PLAYERCLIP, CONTENTS_SOLID, EntityFlags};
use glam::Vec3;

use super::configstrings::ClassicConfigstringState;
use super::events::{BotTriggerBus, BotTriggerEvent};
use super::types::{
    ArmedDynamite, CabinetKind, CarryableState, ClassicGoal, ClassicGoalKind, ClassicMapGoals,
    ClassicSpawnPoint, EmplacementKind,
};
use crate::bots::path::{BotTeam, DynamicGateKind, DynamicNavState};
use crate::bots::runtime::BotPlayerObservation;
use crate::bots::scheduler::blackboard_goal_id;
use crate::game_abi::SnapshotEntityEntry;

/// W:ET `entityType_t` constants used for mod-agnostic entity classification.
const ET_ITEM: i32 = 2;
const ET_TRAP: i32 = 18;
const ET_TANK_INDICATOR_DEAD: i32 = 39;
const ET_MG42_BARREL: i32 = 44;
const ET_AAGUN: i32 = 50;
const ET_CABINET_H: i32 = 51;
const ET_CABINET_A: i32 = 52;

/// `EF_NONSOLID_BMODEL` (`bg_public.h`): unbuilt constructible or non-solid brush model.
const EF_NONSOLID_BMODEL: i32 = 0x0000_0002;
/// `EF_DEAD` (`bg_public.h`).
const EF_DEAD: i32 = EntityFlags::DEAD.bits() as i32;
/// `EF_MG42_ACTIVE` (`bg_public.h`).
const EF_MG42_ACTIVE: i32 = EntityFlags::MG42_ACTIVE.bits() as i32;
/// `EF_AAGUN_ACTIVE` (`bg_public.h`).
const EF_AAGUN_ACTIVE: i32 = EntityFlags::AAGUN_ACTIVE.bits() as i32;

/// Stock W:ET / ET:Legacy `bg_itemlist` indices for carryable flags.
const ITEM_RED_FLAG_ETMAIN: i32 = 72;
const ITEM_BLUE_FLAG_ETMAIN: i32 = 73;
const ITEM_RED_FLAG_LEGACY: i32 = 79;
const ITEM_BLUE_FLAG_LEGACY: i32 = 80;

/// Default auto-return duration (ms) for a dropped carryable flag when no exact timer is exposed.
const DEFAULT_DROPPED_FLAG_RETURN_MS: u64 = 30_000;

/// Mod-agnostic ABI-stable snapshot of one `sharedEntity_t` (`entityState_t` + `entityShared_t`).
#[derive(Debug, Clone)]
pub struct ObservedSharedEntity {
    pub entity: EntityState,
    pub linked: bool,
    pub bmodel: bool,
    pub contents: u32,
    pub sv_flags: i32,
    pub absmin: Vec3,
    pub absmax: Vec3,
    pub current_origin: Vec3,
    pub current_angles: Vec3,
    pub owner_num: i32,
}

impl ObservedSharedEntity {
    /// Convert a [`SnapshotEntityEntry`] fallback (for pure-Rust or bridged hosts) into an
    /// [`ObservedSharedEntity`].
    #[must_use]
    pub fn from_snapshot_entry(entry: &SnapshotEntityEntry) -> Self {
        let solid_contents = if entry.entity.solid != 0 {
            CONTENTS_SOLID
        } else {
            0
        };
        Self {
            entity: entry.entity,
            linked: true,
            bmodel: entry.entity.solid == 0x00FF_FFFF || entry.entity.modelindex > 0,
            contents: solid_contents,
            sv_flags: entry.sv_flags,
            absmin: entry.absmin,
            absmax: entry.absmax,
            current_origin: entry.entity.pos.tr_base,
            current_angles: entry.entity.apos.tr_base,
            owner_num: entry.entity.other_entity_num,
        }
    }

    /// World-space center derived from `(absmin, absmax)`, falling back to `current_origin` or
    /// `entity.pos.tr_base`.
    #[must_use]
    pub fn world_center(&self) -> Vec3 {
        if self.absmin.x < self.absmax.x
            && self.absmin.y < self.absmax.y
            && self.absmin.z < self.absmax.z
        {
            (self.absmin + self.absmax) * 0.5
        } else if self.current_origin != Vec3::ZERO {
            self.current_origin
        } else {
            self.entity.pos.tr_base
        }
    }

    /// Returns `true` when this brush entity currently blocks player movement.
    #[inline]
    #[must_use]
    pub const fn is_solid_brush(&self) -> bool {
        self.linked
            && (self.contents & (CONTENTS_SOLID | CONTENTS_PLAYERCLIP)) != 0
            && (self.entity.e_flags & EF_NONSOLID_BMODEL) == 0
            && self.entity.solid != 0
    }
}

/// Functional category of a BSP inline brush model (`*N`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BspInlineEntityKind {
    Door,
    Constructible,
    Explosive,
    Breakable,
    Switch,
    HealthCabinet,
    AmmoCabinet,
    ScriptMover,
    Checkpoint,
    Other,
}

/// Static BSP entity metadata indexed by inline brush model index (`*N` -> `N`).
#[derive(Debug, Clone, PartialEq)]
pub struct BspInlineModelEntry {
    pub inline_model: i32,
    pub bsp_entity_index: usize,
    pub classname: String,
    pub name: String,
    pub kind: BspInlineEntityKind,
    pub spawnflags: u32,
    pub team_owner: Option<BotTeam>,
    pub is_bridge_or_ramp: bool,
    pub is_barrier_or_wall: bool,
    pub initial_origin: Vec3,
}

/// Live runtime state of one BSP inline brush entity correlated from `ObservedSharedEntity`.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackedBrushEntity {
    pub inline_model: i32,
    pub entity_num: Option<i32>,
    pub linked: bool,
    pub solid: bool,
    pub contents: u32,
    pub sv_flags: i32,
    pub origin: Vec3,
    pub absmin: Vec3,
    pub absmax: Vec3,
    pub damaged: bool,
    pub open: bool,
    pub ever_seen: bool,
    pub last_seen_ms: i32,
}

impl TrackedBrushEntity {
    fn from_entry(entry: &BspInlineModelEntry) -> Self {
        let starts_solid = match entry.kind {
            BspInlineEntityKind::Constructible => (entry.spawnflags & 1) != 0,
            BspInlineEntityKind::Explosive | BspInlineEntityKind::Breakable => true,
            BspInlineEntityKind::Door => true,
            _ => false,
        };
        Self {
            inline_model: entry.inline_model,
            entity_num: None,
            linked: starts_solid,
            solid: starts_solid,
            contents: if starts_solid { CONTENTS_SOLID } else { 0 },
            sv_flags: 0,
            origin: entry.initial_origin,
            absmin: Vec3::ZERO,
            absmax: Vec3::ZERO,
            damaged: false,
            open: false,
            ever_seen: false,
            last_seen_ms: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct CachedClassicGatePolys {
    nav_ptr: usize,
    tile_count: usize,
    polys_by_model: HashMap<i32, Vec<NavPolyRef>>,
}

/// Mod-agnostic Classic `qagame` World Observer owned by [`crate::bots::BotRuntime`].
#[derive(Debug, Clone, Default)]
pub struct ClassicWorldObserver {
    /// Static BSP entity index keyed by inline brush model number (`*N` -> `N`).
    pub inline_models: HashMap<i32, BspInlineModelEntry>,
    /// Live runtime brush states correlated each frame by inline brush model index.
    pub tracked_brushes: HashMap<i32, TrackedBrushEntity>,
    /// Live decoded configstring state (`CS_OID_*`, `CS_MULTI_*`, `CS_WOLFINFO`, `CS_PLAYERS`).
    pub configstrings: ClassicConfigstringState,
    /// Bounded trigger & event bus fed by `G_SEND_SERVER_COMMAND` and `PlayerState` transitions.
    pub trigger_bus: BotTriggerBus,
    /// Events observed on the most recent `observe_frame` call (for telemetry/tests).
    pub last_frame_events: Vec<BotTriggerEvent>,
    initial_cs_synced: bool,
    gate_poly_cache: Option<CachedClassicGatePolys>,
}

impl ClassicWorldObserver {
    /// Build a [`ClassicWorldObserver`] by indexing every inline brush model (`*N`) in the parsed
    /// BSP entity lump.
    #[must_use]
    pub fn from_bsp_entities(entities: &[BspEntity]) -> Self {
        let mut inline_models = HashMap::new();
        let mut tracked_brushes = HashMap::new();

        for (idx, ent) in entities.iter().enumerate() {
            let Some(model_raw) = ent.get("model") else {
                continue;
            };
            let Some(model_num_str) = model_raw.trim().strip_prefix('*') else {
                continue;
            };
            let Ok(inline_model) = model_num_str.parse::<i32>() else {
                continue;
            };
            if inline_model <= 0 {
                continue;
            }
            let classname = ent.classname().unwrap_or("").to_owned();
            let kind = classify_bsp_classname(&classname);
            let spawnflags = ent
                .get("spawnflags")
                .and_then(|v| v.trim().parse::<u32>().ok())
                .unwrap_or(0);
            let name = ent
                .get("scriptname")
                .or_else(|| ent.get("targetname"))
                .or_else(|| ent.get("track"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{classname}_{idx}"));
            let lower_name = name.to_ascii_lowercase();
            let team_owner = infer_inline_entity_team(ent, kind, spawnflags, &lower_name);
            let is_bridge_or_ramp = kind == BspInlineEntityKind::Constructible
                && (lower_name.contains("bridge")
                    || lower_name.contains("ramp")
                    || lower_name.contains("footbridge")
                    || lower_name.contains("crossing")
                    || lower_name.contains("stairs")
                    || lower_name.contains("scaffold")
                    || lower_name.contains("walkway"));
            let is_barrier_or_wall = matches!(
                kind,
                BspInlineEntityKind::Explosive | BspInlineEntityKind::Breakable
            ) || (kind == BspInlineEntityKind::Constructible
                && !is_bridge_or_ramp
                && (lower_name.contains("barrier")
                    || lower_name.contains("wall")
                    || lower_name.contains("gate")
                    || lower_name.contains("door")
                    || lower_name.contains("grate")
                    || lower_name.contains("barricade")
                    || lower_name.contains("block")
                    || lower_name.contains("fence")));
            let initial_origin = ent.get("origin").and_then(parse_vec3).unwrap_or(Vec3::ZERO);

            let entry = BspInlineModelEntry {
                inline_model,
                bsp_entity_index: idx,
                classname,
                name,
                kind,
                spawnflags,
                team_owner,
                is_bridge_or_ramp,
                is_barrier_or_wall,
                initial_origin,
            };
            tracked_brushes.insert(inline_model, TrackedBrushEntity::from_entry(&entry));
            inline_models.insert(inline_model, entry);
        }

        Self {
            inline_models,
            tracked_brushes,
            configstrings: ClassicConfigstringState::new(),
            trigger_bus: BotTriggerBus::default(),
            last_frame_events: Vec::new(),
            initial_cs_synced: false,
            gate_poly_cache: None,
        }
    }

    /// Reset transient round state on `map_restart` while keeping the BSP inline-model index.
    pub fn reset_for_restart(&mut self) {
        self.configstrings.clear();
        self.trigger_bus.clear();
        self.last_frame_events.clear();
        self.initial_cs_synced = false;
        self.gate_poly_cache = None;
        for (&model_idx, entry) in &self.inline_models {
            self.tracked_brushes
                .insert(model_idx, TrackedBrushEntity::from_entry(entry));
        }
    }

    /// Returns `true` when the observer has not yet ingested the map's initial configstring table.
    #[inline]
    #[must_use]
    pub const fn needs_initial_configstring_sync(&self) -> bool {
        !self.initial_cs_synced
    }

    /// Seed the configstring decoder from the server's full live configstring map.
    pub fn sync_all_configstrings(&mut self, table: &BTreeMap<u16, String>) {
        self.configstrings.apply_all(table);
        self.initial_cs_synced = true;
    }

    /// Ingest a single runtime configstring update from `G_SET_CONFIGSTRING`.
    pub fn ingest_configstring(&mut self, index: u16, value: &str, level_time_ms: i32) {
        if self.configstrings.apply(index, value) {
            self.trigger_bus.push(BotTriggerEvent::ConfigstringUpdated {
                index,
                value: value.to_owned(),
                level_time_ms,
            });
        }
    }

    /// Ingest one `G_SEND_SERVER_COMMAND` string into the trigger bus (and decode embedded `cs`
    /// commands if present).
    pub fn ingest_server_command(&mut self, raw_cmd: &str, level_time_ms: i32) {
        self.trigger_bus
            .ingest_server_command(raw_cmd, level_time_ms);
    }

    /// Run one full world-observer pass: correlate live `sharedEntity_t` brush models, toggle
    /// [`DynamicNavState`] gates, detect `PlayerState` vital transitions, drain structured trigger
    /// events, and synchronize live state into [`ClassicMapGoals`].
    ///
    /// Returns the drained [`BotTriggerEvent`]s observed this frame so [`crate::bots::BotRuntime`]
    /// can dispatch squad/voice reactions immediately.
    #[allow(clippy::too_many_arguments)]
    pub fn observe_frame(
        &mut self,
        level_time_ms: i32,
        shared: &[ObservedSharedEntity],
        players: &[BotPlayerObservation],
        armed_dynamite: &[ArmedDynamite],
        navmesh: Option<&EgwNavMesh>,
        dynamic_nav: &mut DynamicNavState,
        goals: Option<&mut ClassicMapGoals>,
    ) -> Vec<BotTriggerEvent> {
        self.correlate_inline_models(level_time_ms, shared, navmesh, dynamic_nav);
        self.trigger_bus
            .observe_player_transitions(players, level_time_ms);

        let events = self.trigger_bus.drain_events();
        for ev in &events {
            if let BotTriggerEvent::ConfigstringUpdated { index, value, .. } = ev {
                self.configstrings.apply(*index, value);
            }
        }
        self.last_frame_events.clone_from(&events);

        if let Some(goals) = goals {
            self.sync_classic_goals(
                goals,
                shared,
                players,
                armed_dynamite,
                &events,
                level_time_ms,
            );
        }

        events
    }

    /// Correlate live [`ObservedSharedEntity`] records against the BSP `*N` index and update
    /// [`DynamicNavState`] gates for bridges, barriers, destructible walls, and team doors.
    pub fn correlate_inline_models(
        &mut self,
        level_time_ms: i32,
        shared: &[ObservedSharedEntity],
        navmesh: Option<&EgwNavMesh>,
        dynamic_nav: &mut DynamicNavState,
    ) {
        let mut seen_models: HashSet<i32> = HashSet::with_capacity(self.inline_models.len());

        for obs in shared {
            let model_idx = obs.entity.modelindex;
            if model_idx <= 0 || (!obs.bmodel && !self.inline_models.contains_key(&model_idx)) {
                continue;
            }
            let Some(entry) = self.inline_models.get(&model_idx) else {
                continue;
            };
            seen_models.insert(model_idx);
            let solid_now = obs.is_solid_brush();
            let center = obs.world_center();
            let moved_open = entry.kind == BspInlineEntityKind::Door
                && (!solid_now
                    || obs.current_origin.distance(entry.initial_origin) > 16.0
                    || obs.current_angles.length_squared() > 25.0);
            let damaged_now = (obs.entity.e_flags & EF_DEAD) != 0 || obs.entity.frame == 2;

            if let Some(tracked) = self.tracked_brushes.get_mut(&model_idx) {
                tracked.entity_num = Some(obs.entity.number);
                tracked.linked = obs.linked;
                tracked.solid = solid_now;
                tracked.contents = obs.contents;
                tracked.sv_flags = obs.sv_flags;
                tracked.origin = center;
                if obs.absmin.x < obs.absmax.x
                    && obs.absmin.y < obs.absmax.y
                    && obs.absmin.z < obs.absmax.z
                {
                    tracked.absmin = obs.absmin;
                    tracked.absmax = obs.absmax;
                }
                tracked.damaged = damaged_now;
                tracked.open = moved_open;
                tracked.ever_seen = true;
                tracked.last_seen_ms = level_time_ms;
            }
        }

        // Handle previously-seen explosives / breakables / constructibles that qagame unlinked or
        // freed from the snapshot entity list after destruction.
        for (&model_idx, entry) in &self.inline_models {
            if seen_models.contains(&model_idx) {
                continue;
            }
            if let Some(tracked) = self.tracked_brushes.get_mut(&model_idx)
                && tracked.ever_seen
                && matches!(
                    entry.kind,
                    BspInlineEntityKind::Explosive
                        | BspInlineEntityKind::Breakable
                        | BspInlineEntityKind::Constructible
                )
            {
                tracked.linked = false;
                tracked.solid = false;
                tracked.contents = 0;
            }
        }

        let Some(nav) = navmesh else {
            return;
        };
        let nav_ptr = std::ptr::from_ref(nav) as usize;
        let tile_count = nav.tiles.len();
        let cache_stale = self
            .gate_poly_cache
            .as_ref()
            .is_none_or(|c| c.nav_ptr != nav_ptr || c.tile_count != tile_count);
        if cache_stale {
            self.gate_poly_cache = Some(CachedClassicGatePolys {
                nav_ptr,
                tile_count,
                polys_by_model: HashMap::new(),
            });
        }

        let Some(cache) = self.gate_poly_cache.as_mut() else {
            return;
        };

        for (&model_idx, entry) in &self.inline_models {
            let Some(tracked) = self.tracked_brushes.get(&model_idx) else {
                continue;
            };
            let Some(gate) = compute_dynamic_gate(entry, tracked) else {
                continue;
            };
            let has_valid_bounds = tracked.absmin.x < tracked.absmax.x
                && tracked.absmin.y < tracked.absmax.y
                && tracked.absmin.z < tracked.absmax.z;
            if !cache.polys_by_model.contains_key(&model_idx) && has_valid_bounds {
                let polys = find_overlapping_nav_polys(nav, tracked.absmin, tracked.absmax);
                if !polys.is_empty() {
                    cache.polys_by_model.insert(model_idx, polys);
                }
            }
            if let Some(polys) = cache.polys_by_model.get(&model_idx) {
                for &poly_ref in polys {
                    dynamic_nav.set_poly_gate(poly_ref, gate);
                }
            }
        }
    }

    /// Synchronize live entity states, configstrings, and trigger events into [`ClassicMapGoals`].
    pub fn sync_classic_goals(
        &mut self,
        goals: &mut ClassicMapGoals,
        shared: &[ObservedSharedEntity],
        players: &[BotPlayerObservation],
        armed_dynamite: &[ArmedDynamite],
        events: &[BotTriggerEvent],
        level_time_ms: i32,
    ) {
        let now_u64 = level_time_ms.max(0) as u64;

        // 1. Update `CS_PLAYERS` carry flags from live `PlayerState.powerups` (`PW_REDFLAG` /
        //    `PW_BLUEFLAG`).
        let mut red_flag_carrier: Option<(usize, BotTeam, Vec3)> = None;
        let mut blue_flag_carrier: Option<(usize, BotTeam, Vec3)> = None;
        for p in players {
            let carries_red = p.alive && p.is_carrying_red_flag();
            let carries_blue = p.alive && p.is_carrying_blue_flag();
            if carries_red {
                red_flag_carrier = Some((p.slot_idx, p.team, p.origin));
            }
            if carries_blue {
                blue_flag_carrier = Some((p.slot_idx, p.team, p.origin));
            }
            if let Some(Some(cs_p)) = self.configstrings.players.get_mut(p.slot_idx) {
                cs_p.carrying_objective = carries_red || carries_blue;
            }
        }

        // 2. Sync live inline `*N` brush state into `ClassicGoal`s.
        for (&model_idx, entry) in &self.inline_models {
            let Some(tracked) = self.tracked_brushes.get(&model_idx) else {
                continue;
            };
            if !tracked.ever_seen {
                continue;
            }
            if let Some(goal) = find_goal_for_inline_entry_mut(&mut goals.goals, entry) {
                if tracked.origin != Vec3::ZERO {
                    goal.pos = tracked.origin;
                }
                match &mut goal.kind {
                    ClassicGoalKind::BuildConstructible { built, .. } => {
                        *built = tracked.solid;
                    }
                    ClassicGoalKind::PlantExplosive { destroyed, .. } => {
                        *destroyed = !tracked.solid || tracked.damaged;
                    }
                    ClassicGoalKind::EscortVehicle { damaged, .. } => {
                        *damaged = tracked.damaged;
                    }
                    ClassicGoalKind::InteractiveSwitch { ready, .. } => {
                        *ready = tracked.linked;
                    }
                    _ => {}
                }
            }
        }

        // 3. Sync `CS_OID_DATA` live objective flags (destroyed status, command post ownership).
        for (oid_idx, oid_opt) in self.configstrings.oid_data.iter().enumerate() {
            let Some(oid) = oid_opt.as_ref() else {
                continue;
            };
            let oid_name = self.configstrings.oid_display_name(oid_idx);
            if let Some(goal) = find_goal_by_name_or_pos_mut(&mut goals.goals, oid_name, oid.origin)
            {
                match &mut goal.kind {
                    ClassicGoalKind::PlantExplosive { destroyed, .. } => {
                        if oid.is_destroyed() {
                            *destroyed = true;
                        }
                    }
                    ClassicGoalKind::BuildConstructible {
                        built,
                        is_command_post,
                        ..
                    } => {
                        if oid.is_destroyed() {
                            *built = false;
                        } else if *is_command_post && oid.owner().is_some() {
                            *built = true;
                        }
                    }
                    _ => {}
                }
            }
        }

        // 4. Sync live world entities: carryable flag items, checkpoints, tank dead indicators,
        //    cabinets, and static MG42/AA emplacements.
        let mut dropped_red_flag: Option<Vec3> = None;
        let mut dropped_blue_flag: Option<Vec3> = None;
        let mut dead_tank_positions: Vec<Vec3> = Vec::new();

        for obs in shared {
            let es = &obs.entity;
            match es.e_type {
                ET_ITEM if obs.linked => {
                    let model_path = self
                        .configstrings
                        .models
                        .get(&es.modelindex)
                        .map_or("", String::as_str);
                    if is_red_flag_item(es.modelindex, model_path) {
                        dropped_red_flag = Some(obs.world_center());
                    } else if is_blue_flag_item(es.modelindex, model_path) {
                        dropped_blue_flag = Some(obs.world_center());
                    }
                }
                ET_TANK_INDICATOR_DEAD if obs.linked => {
                    dead_tank_positions.push(obs.world_center());
                }
                ET_TRAP if obs.linked => {
                    let pos = obs.world_center();
                    // For CG_Trap flagpoles, teamNum selects the animation table.
                    let cp_team = if es.team_num == 1 {
                        match es.frame {
                            1 | 3 | 6 => BotTeam::Axis,
                            2 | 4 | 5 => BotTeam::Allies,
                            _ => continue,
                        }
                    } else {
                        BotTeam::from_et_team(es.team_num)
                    };
                    if matches!(cp_team, BotTeam::Axis | BotTeam::Allies) {
                        for goal in &mut goals.goals {
                            if let ClassicGoalKind::CheckpointFlag { owner, .. } = &mut goal.kind
                                && goal.pos.distance(pos) <= 160.0
                            {
                                *owner = Some(cp_team);
                            }
                        }
                    }
                }
                ET_CABINET_H | ET_CABINET_A if obs.linked => {
                    let pos = obs.world_center();
                    let expected_kind = if es.e_type == ET_CABINET_H {
                        CabinetKind::Health
                    } else {
                        CabinetKind::Ammo
                    };
                    for goal in &mut goals.goals {
                        if let ClassicGoalKind::Cabinet {
                            kind,
                            stock,
                            max_stock,
                        } = &mut goal.kind
                            && *kind == expected_kind
                            && goal.pos.distance(pos) <= 160.0
                        {
                            *stock = es.on_fire_start.max(0) as u32;
                            if es.on_fire_end > 0 {
                                *max_stock = es.on_fire_end as u32;
                            }
                        }
                    }
                }
                ET_MG42_BARREL | ET_AAGUN if obs.linked => {
                    let pos = obs.world_center();
                    let expected = if es.e_type == ET_AAGUN {
                        EmplacementKind::AaGun
                    } else {
                        EmplacementKind::Mg42
                    };
                    let is_intact = (es.e_flags & EF_DEAD) == 0 && es.frame != 2;
                    let gunner = find_emplacement_gunner(players, pos, expected);
                    for goal in &mut goals.goals {
                        if let ClassicGoalKind::StaticEmplacement {
                            kind,
                            intact,
                            gunner_slot,
                            ..
                        } = &mut goal.kind
                            && *kind == expected
                            && goal.pos.distance(pos) <= 128.0
                        {
                            *intact = is_intact;
                            *gunner_slot = gunner;
                        }
                    }
                }
                _ => {}
            }
        }

        // Apply carryable flag carrier / dropped / home state.
        for goal in &mut goals.goals {
            if let ClassicGoalKind::CarryableFlag {
                owner_team,
                home_pos,
                state,
                ..
            } = &mut goal.kind
            {
                let (carrier, dropped_item) = match owner_team {
                    BotTeam::Axis => (red_flag_carrier, dropped_red_flag),
                    BotTeam::Allies => (blue_flag_carrier, dropped_blue_flag),
                    BotTeam::Spectator => (None, None),
                };
                if let Some((carrier_slot, carrier_team, pos)) = carrier {
                    *state = CarryableState::Carried {
                        carrier_slot,
                        carrier_team,
                        pos,
                    };
                    goal.pos = pos;
                } else if let Some(item_pos) = dropped_item {
                    if item_pos.distance(*home_pos) <= 96.0 {
                        *state = CarryableState::AtHome;
                        goal.pos = *home_pos;
                    } else {
                        let deadline = match *state {
                            CarryableState::Dropped {
                                return_deadline_ms, ..
                            } => return_deadline_ms,
                            _ => now_u64.saturating_add(DEFAULT_DROPPED_FLAG_RETURN_MS),
                        };
                        *state = CarryableState::Dropped {
                            pos: item_pos,
                            return_deadline_ms: deadline,
                        };
                        goal.pos = item_pos;
                    }
                }
            }
        }

        // Apply `ET_TANK_INDICATOR_DEAD` onto nearby `EscortVehicle` goals.
        for dead_pos in &dead_tank_positions {
            for goal in &mut goals.goals {
                if let ClassicGoalKind::EscortVehicle { damaged, .. } = &mut goal.kind
                    && goal.pos.distance(*dead_pos) <= 256.0
                {
                    *damaged = true;
                }
            }
        }

        // 5. Sync `CS_MULTI_SPAWNTARGETS` into `ClassicMapGoals.spawns` and matching checkpoints.
        for spawn_cs in self.configstrings.spawn_targets.iter().flatten() {
            let spawn_idx_usize = usize::from(spawn_cs.spawn_index);
            let existing = goals.spawns.iter_mut().find(|sp| {
                sp.name.eq_ignore_ascii_case(&spawn_cs.name)
                    || spawn_cs
                        .origin
                        .is_some_and(|o| sp.origin.distance(o) <= 256.0)
            });
            if let Some(sp) = existing {
                sp.entity_index = spawn_idx_usize;
                sp.owner = spawn_cs.team;
                sp.active = spawn_cs.active;
                if let Some(origin) = spawn_cs.origin {
                    sp.origin = origin;
                }
            } else if matches!(spawn_cs.team, BotTeam::Axis | BotTeam::Allies) {
                goals.spawns.push(ClassicSpawnPoint {
                    id: blackboard_goal_id(&format!(
                        "cs_spawn:{}:{}",
                        spawn_cs.spawn_index, spawn_cs.name
                    )),
                    entity_index: spawn_idx_usize,
                    name: spawn_cs.name.clone(),
                    origin: spawn_cs.origin.unwrap_or(Vec3::ZERO),
                    owner: spawn_cs.team,
                    active: spawn_cs.active,
                });
            }

            // Also sync matching `CheckpointFlag` ownership when spawn name matches.
            if matches!(spawn_cs.team, BotTeam::Axis | BotTeam::Allies) {
                for goal in &mut goals.goals {
                    if let ClassicGoalKind::CheckpointFlag { owner, .. } = &mut goal.kind
                        && (names_loosely_match(&goal.name, &spawn_cs.name)
                            || spawn_cs
                                .origin
                                .is_some_and(|o| goal.pos.distance(o) <= 320.0))
                    {
                        *owner = Some(spawn_cs.team);
                    }
                }
            }
        }

        // 6. Apply freshly arrived trigger events into `ClassicMapGoals`.
        for ev in events {
            apply_trigger_event_to_goals(goals, ev);
        }

        // 7. Sync live armed dynamite timers, binding each charge to its nearest objective goal.
        goals.armed_dynamite.clear();
        for dyn_item in armed_dynamite {
            let mut resolved = *dyn_item;
            if resolved.goal_id == 0 {
                resolved.goal_id = find_nearest_dynamite_goal_id(&goals.goals, resolved.pos);
            }
            goals.armed_dynamite.push(resolved);
        }
    }
}

fn classify_bsp_classname(classname: &str) -> BspInlineEntityKind {
    match classname {
        "func_door" | "func_door_rotating" => BspInlineEntityKind::Door,
        "func_constructible" => BspInlineEntityKind::Constructible,
        "func_explosive" => BspInlineEntityKind::Explosive,
        "func_breakable" | "func_glass" => BspInlineEntityKind::Breakable,
        "func_button" => BspInlineEntityKind::Switch,
        "trigger_heal" | "misc_cabinet_health" => BspInlineEntityKind::HealthCabinet,
        "trigger_ammo" | "misc_cabinet_supply" => BspInlineEntityKind::AmmoCabinet,
        "script_mover" | "func_train" | "func_plat" => BspInlineEntityKind::ScriptMover,
        "team_WOLF_checkpoint" => BspInlineEntityKind::Checkpoint,
        _ => BspInlineEntityKind::Other,
    }
}

fn infer_inline_entity_team(
    ent: &BspEntity,
    kind: BspInlineEntityKind,
    spawnflags: u32,
    lower_name: &str,
) -> Option<BotTeam> {
    if let Some(team_val) = ent.get("allowteams").or_else(|| ent.get("team")) {
        let low = team_val.trim().to_ascii_lowercase();
        if low == "axis" || low == "1" || low == "r" {
            return Some(BotTeam::Axis);
        }
        if low == "allies" || low == "allied" || low == "2" || low == "b" {
            return Some(BotTeam::Allies);
        }
    }
    if kind == BspInlineEntityKind::Constructible {
        if (spawnflags & 4) != 0 {
            return Some(BotTeam::Axis);
        }
        if (spawnflags & 8) != 0 {
            return Some(BotTeam::Allies);
        }
    }
    if kind == BspInlineEntityKind::Door {
        if lower_name.contains("axis") {
            return Some(BotTeam::Axis);
        }
        if lower_name.contains("allied") || lower_name.contains("allies") {
            return Some(BotTeam::Allies);
        }
    }
    None
}

fn compute_dynamic_gate(
    entry: &BspInlineModelEntry,
    tracked: &TrackedBrushEntity,
) -> Option<DynamicGateKind> {
    match entry.kind {
        BspInlineEntityKind::Constructible => {
            if entry.is_bridge_or_ramp {
                Some(DynamicGateKind::ConstructibleBridge {
                    built: tracked.solid,
                })
            } else if entry.is_barrier_or_wall {
                Some(DynamicGateKind::ExplosiveBarricade {
                    destroyed: !tracked.solid,
                })
            } else {
                None
            }
        }
        BspInlineEntityKind::Explosive | BspInlineEntityKind::Breakable => {
            Some(DynamicGateKind::ExplosiveBarricade {
                destroyed: !tracked.solid || tracked.damaged,
            })
        }
        BspInlineEntityKind::Door => {
            if let Some(owner) = entry.team_owner {
                if tracked.open {
                    Some(DynamicGateKind::Locked { open: true })
                } else {
                    Some(DynamicGateKind::TeamDoor {
                        owner,
                        allow_disguised_covert: true,
                    })
                }
            } else if (entry.spawnflags & 16) != 0 {
                // `TOGGLE` / script-locked door.
                Some(DynamicGateKind::Locked { open: tracked.open })
            } else {
                None
            }
        }
        _ => None,
    }
}

fn find_overlapping_nav_polys(nav: &EgwNavMesh, bmins: Vec3, bmaxs: Vec3) -> Vec<NavPolyRef> {
    let pad = Vec3::new(16.0, 16.0, 32.0);
    let qmins = bmins - pad;
    let qmaxs = bmaxs + pad;
    let mut polys = Vec::new();
    for (tile_idx, tile) in nav.tiles.iter().enumerate() {
        if tile.polys.is_empty()
            || tile.maxs.x < qmins.x
            || tile.mins.x > qmaxs.x
            || tile.maxs.y < qmins.y
            || tile.mins.y > qmaxs.y
            || tile.maxs.z < qmins.z
            || tile.mins.z > qmaxs.z
        {
            continue;
        }
        let Ok(tile_u16) = u16::try_from(tile_idx) else {
            break;
        };
        for (poly_idx, poly) in tile.polys.iter().enumerate() {
            if poly.maxs.x < qmins.x
                || poly.mins.x > qmaxs.x
                || poly.maxs.y < qmins.y
                || poly.mins.y > qmaxs.y
                || poly.maxs.z < qmins.z
                || poly.mins.z > qmaxs.z
            {
                continue;
            }
            if let Ok(poly_u16) = u16::try_from(poly_idx) {
                polys.push(NavPolyRef::new(tile_u16, poly_u16));
            }
        }
    }
    polys
}

fn find_goal_for_inline_entry_mut<'a>(
    goals: &'a mut [ClassicGoal],
    entry: &BspInlineModelEntry,
) -> Option<&'a mut ClassicGoal> {
    if let Some(pos) = goals
        .iter()
        .position(|g| g.entity_index == Some(entry.bsp_entity_index))
    {
        return goals.get_mut(pos);
    }
    goals
        .iter_mut()
        .find(|g| names_loosely_match(&g.name, &entry.name))
}

fn find_goal_by_name_or_pos_mut<'a>(
    goals: &'a mut [ClassicGoal],
    name: &str,
    origin: Vec3,
) -> Option<&'a mut ClassicGoal> {
    if !name.is_empty()
        && let Some(pos) = goals
            .iter()
            .position(|g| names_loosely_match(&g.name, name))
    {
        return goals.get_mut(pos);
    }
    if origin != Vec3::ZERO {
        let mut best: Option<(usize, f32)> = None;
        for (idx, g) in goals.iter().enumerate() {
            let d = g.pos.distance(origin);
            if d <= 192.0 && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((idx, d));
            }
        }
        if let Some((idx, _)) = best {
            return goals.get_mut(idx);
        }
    }
    None
}

fn find_emplacement_gunner(
    players: &[BotPlayerObservation],
    gun_origin: Vec3,
    kind: EmplacementKind,
) -> Option<usize> {
    let required_flag = match kind {
        EmplacementKind::Mg42 => EF_MG42_ACTIVE,
        EmplacementKind::AaGun => EF_AAGUN_ACTIVE,
    };
    players
        .iter()
        .filter(|p| p.alive && (p.ps.e_flags & required_flag) != 0)
        .min_by(|a, b| {
            a.origin
                .distance_squared(gun_origin)
                .total_cmp(&b.origin.distance_squared(gun_origin))
        })
        .filter(|p| p.origin.distance(gun_origin) <= 128.0)
        .map(|p| p.slot_idx)
}

fn is_red_flag_item(modelindex: i32, model_path: &str) -> bool {
    modelindex == ITEM_RED_FLAG_LEGACY
        || modelindex == ITEM_RED_FLAG_ETMAIN
        || model_path.to_ascii_lowercase().contains("redflag")
}

fn is_blue_flag_item(modelindex: i32, model_path: &str) -> bool {
    modelindex == ITEM_BLUE_FLAG_LEGACY
        || modelindex == ITEM_BLUE_FLAG_ETMAIN
        || model_path.to_ascii_lowercase().contains("blueflag")
}

fn apply_trigger_event_to_goals(goals: &mut ClassicMapGoals, ev: &BotTriggerEvent) {
    goals.apply_trigger_event(ev);
    match ev {
        BotTriggerEvent::ConstructibleBuilt { target_text, .. } => {
            for goal in &mut goals.goals {
                if let ClassicGoalKind::BuildConstructible { built, .. } = &mut goal.kind
                    && names_loosely_match(&goal.name, target_text)
                {
                    *built = true;
                }
            }
        }
        BotTriggerEvent::ConstructibleDestroyed { target_text, .. } => {
            for goal in &mut goals.goals {
                if let ClassicGoalKind::BuildConstructible { built, .. } = &mut goal.kind
                    && names_loosely_match(&goal.name, target_text)
                {
                    *built = false;
                }
            }
        }
        BotTriggerEvent::ObjectiveDestroyed { target_text, .. } => {
            for goal in &mut goals.goals {
                if !names_loosely_match(&goal.name, target_text) {
                    continue;
                }
                match &mut goal.kind {
                    ClassicGoalKind::PlantExplosive { destroyed, .. } => *destroyed = true,
                    ClassicGoalKind::BuildConstructible { built, .. } => *built = false,
                    _ => {}
                }
            }
        }
        BotTriggerEvent::CheckpointCaptured {
            target_text,
            team: Some(team),
            ..
        } => {
            let mut matched = false;
            for goal in &mut goals.goals {
                if let ClassicGoalKind::CheckpointFlag { owner, .. } = &mut goal.kind
                    && names_loosely_match(&goal.name, target_text)
                {
                    *owner = Some(*team);
                    matched = true;
                }
            }
            if !matched {
                // Single-checkpoint maps often announce `"Allies capture the Old City!"` where the
                // checkpoint entity targetname is `"oldcityflag"` or `"forward_spawn"`.
                let cp_count = goals
                    .goals
                    .iter()
                    .filter(|g| matches!(g.kind, ClassicGoalKind::CheckpointFlag { .. }))
                    .count();
                if cp_count == 1
                    && let Some(goal) = goals
                        .goals
                        .iter_mut()
                        .find(|g| matches!(g.kind, ClassicGoalKind::CheckpointFlag { .. }))
                    && let ClassicGoalKind::CheckpointFlag { owner, .. } = &mut goal.kind
                {
                    *owner = Some(*team);
                }
            }
        }
        BotTriggerEvent::MoverDamaged { target_text, .. } => {
            for goal in &mut goals.goals {
                if let ClassicGoalKind::EscortVehicle { damaged, .. } = &mut goal.kind
                    && (names_loosely_match(&goal.name, target_text)
                        || target_text.to_ascii_lowercase().contains("tank")
                        || target_text.to_ascii_lowercase().contains("truck"))
                {
                    *damaged = true;
                }
            }
        }
        BotTriggerEvent::MoverRepaired { target_text, .. } => {
            for goal in &mut goals.goals {
                if let ClassicGoalKind::EscortVehicle { damaged, .. } = &mut goal.kind
                    && (names_loosely_match(&goal.name, target_text)
                        || target_text.to_ascii_lowercase().contains("tank")
                        || target_text.to_ascii_lowercase().contains("truck"))
                {
                    *damaged = false;
                }
            }
        }
        BotTriggerEvent::FlagReturned { item_text, .. }
        | BotTriggerEvent::FlagCaptured { item_text, .. } => {
            let single_carryable = goals
                .goals
                .iter()
                .filter(|g| matches!(g.kind, ClassicGoalKind::CarryableFlag { .. }))
                .count()
                == 1;
            for goal in &mut goals.goals {
                if let ClassicGoalKind::CarryableFlag {
                    home_pos, state, ..
                } = &mut goal.kind
                    && (names_loosely_match(&goal.name, item_text) || single_carryable)
                {
                    *state = CarryableState::AtHome;
                    goal.pos = *home_pos;
                }
            }
        }
        _ => {}
    }
}

fn find_nearest_dynamite_goal_id(goals: &[ClassicGoal], dyn_pos: Vec3) -> u64 {
    let mut best: Option<(u64, f32)> = None;
    for goal in goals {
        let eligible = matches!(
            goal.kind,
            ClassicGoalKind::PlantExplosive {
                destroyed: false,
                ..
            } | ClassicGoalKind::BuildConstructible {
                built: true,
                destructible_when_built: true,
                ..
            }
        );
        if !eligible {
            continue;
        }
        let d = goal.pos.distance(dyn_pos);
        if d <= 256.0 && best.is_none_or(|(_, bd)| d < bd) {
            best = Some((goal.id, d));
        }
    }
    best.map_or(0, |(id, _)| id)
}

fn names_loosely_match(goal_name: &str, candidate: &str) -> bool {
    let a = normalize_identifier(goal_name);
    let b = normalize_identifier(candidate);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b || b.contains(&a) || a.contains(&b) {
        return true;
    }
    // Check significant word overlap (tokens >= 4 chars) for announcements like
    // `"Allies have destroyed the Old City Wall!"` vs `"old_city_wall"`.
    let a_tokens: Vec<&str> = a.split(' ').filter(|t| t.len() >= 4).collect();
    if a_tokens.is_empty() {
        return false;
    }
    let matched = a_tokens.iter().filter(|&&t| b.contains(t)).count();
    matched == a_tokens.len() || (a_tokens.len() >= 2 && matched >= 2)
}

fn normalize_identifier(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use etgold_bsp::{ENAV_FORMAT_VERSION, NAV_AREA_WALKABLE, NavPoly, NavTile, parse_entities};
    use etgold_net::PlayerState;
    use etgold_physics::{IbspCollisionWorld, PERS_TEAM, PmType, STAT_HEALTH};

    use super::*;
    use crate::bots::classic_modes::configstrings::CS_MULTI_SPAWNTARGETS;
    use crate::bots::classic_modes::discover_classic_goals;

    fn make_single_poly_navmesh(mins: Vec3, maxs: Vec3) -> EgwNavMesh {
        EgwNavMesh {
            version: ENAV_FORMAT_VERSION,
            origin_xy: [-2048.0, -2048.0],
            tile_size: 4096.0,
            grid_dims: [1, 1],
            agent_radius: 18.0,
            agent_height: 72.0,
            agent_crouch_height: 48.0,
            max_step_height: 18.0,
            world_mins: Vec3::splat(-2048.0),
            world_maxs: Vec3::splat(2048.0),
            tiles: vec![NavTile {
                tx: 0,
                ty: 0,
                mins,
                maxs,
                verts: vec![
                    Vec3::new(mins.x, mins.y, mins.z),
                    Vec3::new(maxs.x, mins.y, mins.z),
                    Vec3::new(maxs.x, maxs.y, mins.z),
                    Vec3::new(mins.x, maxs.y, mins.z),
                ],
                polys: vec![NavPoly {
                    verts: vec![0, 1, 2, 3],
                    mins,
                    maxs,
                    center: (mins + maxs) * 0.5,
                    normal: Vec3::Z,
                    area_flags: NAV_AREA_WALKABLE,
                    clearance_radius: 32.0,
                    first_link: 0,
                    link_count: 0,
                }],
                links: Vec::new(),
            }],
            offmesh_links: Vec::new(),
        }
    }

    fn make_shared_bmodel(
        entity_num: i32,
        modelindex: i32,
        linked: bool,
        solid: bool,
        mins: Vec3,
        maxs: Vec3,
    ) -> ObservedSharedEntity {
        let mut es = EntityState {
            number: entity_num,
            modelindex,
            solid: if solid { 0x00FF_FFFF } else { 0 },
            e_flags: if solid { 0 } else { EF_NONSOLID_BMODEL },
            ..EntityState::default()
        };
        es.pos.tr_base = (mins + maxs) * 0.5;
        ObservedSharedEntity {
            entity: es,
            linked,
            bmodel: true,
            contents: if solid { CONTENTS_SOLID } else { 0 },
            sv_flags: 0,
            absmin: mins,
            absmax: maxs,
            current_origin: (mins + maxs) * 0.5,
            current_angles: Vec3::ZERO,
            owner_num: 1023,
        }
    }

    #[test]
    fn inline_brush_correlation_toggles_dynamic_nav_gates_and_syncs_classic_goals() {
        let ent_str = concat!(
            "{\n\"classname\" \"worldspawn\"\n}\n",
            "{\n\"classname\" \"func_constructible\"\n\"scriptname\" \"river_bridge\"\n\
             \"model\" \"*5\"\n\"origin\" \"100 100 0\"\n\"spawnflags\" \"8\"\n}\n",
            "{\n\"classname\" \"func_explosive\"\n\"scriptname\" \"old_city_wall\"\n\
             \"model\" \"*6\"\n\"origin\" \"500 100 0\"\n}\n",
            "{\n\"classname\" \"script_mover\"\n\"scriptname\" \"tank\"\n\
             \"model\" \"*7\"\n\"origin\" \"0 0 0\"\n\"spawnflags\" \"2\"\n}\n",
            "{\n\"classname\" \"team_CTF_redflag\"\n\"targetname\" \"gold_crate\"\n\
             \"origin\" \"800 0 0\"\n}\n",
            "{\n\"classname\" \"team_WOLF_objective\"\n\"description\" \"Old City\"\n\
             \"origin\" \"400 0 0\"\n\"spawnflags\" \"1\"\n}\n",
        );
        let parsed = parse_entities(ent_str).expect("parse entities");
        let mut goals = discover_classic_goals(&parsed);
        let mut observer = ClassicWorldObserver::from_bsp_entities(&parsed);
        let mut dyn_nav = DynamicNavState::new();

        // Navmesh covering the bridge at (50..150, 50..150, -16..32).
        let bridge_mins = Vec3::new(50.0, 50.0, -16.0);
        let bridge_maxs = Vec3::new(150.0, 150.0, 32.0);
        let nav = make_single_poly_navmesh(bridge_mins, bridge_maxs);
        let poly = NavPolyRef::new(0, 0);

        // Tick 1: bridge unbuilt, wall intact, tank at (200, 0, 0).
        let wall_mins = Vec3::new(450.0, 50.0, -16.0);
        let wall_maxs = Vec3::new(550.0, 150.0, 64.0);
        let tank_mins = Vec3::new(150.0, -40.0, 0.0);
        let tank_maxs = Vec3::new(250.0, 40.0, 80.0);
        let shared_t1 = vec![
            make_shared_bmodel(100, 5, false, false, bridge_mins, bridge_maxs),
            make_shared_bmodel(101, 6, true, true, wall_mins, wall_maxs),
            make_shared_bmodel(102, 7, true, true, tank_mins, tank_maxs),
        ];

        observer.observe_frame(
            1_000,
            &shared_t1,
            &[],
            &[],
            Some(&nav),
            &mut dyn_nav,
            Some(&mut goals),
        );
        assert!(!dyn_nav.is_poly_passable(poly, BotTeam::Allies, false));
        assert!(!dyn_nav.is_poly_passable(poly, BotTeam::Axis, false));
        let gen1 = dyn_nav.generation();
        assert!(goals.goals.iter().any(|g| {
            g.name == "river_bridge"
                && matches!(
                    g.kind,
                    ClassicGoalKind::BuildConstructible { built: false, .. }
                )
        }));
        assert!(goals.goals.iter().any(|g| {
            g.name == "old_city_wall"
                && matches!(
                    g.kind,
                    ClassicGoalKind::PlantExplosive {
                        destroyed: false,
                        ..
                    }
                )
        }));
        assert!(goals.goals.iter().any(|g| {
            g.name == "tank"
                && matches!(g.kind, ClassicGoalKind::EscortVehicle { .. })
                && g.pos.distance(Vec3::new(200.0, 0.0, 40.0)) < 1.0
        }));

        // Tick 2: bridge gets built (solid), wall blows (unlinked), Allies steal gold & flip spawn!
        let mut carrier_ps = PlayerState {
            pm_type: PmType::Normal as i32,
            origin: Vec3::new(900.0, 50.0, 0.0),
            ..PlayerState::default()
        };
        carrier_ps.stats[STAT_HEALTH] = 100;
        carrier_ps.persistant[PERS_TEAM] = 2;
        carrier_ps.powerups[5] = 99_000; // PW_REDFLAG
        let carrier = BotPlayerObservation::from_player_state(
            3,
            false,
            carrier_ps,
            None,
            &IbspCollisionWorld::empty(),
        );
        observer.ingest_configstring(CS_MULTI_SPAWNTARGETS + 1, r"\s\Old City\t\2", 1_050);

        let shared_t2 = vec![
            make_shared_bmodel(100, 5, true, true, bridge_mins, bridge_maxs),
            make_shared_bmodel(101, 6, false, false, wall_mins, wall_maxs),
            make_shared_bmodel(102, 7, true, true, tank_mins, tank_maxs),
        ];
        observer.observe_frame(
            1_050,
            &shared_t2,
            &[carrier],
            &[],
            Some(&nav),
            &mut dyn_nav,
            Some(&mut goals),
        );

        // Dynamic nav gate flips within 1 tick and bumps generation.
        assert!(dyn_nav.is_poly_passable(poly, BotTeam::Allies, false));
        assert!(dyn_nav.is_poly_passable(poly, BotTeam::Axis, false));
        assert!(dyn_nav.generation() > gen1);

        // Bridge built, wall destroyed, gold carried by slot 3, forward spawn flipped to Allies!
        assert!(goals.goals.iter().any(|g| {
            g.name == "river_bridge"
                && matches!(
                    g.kind,
                    ClassicGoalKind::BuildConstructible { built: true, .. }
                )
        }));
        assert!(goals.goals.iter().any(|g| {
            g.name == "old_city_wall"
                && matches!(
                    g.kind,
                    ClassicGoalKind::PlantExplosive {
                        destroyed: true,
                        ..
                    }
                )
        }));
        assert!(goals.goals.iter().any(|g| {
            matches!(
                g.kind,
                ClassicGoalKind::CarryableFlag {
                    state: CarryableState::Carried {
                        carrier_slot: 3,
                        carrier_team: BotTeam::Allies,
                        ..
                    },
                    ..
                }
            )
        }));
        let old_city_spawn = goals
            .spawns
            .iter()
            .find(|s| s.name == "Old City")
            .expect("Old City spawn");
        assert_eq!(old_city_spawn.owner, BotTeam::Allies);
        assert_eq!(old_city_spawn.entity_index, 2);
        assert!(old_city_spawn.active);
    }
}
