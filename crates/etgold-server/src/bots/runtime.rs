//! End-to-end runtime coordinator wiring all native Bot AI subsystems into
//! [`crate::DedicatedServer`].
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`).

mod map_ai;
mod motion;
mod observation;
mod passes;
mod step;
mod vfs_load;

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use etgold_bsp::{EgwNavMesh, NavPolyRef};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_nav::{NavBakeConfig, bake_bsp_navmesh_bytes, bsp_cache_crc};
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
    ClassManager, CovertOpsBrain, EngineerBrain, FieldOpsBrain, MedicBrain, SoldierBrain,
    StageObjectiveDemand,
};
use super::classic_modes::{
    ArmedDynamite, BotTriggerEvent, ClassicActionDecision, ClassicBotHints, ClassicGameMode,
    ClassicMapGoals, ClassicWorldObserver, EmplacementArcParams, EmplacementController,
    GoalsGmApplyReport, ObservedSharedEntity, ParsedGoalsGm, apply_goals_gm,
    discover_classic_goals, parse_goals_gm,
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

/// Per-bot stateful AI brains covering perception, aiming, class state machines, fireteams,
/// vehicles, emplacements, and active objective assignments.
#[derive(Debug, Clone)]
struct BotBrainState {
    motion: motion::FootMotion,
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
            motion: motion::FootMotion::default(),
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

/// Per-bot diagnostic introspection bitmask controlled by `bot debugbot <target> <mode>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct BotDebugFlags(u8);

impl BotDebugFlags {
    pub const NONE: Self = Self(0);
    pub const INFO: Self = Self(1 << 0);
    pub const AIM: Self = Self(1 << 1);
    pub const PATH: Self = Self(1 << 2);
    pub const GOALS: Self = Self(1 << 3);
    pub const FPINFO: Self = Self(1 << 4);
    pub const ALL: Self = Self(0x1F);

    /// Raw underlying bits.
    #[inline]
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Returns `true` when no debug flags are enabled.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when every bit in `other` is set on `self`.
    #[inline]
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Enable all bits in `other`.
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Parse a `bot debugbot` mode token (`info`, `aim`, `path`, `goals`, `fpinfo`, `all`, `off`).
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "0" => Some(Self::NONE),
            "info" => Some(Self::INFO),
            "aim" => Some(Self::AIM),
            "path" => Some(Self::PATH),
            "goals" | "goal" => Some(Self::GOALS),
            "fpinfo" | "fp" => Some(Self::FPINFO),
            "all" => Some(Self::ALL),
            _ => None,
        }
    }

    /// Human-readable comma-separated label of active flags.
    #[must_use]
    pub fn label(self) -> String {
        if self.is_empty() {
            return "off".to_owned();
        }
        let mut parts = Vec::with_capacity(5);
        if self.contains(Self::INFO) {
            parts.push("info");
        }
        if self.contains(Self::AIM) {
            parts.push("aim");
        }
        if self.contains(Self::PATH) {
            parts.push("path");
        }
        if self.contains(Self::GOALS) {
            parts.push("goals");
        }
        if self.contains(Self::FPINFO) {
            parts.push("fpinfo");
        }
        parts.join("|")
    }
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
            sensory_events: Vec::new(),
            pending_human_requests: Vec::new(),
            spatial_scratch: Vec::with_capacity(64),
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
    /// hints and `_goals.gm` tables) when not running Territory mode, and preserve active bot
    /// slots across map changes.
    pub fn on_map_change(
        &mut self,
        map_name: &str,
        entity_string: &str,
        gametype: i32,
        has_territory_engine: bool,
        vfs: &Vfs,
    ) {
        self.on_map_change_with_world(
            map_name,
            entity_string,
            gametype,
            has_territory_engine,
            vfs,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_map_change_with_world(
        &mut self,
        map_name: &str,
        entity_string: &str,
        gametype: i32,
        has_territory_engine: bool,
        vfs: &Vfs,
        world: Option<&dyn etgold_physics::CollisionWorld>,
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
        self.class_manager.clear_stage_limits();
        self.offmesh_index = None;
        self.bridge_gate_cache = None;
        self.vehicle_dismount_until_ms.clear();
        for brain in self.brains.values_mut() {
            *brain = BotBrainState::default();
        }
        self.active_script_summary = BotScriptSummary::default();
        self.classic_observer = None;
        self.reload_bot_scripts_with_world(
            map_name,
            entity_string,
            gametype,
            has_territory_engine,
            vfs,
            None,
            world,
        );
        self.quota_dirty = true;
    }

    /// Hot-reload `.bot.toml` hints and Omni-Bot `<map>_goals.gm` tables from `home_game_dir` /
    /// `vfs`, re-evaluating [`ClassicMapGoals`] and [`EgwObjectiveMap`] without restarting the
    /// match or disconnecting any bots.
    pub fn reload_bot_scripts(
        &mut self,
        map_name: &str,
        entity_string: &str,
        gametype: i32,
        has_territory_engine: bool,
        vfs: &Vfs,
        home_game_dir: Option<&Path>,
    ) -> BotScriptSummary {
        self.reload_bot_scripts_with_world(
            map_name,
            entity_string,
            gametype,
            has_territory_engine,
            vfs,
            home_game_dir,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn reload_bot_scripts_with_world(
        &mut self,
        map_name: &str,
        entity_string: &str,
        gametype: i32,
        has_territory_engine: bool,
        vfs: &Vfs,
        home_game_dir: Option<&Path>,
        world: Option<&dyn etgold_physics::CollisionWorld>,
    ) -> BotScriptSummary {
        self.classic_mode = ClassicGameMode::from_et_gametype(gametype);
        self.reset_map_ai();
        self.clear_bot_goal_decisions(None);
        self.blackboard.clear();
        self.class_manager.clear_stage_limits();

        if has_territory_engine {
            self.classic_goals = None;
            self.classic_observer = None;
            self.egw_objective_map = None;
            self.active_script_summary =
                probe_map_scripts(map_name, vfs, home_game_dir, None, None, None, None);
            return self.active_script_summary.clone();
        }

        let mut parsed_entities = etgold_bsp::parse_entities(entity_string).unwrap_or_default();
        if let Some(world) = world {
            for entity in &mut parsed_entities {
                crate::objectives::locate_trigger(&mut entity.properties, world);
            }
        }
        self.classic_observer
            .get_or_insert_with(|| ClassicWorldObserver::from_bsp_entities(&parsed_entities));
        let mut goals = discover_classic_goals(&parsed_entities);
        let loaded_gm = load_goals_gm_with_home(vfs, home_game_dir, map_name);
        let loaded_hints = load_bot_hints_with_home(vfs, home_game_dir, map_name).or_else(|| {
            if loaded_gm.is_some() || goals.goals.is_empty() {
                return None;
            }
            stock_hints(map_name)
        });
        if let Some((_, ref hints)) = loaded_hints {
            goals.apply_hints(hints);
        }
        let gm_report = loaded_gm
            .as_ref()
            .map(|(_, parsed)| apply_goals_gm(&mut goals, parsed));
        goals.configure_blackboard_caps(&mut self.blackboard);
        self.classic_goals = Some(goals);

        let mut obj_map = EgwObjectiveMap::from_entity_string(entity_string);
        if let Some((_, ref hints)) = loaded_hints {
            obj_map.apply_hints(hints);
        }
        self.egw_objective_map = obj_map.has_objectives().then_some(obj_map);

        let prev_navlinks = self
            .active_script_summary
            .navlinks_override_path
            .clone()
            .map(|p| (p, self.active_script_summary.navlinks_override_count));
        self.active_script_summary = probe_map_scripts(
            map_name,
            vfs,
            home_game_dir,
            loaded_hints.as_ref(),
            loaded_gm.as_ref(),
            gm_report,
            prev_navlinks,
        );
        self.load_map_ai(map_name, vfs, home_game_dir, loaded_hints.map(|(_, h)| h));
        self.active_script_summary.clone()
    }

    /// Refresh [`Self::active_script_summary`] discovery metadata if the active map changed
    /// without invoking [`Self::reload_bot_scripts`].
    pub fn refresh_script_summary_metadata(
        &mut self,
        map_name: &str,
        vfs: &Vfs,
        home_game_dir: Option<&Path>,
    ) {
        if !self
            .active_script_summary
            .map_name
            .eq_ignore_ascii_case(map_name)
        {
            self.active_script_summary.map_name = map_name.to_owned();
        }
        if self.active_script_summary.bot_toml_path.is_none() {
            self.active_script_summary.bot_toml_path = probe_first_existing_map_file(
                vfs,
                home_game_dir,
                &[format!("maps/{map_name}.bot.toml")],
            );
        }
        if self.active_script_summary.goals_gm_path.is_none() {
            self.active_script_summary.goals_gm_path = probe_first_existing_map_file(
                vfs,
                home_game_dir,
                &[
                    format!("maps/{map_name}_goals.gm"),
                    format!("nav/{map_name}_goals.gm"),
                    format!("omni-bot/et/nav/{map_name}_goals.gm"),
                ],
            );
        }
        if self.active_script_summary.map_script_path.is_none() {
            self.active_script_summary.map_script_path = probe_first_existing_map_file(
                vfs,
                home_game_dir,
                &[format!("maps/{map_name}.script")],
            );
        }
        if self.active_script_summary.map_gm_path.is_none() {
            self.active_script_summary.map_gm_path = probe_first_existing_map_file(
                vfs,
                home_game_dir,
                &[
                    format!("maps/{map_name}.gm"),
                    format!("nav/{map_name}.gm"),
                    format!("omni-bot/et/nav/{map_name}.gm"),
                ],
            );
        }
        if self.active_script_summary.navlinks_override_path.is_none() {
            self.active_script_summary.navlinks_override_path = probe_first_existing_map_file(
                vfs,
                home_game_dir,
                &[format!("maps/{map_name}.navlinks.toml")],
            );
        }
    }

    /// Invalidate cached navmesh spatial/path structures and clear active bot paths after live
    /// navmesh re-baking or off-mesh link edits.
    pub fn invalidate_nav_caches(&mut self) {
        self.scheduler.clear_paths();
        self.sector_cache.clear();
        self.offmesh_index = None;
        self.bridge_gate_cache = None;
        let slots: Vec<usize> = self.manager.agents().map(|a| a.client_num).collect();
        for slot in slots {
            if let Some(agent) = self.manager.agent_mut(slot) {
                agent.locomotion.clear_path();
            }
        }
    }

    /// Clear cached per-bot goal decisions and blackboard reservations (for a single `goal_id`,
    /// or all goals when `goal_id` is `None`).
    pub fn clear_bot_goal_decisions(&mut self, goal_id: Option<u64>) {
        for (&slot, brain) in &mut self.brains {
            let match_decision = match goal_id {
                Some(target) => brain.classic_decision.is_some_and(|d| d.goal_id == target),
                None => true,
            };
            if match_decision {
                brain.classic_decision = None;
            }
            let match_reserved = match goal_id {
                Some(target) => brain.reserved_goal_id == Some(target),
                None => brain.reserved_goal_id.is_some(),
            };
            if match_reserved && let Some(gid) = brain.reserved_goal_id.take() {
                if let Some(agent) = self.manager.agent(slot) {
                    self.blackboard.release(agent.team, slot, gid);
                } else {
                    self.blackboard.release_all_for_bot(slot);
                }
            }
        }
    }

    /// Re-bake the active IBSP v47 `.bsp` map from `vfs` using [`etgold_nav::bake_bsp_navmesh`],
    /// atomically refreshing `<fs_homepath>/navcache/<map>_<crc>.egwnav` and invalidating bot
    /// path caches.
    pub fn rebake_navmesh_from_vfs(
        &mut self,
        vfs: &Vfs,
        fs_homepath: &Path,
        map_name: &str,
    ) -> Result<(EgwNavMesh, Option<PathBuf>), String> {
        let trimmed = map_name.trim();
        if trimmed.is_empty() {
            return Err("no active map loaded".to_owned());
        }
        let bsp_path = format!("maps/{trimmed}.bsp");
        let bsp_bytes = vfs
            .read_bytes(&bsp_path)
            .or_else(|_| vfs.read_discoverable_bytes(&bsp_path))
            .map_err(|_| format!("'{bsp_path}' not found in VFS"))?;
        if bsp_bytes.is_empty() {
            return Err(format!("'{bsp_path}' is empty"));
        }
        let config = NavBakeConfig::for_server_bsp_autobake();
        let nav = bake_bsp_navmesh_bytes(&bsp_bytes, &config)
            .map_err(|err| format!("navmesh bake failed: {err}"))?;

        let crc = bsp_cache_crc(&bsp_bytes);
        let cache_path = navcache_path_for_map(fs_homepath, trimmed, crc);
        if let Some(ref path) = cache_path
            && let Err(err) = write_encoded_navmesh_atomic(path, &nav)
        {
            tracing::warn!(path = %path.display(), %err, "failed to update navcache after rebake");
        }
        self.invalidate_nav_caches();
        Ok((nav, cache_path))
    }

    /// Clear all native bot runtime state when entering a Classic map so ETGold's native bot
    /// logic stays completely inactive and `qagame`'s Omni-Bot handles Classic bots.
    pub fn reset_for_classic_map(&mut self) {
        self.reset_map_ai();
        self.manager.clear_bots();
        self.scheduler.on_map_change();
        self.blackboard.clear();
        self.sector_cache.clear();
        self.spatial_grid.clear();
        self.voice_throttle.clear();
        self.sensory_events.clear();
        self.pending_human_requests.clear();
        self.mg42.clear();
        self.class_manager.clear_stage_limits();
        self.debug_bot_flags.clear();
        self.active_script_summary = BotScriptSummary::default();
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
        self.restart_map_ai();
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
        self.advance_map_ai(level_time_ms.max(0) as u64, &events, players, navmesh);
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
        self.debug_bot_flags.remove(&slot_idx);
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

    /// Format a structured per-bot diagnostic report for `bot debugbot <slot|name|all> <mode>`.
    #[must_use]
    pub fn format_debug_bot_report(
        &self,
        slot: usize,
        requested_flags: BotDebugFlags,
        origin: Vec3,
        view_angles: Vec3,
        health: i32,
        weapon: u8,
    ) -> Option<String> {
        let agent = self.manager.agent(slot)?;
        let active_flags = self
            .debug_bot_flags
            .get(&slot)
            .copied()
            .unwrap_or(BotDebugFlags::NONE);
        let show = if requested_flags.is_empty() {
            BotDebugFlags::INFO
        } else {
            requested_flags
        };
        let brain = self.brains.get(&slot);

        let mut out = String::new();
        let _ = writeln!(
            out,
            "[debugbot slot={slot} name=\"{}\" team={:?} class={:?} vital={:?} flags={}]",
            agent.name,
            agent.team,
            agent.class,
            agent.vital,
            active_flags.label(),
        );

        let goal_summary = self.format_bot_goal_summary(slot, brain);
        let class_brain_state = format_class_brain_state(agent.class, brain);

        if show.contains(BotDebugFlags::INFO) || show.contains(BotDebugFlags::FPINFO) {
            let _ = writeln!(
                out,
                "  info: hp={health} weapon={weapon} pos=({:.0},{:.0},{:.0}) \
                 angles=({:.1},{:.1},{:.1}) move_skill={}({:?}) paused={}",
                origin.x,
                origin.y,
                origin.z,
                view_angles.x,
                view_angles.y,
                view_angles.z,
                self.manager.config.move_skill.as_i32(),
                self.manager.config.move_skill,
                u8::from(self.bots_paused),
            );
            let _ = writeln!(out, "  goal: {goal_summary}");
            let _ = writeln!(out, "  class_brain: {class_brain_state}");
        }

        if show.contains(BotDebugFlags::GOALS) || show.contains(BotDebugFlags::INFO) {
            let role = self
                .classic_goals
                .as_ref()
                .map_or(0, |g| g.roles.role_of(slot).bits());
            let reservation = match brain.and_then(|b| b.reserved_goal_id) {
                Some(gid) => {
                    let gname = self
                        .classic_goals
                        .as_ref()
                        .and_then(|g| g.goals.iter().find(|goal| goal.id == gid))
                        .map_or("unknown", |goal| goal.name.as_str());
                    let ip = self.blackboard.users_in_progress(agent.team, gid);
                    let iu = self.blackboard.users_in_use(agent.team, gid);
                    let caps = self.blackboard.goal_caps(agent.team, gid);
                    format!(
                        "id=0x{gid:016x} ({gname}) in_progress={ip}/{} in_use={iu}/{}",
                        caps.max_in_progress, caps.max_in_use
                    )
                }
                None => "none".to_owned(),
            };
            let _ = writeln!(out, "  blackboard: {reservation} role_bits=0x{role:x}");
            if show.contains(BotDebugFlags::GOALS) {
                let _ = writeln!(out, "  active_goal: {goal_summary}");
                if let Some(goals) = self.classic_goals.as_ref() {
                    let eligible: Vec<&str> = goals
                        .goals
                        .iter()
                        .filter(|g| g.active && g.props.is_available_for(agent.team))
                        .take(6)
                        .map(|g| g.name.as_str())
                        .collect();
                    let _ = writeln!(
                        out,
                        "  team_goals({}): [{}]",
                        goals.goals.len(),
                        eligible.join(", ")
                    );
                }
            }
        }

        if show.contains(BotDebugFlags::AIM)
            || show.contains(BotDebugFlags::INFO)
            || show.contains(BotDebugFlags::FPINFO)
        {
            if let Some(b) = brain {
                let aa = b.aim.aim_angles();
                let adj = b.aim.adjust_aim();
                let best = b.perception.best_target().map_or_else(
                    || "none".to_owned(),
                    |t| {
                        format!(
                            "ent={} vis={} dist={:.0} threat={:.2} pos=({:.0},{:.0},{:.0})",
                            t.entity_id,
                            u8::from(t.currently_visible),
                            t.distance,
                            t.threat_score,
                            t.last_known_pos.x,
                            t.last_known_pos.y,
                            t.last_known_pos.z
                        )
                    },
                );
                let _ = writeln!(
                    out,
                    "  aim: angles=({:.1},{:.1}) cooling={} adjust_aim={}({:+.2}) \
                     targets={} best=[{best}]",
                    aa.x,
                    aa.y,
                    u8::from(b.aim.is_overheat_cooling()),
                    u8::from(adj.enabled),
                    adj.offset_tiers(),
                    b.perception.targets().len(),
                );
                if show.contains(BotDebugFlags::AIM) && !b.perception.targets().is_empty() {
                    let mut tracked: Vec<_> = b.perception.targets().values().copied().collect();
                    tracked.sort_by_key(|t| t.entity_id);
                    for t in tracked.iter().take(6) {
                        let _ = writeln!(
                            out,
                            "    target ent={} vis={} dist={:.0} threat={:.2} \
                             pos=({:.0},{:.0},{:.0})",
                            t.entity_id,
                            u8::from(t.currently_visible),
                            t.distance,
                            t.threat_score,
                            t.last_known_pos.x,
                            t.last_known_pos.y,
                            t.last_known_pos.z
                        );
                    }
                }
            } else {
                let _ = writeln!(out, "  aim: brain=uninitialized");
            }
        }

        if show.contains(BotDebugFlags::PATH) || show.contains(BotDebugFlags::FPINFO) {
            let dest = agent.goal.map_or_else(
                || "none".to_owned(),
                |g| format!("({:.0},{:.0},{:.0})", g.x, g.y, g.z),
            );
            match agent.locomotion.path() {
                Some(path) => {
                    let cur_wp = agent.locomotion.current_waypoint().map_or_else(
                        || "none".to_owned(),
                        |w| {
                            format!(
                                "({:.0},{:.0},{:.0}) dist={:.0}",
                                w.pos.x,
                                w.pos.y,
                                w.pos.z,
                                w.pos.distance(origin)
                            )
                        },
                    );
                    let _ = writeln!(
                        out,
                        "  path: dest={dest} partial={} wps={} cost={:.0} exp={} stalled={} \
                         next={cur_wp}",
                        u8::from(path.partial),
                        path.waypoints.len(),
                        path.total_cost,
                        path.expansions,
                        u8::from(agent.locomotion.is_stalled()),
                    );
                    if show.contains(BotDebugFlags::PATH) {
                        for (idx, wp) in path.waypoints.iter().take(8).enumerate() {
                            let _ = writeln!(
                                out,
                                "    wp[{idx}]: ({:.0},{:.0},{:.0}) flags=0x{:x} offmesh={:?}",
                                wp.pos.x, wp.pos.y, wp.pos.z, wp.area_flags, wp.offmesh_link
                            );
                        }
                    }
                }
                None => {
                    let _ = writeln!(
                        out,
                        "  path: dest={dest} active=none stalled={}",
                        u8::from(agent.locomotion.is_stalled()),
                    );
                }
            }
        }

        if show.contains(BotDebugFlags::FPINFO) {
            let ft = brain.map_or_else(
                || "none".to_owned(),
                |b| {
                    format!(
                        "ft={:?} order={:?} vehicle_imm={}",
                        b.fireteam.fireteam_id, b.fireteam.active_order, b.immobilized_ms
                    )
                },
            );
            let _ = writeln!(out, "  fpinfo: job={} {ft}", self.debug_job_label(slot));
        }

        Some(out)
    }

    fn format_bot_goal_summary(&self, slot: usize, brain: Option<&BotBrainState>) -> String {
        if let Some(gun) = self.mg42.job_gun(slot) {
            return format!("Mg42Job@{gun}");
        }
        let Some(b) = brain else {
            return "none".to_owned();
        };
        if let Some(ref d) = b.classic_decision {
            let name = self
                .classic_goals
                .as_ref()
                .and_then(|g| g.goals.iter().find(|goal| goal.id == d.goal_id))
                .map_or("classic", |goal| goal.name.as_str());
            return format!(
                "{:?}({name}) score={:.2} phase={:?} pos=({:.0},{:.0},{:.0})",
                d.action,
                d.score,
                d.reservation_phase,
                d.target_pos.x,
                d.target_pos.y,
                d.target_pos.z
            );
        }
        if let Some(ref a) = b.objective_assignment {
            let pos = a.directive.target_pos();
            return format!(
                "{}@{} role={:?} score={:.2} pos=({:.0},{:.0},{:.0})",
                a.directive.label_prefix(),
                a.directive.target_label(),
                a.role,
                a.priority,
                pos.x,
                pos.y,
                pos.z
            );
        }
        if let Some(ref a) = b.territory_assignment {
            let pos = vfs_load::directive_target_pos(&a.directive);
            return format!(
                "Territory@r{} role={:?} score={:.2} pos=({:.0},{:.0},{:.0})",
                a.region_index, a.role, a.priority, pos.x, pos.y, pos.z
            );
        }
        "none".to_owned()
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
        if self.bots_paused {
            self.sensory_events.clear();
            self.pending_human_requests.clear();
            return BotTickBatch::default();
        }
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

static REBAKE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn format_class_brain_state(class: BotClass, brain: Option<&BotBrainState>) -> String {
    let Some(b) = brain else {
        return "uninitialized".to_owned();
    };
    match class {
        BotClass::Medic => format!("{:?}", b.medic),
        BotClass::FieldOps => format!("{:?}", b.field_ops),
        BotClass::Engineer => format!("{:?}", b.engineer),
        BotClass::Soldier => format!("{:?}", b.soldier),
        BotClass::CovertOps => format!("{:?}", b.covert_ops),
    }
}

fn read_map_text_candidate(
    vfs: &Vfs,
    home_game_dir: Option<&Path>,
    rel_path: &str,
) -> Option<(String, String)> {
    let (path, bytes) = map_ai::read_candidate(vfs, home_game_dir, rel_path, 4 * 1024 * 1024)?;
    Some((path, etgold_vfs::decode_et_text_owned(bytes)))
}

fn stock_hints(map: &str) -> Option<(String, ClassicBotHints)> {
    let data = match map.to_ascii_lowercase().as_str() {
        "battery" => include_str!("runtime/stock/battery.bot.toml"),
        "fueldump" => include_str!("runtime/stock/fueldump.bot.toml"),
        "goldrush" => include_str!("runtime/stock/goldrush.bot.toml"),
        "oasis" => include_str!("runtime/stock/oasis.bot.toml"),
        "radar" => include_str!("runtime/stock/radar.bot.toml"),
        "railgun" => include_str!("runtime/stock/railgun.bot.toml"),
        _ => return None,
    };
    Some((
        format!("builtin:{map}.bot.toml"),
        ClassicBotHints::parse_toml(data).ok()?,
    ))
}

fn load_bot_hints_with_home(
    vfs: &Vfs,
    home_game_dir: Option<&Path>,
    map_name: &str,
) -> Option<(String, ClassicBotHints)> {
    let trimmed = map_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rel = format!("maps/{trimmed}.bot.toml");
    let (source, text) = read_map_text_candidate(vfs, home_game_dir, &rel)?;
    match ClassicBotHints::parse_toml(&text) {
        Ok(hints) => Some((source, hints)),
        Err(err) => {
            tracing::warn!(path = %source, %err, "ignoring invalid .bot.toml hints");
            None
        }
    }
}

fn load_goals_gm_with_home(
    vfs: &Vfs,
    home_game_dir: Option<&Path>,
    map_name: &str,
) -> Option<(String, ParsedGoalsGm)> {
    let trimmed = map_name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidates = [
        format!("maps/{trimmed}_goals.gm"),
        format!("nav/{trimmed}_goals.gm"),
        format!("omni-bot/et/nav/{trimmed}_goals.gm"),
        format!("{trimmed}_goals.gm"),
    ];
    for rel in candidates {
        let Some((source, text)) = read_map_text_candidate(vfs, home_game_dir, &rel) else {
            continue;
        };
        match parse_goals_gm(&text) {
            Ok(parsed) => return Some((source, parsed)),
            Err(err) => {
                tracing::warn!(path = %source, %err, "ignoring invalid _goals.gm file");
            }
        }
    }
    None
}

fn probe_first_existing_map_file(
    vfs: &Vfs,
    home_game_dir: Option<&Path>,
    rel_candidates: &[String],
) -> Option<String> {
    for rel in rel_candidates {
        if let Some(home_dir) = home_game_dir {
            let disk = home_dir.join(rel);
            if disk.is_file() {
                return Some(disk.to_string_lossy().into_owned());
            }
        }
        if vfs.exists(rel) || vfs.exists_discoverable(rel) {
            return Some(format!("vfs:{rel}"));
        }
    }
    None
}

fn probe_map_scripts(
    map_name: &str,
    vfs: &Vfs,
    home_game_dir: Option<&Path>,
    loaded_hints: Option<&(String, ClassicBotHints)>,
    loaded_gm: Option<&(String, ParsedGoalsGm)>,
    gm_report: Option<GoalsGmApplyReport>,
    navlinks: Option<(String, usize)>,
) -> BotScriptSummary {
    let trimmed = map_name.trim();
    let mut summary = BotScriptSummary {
        map_name: trimmed.to_owned(),
        ..BotScriptSummary::default()
    };
    if let Some((path, hints)) = loaded_hints {
        summary.bot_toml_path = Some(path.clone());
        summary.bot_toml_spots = hints.spots.len();
        summary.bot_toml_stages = hints.stages.len();
        summary.bot_toml_triggers = hints.triggers.len();
    }
    if let Some((path, parsed)) = loaded_gm {
        summary.goals_gm_path = Some(path.clone());
        if let Some(rep) = gm_report {
            summary.goals_gm_imported = rep.imported_goals;
            summary.goals_gm_updated = rep.updated_goals;
            summary.goals_gm_routes = rep.imported_route_nodes;
            summary.goals_gm_branches = rep.imported_route_branches;
        }
        summary.loaded_route_nodes = parsed.routes.iter().map(|r| r.name.clone()).collect();
        summary.loaded_goal_routes = parsed
            .map_routes
            .iter()
            .map(|(goal, branches)| {
                let b: Vec<(String, f32)> = branches
                    .iter()
                    .map(|br| (br.node_name.clone(), br.weight))
                    .collect();
                (goal.clone(), b)
            })
            .collect();
    }
    if !trimmed.is_empty() {
        summary.map_script_path =
            probe_first_existing_map_file(vfs, home_game_dir, &[format!("maps/{trimmed}.script")]);
        summary.map_gm_path = probe_first_existing_map_file(
            vfs,
            home_game_dir,
            &[
                format!("maps/{trimmed}.gm"),
                format!("nav/{trimmed}.gm"),
                format!("omni-bot/et/nav/{trimmed}.gm"),
            ],
        );
        if let Some((path, count)) = navlinks {
            summary.navlinks_override_path = Some(path);
            summary.navlinks_override_count = count;
        } else {
            summary.navlinks_override_path = probe_first_existing_map_file(
                vfs,
                home_game_dir,
                &[format!("maps/{trimmed}.navlinks.toml")],
            );
        }
    }
    summary
}

fn write_encoded_navmesh_atomic(cache_path: &Path, nav: &EgwNavMesh) -> Result<(), String> {
    let encoded = nav.encode().map_err(|e| e.to_string())?;
    let Some(cache_dir) = cache_path.parent() else {
        return Err("navcache path has no parent directory".to_owned());
    };
    fs::create_dir_all(cache_dir).map_err(|e| e.to_string())?;
    let seq = REBAKE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = cache_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("nav.egwnav");
    let tmp_path = cache_dir.join(format!(
        ".{file_name}.{}.{seq}.rebake.tmp",
        std::process::id()
    ));
    fs::write(&tmp_path, &encoded).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        e.to_string()
    })?;
    fs::rename(&tmp_path, cache_path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        e.to_string()
    })
}
