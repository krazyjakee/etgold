//! Mod-agnostic Classic `qagame` World Observer (#217).
//!
//! Reconstructs live Classic gameplay state solely from ABI-stable engine surfaces (`EntityState`,
//! `entityShared_t`, BSP inline brush model correlation `*N`, configstrings, and
//! `G_SEND_SERVER_COMMAND`), toggling [`DynamicNavState`] gates and synchronizing
//! [`ClassicMapGoals`] within 1 tick without reading mod-private `gentity_t` fields.

use std::collections::{BTreeMap, HashMap};

use etgold_bsp::{BspEntity, EgwNavMesh, NavPolyRef, parse_vec3};
use etgold_net::EntityState;
use etgold_physics::{CONTENTS_PLAYERCLIP, CONTENTS_SOLID, EntityFlags};
use glam::Vec3;

use super::configstrings::ClassicConfigstringState;
use super::events::{BotTriggerBus, BotTriggerEvent};
use super::types::{ArmedDynamite, ClassicMapGoals};
use crate::bots::path::{BotTeam, DynamicNavState};
use crate::bots::runtime::BotPlayerObservation;
use crate::game_abi::SnapshotEntityEntry;

mod inline_models;
mod trigger_sync;

#[cfg(test)]
mod tests;

use inline_models::{classify_bsp_classname, infer_inline_entity_team};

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
    /// Last queried `(absmin, absmax)` for negative-cached models overlapping 0 nav polys; if a
    /// moving brush (e.g. `START_OPEN` door) later moves onto nav polys, the bounds change
    /// invalidates the negative cache entry.
    empty_bounds_by_model: HashMap<i32, (Vec3, Vec3)>,
}

#[derive(Debug, Clone)]
struct CachedInlineGoalMap {
    goals_signature: u64,
    goals_len: usize,
    goal_idx_by_model: HashMap<i32, Option<usize>>,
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
    inline_goal_cache: Option<CachedInlineGoalMap>,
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
            inline_goal_cache: None,
        }
    }

    /// Reset transient round state on `map_restart` while keeping the BSP inline-model index.
    pub fn reset_for_restart(&mut self) {
        self.configstrings.clear();
        self.trigger_bus.clear();
        self.last_frame_events.clear();
        self.initial_cs_synced = false;
        self.gate_poly_cache = None;
        self.inline_goal_cache = None;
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
}
