use std::collections::{HashMap, VecDeque};

use etgold_bsp::EgwNavMesh;
use etgold_cvar::{CvarFlags, CvarRegistry};
use glam::Vec3;

use super::path_cache::SectorPathCache;
use crate::bots::lifecycle::MAX_BOT_SLOTS;
use crate::bots::path::{
    AStarScratch, DEFAULT_INFANTRY_CLEARANCE, DynamicNavState, NavPath, OffMeshAdjacencyIndex,
    PathFilter, find_routed_path_with_scratch,
};

/// Default server tick rate assumed by [`BotBudgetConfig`] (`sv_fps 20`).
pub const DEFAULT_SCHEDULER_SV_FPS: u32 = 20;
/// Default strategic director cadence in Hz (0.5–1 Hz).
pub const DEFAULT_STRATEGIC_HZ: f32 = 1.0;
/// Default tactical decision cadence in Hz (2–4 Hz).
pub const DEFAULT_TACTICAL_HZ: f32 = 4.0;
/// Default perception scan cadence in Hz (5–10 Hz).
pub const DEFAULT_PERCEPTION_HZ: f32 = 10.0;
/// Default hard cap on total A* polygon expansions across all bots per server tick.
pub const DEFAULT_MAX_ASTAR_EXPANSIONS_PER_TICK: usize = 16_384;
/// Default hard cap on A* path queries started per server tick.
pub const DEFAULT_MAX_PATH_QUERIES_PER_TICK: usize = 8;
/// Default per-query expansion cap so a single complex path never exhausts the tick budget while
/// still reaching bridge detours across large 49k-unit `.egw` terrain worlds.
pub const DEFAULT_MAX_EXPANSIONS_PER_QUERY: usize = 6_144;
/// Default hard cap on `CollisionWorld` LOS raycasts across all bots per server tick.
pub const DEFAULT_MAX_LOS_TRACES_PER_TICK: usize = 64;
/// Default hard cap on proactive wall-detour collision traces across all bots per server tick.
pub const DEFAULT_MAX_DETOUR_TRACES_PER_TICK: usize = 128;
/// Default capacity of the stuck-position telemetry ring buffer.
pub const DEFAULT_STUCK_LOG_CAPACITY: usize = 64;

/// Bitmask controlling lightweight `bot_debug` diagnostics output.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct BotDebugConfig {
    /// Raw bitmask (`0` = off, `1` = budgets, `2` = goals, `4` = paths, `8` = stuck).
    pub mask: u32,
}

impl BotDebugConfig {
    pub const NONE: u32 = 0;
    pub const BUDGETS: u32 = 1 << 0;
    pub const GOALS: u32 = 1 << 1;
    pub const PATHS: u32 = 1 << 2;
    pub const STUCK: u32 = 1 << 3;
    pub const ALL: u32 = Self::BUDGETS | Self::GOALS | Self::PATHS | Self::STUCK;

    /// Create a [`BotDebugConfig`] from a raw bitmask.
    #[inline]
    #[must_use]
    pub const fn from_mask(mask: u32) -> Self {
        Self {
            mask: mask & Self::ALL,
        }
    }

    /// Returns `true` when any debug flag is enabled.
    #[inline]
    #[must_use]
    pub const fn is_enabled(self) -> bool {
        self.mask != 0
    }

    /// Returns `true` if `flag` is enabled.
    #[inline]
    #[must_use]
    pub const fn has(self, flag: u32) -> bool {
        (self.mask & flag) != 0
    }

    /// Parse a `bot_debug` console command argument (`off`, `all`, `budgets`, `goals`, `paths`,
    /// `stuck`, or an integer bitmask).
    pub fn parse_command_arg(arg: &str) -> Result<Self, String> {
        let trimmed = arg.trim();
        if trimmed.is_empty() {
            return Err("usage: bot_debug <off|all|budgets|goals|paths|stuck|mask>".to_owned());
        }
        if let Ok(mask) = trimmed.parse::<u32>() {
            return Ok(Self::from_mask(mask));
        }
        let mut mask = 0u32;
        for token in trimmed
            .split(['|', ',', '+', ' '])
            .filter(|t| !t.is_empty())
        {
            match token.to_ascii_lowercase().as_str() {
                "0" | "off" | "none" => return Ok(Self::from_mask(Self::NONE)),
                "all" | "on" => mask |= Self::ALL,
                "budget" | "budgets" => mask |= Self::BUDGETS,
                "goal" | "goals" => mask |= Self::GOALS,
                "path" | "paths" => mask |= Self::PATHS,
                "stuck" => mask |= Self::STUCK,
                other => return Err(format!("unknown bot_debug flag '{other}'")),
            }
        }
        Ok(Self::from_mask(mask))
    }
}

/// Configurable per-tick CPU and scheduling budgets for 128–256 bots.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BotBudgetConfig {
    /// Server tick rate (`sv_fps`, clamped to `10..=120`).
    pub sv_fps: u32,
    /// Strategic director update frequency in Hz (`0.25..=2.0`).
    pub strategic_hz: f32,
    /// Tactical goal evaluation frequency in Hz (`1.0..=10.0`).
    pub tactical_hz: f32,
    /// Perception scan frequency in Hz (`2.0..=20.0`).
    pub perception_hz: f32,
    /// Hard upper bound on total A* polygon expansions across all bots in one tick.
    pub max_astar_expansions_per_tick: usize,
    /// Hard upper bound on A* path queries executed in one tick.
    pub max_path_queries_per_tick: usize,
    /// Hard upper bound on A* polygon expansions for any single path query.
    pub max_expansions_per_query: usize,
    /// Hard upper bound on `CollisionWorld` LOS raycasts issued in one tick.
    pub max_los_traces_per_tick: usize,
    /// Hard upper bound on proactive wall-detour collision traces issued across all bots per tick.
    pub max_detour_traces_per_tick: usize,
    /// When `true` (`bot_sleep_when_empty`), hibernate bot AI whenever zero human players are
    /// connected.
    pub sleep_when_empty: bool,
    /// Diagnostic `bot_debug` flags.
    pub debug: BotDebugConfig,
}

impl Default for BotBudgetConfig {
    fn default() -> Self {
        Self {
            sv_fps: DEFAULT_SCHEDULER_SV_FPS,
            strategic_hz: DEFAULT_STRATEGIC_HZ,
            tactical_hz: DEFAULT_TACTICAL_HZ,
            perception_hz: DEFAULT_PERCEPTION_HZ,
            max_astar_expansions_per_tick: DEFAULT_MAX_ASTAR_EXPANSIONS_PER_TICK,
            max_path_queries_per_tick: DEFAULT_MAX_PATH_QUERIES_PER_TICK,
            max_expansions_per_query: DEFAULT_MAX_EXPANSIONS_PER_QUERY,
            max_los_traces_per_tick: DEFAULT_MAX_LOS_TRACES_PER_TICK,
            max_detour_traces_per_tick: DEFAULT_MAX_DETOUR_TRACES_PER_TICK,
            sleep_when_empty: true,
            debug: BotDebugConfig::default(),
        }
    }
}

impl BotBudgetConfig {
    /// Register scheduler & budget cvars (`bot_sleep_when_empty`, `bot_debug`,
    /// `bot_astar_budget`, `bot_path_queries_per_tick`, `bot_los_budget`).
    pub fn register_cvars(&self, cvars: &mut CvarRegistry) {
        let _ = cvars.register_bool(
            "bot_sleep_when_empty",
            self.sleep_when_empty,
            CvarFlags::ARCHIVE,
        );
        let _ = cvars.register_i32("bot_debug", self.debug.mask as i32, CvarFlags::empty());
        let _ = cvars.register_i32(
            "bot_astar_budget",
            self.max_astar_expansions_per_tick as i32,
            CvarFlags::ARCHIVE,
        );
        let _ = cvars.register_i32(
            "bot_path_queries_per_tick",
            self.max_path_queries_per_tick as i32,
            CvarFlags::ARCHIVE,
        );
        let _ = cvars.register_i32(
            "bot_los_budget",
            self.max_los_traces_per_tick as i32,
            CvarFlags::ARCHIVE,
        );
    }

    /// Refresh budget & debug settings from `cvars` with safe lower/upper clamps.
    pub fn sync_from_cvars(&mut self, cvars: &CvarRegistry) {
        if let Some(sleep) = cvars.get_bool("bot_sleep_when_empty") {
            self.sleep_when_empty = sleep;
        }
        if let Some(mask) = cvars.get_i32("bot_debug") {
            self.debug = BotDebugConfig::from_mask(mask.max(0) as u32);
        }
        if let Some(astar) = cvars.get_i32("bot_astar_budget") {
            self.max_astar_expansions_per_tick = astar.clamp(64, 32_768) as usize;
        }
        if let Some(queries) = cvars.get_i32("bot_path_queries_per_tick") {
            self.max_path_queries_per_tick = queries.clamp(1, 64) as usize;
        }
        if let Some(los) = cvars.get_i32("bot_los_budget") {
            self.max_los_traces_per_tick = los.clamp(4, 512) as usize;
        }
    }

    #[inline]
    fn clamped_fps(&self) -> f32 {
        self.sv_fps.clamp(10, 120) as f32
    }

    #[inline]
    fn ticks_per_cycle(&self, hz: f32, min_hz: f32, max_hz: f32) -> usize {
        let clamped_hz = if hz.is_finite() {
            hz.clamp(min_hz, max_hz)
        } else {
            min_hz
        };
        (self.clamped_fps() / clamped_hz).round().max(1.0) as usize
    }

    /// Number of server ticks between strategic director passes.
    #[inline]
    #[must_use]
    pub fn strategic_period_ticks(&self) -> usize {
        self.ticks_per_cycle(self.strategic_hz, 0.25, 2.0)
    }

    /// Number of server ticks over which all bots rotate through tactical decisions.
    #[inline]
    #[must_use]
    pub fn tactical_period_ticks(&self) -> usize {
        self.ticks_per_cycle(self.tactical_hz, 1.0, 10.0)
    }

    /// Number of server ticks over which all bots rotate through perception scans.
    #[inline]
    #[must_use]
    pub fn perception_period_ticks(&self) -> usize {
        self.ticks_per_cycle(self.perception_hz, 2.0, 20.0)
    }
}

/// Work plan emitted by [`BotScheduler::begin_tick`] describing which bots run in each frequency
/// tier on the current server tick.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BotTickPlan {
    /// Server tick index.
    pub tick: u64,
    /// `true` when `bot_sleep_when_empty` hibernated all AI work because zero humans are connected.
    pub hibernating: bool,
    /// `true` when the team-level strategic director should run on this tick (0.5–1 Hz).
    pub run_strategic: bool,
    /// Bot slots scheduled for tactical goal evaluation on this tick (2–4 Hz staggered).
    pub tactical_bots: Vec<usize>,
    /// Bot slots scheduled for perception scans on this tick (5–10 Hz staggered).
    pub perception_bots: Vec<usize>,
    /// Bot slots scheduled for lightweight steering/aiming (every tick unless hibernating).
    pub steering_bots: Vec<usize>,
}

/// Queued navmesh pathfinding request served in strict round-robin order by [`BotScheduler`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathQueryRequest {
    /// Requesting bot's client slot index.
    pub client_num: usize,
    /// Start position in native id Tech 3 Z-up Quake units.
    pub start: Vec3,
    /// Goal position in native id Tech 3 Z-up Quake units.
    pub goal: Vec3,
    /// Navmesh traversal filter (team, disguise, clearance, area weights).
    pub filter: PathFilter,
    /// Optional blackboard goal identifier associated with this request (for failure cooldowns).
    pub goal_id: Option<u64>,
}

/// Outcome of a scheduled navmesh path query processed within the tick's A* budget.
#[derive(Debug, Clone, PartialEq)]
pub struct ScheduledPathResult {
    /// Requesting bot's client slot index.
    pub client_num: usize,
    /// Associated blackboard goal identifier, if any.
    pub goal_id: Option<u64>,
    /// Resolved path (complete or partial), or `None` if start/goal could not snap to the navmesh.
    pub path: Option<NavPath>,
}

/// Recorded stuck-bot diagnostic event stored in [`BotTickTelemetry`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StuckEventLog {
    pub tick: u64,
    pub now_ms: u64,
    pub client_num: usize,
    pub pos: Vec3,
    /// Tier (`1` = micro-nudge/jump, `2` = repath, `3` = kill fallback).
    pub recovery_tier: u8,
}

/// Per-tick and rolling diagnostic telemetry for [`BotScheduler`].
#[derive(Debug, Clone)]
pub struct BotTickTelemetry {
    pub tick: u64,
    pub hibernating: bool,
    pub active_bots: usize,
    pub strategic_ran: bool,
    pub tactical_scheduled: usize,
    pub perception_scheduled: usize,
    pub steering_scheduled: usize,
    pub path_queries_executed: usize,
    pub path_cache_hits: usize,
    pub path_queue_depth: usize,
    pub astar_expansions_used: usize,
    pub los_traces_used: usize,
    pub total_ticks: u64,
    pub total_hibernated_ticks: u64,
    pub peak_astar_expansions: usize,
    pub peak_los_traces: usize,
    stuck_log: VecDeque<StuckEventLog>,
    stuck_log_capacity: usize,
}

impl Default for BotTickTelemetry {
    fn default() -> Self {
        Self {
            tick: 0,
            hibernating: false,
            active_bots: 0,
            strategic_ran: false,
            tactical_scheduled: 0,
            perception_scheduled: 0,
            steering_scheduled: 0,
            path_queries_executed: 0,
            path_cache_hits: 0,
            path_queue_depth: 0,
            astar_expansions_used: 0,
            los_traces_used: 0,
            total_ticks: 0,
            total_hibernated_ticks: 0,
            peak_astar_expansions: 0,
            peak_los_traces: 0,
            stuck_log: VecDeque::with_capacity(DEFAULT_STUCK_LOG_CAPACITY),
            stuck_log_capacity: DEFAULT_STUCK_LOG_CAPACITY,
        }
    }
}

impl BotTickTelemetry {
    /// Record a stuck recovery event in the bounded ring buffer.
    pub fn record_stuck(&mut self, event: StuckEventLog) {
        while self.stuck_log.len() >= self.stuck_log_capacity {
            self.stuck_log.pop_front();
        }
        self.stuck_log.push_back(event);
    }

    /// Inspect recently logged stuck-bot positions (oldest to newest).
    #[must_use]
    pub fn stuck_events(&self) -> &VecDeque<StuckEventLog> {
        &self.stuck_log
    }

    /// Format a compact single-line telemetry summary suitable for `bot_debug` console output.
    #[must_use]
    pub fn summary_line(&self) -> String {
        format!(
            "tick={} bots={} sleep={} strat={} tact={} perc={} astar={} (peak {}) \
             paths={} cache_hits={} q={} los={} (peak {}) stuck_logged={}",
            self.tick,
            self.active_bots,
            u8::from(self.hibernating),
            u8::from(self.strategic_ran),
            self.tactical_scheduled,
            self.perception_scheduled,
            self.astar_expansions_used,
            self.peak_astar_expansions,
            self.path_queries_executed,
            self.path_cache_hits,
            self.path_queue_depth,
            self.los_traces_used,
            self.peak_los_traces,
            self.stuck_log.len(),
        )
    }
}

/// Multi-rate staggered scheduler and per-tick CPU budget governor for 128–256 bots.
#[derive(Debug, Clone)]
pub struct BotScheduler {
    pub config: BotBudgetConfig,
    tactical_cursor: usize,
    perception_cursor: usize,
    los_service_seq: u64,
    last_los_service: [u64; MAX_BOT_SLOTS],
    path_queue: VecDeque<usize>,
    pending_paths: HashMap<usize, (PathQueryRequest, Vec<Vec3>)>,
    los_traces_this_tick: usize,
    detour_traces_this_tick: usize,
    astar_expansions_this_tick: usize,
    path_queries_this_tick: usize,
    hibernating_this_tick: bool,
    astar_scratch: AStarScratch,
    los_order_scratch: Vec<usize>,
    los_granted_scratch: Vec<usize>,
    telemetry: BotTickTelemetry,
}

impl Default for BotScheduler {
    fn default() -> Self {
        Self::new(BotBudgetConfig::default())
    }
}

impl BotScheduler {
    /// Create a new [`BotScheduler`] governed by `config`.
    #[must_use]
    pub fn new(config: BotBudgetConfig) -> Self {
        Self {
            config,
            tactical_cursor: 0,
            perception_cursor: 0,
            los_service_seq: 0,
            last_los_service: [0; MAX_BOT_SLOTS],
            path_queue: VecDeque::new(),
            pending_paths: HashMap::new(),
            los_traces_this_tick: 0,
            detour_traces_this_tick: 0,
            astar_expansions_this_tick: 0,
            path_queries_this_tick: 0,
            hibernating_this_tick: false,
            astar_scratch: AStarScratch::new(),
            los_order_scratch: Vec::new(),
            los_granted_scratch: Vec::new(),
            telemetry: BotTickTelemetry::default(),
        }
    }

    /// Read-only view of the latest tick telemetry and stuck-position log.
    #[inline]
    #[must_use]
    pub const fn telemetry(&self) -> &BotTickTelemetry {
        &self.telemetry
    }

    /// Record a stuck recovery event into telemetry (and emit a `tracing::debug!` entry when
    /// `BotDebugConfig::STUCK` is enabled).
    pub fn record_stuck_event(
        &mut self,
        tick: u64,
        now_ms: u64,
        client_num: usize,
        pos: Vec3,
        recovery_tier: u8,
    ) {
        self.telemetry.record_stuck(StuckEventLog {
            tick,
            now_ms,
            client_num,
            pos,
            recovery_tier,
        });
        if self.config.debug.has(BotDebugConfig::STUCK) {
            tracing::debug!(
                tick,
                now_ms,
                client_num,
                pos = ?pos,
                recovery_tier,
                "bot stuck recovery triggered"
            );
        }
    }

    /// Number of unique bots currently awaiting a budgeted navmesh path query.
    #[inline]
    #[must_use]
    pub fn pending_path_queries(&self) -> usize {
        self.pending_paths.len()
    }

    /// Remaining LOS raycast traces available in the current tick.
    #[inline]
    #[must_use]
    pub fn remaining_los_traces(&self) -> usize {
        if self.hibernating_this_tick {
            return 0;
        }
        self.config
            .max_los_traces_per_tick
            .saturating_sub(self.los_traces_this_tick)
    }

    /// Remaining proactive wall-detour traces available in the current tick.
    #[inline]
    #[must_use]
    pub fn remaining_detour_traces(&self) -> usize {
        if self.hibernating_this_tick {
            return 0;
        }
        self.config
            .max_detour_traces_per_tick
            .saturating_sub(self.detour_traces_this_tick)
    }

    /// Record `used` proactive wall-detour collision traces against the current tick's budget.
    #[inline]
    pub fn record_detour_traces(&mut self, used: usize) {
        self.detour_traces_this_tick = self.detour_traces_this_tick.saturating_add(used);
    }

    /// Clear transient queues and cursors on map change.
    pub fn on_map_change(&mut self) {
        self.tactical_cursor = 0;
        self.perception_cursor = 0;
        self.los_service_seq = 0;
        self.last_los_service.fill(0);
        self.path_queue.clear();
        self.pending_paths.clear();
        self.los_traces_this_tick = 0;
        self.detour_traces_this_tick = 0;
        self.astar_expansions_this_tick = 0;
        self.path_queries_this_tick = 0;
        self.hibernating_this_tick = false;
        self.astar_scratch.clear();
    }

    /// Remove any queued path request belonging to a disconnected/kicked bot slot.
    pub fn remove_bot(&mut self, client_num: usize) {
        self.pending_paths.remove(&client_num);
    }

    /// Begin a new server tick, resetting per-tick budgets and selecting staggered bot slices for
    /// strategic (0.5-1 Hz), tactical (2-4 Hz), perception (5-10 Hz), and steering every tick.
    ///
    /// When `config.sleep_when_empty && human_count == 0`, returns a hibernating [`BotTickPlan`]
    /// with empty bot buckets and zero budgets.
    pub fn begin_tick(
        &mut self,
        tick: u64,
        human_count: usize,
        active_bots: &[usize],
    ) -> BotTickPlan {
        let mut plan = BotTickPlan::default();
        self.begin_tick_into(tick, human_count, active_bots, &mut plan);
        plan
    }

    /// Zero-allocation variant of [`Self::begin_tick`] reusing the `Vec` buffers inside `plan`.
    pub fn begin_tick_into(
        &mut self,
        tick: u64,
        human_count: usize,
        active_bots: &[usize],
        plan: &mut BotTickPlan,
    ) {
        self.los_traces_this_tick = 0;
        self.detour_traces_this_tick = 0;
        self.astar_expansions_this_tick = 0;
        self.path_queries_this_tick = 0;
        self.telemetry.tick = tick;
        self.telemetry.active_bots = active_bots.len();
        self.telemetry.path_queries_executed = 0;
        self.telemetry.path_cache_hits = 0;
        self.telemetry.astar_expansions_used = 0;
        self.telemetry.los_traces_used = 0;
        self.telemetry.path_queue_depth = self.pending_paths.len();
        self.telemetry.total_ticks = self.telemetry.total_ticks.saturating_add(1);

        let hibernating = self.config.sleep_when_empty && human_count == 0;
        self.hibernating_this_tick = hibernating;
        self.telemetry.hibernating = hibernating;

        plan.tick = tick;
        plan.hibernating = hibernating;
        plan.run_strategic = false;
        plan.tactical_bots.clear();
        plan.perception_bots.clear();
        plan.steering_bots.clear();

        if hibernating || active_bots.is_empty() {
            if hibernating {
                self.telemetry.total_hibernated_ticks =
                    self.telemetry.total_hibernated_ticks.saturating_add(1);
            }
            self.telemetry.strategic_ran = false;
            self.telemetry.tactical_scheduled = 0;
            self.telemetry.perception_scheduled = 0;
            self.telemetry.steering_scheduled = 0;
            return;
        }

        let strategic_period = self.config.strategic_period_ticks().max(1) as u64;
        let run_strategic = tick.is_multiple_of(strategic_period);

        let tactical_period = self.config.tactical_period_ticks().max(1);
        let tactical_batch = active_bots.len().div_ceil(tactical_period);
        select_round_robin_into(
            active_bots,
            &mut self.tactical_cursor,
            tactical_batch,
            &mut plan.tactical_bots,
        );

        let perception_period = self.config.perception_period_ticks().max(1);
        let perception_batch = active_bots.len().div_ceil(perception_period);
        select_round_robin_into(
            active_bots,
            &mut self.perception_cursor,
            perception_batch,
            &mut plan.perception_bots,
        );

        plan.steering_bots.extend_from_slice(active_bots);
        plan.run_strategic = run_strategic;

        self.telemetry.strategic_ran = run_strategic;
        self.telemetry.tactical_scheduled = plan.tactical_bots.len();
        self.telemetry.perception_scheduled = plan.perception_bots.len();
        self.telemetry.steering_scheduled = plan.steering_bots.len();
    }

    /// Share the mesh budget with directed waypoint searches.
    pub(crate) fn waypoint_budget(&self) -> Option<usize> {
        let remaining = self
            .config
            .max_astar_expansions_per_tick
            .saturating_sub(self.astar_expansions_this_tick);
        (!self.hibernating_this_tick
            && remaining > 0
            && self.path_queries_this_tick < self.config.max_path_queries_per_tick)
            .then_some(remaining.min(self.config.max_expansions_per_query.max(1)))
    }

    pub(crate) fn record_path_query(&mut self, expansions: usize) {
        self.path_queries_this_tick += 1;
        self.astar_expansions_this_tick += expansions.max(1);
        self.telemetry.path_queries_executed = self.path_queries_this_tick;
        self.telemetry.astar_expansions_used = self.astar_expansions_this_tick;
        self.telemetry.peak_astar_expansions = self
            .telemetry
            .peak_astar_expansions
            .max(self.astar_expansions_this_tick);
    }

    pub(crate) fn clear_paths(&mut self) {
        self.path_queue.clear();
        self.pending_paths.clear();
        self.telemetry.path_queue_depth = 0;
    }

    /// Queue a navmesh pathfinding request for `req.client_num`.
    ///
    /// If the bot already has a pending request in the queue, its request parameters are updated
    /// in place while preserving its round-robin position so bots neither starve nor duplicate
    /// queue slots.
    pub fn enqueue_path_query(&mut self, req: PathQueryRequest) {
        self.enqueue_routed_path_query(req, Vec::new());
    }

    pub(crate) fn enqueue_routed_path_query(&mut self, req: PathQueryRequest, via: Vec<Vec3>) {
        let client_num = req.client_num;
        let is_new = self.pending_paths.insert(client_num, (req, via)).is_none();
        if is_new {
            self.path_queue.push_back(client_num);
        }
        self.telemetry.path_queue_depth = self.pending_paths.len();
    }

    /// Drain queued pathfinding requests in FIFO round-robin order up to this tick's
    /// `max_path_queries_per_tick` and `max_astar_expansions_per_tick` caps.
    ///
    /// When `sector_cache` is provided, complete paths between the same `(team, disguised_covert,
    /// start_sector, goal_sector)` at the current [`DynamicNavState::generation`] are reused with
    /// zero A* expansions.
    pub fn process_path_queue(
        &mut self,
        nav: &EgwNavMesh,
        dynamic: &DynamicNavState,
        sector_cache: Option<&mut SectorPathCache>,
    ) -> Vec<ScheduledPathResult> {
        self.process_path_queue_with_index(nav, None, dynamic, sector_cache)
    }

    /// Same as [`Self::process_path_queue`], reusing a pre-built [`OffMeshAdjacencyIndex`].
    pub fn process_path_queue_with_index(
        &mut self,
        nav: &EgwNavMesh,
        offmesh_index: Option<&OffMeshAdjacencyIndex>,
        dynamic: &DynamicNavState,
        sector_cache: Option<&mut SectorPathCache>,
    ) -> Vec<ScheduledPathResult> {
        self.process_path_queue_with_fallback(
            nav,
            offmesh_index,
            dynamic,
            sector_cache,
            |_, _, path| path,
        )
    }

    /// Give an incomplete authored route a chance to use the waypoint graph
    /// before spending the rest of this tick's budget on the next queued bot.
    pub(crate) fn process_path_queue_with_fallback(
        &mut self,
        nav: &EgwNavMesh,
        offmesh_index: Option<&OffMeshAdjacencyIndex>,
        dynamic: &DynamicNavState,
        mut sector_cache: Option<&mut SectorPathCache>,
        mut fallback: impl FnMut(&mut Self, &PathQueryRequest, Option<NavPath>) -> Option<NavPath>,
    ) -> Vec<ScheduledPathResult> {
        let mut results = Vec::new();
        if self.hibernating_this_tick {
            return results;
        }

        let max_queries = self.config.max_path_queries_per_tick;
        let max_expansions = self.config.max_astar_expansions_per_tick;
        let per_query_cap = self.config.max_expansions_per_query.max(1);

        while self.path_queries_this_tick < max_queries
            && self.astar_expansions_this_tick < max_expansions
        {
            let Some(client_num) = self.path_queue.pop_front() else {
                break;
            };
            let Some((req, via)) = self.pending_paths.remove(&client_num) else {
                continue;
            };

            // Wide-clearance vehicle routes bypass the coarse 1024u sector cache: vehicles are few
            // and substituting another hull's first waypoint across a 1024u cell sends them into
            // walls or backward. Infantry paths still share cached sector routes keyed by filter.
            // The sector key has no intermediate waypoints.
            let use_sector_cache =
                via.is_empty() && req.filter.min_clearance <= DEFAULT_INFANTRY_CLEARANCE + 1.0;

            if use_sector_cache
                && let Some(cache) = sector_cache.as_deref_mut()
                && let Some(cached_path) =
                    cache.lookup_for_filter(&req.filter, req.start, req.goal, dynamic.generation())
            {
                self.telemetry.path_cache_hits += 1;
                results.push(ScheduledPathResult {
                    client_num,
                    goal_id: req.goal_id,
                    path: Some(cached_path),
                });
                continue;
            }

            let remaining_expansions =
                max_expansions.saturating_sub(self.astar_expansions_this_tick);
            let mut capped_filter = req.filter;
            capped_filter.max_expansions = capped_filter
                .max_expansions
                .min(per_query_cap)
                .min(remaining_expansions)
                .max(1);

            let planned = find_routed_path_with_scratch(
                nav,
                offmesh_index,
                req.start,
                &via,
                req.goal,
                &capped_filter,
                dynamic,
                true,
                &mut self.astar_scratch,
            );
            self.record_path_query(self.astar_scratch.expansions());

            if use_sector_cache
                && let (Some(cache), Some(path)) = (sector_cache.as_deref_mut(), planned.as_ref())
                && !path.partial
            {
                cache.insert_for_filter(&req.filter, req.start, req.goal, path.clone());
            }

            let path = if !via.is_empty() && planned.as_ref().is_none_or(|p| p.partial) {
                fallback(self, &req, planned)
            } else {
                planned
            };
            results.push(ScheduledPathResult {
                client_num,
                goal_id: req.goal_id,
                path,
            });
        }

        self.telemetry.path_queue_depth = self.pending_paths.len();
        results
    }

    /// Consume a single LOS trace from the current tick's budget, returning `false` if exhausted
    /// or hibernating.
    #[inline]
    pub fn consume_los_trace(&mut self) -> bool {
        if self.hibernating_this_tick
            || self.los_traces_this_tick >= self.config.max_los_traces_per_tick
        {
            return false;
        }
        self.los_traces_this_tick += 1;
        self.telemetry.los_traces_used = self.los_traces_this_tick;
        self.telemetry.peak_los_traces = self
            .telemetry
            .peak_los_traces
            .max(self.los_traces_this_tick);
        true
    }

    /// Fairly distribute this tick's remaining LOS raycast budget across `(client_num, requested)`
    /// pairs by prioritizing the longest-unserved bots first so no bot starves regardless of
    /// staggered perception batch alignment at 128–256 player scale.
    pub fn allocate_los_budgets(&mut self, requests: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        self.allocate_los_budgets_into(requests, &mut out);
        out
    }

    /// Zero-allocation variant of [`Self::allocate_los_budgets`] reusing internal scratch buffers
    /// and caller-provided `out`.
    pub fn allocate_los_budgets_into(
        &mut self,
        requests: &[(usize, usize)],
        out: &mut Vec<(usize, usize)>,
    ) {
        out.clear();
        if self.hibernating_this_tick || requests.is_empty() {
            return;
        }
        let mut remaining = self.remaining_los_traces();
        if remaining == 0 {
            return;
        }

        // Order active requesters by least-recently-served sequence (ties broken by slot index) so
        // staggered perception subsets can never phase-lock and starve any bot.
        self.los_order_scratch.clear();
        for (i, &(_, req)) in requests.iter().enumerate() {
            if req > 0 {
                self.los_order_scratch.push(i);
            }
        }
        let last_los_service = &self.last_los_service;
        self.los_order_scratch.sort_by_key(|&i| {
            let slot = requests[i].0;
            let last_seq = last_los_service.get(slot).copied().unwrap_or(0);
            (last_seq, slot)
        });

        self.los_granted_scratch.clear();
        self.los_granted_scratch.resize(requests.len(), 0);

        for &idx in &self.los_order_scratch {
            if remaining == 0 {
                break;
            }
            self.los_granted_scratch[idx] = 1;
            remaining -= 1;
            self.los_service_seq = self.los_service_seq.saturating_add(1);
            let slot = requests[idx].0;
            if let Some(entry) = self.last_los_service.get_mut(slot) {
                *entry = self.los_service_seq;
            }
        }

        if remaining > 0 {
            for &idx in &self.los_order_scratch {
                if remaining == 0 {
                    break;
                }
                let extra_need = requests[idx]
                    .1
                    .saturating_sub(self.los_granted_scratch[idx]);
                if extra_need > 0 {
                    let take = extra_need.min(remaining);
                    self.los_granted_scratch[idx] += take;
                    remaining -= take;
                }
            }
        }

        let mut total_granted = 0usize;
        for (i, &count) in self.los_granted_scratch.iter().enumerate() {
            if count > 0 {
                total_granted += count;
                out.push((requests[i].0, count));
            }
        }

        self.los_traces_this_tick += total_granted;
        self.telemetry.los_traces_used = self.los_traces_this_tick;
        self.telemetry.peak_los_traces = self
            .telemetry
            .peak_los_traces
            .max(self.los_traces_this_tick);
    }
}

fn select_round_robin_into(
    items: &[usize],
    cursor: &mut usize,
    count: usize,
    out: &mut Vec<usize>,
) {
    out.clear();
    if items.is_empty() || count == 0 {
        return;
    }
    let n = items.len();
    let take = count.min(n);
    let start = *cursor % n;
    out.reserve(take);
    for offset in 0..take {
        out.push(items[(start + offset) % n]);
    }
    *cursor = (start + take) % n;
}

const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0100_0000_01b3;

#[inline]
fn fnv1a_feed_bytes(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV1A_PRIME);
    }
    hash
}

#[inline]
fn fnv1a_feed_u64(hash: u64, mut val: u64) -> u64 {
    let mut buf = [0u8; 20];
    let mut pos = buf.len();
    if val == 0 {
        pos -= 1;
        buf[pos] = b'0';
    } else {
        while val > 0 {
            pos -= 1;
            buf[pos] = b'0' + (val % 10) as u8;
            val /= 10;
        }
    }
    fnv1a_feed_bytes(hash, &buf[pos..])
}

#[inline]
fn fnv1a_feed_i32(mut hash: u64, val: i32) -> u64 {
    if val < 0 {
        hash = fnv1a_feed_bytes(hash, b"-");
    }
    fnv1a_feed_u64(hash, u64::from(val.unsigned_abs()))
}

/// Stable 64-bit FNV-1a hash helper to derive compact [`super::TeamBlackboard`] goal IDs from
/// entity or objective names without per-tick `String` allocations.
#[must_use]
pub fn blackboard_goal_id(name: &str) -> u64 {
    fnv1a_feed_bytes(FNV1A_OFFSET_BASIS, name.as_bytes())
}

/// Zero-allocation equivalent of `blackboard_goal_id(&format!("{prefix}:{mid}:{tail}"))`.
#[must_use]
pub fn blackboard_goal_id_str_usize(prefix: &str, mid: &str, tail: usize) -> u64 {
    let h = fnv1a_feed_bytes(FNV1A_OFFSET_BASIS, prefix.as_bytes());
    let h = fnv1a_feed_bytes(h, b":");
    let h = fnv1a_feed_bytes(h, mid.as_bytes());
    let h = fnv1a_feed_bytes(h, b":");
    fnv1a_feed_u64(h, tail as u64)
}

/// Zero-allocation equivalent of `blackboard_goal_id(&format!("{prefix}:{a}:{b}"))`.
#[must_use]
pub fn blackboard_goal_id_u2(prefix: &str, a: usize, b: usize) -> u64 {
    let h = fnv1a_feed_bytes(FNV1A_OFFSET_BASIS, prefix.as_bytes());
    let h = fnv1a_feed_bytes(h, b":");
    let h = fnv1a_feed_u64(h, a as u64);
    let h = fnv1a_feed_bytes(h, b":");
    fnv1a_feed_u64(h, b as u64)
}

/// Zero-allocation equivalent of `blackboard_goal_id(&format!("{prefix}:{a}"))`.
#[must_use]
pub fn blackboard_goal_id_i1(prefix: &str, a: i32) -> u64 {
    let h = fnv1a_feed_bytes(FNV1A_OFFSET_BASIS, prefix.as_bytes());
    let h = fnv1a_feed_bytes(h, b":");
    fnv1a_feed_i32(h, a)
}

/// Zero-allocation equivalent of `blackboard_goal_id(&format!("{prefix}:{a}:{b}"))`.
#[must_use]
pub fn blackboard_goal_id_i_u(prefix: &str, a: i32, b: u8) -> u64 {
    let h = fnv1a_feed_bytes(FNV1A_OFFSET_BASIS, prefix.as_bytes());
    let h = fnv1a_feed_bytes(h, b":");
    let h = fnv1a_feed_i32(h, a);
    let h = fnv1a_feed_bytes(h, b":");
    fnv1a_feed_u64(h, u64::from(b))
}
