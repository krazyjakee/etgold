//! End-to-end runtime coordinator wiring all native Bot AI subsystems into
//! [`crate::DedicatedServer`].
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`).

mod debug_report;
mod lifecycle;
mod map_ai;
mod motion;
mod observation;
mod passes;
mod script_probe;
mod step;
#[cfg(test)]
mod tests;
mod vfs_load;

use std::collections::{BTreeMap, HashMap, VecDeque};

use etgold_bsp::{EgwNavMesh, NavPolyRef};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_net::PlayerVehicleSeat;
use glam::Vec3;

pub use debug_report::BotDebugFlags;
pub use observation::{
    BotFillMode, BotPlayerObservation, BotStepAction, BotTickBatch, BotWorldContext,
};
pub use vfs_load::{
    load_navmesh_from_vfs, load_or_bake_bsp_navmesh_cached, load_or_bake_navmesh_from_vfs,
    navcache_path_for_map,
};

use super::BotManager;
use super::classes::{
    AmmoAllyInfo, ClassManager, CovertOpsBrain, EngineerBrain, FieldOpsBrain, MedicAllyInfo,
    MedicBrain, SoldierBrain, StageObjectiveDemand,
};
use super::classic_modes::{
    ClassicActionDecision, ClassicGameMode, ClassicMapGoals, ClassicWorldObserver,
    EmplacementArcParams, EmplacementController,
};
use super::combat::BotAimController;
use super::lifecycle::{BotClass, BotConfig};
use super::locomotion::{BotDifficulty, BotMoveSkill};
use super::mg42::BotMg42Director;
use super::mod_compat::{EtModKind, ModBotCompat};
use super::objectives::{
    BotObjectiveAssignment, EgwObjectiveAssignment, EgwObjectiveDirector, EgwObjectiveMap,
    TerritoryStrategicDirector,
};
use super::path::BotTeam;
use super::perception::{BotPerception, SensoryEvent, WorldHazard};
use super::scheduler::{
    BotBudgetConfig, BotScheduler, BotSpatialGrid, BotVoiceThrottle, SectorPathCache, SpatialEntry,
    TeamBlackboard,
};
use super::squad::{
    BotFireteamState, DEFAULT_FIRETEAM_ORDER_DURATION_MS, FireteamOrder, HumanSquadRequest,
    VoiceChatLimiter, WorldPickup, parse_human_chat_request, parse_human_voice_macro,
};
use super::vehicles::{BotVehicleSnapshot, VehicleDriverState};
use super::weapon_restrictions::{RestrictedHeavyCounts, WeaponRestrictions};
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

/// Dense `O(1)` slot-to-player-index lookup table backed by a `[u32; NATIVE_MAX_CLIENTS]` array
/// (512 bytes, zero hashing or heap allocation in normal 128-slot matches, with a tiny overflow
/// fallback for synthetic out-of-range test slots).
#[derive(Debug, Clone)]
pub(super) struct SlotIndexMap {
    dense: [u32; crate::config::NATIVE_MAX_CLIENTS],
    overflow: Vec<(usize, usize)>,
}

impl Default for SlotIndexMap {
    fn default() -> Self {
        Self {
            dense: [u32::MAX; crate::config::NATIVE_MAX_CLIENTS],
            overflow: Vec::new(),
        }
    }
}

impl SlotIndexMap {
    #[inline]
    pub(super) fn clear(&mut self) {
        self.dense.fill(u32::MAX);
        self.overflow.clear();
    }

    #[inline]
    pub(super) fn insert(&mut self, slot: usize, idx: usize) {
        if let Some(entry) = self.dense.get_mut(slot) {
            *entry = idx as u32;
        } else if let Some((_, existing)) = self.overflow.iter_mut().find(|(s, _)| *s == slot) {
            *existing = idx;
        } else {
            self.overflow.push((slot, idx));
        }
    }

    #[inline]
    pub(super) fn get(&self, slot: usize) -> Option<usize> {
        if let Some(&entry) = self.dense.get(slot) {
            return (entry != u32::MAX).then_some(entry as usize);
        }
        self.overflow
            .iter()
            .find_map(|&(s, idx)| (s == slot).then_some(idx))
    }
}

/// Precomputed per-team ally slices & reusable per-bot scratch buffers refreshed once per tick
/// in [`BotRuntime::step_tick`] so foot combat and class brains never allocate per-bot `O(P)`
/// `Vec`s.
#[derive(Debug, Default)]
pub(super) struct TickAllyScratch {
    /// Alive players per team (`[0]` = Axis, `[1]` = Allies): `(slot_idx, origin, ammo_fraction)`.
    alive_by_team: [Vec<(usize, Vec3, f32)>; 2],
    /// Alive or wounded players per team (`[0]` = Axis, `[1]` = Allies) for Medic queries.
    assist_by_team: [Vec<MedicAllyInfo>; 2],
    /// Reusable per-bot scratch for `MedicTickInput::allies`.
    pub(super) medic_allies: Vec<MedicAllyInfo>,
    /// Reusable per-bot scratch for `FieldOpsTickInput::allies`.
    pub(super) ammo_allies: Vec<AmmoAllyInfo>,
    /// Reusable per-bot scratch for `friendly_positions` (used by Field Ops and FF combat aim).
    pub(super) friendly_positions: Vec<Vec3>,
}

impl TickAllyScratch {
    pub(super) fn populate(&mut self, players: &[BotPlayerObservation]) {
        for v in &mut self.alive_by_team {
            v.clear();
        }
        for v in &mut self.assist_by_team {
            v.clear();
        }
        for p in players {
            let Some(ti) = p.team.team_index() else {
                continue;
            };
            if p.alive {
                self.alive_by_team[ti].push((p.slot_idx, p.origin, p.ammo_fraction));
            }
            if p.alive || p.wounded {
                self.assist_by_team[ti].push(MedicAllyInfo {
                    entity_id: p.slot_idx as i32,
                    pos: p.origin,
                    health: p.health,
                    max_health: p.max_health,
                    is_downed: p.wounded,
                });
            }
        }
    }

    #[inline]
    pub(super) fn fill_friendly_positions(&mut self, team: BotTeam, exclude_slot: usize) {
        self.friendly_positions.clear();
        let Some(ti) = team.team_index() else {
            return;
        };
        for &(slot_idx, origin, _) in &self.alive_by_team[ti] {
            if slot_idx != exclude_slot {
                self.friendly_positions.push(origin);
            }
        }
    }

    #[inline]
    pub(super) fn fill_medic_allies(
        &mut self,
        team: BotTeam,
        exclude_slot: usize,
        mut can_assist: impl FnMut(i32) -> bool,
    ) {
        self.medic_allies.clear();
        let Some(ti) = team.team_index() else {
            return;
        };
        let exclude_id = exclude_slot as i32;
        for &ally in &self.assist_by_team[ti] {
            if ally.entity_id != exclude_id && can_assist(ally.entity_id) {
                self.medic_allies.push(ally);
            }
        }
    }

    #[inline]
    pub(super) fn fill_field_ops_allies(&mut self, team: BotTeam, exclude_slot: usize) {
        self.ammo_allies.clear();
        self.friendly_positions.clear();
        let Some(ti) = team.team_index() else {
            return;
        };
        for &(slot_idx, origin, ammo_fraction) in &self.alive_by_team[ti] {
            if slot_idx == exclude_slot {
                continue;
            }
            self.ammo_allies.push(AmmoAllyInfo {
                entity_id: slot_idx as i32,
                pos: origin,
                needs_ammo: ammo_fraction < 0.35,
                requested_ammo: false,
            });
            self.friendly_positions.push(origin);
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum AssistTarget {
    Support(Vec3),
    Escort(usize),
}

/// Per-bot stateful AI brains covering perception, aiming, class state machines, fireteams,
/// vehicles, emplacements, and active objective assignments.
#[derive(Debug, Clone)]
struct BotBrainState {
    motion: motion::FootMotion,
    perception: BotPerception,
    sensory_cursor: u64,
    pending_class: Option<BotClass>,
    deployment_target: Option<Vec3>,
    aim: BotAimController,
    medic: MedicBrain,
    field_ops: FieldOpsBrain,
    engineer: EngineerBrain,
    soldier: SoldierBrain,
    covert_ops: CovertOpsBrain,
    fireteam: BotFireteamState,
    formation: Option<step::Formation>,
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
    /// Track displacement across replans, including paths that end short of the goal.
    foot_anchor: Option<(Vec3, i32)>,
    /// Longer window for bots circling a failed approach across multiple replans.
    approach_anchor: Option<(Vec3, i32)>,
    /// Grounded escape destination and deadline while leaving a failed EGW approach.
    foot_escape: Option<(Vec3, i32)>,
    resupply_retry_ms: i32,
    reserved_goal_id: Option<u64>,
    /// Blackboard goal ID of the vehicle seat this foot bot currently reserved (`veh_seat:*`),
    /// preventing dozens of bots from abandoning objectives to mob the exact same open seat.
    reserved_vehicle_seat_goal: Option<(BotTeam, u64)>,
    pending_human_assist: Option<(AssistTarget, i32)>,
    last_spawn_cmd: Option<String>,
    last_health: i32,
    was_alive: bool,
    was_wounded: bool,
    requests: step::SupportRequests,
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
            motion: motion::FootMotion::default(),
            perception: BotPerception::new(),
            sensory_cursor: 0,
            pending_class: None,
            deployment_target: None,
            aim: BotAimController::new(),
            medic: MedicBrain::new(),
            field_ops: FieldOpsBrain::new(),
            engineer: EngineerBrain::new(),
            soldier: SoldierBrain::new(),
            covert_ops: CovertOpsBrain::new(),
            fireteam: BotFireteamState::default(),
            formation: None,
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
            foot_anchor: None,
            approach_anchor: None,
            foot_escape: None,
            resupply_retry_ms: 0,
            reserved_goal_id: None,
            reserved_vehicle_seat_goal: None,
            pending_human_assist: None,
            last_spawn_cmd: None,
            last_health: 100,
            was_alive: false,
            was_wounded: false,
            requests: Default::default(),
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

/// Summary of loaded and discovered bot map scripts / goal tables for `bot show_scripts`,
/// `bot show_routes`, and `bot reload_scripts`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BotScriptSummary {
    pub map_name: String,
    pub bot_toml_path: Option<String>,
    pub bot_toml_spots: usize,
    pub bot_toml_stages: usize,
    pub bot_toml_triggers: usize,
    pub goals_gm_path: Option<String>,
    pub goals_gm_imported: usize,
    pub goals_gm_updated: usize,
    pub goals_gm_routes: usize,
    pub goals_gm_branches: usize,
    pub map_script_path: Option<String>,
    pub map_gm_path: Option<String>,
    pub way_path: Option<String>,
    pub waypoint_count: usize,
    pub gm_running: bool,
    pub gm_triggers: usize,
    pub stage_index: u32,
    pub navlinks_override_path: Option<String>,
    pub navlinks_override_count: usize,
    /// Route node names discovered from `_goals.gm` or authored via `bot goal_create ROUTE`.
    pub loaded_route_nodes: Vec<String>,
    /// Top-level `MapRoutes` `(goal_pattern, [(route_node, weight)])` loaded from `_goals.gm`.
    pub loaded_goal_routes: Vec<(String, Vec<(String, f32)>)>,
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
    map_ai: map_ai::MapAi,
    pub fill_mode: BotFillMode,
    /// Optional Omni-Bot `MinBots` minimum bot count floor applied alongside `MinPlayers`.
    pub omnibot_min_bots: usize,
    /// `true` once `omni-bot.cfg` values have been applied to non-overridden bot settings.
    pub omnibot_cfg_applied: bool,
    /// `true` when bot AI thinking & movement are paused via `bot pause 1` / `bot_pause 1`
    /// while keeping bot client slots connected.
    pub bots_paused: bool,
    /// Automatic Axis/Allies team balancing toggle controlled by `bot balanceteams <0|1>`.
    pub balance_teams: bool,
    /// Optional per-team bot cap controlled by `bot maxbotsperteam <n|-1>`.
    pub max_bots_per_team: Option<usize>,
    /// Omni-Bot-compatible per-team min/max class quota manager (`bot minclass` / `bot maxclass`).
    pub class_manager: ClassManager,
    /// Server-wide & per-team weapon restriction policy (`bot weapon_restrict`).
    pub weapon_restrictions: WeaponRestrictions,
    /// Per-bot diagnostic flags toggled by `bot debugbot <target> <mode>`.
    pub debug_bot_flags: BTreeMap<usize, BotDebugFlags>,
    /// Loaded/discovered map script and goal-table summary (`bot show_scripts` / `reload_scripts`).
    pub active_script_summary: BotScriptSummary,
    /// Native MG42 gunner jobs (R4).
    pub mg42: BotMg42Director,
    brains: HashMap<usize, BotBrainState>,
    /// Level time (ms) until which passengers of a vehicle entity should dismount after the
    /// driver reached its frontline drop-off point.
    vehicle_dismount_until_ms: HashMap<i32, i32>,
    sensory_events: VecDeque<SensoryEvent>,
    sensory_sequence: u64,
    pending_human_requests: Vec<(BotTeam, HumanSquadRequest)>,
    spatial_scratch: Vec<SpatialEntry>,
    active_bots_scratch: Vec<usize>,
    player_by_slot_scratch: SlotIndexMap,
    los_requests_scratch: Vec<(usize, usize)>,
    max_hazard_radius: f32,
    max_vehicle_hull_radius: f32,
    foot_hazards_scratch: Vec<WorldHazard>,
    foot_pickups_scratch: Vec<WorldPickup>,
    foot_vehicles_scratch: Vec<BotVehicleSnapshot>,
    tick_scratch: TickAllyScratch,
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
            map_ai: map_ai::MapAi::default(),
            fill_mode: BotFillMode::MinPlayers,
            omnibot_min_bots: 0,
            omnibot_cfg_applied: false,
            bots_paused: false,
            balance_teams: true,
            max_bots_per_team: None,
            class_manager: ClassManager::new(),
            weapon_restrictions: WeaponRestrictions::new(),
            debug_bot_flags: BTreeMap::new(),
            active_script_summary: BotScriptSummary::default(),
            mg42: BotMg42Director::default(),
            brains: HashMap::new(),
            vehicle_dismount_until_ms: HashMap::new(),
            sensory_events: VecDeque::with_capacity(MAX_SENSORY_EVENTS),
            sensory_sequence: 0,
            pending_human_requests: Vec::new(),
            spatial_scratch: Vec::with_capacity(64),
            active_bots_scratch: Vec::with_capacity(crate::config::NATIVE_MAX_CLIENTS),
            player_by_slot_scratch: SlotIndexMap::default(),
            los_requests_scratch: Vec::with_capacity(crate::config::NATIVE_MAX_CLIENTS),
            max_hazard_radius: 0.0,
            max_vehicle_hull_radius: 0.0,
            foot_hazards_scratch: Vec::with_capacity(16),
            foot_pickups_scratch: Vec::with_capacity(16),
            foot_vehicles_scratch: Vec::with_capacity(8),
            tick_scratch: TickAllyScratch::default(),
            offmesh_index: None,
            bridge_gate_cache: None,
            last_quota_check_ms: i32::MIN / 2,
            quota_dirty: true,
        }
    }

    /// Current independent combat movement skill (`bot_moveskill`, `0..=4`).
    #[inline]
    #[must_use]
    pub const fn move_skill(&self) -> BotMoveSkill {
        self.manager.config.move_skill
    }

    /// Update independent combat movement skill (`bot_moveskill`, `0..=4`).
    #[inline]
    pub fn set_move_skill(&mut self, skill: BotMoveSkill) {
        self.manager.config.move_skill = skill;
    }

    /// Register all `bot_*` cvars (`lifecycle`, `scheduler`, plus `bot_skill`, `bot_fill_mode`,
    /// and `bot_pause`).
    pub fn register_cvars(&self, cvars: &mut CvarRegistry) {
        self.manager.config.register_cvars(cvars);
        self.scheduler.config.register_cvars(cvars);
        let _ = cvars.register_i32(
            "bot_skill",
            self.manager.config.difficulty.as_i32(),
            CvarFlags::ARCHIVE,
        );
        let _ = cvars.register("bot_fill_mode", self.fill_mode.as_str(), CvarFlags::ARCHIVE);
        let _ = cvars.register_bool("bot_pause", self.bots_paused, CvarFlags::empty());
    }

    /// Synchronize live bot & scheduler configs from `cvars` (including `bot_skill` alias,
    /// `bot_fill_mode`, and `bot_pause`).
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
        if let Some(paused) = cvars.get_bool("bot_pause") {
            self.bots_paused = paused;
            if paused {
                self.sensory_events.clear();
            }
        }

        if self.manager.config.enable != prev_enable
            || self.manager.config.min_players != prev_min
            || self.manager.config.max_bots != prev_max
            || self.fill_mode != prev_fill
        {
            self.quota_dirty = true;
        }
    }

    /// Drop a classic assignment and its route together, including queued replans.
    fn release_classic_job(&mut self, slot: usize) {
        let Some(brain) = self.brains.get_mut(&slot) else {
            return;
        };
        if brain.classic_decision.take().is_none() {
            return;
        }
        brain.foot_anchor = None;
        brain.approach_anchor = None;
        let reservation = brain.reserved_goal_id.take();
        if let Some(agent) = self.manager.agent_mut(slot) {
            if let Some(id) = reservation {
                self.blackboard.release(agent.team, slot, id);
            }
            agent.goal = None;
            agent.locomotion.clear_path();
        } else {
            self.blackboard.release_all_for_bot(slot);
        }
        self.scheduler.remove_bot(slot);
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
        // Only board pure watercraft when the objective is genuinely far enough away to warrant an
        // amphibious transit rather than a short inland walk.
        if veh.spec.class.is_watercraft_only()
            && decision.role != etgold_physics::SeatRole::Gunner
            && travel_goal.is_some_and(|goal| origin.distance(goal) < 1_800.0)
        {
            return false;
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

    /// Number of currently tracked hostile perception targets for `slot`.
    #[must_use]
    pub fn perception_target_count(&self, slot: usize) -> usize {
        self.brains
            .get(&slot)
            .map_or(0, |b| b.perception.targets().len())
    }

    /// Record a sensory event (gunfire, explosion, footstep, incoming damage) for perception.
    pub fn record_sensory_event(&mut self, event: SensoryEvent) {
        if self.bots_paused {
            return;
        }
        if self.sensory_events.len() == MAX_SENSORY_EVENTS {
            self.sensory_events.pop_front();
        }
        self.sensory_events.push_back(event);
        self.sensory_sequence = self.sensory_sequence.wrapping_add(1);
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
                    for poly_ref in nav.query_polys_in_aabb(qmins, qmaxs) {
                        if let Some((_, poly)) = nav.get_poly(poly_ref)
                            && bridge.overlaps_deck_poly(poly.mins, poly.maxs, poly.center)
                        {
                            polys.push(poly_ref);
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
        // Route Fireteam leader orders when the human leads a native fireteam containing bots.
        let mut issued_follow = false;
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
                    issued_follow |= order == FireteamOrder::FollowMe;
                }
            }
        }
        // A fireteam fall-in already has followers. Don't also recruit a lone escort.
        if let Some(req) = parsed
            && !issued_follow
            && self.pending_human_requests.len() < 32
        {
            self.pending_human_requests.push((sender_team, req));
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
    /// and existing bot teammates, enforcing [`Self::class_manager`] and
    /// [`Self::weapon_restrictions`].
    #[must_use]
    pub fn select_balanced_class_and_loadout(
        &self,
        team: BotTeam,
        players: &[BotPlayerObservation],
        has_vehicles: bool,
    ) -> (BotClass, u8, u8) {
        let (roster, heavy, team_size) = compute_team_roster_and_heavy(team, players);
        let mut demand = StageObjectiveDemand {
            stage_index: self.map_ai.stages.current_stage(),
            needs_anti_vehicle: has_vehicles,
            ..StageObjectiveDemand::default()
        };
        if let Some(goals) = &self.classic_goals {
            use super::classic_modes::ClassicGoalKind;
            for goal in &goals.goals {
                if goal.active && goal.props.is_available_for(team) {
                    match goal.kind {
                        ClassicGoalKind::BuildConstructible {
                            owner_team,
                            built: false,
                            ..
                        } if owner_team.includes(team) => demand.needs_build_or_repair = true,
                        ClassicGoalKind::PlantExplosive {
                            attacker_team,
                            destroyed: false,
                            ..
                        } if attacker_team.includes(team) => demand.needs_plant_or_defuse = true,
                        _ => {}
                    }
                }
            }
        }
        let class = self
            .class_manager
            .choose_class(team, &roster, &demand, None);
        let restricted_heavy = RestrictedHeavyCounts::from(heavy);
        let total_players = players.len().saturating_add(1);
        let loadout = self.weapon_restrictions.select_restricted_loadout(
            team,
            class,
            &restricted_heavy,
            team_size.saturating_add(1),
            total_players,
            false,
            false,
            None,
            has_vehicles,
            false,
            ModBotCompat::new(EtModKind::Legacy),
        );
        (class, loadout.primary_weapon, loadout.secondary_weapon)
    }

    fn reconcile_observations(
        &mut self,
        ctx: &BotWorldContext<'_>,
        active_bots: &[usize],
        player_by_slot: &SlotIndexMap,
    ) {
        // Reconcile host state before planning or scanning. A class command can be
        // latched until reinforcement, or replaced by the host under class limits.
        for &slot in active_bots {
            let brain = self.brains.entry(slot).or_default();
            let Some(idx) = player_by_slot.get(slot) else {
                brain.sensory_cursor = self.sensory_sequence;
                continue;
            };
            let obs = &ctx.players[idx];
            if !obs.alive {
                brain.sensory_cursor = self.sensory_sequence;
                if brain.was_alive {
                    self.scheduler.remove_bot(slot);
                    if let Some(agent) = self.manager.agent_mut(slot) {
                        agent.goal = None;
                        agent.locomotion.clear_path();
                    }
                }
                brain.objective_assignment = None;
                if let Some(job) = brain.territory_assignment.take() {
                    brain.deployment_target = Some(vfs_load::directive_target_pos(&job.directive));
                }
                continue;
            }
            brain.deployment_target = None;
            if !brain.was_alive {
                brain.perception.reset();
            }
            if brain.pending_class == Some(obs.class) || (!brain.was_alive && !brain.was_wounded) {
                brain.pending_class = None;
            }
            if let Some(agent) = self.manager.agent_mut(slot)
                && agent.team_class_synced
                && agent.team == obs.team
                && agent.class != obs.class
            {
                agent.class = obs.class;
                agent.goal = None;
                agent.locomotion.clear_path();
                self.scheduler.remove_bot(slot);
                brain.territory_assignment = None;
                brain.objective_assignment = None;
                self.release_classic_job(slot);
            }
        }
    }

    /// Run one full scheduled Bot AI tick across all active bots.
    pub fn step_tick(
        &mut self,
        ctx: &BotWorldContext<'_>,
        mut territory_engine: Option<&mut TerritoryEngine>,
        mut standalone_fireteams: Option<&mut ExpandedFireteamManager>,
    ) -> BotTickBatch {
        if self.bots_paused {
            self.sensory_events.clear();
            self.pending_human_requests.clear();
            return BotTickBatch::default();
        }
        let mut active_bots = std::mem::take(&mut self.active_bots_scratch);
        active_bots.clear();
        active_bots.extend(self.manager.agents().map(|a| a.client_num));
        if active_bots.is_empty() {
            self.active_bots_scratch = active_bots;
            self.sensory_events.clear();
            self.pending_human_requests.clear();
            return BotTickBatch::default();
        }

        self.scheduler.config.sv_fps = ctx.sv_fps.clamp(10, 120);
        let plan = self
            .scheduler
            .begin_tick(ctx.tick, ctx.human_count, &active_bots);
        if plan.hibernating {
            self.active_bots_scratch = active_bots;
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

        let mut player_by_slot = std::mem::take(&mut self.player_by_slot_scratch);
        player_by_slot.clear();
        for (idx, p) in ctx.players.iter().enumerate() {
            player_by_slot.insert(p.slot_idx, idx);
        }

        self.reconcile_observations(ctx, &active_bots, &player_by_slot);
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

        self.tick_scratch.populate(ctx.players);
        let mut actions = Vec::with_capacity(plan.steering_bots.len());
        for &slot in &plan.steering_bots {
            let Some(p_idx) = player_by_slot.get(slot) else {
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

        // A staggered scan consumes only its own events. Keep the unread suffix
        // for other bots, even when several events share a server timestamp.
        let unread = active_bots
            .iter()
            .filter_map(|slot| self.brains.get(slot))
            .map(|brain| self.sensory_sequence.wrapping_sub(brain.sensory_cursor))
            .max()
            .unwrap_or(0);
        self.active_bots_scratch = active_bots;
        self.player_by_slot_scratch = player_by_slot;
        let consumed = self.sensory_events.len().saturating_sub(unread as usize);
        self.sensory_events.drain(..consumed);
        BotTickBatch {
            hibernating: false,
            actions,
            fireteams_changed,
        }
    }
}
