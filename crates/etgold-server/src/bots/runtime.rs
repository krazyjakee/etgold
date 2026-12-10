//! End-to-end runtime coordinator wiring all native Bot AI subsystems into
//! [`crate::DedicatedServer`].
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`).

mod observation;
mod passes;
mod step;
mod vfs_load;

use std::collections::{BTreeMap, HashMap};

use etgold_bsp::{EgwNavMesh, NavPolyRef};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_net::PlayerVehicleSeat;
use etgold_vfs::Vfs;
use glam::Vec3;

pub use observation::{
    BotFillMode, BotPlayerObservation, BotStepAction, BotTickBatch, BotWorldContext,
};
pub use vfs_load::{
    load_classic_bot_hints_from_vfs, load_navmesh_from_vfs, load_or_bake_bsp_navmesh_cached,
    load_or_bake_navmesh_from_vfs, navcache_path_for_map,
};

use super::BotManager;
use super::classes::{
    CovertOpsBrain, EngineerBrain, FieldOpsBrain, MedicBrain, SoldierBrain, choose_balanced_class,
    select_bot_loadout,
};
use super::classic_modes::{
    ArmedDynamite, BotTriggerEvent, ClassicActionDecision, ClassicGameMode, ClassicMapGoals,
    ClassicWorldObserver, EmplacementArcParams, EmplacementController, ObservedSharedEntity,
    discover_classic_goals,
};
use super::combat::BotAimController;
use super::lifecycle::{BotClass, BotConfig};
use super::locomotion::BotDifficulty;
use super::mg42::BotMg42Director;
use super::objectives::{
    BotObjectiveAssignment, EgwObjectiveAssignment, EgwObjectiveDirector, EgwObjectiveMap,
    TerritoryStrategicDirector,
};
use super::path::BotTeam;
use super::perception::{BotPerception, SensoryEvent};
use super::scheduler::{
    BotBudgetConfig, BotScheduler, BotSpatialGrid, BotVoiceThrottle, SectorPathCache, SpatialEntry,
    TeamBlackboard,
};
use super::squad::{
    BotFireteamState, DEFAULT_FIRETEAM_ORDER_DURATION_MS, FireteamOrder, HumanSquadRequest,
    VoiceChatLimiter, parse_human_chat_request, parse_human_voice_macro,
};
use super::vehicles::VehicleDriverState;
use crate::territory::{ExpandedFireteamManager, TerritoryEngine};
use vfs_load::{CachedOffMeshIndex, compute_team_roster_and_heavy, parse_fireteam_order_text};

/// Maximum number of queued sensory events kept between ticks.
const MAX_SENSORY_EVENTS: usize = 128;
/// Duration (ms) a bot prioritizes answering a human squad support request.
const HUMAN_ASSIST_DURATION_MS: i32 = 8_000;

/// How long (ms) after the foot step last owned the bot's destination the tactical pass keeps
/// off `agent.goal` (a few steering ticks of slack for scheduler round-robin gaps).
const FOOT_GOAL_HOLD_MS: i32 = 600;

/// Foot destinations at most this far away (Quake units) walk a direct path immediately instead
/// of waiting on the budgeted A* queue (final approach to a revive / build / pickup spot).
const FOOT_DIRECT_PATH_DIST: f32 = 192.0;

/// Bots only board a vehicle when their travel goal is at least this far away (Quake units).
const BOARD_MIN_GOAL_DIST: f32 = 2_500.0;

/// Maximum hull-surface distance (Quake units) a foot bot will walk off its path to claim an
/// unmanned vehicle (human-crewed vehicles allow a wider search radius).
pub(super) const UNMANNED_VEHICLE_BOARD_DIST: f32 = 520.0;

/// Maximum hull-surface distance (Quake units) a foot bot will walk to crew a human vehicle.
pub(super) const HUMAN_VEHICLE_BOARD_DIST: f32 = 750.0;

/// Minimum spacing (ms) between wall-detour probes for one stuck bot.
const WALL_DETOUR_INTERVAL_MS: i32 = 1_000;
/// Cadence (ms) for proactive wall lookahead probes before a bot hits a thin wall.
const PROACTIVE_WALL_PROBE_INTERVAL_MS: i32 = 500;

/// Per-bot stateful AI brains covering perception, aiming, class state machines, fireteams,
/// vehicles, emplacements, and active objective assignments.
#[derive(Debug, Clone)]
struct BotBrainState {
    perception: BotPerception,
    aim: BotAimController,
    medic: MedicBrain,
    field_ops: FieldOpsBrain,
    engineer: EngineerBrain,
    soldier: SoldierBrain,
    covert_ops: CovertOpsBrain,
    fireteam: BotFireteamState,
    vehicle_driver: VehicleDriverState,
    emplacement: EmplacementController,
    top_mg_cooling: bool,
    immobilized_ms: u32,
    prev_vehicle_pos: Option<Vec3>,
    /// `true` when the driver intentionally held position on the previous tick (Tank standoff or
    /// Transport Truck pickup pause) so `immobilized_ms` does not falsely bail out a healthy crew.
    last_vehicle_holding: bool,
    /// `true` while the driver was executing a reverse-unstuck or water-escape maneuver on the
    /// previous tick so backing away from a wall doesn't reset `immobilized_ms`.
    last_vehicle_reversing: bool,
    /// Vehicle seat the bot occupied on its last seated step (resets per-vehicle timers when the
    /// bot boards a different vehicle or seat).
    last_vehicle_seat: Option<PlayerVehicleSeat>,
    /// `(vehicle entity, until level ms)`: a vehicle the bot bailed out of, not re-boarded until
    /// the cooldown ends (an immobile car would otherwise trap the bot in a board/bail loop).
    bailed_vehicle: Option<(i32, i32)>,
    territory_assignment: Option<BotObjectiveAssignment>,
    objective_assignment: Option<EgwObjectiveAssignment>,
    classic_decision: Option<ClassicActionDecision>,
    reserved_goal_id: Option<u64>,
    /// Blackboard goal ID of the vehicle seat this foot bot currently reserved (`veh_seat:*`),
    /// preventing dozens of bots from abandoning objectives to mob the exact same open seat.
    reserved_vehicle_seat_goal: Option<(BotTeam, u64)>,
    pending_human_assist: Option<(Vec3, i32)>,
    last_spawn_cmd: Option<String>,
    last_health: i32,
    was_alive: bool,
    was_wounded: bool,
    last_damage_yaw: Option<f32>,
    last_damage_ms: i32,
    last_territory_cmd_ms: i32,
    /// Level time (ms) the foot step last drove the bot toward its own short-term destination
    /// (revive, build/plant, pickup, hazard escape, fireteam follow, human assist). While recent,
    /// the tactical pass leaves `agent.goal` / the navmesh path to the foot step.
    foot_goal_ms: i32,
    /// Level time (ms) of the last wall-detour probe (rate limit).
    last_detour_ms: i32,
    /// Level time (ms) of the last proactive wall lookahead probe.
    last_proactive_wall_ms: i32,
}

impl Default for BotBrainState {
    fn default() -> Self {
        Self {
            perception: BotPerception::new(),
            aim: BotAimController::new(),
            medic: MedicBrain::new(),
            field_ops: FieldOpsBrain::new(),
            engineer: EngineerBrain::new(),
            soldier: SoldierBrain::new(),
            covert_ops: CovertOpsBrain::new(),
            fireteam: BotFireteamState::default(),
            vehicle_driver: VehicleDriverState::new(),
            emplacement: EmplacementController::new(EmplacementArcParams::default()),
            top_mg_cooling: false,
            immobilized_ms: 0,
            prev_vehicle_pos: None,
            last_vehicle_holding: false,
            last_vehicle_reversing: false,
            last_vehicle_seat: None,
            bailed_vehicle: None,
            territory_assignment: None,
            objective_assignment: None,
            classic_decision: None,
            reserved_goal_id: None,
            reserved_vehicle_seat_goal: None,
            pending_human_assist: None,
            last_spawn_cmd: None,
            last_health: 100,
            was_alive: false,
            was_wounded: false,
            last_damage_yaw: None,
            last_damage_ms: i32::MIN / 2,
            last_territory_cmd_ms: i32::MIN / 2,
            foot_goal_ms: i32::MIN / 2,
            last_detour_ms: i32::MIN / 2,
            last_proactive_wall_ms: i32::MIN / 2,
        }
    }
}

/// Cached navmesh polygon sets belonging to each live dynamic bridge objective so steady-state
/// per-tick gating never re-scans the full navmesh.
#[derive(Debug, Clone)]
struct CachedBridgePolys {
    nav_ptr: usize,
    tile_count: usize,
    bridge_polys: Vec<Vec<NavPolyRef>>,
}

/// Unified server-side Bot AI runtime coordinating all bot subsystems inside
/// [`crate::DedicatedServer`].
#[derive(Debug)]
pub struct BotRuntime {
    pub manager: BotManager,
    pub scheduler: BotScheduler,
    pub blackboard: TeamBlackboard,
    pub sector_cache: SectorPathCache,
    pub spatial_grid: BotSpatialGrid,
    pub voice_throttle: BotVoiceThrottle,
    pub voice_limiter: VoiceChatLimiter,
    pub territory_director: TerritoryStrategicDirector,
    pub egw_objective_director: EgwObjectiveDirector,
    pub egw_objective_map: Option<EgwObjectiveMap>,
    pub classic_goals: Option<ClassicMapGoals>,
    pub classic_observer: Option<ClassicWorldObserver>,
    pub classic_mode: ClassicGameMode,
    pub fill_mode: BotFillMode,
    /// Optional Omni-Bot `MinBots` minimum bot count floor applied alongside `MinPlayers`.
    pub omnibot_min_bots: usize,
    /// `true` once `omni-bot.cfg` values have been applied to non-overridden bot settings.
    pub omnibot_cfg_applied: bool,
    /// Native MG42 gunner jobs (R4).
    pub mg42: BotMg42Director,
    brains: HashMap<usize, BotBrainState>,
    /// Level time (ms) until which passengers of a vehicle entity should dismount after the
    /// driver reached its frontline drop-off point.
    vehicle_dismount_until_ms: HashMap<i32, i32>,
    sensory_events: Vec<SensoryEvent>,
    pending_human_requests: Vec<(BotTeam, HumanSquadRequest)>,
    spatial_scratch: Vec<SpatialEntry>,
    offmesh_index: Option<CachedOffMeshIndex>,
    bridge_gate_cache: Option<CachedBridgePolys>,
    pub last_quota_check_ms: i32,
    pub quota_dirty: bool,
}

impl Default for BotRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl BotRuntime {
    /// Construct a fresh [`BotRuntime`] with default `bot_*` config and 128–256p budgets.
    #[must_use]
    pub fn new() -> Self {
        Self {
            manager: BotManager::new(BotConfig::default()),
            scheduler: BotScheduler::new(BotBudgetConfig::default()),
            blackboard: TeamBlackboard::new(),
            sector_cache: SectorPathCache::default(),
            spatial_grid: BotSpatialGrid::default(),
            voice_throttle: BotVoiceThrottle::default(),
            voice_limiter: VoiceChatLimiter::new(),
            territory_director: TerritoryStrategicDirector,
            egw_objective_director: EgwObjectiveDirector,
            egw_objective_map: None,
            classic_goals: None,
            classic_observer: None,
            classic_mode: ClassicGameMode::Objective,
            fill_mode: BotFillMode::MinPlayers,
            omnibot_min_bots: 0,
            omnibot_cfg_applied: false,
            mg42: BotMg42Director::default(),
            brains: HashMap::new(),
            vehicle_dismount_until_ms: HashMap::new(),
            sensory_events: Vec::new(),
            pending_human_requests: Vec::new(),
            spatial_scratch: Vec::with_capacity(64),
            offmesh_index: None,
            bridge_gate_cache: None,
            last_quota_check_ms: i32::MIN / 2,
            quota_dirty: true,
        }
    }

    /// Register all `bot_*` cvars (`lifecycle`, `scheduler`, plus `bot_skill` and
    /// `bot_fill_mode`).
    pub fn register_cvars(&self, cvars: &mut CvarRegistry) {
        self.manager.config.register_cvars(cvars);
        self.scheduler.config.register_cvars(cvars);
        let _ = cvars.register_i32(
            "bot_skill",
            self.manager.config.difficulty.as_i32(),
            CvarFlags::ARCHIVE,
        );
        let _ = cvars.register("bot_fill_mode", self.fill_mode.as_str(), CvarFlags::ARCHIVE);
    }

    /// Synchronize live bot & scheduler configs from `cvars` (including `bot_skill` alias and
    /// `bot_fill_mode`).
    pub fn sync_from_cvars(&mut self, cvars: &CvarRegistry) {
        let prev_diff = self.manager.config.difficulty;
        let prev_enable = self.manager.config.enable;
        let prev_min = self.manager.config.min_players;
        let prev_max = self.manager.config.max_bots;
        let prev_fill = self.fill_mode;

        self.manager.config.sync_from_cvars(cvars);
        self.scheduler.config.sync_from_cvars(cvars);

        // Support `bot_skill` as an alias for `bot_difficulty` when changed directly.
        if let Some(skill) = cvars.get_i32("bot_skill") {
            let skill_diff = BotDifficulty::from_i32(skill);
            if self.manager.config.difficulty == prev_diff && skill_diff != prev_diff {
                self.manager.config.difficulty = skill_diff;
            }
        }
        if let Some(fill_raw) = cvars.get_str("bot_fill_mode") {
            self.fill_mode = BotFillMode::parse(fill_raw);
        }

        if self.manager.config.enable != prev_enable
            || self.manager.config.min_players != prev_min
            || self.manager.config.max_bots != prev_max
            || self.fill_mode != prev_fill
        {
            self.quota_dirty = true;
        }
    }

    /// Reset transient per-map AI state, discover classic W:ET goals (+ optional `.bot.toml`
    /// hints) when not running Territory mode, and preserve active bot slots across map changes.
    pub fn on_map_change(
        &mut self,
        map_name: &str,
        entity_string: &str,
        gametype: i32,
        has_territory_engine: bool,
        vfs: &Vfs,
    ) {
        self.manager.on_map_change();
        self.scheduler.on_map_change();
        self.blackboard.clear();
        self.sector_cache.clear();
        self.spatial_grid.clear();
        self.voice_throttle.clear();
        self.sensory_events.clear();
        self.pending_human_requests.clear();
        self.mg42.clear();
        self.offmesh_index = None;
        self.bridge_gate_cache = None;
        self.vehicle_dismount_until_ms.clear();
        for brain in self.brains.values_mut() {
            *brain = BotBrainState::default();
        }
        self.classic_mode = ClassicGameMode::from_et_gametype(gametype);

        if has_territory_engine {
            self.classic_goals = None;
            self.classic_observer = None;
            self.egw_objective_map = None;
        } else {
            let hints = load_classic_bot_hints_from_vfs(vfs, map_name);
            let parsed_entities = etgold_bsp::parse_entities(entity_string).unwrap_or_default();
            let mut goals = discover_classic_goals(&parsed_entities);
            if let Some(ref hints) = hints {
                goals.apply_hints(hints);
            }
            goals.configure_blackboard_caps(&mut self.blackboard);
            self.classic_goals = Some(goals);
            self.classic_observer = Some(ClassicWorldObserver::from_bsp_entities(&parsed_entities));

            let mut obj_map = EgwObjectiveMap::from_entity_string(entity_string);
            if let Some(ref hints) = hints {
                obj_map.apply_hints(hints);
            }
            self.egw_objective_map = obj_map.has_objectives().then_some(obj_map);
        }
        self.quota_dirty = true;
    }

    /// Clear all native bot runtime state when entering a Classic map so ETGold's native bot
    /// logic stays completely inactive and `qagame`'s Omni-Bot handles Classic bots.
    pub fn reset_for_classic_map(&mut self) {
        self.manager.clear_bots();
        self.scheduler.on_map_change();
        self.blackboard.clear();
        self.sector_cache.clear();
        self.spatial_grid.clear();
        self.voice_throttle.clear();
        self.sensory_events.clear();
        self.pending_human_requests.clear();
        self.mg42.clear();
        self.offmesh_index = None;
        self.bridge_gate_cache = None;
        self.vehicle_dismount_until_ms.clear();
        self.brains.clear();
        self.egw_objective_map = None;
        self.classic_goals = None;
        self.classic_observer = None;
        self.quota_dirty = false;
    }

    /// Reset transient round state on `map_restart` while keeping map goals & bot roster intact.
    pub fn on_map_restart(&mut self) {
        self.manager.on_map_change();
        self.scheduler.on_map_change();
        self.blackboard.clear();
        self.sector_cache.clear();
        self.voice_throttle.clear();
        self.sensory_events.clear();
        self.pending_human_requests.clear();
        self.mg42.clear();
        self.offmesh_index = None;
        self.bridge_gate_cache = None;
        self.vehicle_dismount_until_ms.clear();
        for brain in self.brains.values_mut() {
            *brain = BotBrainState::default();
        }
        if let Some(obs) = self.classic_observer.as_mut() {
            obs.reset_for_restart();
        }
        if let Some(goals) = self.classic_goals.as_ref() {
            goals.configure_blackboard_caps(&mut self.blackboard);
        }
    }

    /// Seed the Classic World Observer from the server's full configstring table once after a map
    /// load or `map_restart`.
    pub fn sync_classic_configstrings_if_needed(&mut self, table: &BTreeMap<u16, String>) {
        if let Some(obs) = self.classic_observer.as_mut()
            && obs.needs_initial_configstring_sync()
        {
            obs.sync_all_configstrings(table);
        }
    }

    /// Ingest a runtime `G_SET_CONFIGSTRING` update into the Classic World Observer.
    pub fn ingest_classic_configstring(&mut self, index: u16, value: &str, level_time_ms: i32) {
        if let Some(obs) = self.classic_observer.as_mut() {
            obs.ingest_configstring(index, value, level_time_ms);
        }
    }

    /// Ingest a `G_SEND_SERVER_COMMAND` string into the Classic World Observer trigger bus.
    pub fn ingest_classic_server_command(&mut self, raw_cmd: &str, level_time_ms: i32) {
        if let Some(obs) = self.classic_observer.as_mut() {
            obs.ingest_server_command(raw_cmd, level_time_ms);
        }
    }

    /// Run one frame of the mod-agnostic Classic World Observer (#217): correlate inline `*N`
    /// brush models, toggle [`crate::bots::DynamicNavState`] gates, drain typed trigger events,
    /// and synchronize live gameplay state into [`ClassicMapGoals`].
    pub fn observe_classic_world(
        &mut self,
        level_time_ms: i32,
        shared_entities: &[ObservedSharedEntity],
        players: &[BotPlayerObservation],
        armed_dynamite: &[ArmedDynamite],
        navmesh: Option<&EgwNavMesh>,
    ) {
        let Some(observer) = self.classic_observer.as_mut() else {
            return;
        };
        let events = observer.observe_frame(
            level_time_ms,
            shared_entities,
            players,
            armed_dynamite,
            navmesh,
            &mut self.manager.dynamic_nav,
            self.classic_goals.as_mut(),
        );
        for ev in events {
            if let BotTriggerEvent::HumanChatRequest {
                sender_slot: Some(slot),
                is_voice,
                text,
                level_time_ms: ev_time,
                ..
            } = ev
                && let Some(p) = players.iter().find(|p| p.slot_idx == slot && !p.is_bot)
                && matches!(p.team, BotTeam::Axis | BotTeam::Allies)
            {
                self.on_human_team_message(is_voice, slot, p.team, p.origin, &text, ev_time, None);
            }
        }
    }

    /// Ensure per-bot brain state exists for newly registered `slot_idx`.
    pub fn on_bot_added(&mut self, slot_idx: usize) {
        self.brains.entry(slot_idx).or_default();
    }

    /// Clean up all per-bot state across manager, scheduler, blackboard, voice limiter, and brains.
    pub fn on_bot_removed(&mut self, slot_idx: usize) {
        self.manager.remove_bot_slot(slot_idx);
        self.scheduler.remove_bot(slot_idx);
        self.blackboard.release_all_for_bot(slot_idx);
        self.voice_limiter.forget_bot(slot_idx);
        self.brains.remove(&slot_idx);
        self.mg42.forget_bot(slot_idx);
    }

    /// Release any vehicle-seat reservation currently held by `slot` on [`Self::blackboard`].
    pub(super) fn release_vehicle_seat_reservation(&mut self, slot: usize) {
        if let Some((team, gid)) = self
            .brains
            .get_mut(&slot)
            .and_then(|b| b.reserved_vehicle_seat_goal.take())
        {
            self.blackboard.release(team, slot, gid);
        }
    }

    /// Returns the bot's primary tactical travel goal (territory, EGW objective, or classic goal).
    pub(super) fn bot_travel_goal(&self, slot: usize) -> Option<Vec3> {
        self.brains.get(&slot).and_then(|b| {
            b.territory_assignment
                .as_ref()
                .map(|a| vfs_load::directive_target_pos(&a.directive))
                .or_else(|| {
                    b.objective_assignment
                        .as_ref()
                        .map(|a| a.directive.target_pos())
                })
                .or_else(|| b.classic_decision.map(|d| d.target_pos))
        })
    }

    /// Returns `true` when `decision` is a convenient vehicle boarding opportunity for `slot`
    /// heading toward `travel_goal` — preventing bots from wandering off-road across the map
    /// toward distant unmanned vehicles or hopping into bot-driven rides heading the wrong way.
    pub(super) fn is_convenient_vehicle_board(
        &self,
        origin: Vec3,
        travel_goal: Option<Vec3>,
        decision: &super::vehicles::VehicleBoardDecision,
        vehicles: &[super::vehicles::BotVehicleSnapshot],
    ) -> bool {
        let Some(veh) = vehicles
            .iter()
            .find(|v| v.entity_num == decision.vehicle_entity)
        else {
            return false;
        };
        let surf_dist = origin.distance(decision.approach_pos);
        if veh.has_human_crew() {
            return surf_dist <= HUMAN_VEHICLE_BOARD_DIST;
        }
        match decision.role {
            etgold_physics::SeatRole::Driver | etgold_physics::SeatRole::DriverGunner => {
                surf_dist <= UNMANNED_VEHICLE_BOARD_DIST
            }
            etgold_physics::SeatRole::Gunner => surf_dist <= UNMANNED_VEHICLE_BOARD_DIST,
            etgold_physics::SeatRole::Passenger => {
                // Only hop into a bot-driven passenger seat when it is close AND the bot driver's
                // destination lies roughly in the same direction as our own objective.
                let Some(bot_goal) = travel_goal else {
                    return false;
                };
                let Some(driver) = veh.seats.first().and_then(|s| *s) else {
                    return false;
                };
                if driver.is_human {
                    return surf_dist <= HUMAN_VEHICLE_BOARD_DIST;
                }
                let Ok(driver_slot) = usize::try_from(driver.client_num) else {
                    return false;
                };
                let Some(driver_goal) = self.bot_travel_goal(driver_slot) else {
                    return false;
                };
                let veh_pos = veh.move_state.origin;
                let driver_dir = (driver_goal - veh_pos).truncate().normalize_or_zero();
                let bot_dir = (bot_goal - origin).truncate().normalize_or_zero();
                driver_dir != glam::Vec2::ZERO
                    && bot_dir != glam::Vec2::ZERO
                    && driver_dir.dot(bot_dir) >= 0.35
            }
        }
    }

    /// Record a sensory event (gunfire, explosion, footstep, incoming damage) for perception.
    pub fn record_sensory_event(&mut self, event: SensoryEvent) {
        if self.sensory_events.len() < MAX_SENSORY_EVENTS {
            self.sensory_events.push(event);
        }
    }

    /// Synchronize [`BotManager::dynamic_nav`] bridge gates with live `effect "bridge"` objectives
    /// (e.g. `millford_bridge`, `assault_footbridge_*`). Polygons overlapping each bridge span are
    /// cached once per loaded navmesh, so steady-state updates only toggle changed states.
    pub fn sync_dynamic_bridges(
        &mut self,
        nav: &EgwNavMesh,
        bridges: &[crate::objectives::BotDynamicBridge],
    ) {
        if bridges.is_empty() {
            return;
        }
        let nav_ptr = std::ptr::from_ref(nav) as usize;
        let tile_count = nav.tiles.len();
        let stale = self.bridge_gate_cache.as_ref().is_none_or(|c| {
            c.nav_ptr != nav_ptr
                || c.tile_count != tile_count
                || c.bridge_polys.len() != bridges.len()
        });
        if stale {
            let mut bridge_polys = Vec::with_capacity(bridges.len());
            for bridge in bridges {
                let mut polys = Vec::new();
                if let Some((bmins, bmaxs)) = bridge.world_aabb() {
                    let pad = Vec3::new(16.0, 16.0, 32.0);
                    let qmins = bmins - pad;
                    let qmaxs = bmaxs + pad;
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
                            {
                                continue;
                            }
                            if bridge.overlaps_deck_poly(poly.mins, poly.maxs, poly.center)
                                && let Ok(poly_u16) = u16::try_from(poly_idx)
                            {
                                polys.push(NavPolyRef::new(tile_u16, poly_u16));
                            }
                        }
                    }
                }
                bridge_polys.push(polys);
            }
            self.bridge_gate_cache = Some(CachedBridgePolys {
                nav_ptr,
                tile_count,
                bridge_polys,
            });
        }
        if let Some(cache) = self.bridge_gate_cache.as_ref() {
            for (polys, bridge) in cache.bridge_polys.iter().zip(bridges) {
                for &poly_ref in polys {
                    self.manager
                        .dynamic_nav
                        .set_bridge_built(poly_ref, bridge.built);
                }
            }
        }
    }

    /// Record a human `vsay_team`, `say_team`, `vsay_buddy`, or `say_buddy` command for bot squad
    /// response & fireteam orders.
    #[allow(clippy::too_many_arguments)]
    pub fn on_human_team_message(
        &mut self,
        is_vsay: bool,
        sender_slot: usize,
        sender_team: BotTeam,
        sender_pos: Vec3,
        text: &str,
        level_time_ms: i32,
        fireteams: Option<&ExpandedFireteamManager>,
    ) {
        let sender_cid = sender_slot as i32;
        let parsed = if is_vsay {
            parse_human_voice_macro(text, sender_cid, sender_pos)
        } else {
            parse_human_chat_request(text, sender_cid, sender_pos)
        };
        if let Some(req) = parsed
            && self.pending_human_requests.len() < 32
        {
            self.pending_human_requests.push((sender_team, req));
        }

        // Route Fireteam leader orders when the human leads a native fireteam containing bots.
        if let Some(fireteams) = fireteams
            && let Some(ft) = fireteams.fireteam_of(sender_cid)
            && ft.leader_client_num == sender_cid
            && let Some(order) = parse_fireteam_order_text(text, sender_pos)
        {
            for &member in &ft.members {
                if member != sender_cid
                    && let Ok(slot) = usize::try_from(member)
                    && let Some(brain) = self.brains.get_mut(&slot)
                    && brain.fireteam.fireteam_id == Some(ft.id)
                {
                    let duration =
                        if matches!(order, FireteamOrder::FollowMe | FireteamOrder::Release) {
                            0
                        } else {
                            DEFAULT_FIRETEAM_ORDER_DURATION_MS
                        };
                    brain.fireteam.issue_order(order, level_time_ms, duration);
                }
            }
        }
    }

    /// Sync bot fireteam tracking after a human invites/adds a bot to a native fireteam.
    pub fn on_bot_joined_fireteam(
        &mut self,
        bot_slot: usize,
        fireteam_id: u16,
        leader_cid: i32,
        level_time_ms: i32,
    ) {
        let brain = self.brains.entry(bot_slot).or_default();
        brain.fireteam.fireteam_id = Some(fireteam_id);
        brain.fireteam.human_leader_client_num = Some(leader_cid);
        brain.fireteam.active_order = FireteamOrder::FollowMe;
        brain.fireteam.order_issued_ms = level_time_ms;
        brain.fireteam.order_expiry_ms = 0;
    }

    /// Clear bot fireteam tracking when a bot is kicked or its fireteam is disbanded.
    pub fn on_bot_left_fireteam(&mut self, bot_slot: usize) {
        if let Some(brain) = self.brains.get_mut(&bot_slot) {
            brain.fireteam = BotFireteamState::default();
        }
    }

    /// Pick a team-balanced class and loadout for an auto-backfilled bot accounting for both human
    /// and existing bot teammates.
    #[must_use]
    pub fn select_balanced_class_and_loadout(
        &self,
        team: BotTeam,
        players: &[BotPlayerObservation],
        has_vehicles: bool,
    ) -> (BotClass, u8, u8) {
        let (roster, heavy, team_size) = compute_team_roster_and_heavy(team, players);
        let class = choose_balanced_class(&roster);
        let loadout = select_bot_loadout(
            team,
            class,
            &heavy,
            team_size.saturating_add(1),
            false,
            false,
            has_vehicles,
            false,
        );
        (class, loadout.primary_weapon, loadout.secondary_weapon)
    }

    /// Short `bot_status` label for a seated bot's vehicle-driving state: immobilized timer,
    /// driver stall / reverse-unstuck timers, and the last vehicle anchor position.
    #[must_use]
    pub fn debug_vehicle_label(&self, slot: usize) -> String {
        let Some(brain) = self.brains.get(&slot) else {
            return String::new();
        };
        let anchor = brain
            .prev_vehicle_pos
            .map_or_else(|| "-".to_owned(), |p| format!("({:.0},{:.0})", p.x, p.y));
        format!(
            " imm={} stall={} rev={} anchor={anchor}",
            brain.immobilized_ms,
            brain.vehicle_driver.stalled_ms(),
            brain.vehicle_driver.reverse_remaining_ms()
        )
    }

    /// Short `bot_status` label for a bot's current tactical job (MG42 gunner job, territory
    /// directive + region, objective-mode directive, or classic goal), e.g. `CapturePoint@r4`.
    #[must_use]
    pub fn debug_job_label(&self, slot: usize) -> String {
        if let Some(gun) = self.mg42.job_gun(slot) {
            return format!("Mg42Job@{gun}");
        }
        let Some(brain) = self.brains.get(&slot) else {
            return "-".to_owned();
        };
        if let Some(assign) = brain.territory_assignment.as_ref() {
            let kind = format!("{:?}", assign.directive);
            let kind = kind.split([' ', '{', '(']).next().unwrap_or("?").to_owned();
            return format!("{kind}@r{}", assign.region_index);
        }
        if let Some(assign) = brain.objective_assignment.as_ref() {
            return format!(
                "{}@{}",
                assign.directive.label_prefix(),
                assign.directive.target_label()
            );
        }
        brain
            .classic_decision
            .map_or_else(|| "-".to_owned(), |d| format!("{:?}", d.action))
    }

    /// Run one full scheduled Bot AI tick across all active bots.
    pub fn step_tick(
        &mut self,
        ctx: &BotWorldContext<'_>,
        mut territory_engine: Option<&mut TerritoryEngine>,
        mut standalone_fireteams: Option<&mut ExpandedFireteamManager>,
    ) -> BotTickBatch {
        let active_bots: Vec<usize> = self.manager.agents().map(|a| a.client_num).collect();
        if active_bots.is_empty() {
            self.sensory_events.clear();
            self.pending_human_requests.clear();
            return BotTickBatch::default();
        }

        self.scheduler.config.sv_fps = ctx.sv_fps.clamp(10, 120);
        let plan = self
            .scheduler
            .begin_tick(ctx.tick, ctx.human_count, &active_bots);
        if plan.hibernating {
            self.sensory_events.clear();
            self.pending_human_requests.clear();
            return BotTickBatch {
                hibernating: true,
                actions: Vec::new(),
                fireteams_changed: false,
            };
        }

        let now_u64 = ctx.level_time_ms.max(0) as u64;
        if ctx.tick.is_multiple_of(20) {
            self.blackboard.prune_expired_delays(now_u64);
        }

        let mut player_by_slot: HashMap<usize, usize> = HashMap::with_capacity(ctx.players.len());
        for (idx, p) in ctx.players.iter().enumerate() {
            player_by_slot.insert(p.slot_idx, idx);
        }

        self.rebuild_spatial_grid(ctx);

        let mut fireteams_changed = false;
        if plan.run_strategic {
            if let Some(engine) = territory_engine.as_deref_mut() {
                self.run_territory_strategic_pass(ctx, engine, &player_by_slot);
                fireteams_changed = self.sync_bot_fireteams(ctx, &mut engine.fireteams);
            } else {
                if let Some(goals) = self.classic_goals.as_mut()
                    && (self.classic_observer.is_none()
                        || goals.armed_dynamite.len() != ctx.armed_dynamite.len())
                {
                    goals.armed_dynamite.clear();
                    goals.armed_dynamite.extend_from_slice(ctx.armed_dynamite);
                }
                if self.egw_objective_map.is_some() {
                    self.run_egw_objective_strategic_pass(ctx, &player_by_slot);
                }
                if let Some(fireteams) = standalone_fireteams.as_deref_mut() {
                    fireteams_changed = self.sync_bot_fireteams(ctx, fireteams);
                }
            }
        }

        let mut extra_commands: HashMap<usize, Vec<String>> = HashMap::new();
        self.process_human_requests(ctx, &player_by_slot, &mut extra_commands);
        self.run_perception_pass(
            ctx,
            &plan.perception_bots,
            &player_by_slot,
            &mut extra_commands,
        );

        let engine_ref = territory_engine.as_deref();
        let fireteams_ref = engine_ref
            .map(|e| &e.fireteams)
            .or(standalone_fireteams.as_deref());
        self.run_tactical_and_path_pass(
            ctx,
            &plan.tactical_bots,
            &player_by_slot,
            engine_ref,
            &mut extra_commands,
        );

        let mut actions = Vec::with_capacity(plan.steering_bots.len());
        for &slot in &plan.steering_bots {
            let Some(&p_idx) = player_by_slot.get(&slot) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            if let Some(mut action) =
                self.step_single_bot(slot, obs, ctx, &player_by_slot, engine_ref, fireteams_ref)
            {
                if let Some(cmds) = extra_commands.remove(&slot) {
                    action.client_commands.extend(cmds);
                }
                actions.push(action);
            }
        }

        self.sensory_events.clear();
        BotTickBatch {
            hibernating: false,
            actions,
            fireteams_changed,
        }
    }
}
