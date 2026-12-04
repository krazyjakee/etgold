//! Large-scale bot AI scheduler, perception/pathfinding budgets, shared team blackboard, and
//! spatial/path acceleration for 128–256 player servers (#161).
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed Z-up (`glam::Vec3`), designed to keep
//! per-tick CPU work strictly bounded regardless of bot count (`sv_fps 20–40`):
//! - [`BotScheduler`]: staggered multi-rate buckets (strategic @ 0.5–1 Hz, tactical @ 2–4 Hz,
//!   perception @ 5–10 Hz, steering every tick) plus strict per-tick round-robin quotas on A*
//!   polygon expansions, path queries, and LOS raycasts, with optional `bot_sleep_when_empty`
//!   hibernation.
//! - [`TeamBlackboard`]: Omni-bot-inspired per-team goal slot reservations
//!   (`MaxUsers_InProgress` / `MaxUsers_InUse`) and per-bot failure cooldowns (`BlackboardDelay`)
//!   preventing 64–128 teammates from dogpiling or thrashing unreachable goals.
//! - [`SectorPathCache`]: shared high-level sector-to-sector path reuse across squadmates,
//!   automatically invalidated whenever [`DynamicNavState::generation`] advances.
//! - [`BotSpatialGrid`]: uniform XY spatial hash grid broadphase (`O(1)` cell lookup) for neighbor
//!   filtering before LOS traces, proximity hazard checks, and pickup watches.
//! - [`BotVoiceThrottle`]: scale-aware inverse-bot-count radio/voice chat throttling.
//! - [`BotDebugConfig`] & [`BotTickTelemetry`]: lightweight `bot_debug` diagnostics, budget
//!   counters, and bounded stuck-position ring buffer.

use std::collections::{HashMap, VecDeque};

use etgold_bsp::EgwNavMesh;
use etgold_cvar::{CvarFlags, CvarRegistry};
use glam::Vec3;

use super::lifecycle::MAX_BOT_SLOTS;
use super::path::{BotTeam, DynamicNavState, NavPath, PathFilter, find_path_allowing_partial};

/// Default server tick rate assumed by [`BotBudgetConfig`] (`sv_fps 20`).
pub const DEFAULT_SCHEDULER_SV_FPS: u32 = 20;
/// Default strategic director cadence in Hz (0.5–1 Hz).
pub const DEFAULT_STRATEGIC_HZ: f32 = 1.0;
/// Default tactical decision cadence in Hz (2–4 Hz).
pub const DEFAULT_TACTICAL_HZ: f32 = 4.0;
/// Default perception scan cadence in Hz (5–10 Hz).
pub const DEFAULT_PERCEPTION_HZ: f32 = 10.0;
/// Default hard cap on total A* polygon expansions across all bots per server tick.
pub const DEFAULT_MAX_ASTAR_EXPANSIONS_PER_TICK: usize = 2_048;
/// Default hard cap on A* path queries started per server tick.
pub const DEFAULT_MAX_PATH_QUERIES_PER_TICK: usize = 8;
/// Default per-query expansion cap so a single complex path never exhausts the tick budget.
pub const DEFAULT_MAX_EXPANSIONS_PER_QUERY: usize = 512;
/// Default hard cap on `CollisionWorld` LOS raycasts across all bots per server tick.
pub const DEFAULT_MAX_LOS_TRACES_PER_TICK: usize = 64;
/// Default uniform XY cell size (Quake units) for [`BotSpatialGrid`].
pub const DEFAULT_SPATIAL_GRID_CELL_SIZE: f32 = 512.0;
/// Default sector dimension (Quake units) for [`SectorPathCache`] keys.
pub const DEFAULT_SECTOR_SIZE: f32 = 1_024.0;
/// Default maximum cached sector-to-sector paths retained in [`SectorPathCache`].
pub const DEFAULT_SECTOR_CACHE_CAPACITY: usize = 512;
/// Default capacity of the stuck-position telemetry ring buffer.
pub const DEFAULT_STUCK_LOG_CAPACITY: usize = 64;
/// Default per-bot voice cooldown base (ms) scaled inversely with team bot count.
pub const DEFAULT_VOICE_BASE_COOLDOWN_MS: u64 = 4_000;
/// Default global team voice channel cooldown base (ms).
pub const DEFAULT_TEAM_VOICE_COOLDOWN_MS: u64 = 1_500;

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
    /// Initial per-tick A* polygon expansion budget.
    pub astar_budget: usize,
    /// Initial per-tick path query budget.
    pub path_query_budget: usize,
    /// Initial per-tick LOS trace budget.
    pub los_trace_budget: usize,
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
    /// Actual A* polygon expansions charged to this tick's budget (`0` on sector cache hit).
    pub expansions_used: usize,
    /// `true` if served directly from [`SectorPathCache`] without running A*.
    pub from_sector_cache: bool,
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

/// Multi-rate staggered scheduler and per-tick CPU budget governor for 128–256 bots (#161).
#[derive(Debug, Clone)]
pub struct BotScheduler {
    pub config: BotBudgetConfig,
    tactical_cursor: usize,
    perception_cursor: usize,
    los_service_seq: u64,
    last_los_service: [u64; MAX_BOT_SLOTS],
    path_queue: VecDeque<usize>,
    pending_paths: HashMap<usize, PathQueryRequest>,
    los_traces_this_tick: usize,
    astar_expansions_this_tick: usize,
    path_queries_this_tick: usize,
    hibernating_this_tick: bool,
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
            astar_expansions_this_tick: 0,
            path_queries_this_tick: 0,
            hibernating_this_tick: false,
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

    /// Remaining A* polygon expansions available in the current tick.
    #[inline]
    #[must_use]
    pub fn remaining_astar_expansions(&self) -> usize {
        if self.hibernating_this_tick {
            return 0;
        }
        self.config
            .max_astar_expansions_per_tick
            .saturating_sub(self.astar_expansions_this_tick)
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
        self.astar_expansions_this_tick = 0;
        self.path_queries_this_tick = 0;
        self.hibernating_this_tick = false;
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
        self.los_traces_this_tick = 0;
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

        if hibernating || active_bots.is_empty() {
            if hibernating {
                self.telemetry.total_hibernated_ticks =
                    self.telemetry.total_hibernated_ticks.saturating_add(1);
            }
            self.telemetry.strategic_ran = false;
            self.telemetry.tactical_scheduled = 0;
            self.telemetry.perception_scheduled = 0;
            self.telemetry.steering_scheduled = 0;
            return BotTickPlan {
                tick,
                hibernating,
                ..BotTickPlan::default()
            };
        }

        let strategic_period = self.config.strategic_period_ticks().max(1) as u64;
        let run_strategic = tick.is_multiple_of(strategic_period);

        let tactical_period = self.config.tactical_period_ticks().max(1);
        let tactical_batch = active_bots.len().div_ceil(tactical_period);
        let tactical_bots =
            select_round_robin(active_bots, &mut self.tactical_cursor, tactical_batch);

        let perception_period = self.config.perception_period_ticks().max(1);
        let perception_batch = active_bots.len().div_ceil(perception_period);
        let perception_bots =
            select_round_robin(active_bots, &mut self.perception_cursor, perception_batch);

        let steering_bots = active_bots.to_vec();

        self.telemetry.strategic_ran = run_strategic;
        self.telemetry.tactical_scheduled = tactical_bots.len();
        self.telemetry.perception_scheduled = perception_bots.len();
        self.telemetry.steering_scheduled = steering_bots.len();

        BotTickPlan {
            tick,
            hibernating: false,
            run_strategic,
            tactical_bots,
            perception_bots,
            steering_bots,
            astar_budget: self.config.max_astar_expansions_per_tick,
            path_query_budget: self.config.max_path_queries_per_tick,
            los_trace_budget: self.config.max_los_traces_per_tick,
        }
    }

    /// Queue a navmesh pathfinding request for `req.client_num`.
    ///
    /// If the bot already has a pending request in the queue, its request parameters are updated
    /// in place while preserving its round-robin position so bots neither starve nor duplicate
    /// queue slots.
    pub fn enqueue_path_query(&mut self, req: PathQueryRequest) {
        let client_num = req.client_num;
        let is_new = self.pending_paths.insert(client_num, req).is_none();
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
        mut sector_cache: Option<&mut SectorPathCache>,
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
            let Some(req) = self.pending_paths.remove(&client_num) else {
                continue;
            };

            if let Some(cache) = sector_cache.as_deref_mut()
                && let Some(cached_path) = cache.lookup(
                    req.filter.team,
                    req.filter.disguised_covert,
                    req.start,
                    req.goal,
                    dynamic.generation(),
                )
            {
                self.telemetry.path_cache_hits += 1;
                results.push(ScheduledPathResult {
                    client_num,
                    goal_id: req.goal_id,
                    path: Some(cached_path),
                    expansions_used: 0,
                    from_sector_cache: true,
                });
                continue;
            }

            let remaining_expansions =
                max_expansions.saturating_sub(self.astar_expansions_this_tick);
            if remaining_expansions == 0 {
                // Re-insert at the front to preserve FIFO fairness on the next tick.
                self.pending_paths.insert(client_num, req);
                self.path_queue.push_front(client_num);
                break;
            }

            let mut capped_filter = req.filter;
            capped_filter.max_expansions = capped_filter
                .max_expansions
                .min(per_query_cap)
                .min(remaining_expansions)
                .max(1);

            let planned =
                find_path_allowing_partial(nav, req.start, req.goal, &capped_filter, dynamic);
            let expansions_used = planned
                .as_ref()
                .map_or(1, |p| p.expansions.max(1))
                .min(remaining_expansions);

            self.path_queries_this_tick += 1;
            self.astar_expansions_this_tick += expansions_used;

            if let (Some(cache), Some(path)) = (sector_cache.as_deref_mut(), planned.as_ref())
                && !path.partial
            {
                cache.insert(
                    req.filter.team,
                    req.filter.disguised_covert,
                    req.start,
                    req.goal,
                    path.clone(),
                );
            }

            results.push(ScheduledPathResult {
                client_num,
                goal_id: req.goal_id,
                path: planned,
                expansions_used,
                from_sector_cache: false,
            });
        }

        self.telemetry.path_queries_executed = self.path_queries_this_tick;
        self.telemetry.astar_expansions_used = self.astar_expansions_this_tick;
        self.telemetry.peak_astar_expansions = self
            .telemetry
            .peak_astar_expansions
            .max(self.astar_expansions_this_tick);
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
    ///
    /// Pass 1 grants 1 trace per requester in oldest-served order; Pass 2 distributes any leftover
    /// budget up to each bot's requested count. Total granted traces never exceed
    /// `remaining_los_traces()`.
    pub fn allocate_los_budgets(&mut self, requests: &[(usize, usize)]) -> Vec<(usize, usize)> {
        if self.hibernating_this_tick || requests.is_empty() {
            return Vec::new();
        }
        let mut remaining = self.remaining_los_traces();
        if remaining == 0 {
            return Vec::new();
        }

        // Order active requesters by least-recently-served sequence (ties broken by slot index) so
        // staggered perception subsets can never phase-lock and starve any bot.
        let mut order: Vec<usize> = (0..requests.len()).filter(|&i| requests[i].1 > 0).collect();
        order.sort_by_key(|&i| {
            let slot = requests[i].0;
            let last_seq = self.last_los_service.get(slot).copied().unwrap_or(0);
            (last_seq, slot)
        });

        let mut granted = vec![0usize; requests.len()];

        // Pass 1: grant 1 trace to each longest-waiting requester.
        for &idx in &order {
            if remaining == 0 {
                break;
            }
            granted[idx] = 1;
            remaining -= 1;
            self.los_service_seq = self.los_service_seq.saturating_add(1);
            let slot = requests[idx].0;
            if let Some(entry) = self.last_los_service.get_mut(slot) {
                *entry = self.los_service_seq;
            }
        }

        // Pass 2: distribute leftover budget up to each bot's requested count.
        if remaining > 0 {
            for &idx in &order {
                if remaining == 0 {
                    break;
                }
                let extra_need = requests[idx].1.saturating_sub(granted[idx]);
                if extra_need > 0 {
                    let take = extra_need.min(remaining);
                    granted[idx] += take;
                    remaining -= take;
                }
            }
        }

        let mut total_granted = 0usize;
        let mut out = Vec::new();
        for (i, &count) in granted.iter().enumerate() {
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
        out
    }
}

fn select_round_robin(items: &[usize], cursor: &mut usize, count: usize) -> Vec<usize> {
    if items.is_empty() || count == 0 {
        return Vec::new();
    }
    let n = items.len();
    let take = count.min(n);
    let start = *cursor % n;
    let mut out = Vec::with_capacity(take);
    for offset in 0..take {
        out.push(items[(start + offset) % n]);
    }
    *cursor = (start + take) % n;
    out
}

/// Stable 64-bit FNV-1a hash helper to derive compact [`TeamBlackboard`] goal IDs from entity or
/// objective names without per-tick `String` allocations.
#[must_use]
pub fn blackboard_goal_id(name: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Per-goal concurrency caps mirroring Omni-bot's `MaxUsers_InProgress` and `MaxUsers_InUse`
/// reservation model (#161).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoalSlotCaps {
    /// Maximum teammates simultaneously travelling toward this goal (`InProgress`).
    pub max_in_progress: usize,
    /// Maximum teammates simultaneously occupying/operating this goal (`InUse`).
    pub max_in_use: usize,
}

impl Default for GoalSlotCaps {
    fn default() -> Self {
        Self {
            max_in_progress: 2,
            max_in_use: 1,
        }
    }
}

impl GoalSlotCaps {
    /// Convenience constructor for explicit `(in_progress, in_use)` limits.
    #[inline]
    #[must_use]
    pub const fn new(max_in_progress: usize, max_in_use: usize) -> Self {
        Self {
            max_in_progress,
            max_in_use,
        }
    }
}

/// Reservation phase of a bot on a shared team goal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GoalReservationPhase {
    /// Bot is en route to the goal (`MaxUsers_InProgress`).
    InProgress,
    /// Bot has arrived and is actively operating/occupying the goal (`MaxUsers_InUse`).
    InUse,
}

#[derive(Debug, Clone)]
struct GoalSlotState {
    caps: GoalSlotCaps,
    in_progress: Vec<usize>,
    in_use: Vec<usize>,
}

impl Default for GoalSlotState {
    fn default() -> Self {
        Self {
            caps: GoalSlotCaps::default(),
            in_progress: Vec::new(),
            in_use: Vec::new(),
        }
    }
}

/// Shared per-team coordination blackboard preventing bot dogpiling (`MaxUsers_InProgress` /
/// `MaxUsers_InUse`) and pathfinding thrash (`BlackboardDelay`) at 128–256 player scale (#161).
#[derive(Debug, Clone, Default)]
pub struct TeamBlackboard {
    slots: HashMap<(BotTeam, u64), GoalSlotState>,
    delays: HashMap<(usize, u64), u64>,
}

impl TeamBlackboard {
    /// Create an empty [`TeamBlackboard`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear all reservations and delays (e.g. on map change or round restart).
    pub fn clear(&mut self) {
        self.slots.clear();
        self.delays.clear();
    }

    /// Configure explicit `MaxUsers_InProgress` / `MaxUsers_InUse` caps for `(team, goal_id)`.
    pub fn set_goal_caps(&mut self, team: BotTeam, goal_id: u64, caps: GoalSlotCaps) {
        let entry = self.slots.entry((team, goal_id)).or_default();
        entry.caps = caps;
    }

    /// Current configured caps for `(team, goal_id)` (or [`GoalSlotCaps::default`] if unset).
    #[must_use]
    pub fn goal_caps(&self, team: BotTeam, goal_id: u64) -> GoalSlotCaps {
        self.slots
            .get(&(team, goal_id))
            .map_or_else(GoalSlotCaps::default, |s| s.caps)
    }

    /// Record a per-bot `BlackboardDelay` cooldown so `bot_slot` skips `goal_id` until
    /// `now_ms + duration_ms`.
    pub fn set_delay(&mut self, bot_slot: usize, goal_id: u64, duration_ms: u64, now_ms: u64) {
        if duration_ms == 0 {
            self.delays.remove(&(bot_slot, goal_id));
            return;
        }
        let expires = now_ms.saturating_add(duration_ms);
        self.delays
            .entry((bot_slot, goal_id))
            .and_modify(|prev| *prev = (*prev).max(expires))
            .or_insert(expires);
    }

    /// Returns `true` if `bot_slot` is currently under a `BlackboardDelay` for `goal_id`.
    #[inline]
    #[must_use]
    pub fn is_delayed(&self, bot_slot: usize, goal_id: u64, now_ms: u64) -> bool {
        self.delays
            .get(&(bot_slot, goal_id))
            .is_some_and(|&expires| now_ms < expires)
    }

    /// Remove expired `BlackboardDelay` entries to keep memory bounded across long matches.
    pub fn prune_expired_delays(&mut self, now_ms: u64) {
        self.delays.retain(|_, &mut expires| now_ms < expires);
    }

    /// Returns `true` if `bot_slot` is not delayed and either already holds a reservation for
    /// `(team, goal_id)` in `phase` or a free slot exists under the configured cap.
    #[must_use]
    pub fn can_reserve(
        &self,
        team: BotTeam,
        bot_slot: usize,
        goal_id: u64,
        phase: GoalReservationPhase,
        now_ms: u64,
    ) -> bool {
        if self.is_delayed(bot_slot, goal_id, now_ms) {
            return false;
        }
        let Some(state) = self.slots.get(&(team, goal_id)) else {
            let defaults = GoalSlotCaps::default();
            return match phase {
                GoalReservationPhase::InProgress => defaults.max_in_progress > 0,
                GoalReservationPhase::InUse => defaults.max_in_use > 0,
            };
        };
        match phase {
            GoalReservationPhase::InProgress => {
                state.in_progress.contains(&bot_slot)
                    || state.in_use.contains(&bot_slot)
                    || state.in_progress.len() < state.caps.max_in_progress
            }
            GoalReservationPhase::InUse => {
                state.in_use.contains(&bot_slot) || state.in_use.len() < state.caps.max_in_use
            }
        }
    }

    /// Attempt to reserve `(team, goal_id)` in `phase` for `bot_slot`.
    ///
    /// Promoting a bot from [`GoalReservationPhase::InProgress`] to [`GoalReservationPhase::InUse`]
    /// atomically vacates its `InProgress` slot once the `InUse` slot is acquired.
    pub fn reserve(
        &mut self,
        team: BotTeam,
        bot_slot: usize,
        goal_id: u64,
        phase: GoalReservationPhase,
        now_ms: u64,
    ) -> bool {
        if self.is_delayed(bot_slot, goal_id, now_ms) {
            return false;
        }
        let state = self.slots.entry((team, goal_id)).or_default();
        match phase {
            GoalReservationPhase::InProgress => {
                if state.in_progress.contains(&bot_slot) || state.in_use.contains(&bot_slot) {
                    return true;
                }
                if state.in_progress.len() >= state.caps.max_in_progress {
                    return false;
                }
                state.in_progress.push(bot_slot);
                true
            }
            GoalReservationPhase::InUse => {
                if state.in_use.contains(&bot_slot) {
                    return true;
                }
                if state.in_use.len() >= state.caps.max_in_use {
                    return false;
                }
                state.in_progress.retain(|&s| s != bot_slot);
                state.in_use.push(bot_slot);
                true
            }
        }
    }

    /// Release any `InProgress` or `InUse` reservation held by `bot_slot` on `(team, goal_id)`.
    pub fn release(&mut self, team: BotTeam, bot_slot: usize, goal_id: u64) {
        if let Some(state) = self.slots.get_mut(&(team, goal_id)) {
            state.in_progress.retain(|&s| s != bot_slot);
            state.in_use.retain(|&s| s != bot_slot);
        }
    }

    /// Release every reservation held by `bot_slot` across all goals (e.g. on death, team switch,
    /// or disconnect).
    pub fn release_all_for_bot(&mut self, bot_slot: usize) {
        for state in self.slots.values_mut() {
            state.in_progress.retain(|&s| s != bot_slot);
            state.in_use.retain(|&s| s != bot_slot);
        }
    }

    /// Current number of teammates reserving `(team, goal_id)` in `InProgress`.
    #[must_use]
    pub fn users_in_progress(&self, team: BotTeam, goal_id: u64) -> usize {
        self.slots
            .get(&(team, goal_id))
            .map_or(0, |s| s.in_progress.len())
    }

    /// Current number of teammates occupying `(team, goal_id)` in `InUse`.
    #[must_use]
    pub fn users_in_use(&self, team: BotTeam, goal_id: u64) -> usize {
        self.slots
            .get(&(team, goal_id))
            .map_or(0, |s| s.in_use.len())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SectorPathKey {
    team: BotTeam,
    disguised_covert: bool,
    start_sector: (i32, i32),
    goal_sector: (i32, i32),
}

/// Shared sector-to-sector high-level path cache reused across squadmates moving between the same
/// territory/world sectors (#161).
///
/// Automatically clears whenever [`DynamicNavState::generation`] changes (e.g. a bridge is built
/// or a barricade is blown).
#[derive(Debug, Clone)]
pub struct SectorPathCache {
    sector_size: f32,
    max_entries: usize,
    nav_generation: u64,
    entries: HashMap<SectorPathKey, NavPath>,
    order: VecDeque<SectorPathKey>,
    hits: u64,
    misses: u64,
}

impl Default for SectorPathCache {
    fn default() -> Self {
        Self::new(DEFAULT_SECTOR_SIZE, DEFAULT_SECTOR_CACHE_CAPACITY)
    }
}

impl SectorPathCache {
    /// Create a new [`SectorPathCache`] with cell width `sector_size` and capacity `max_entries`.
    #[must_use]
    pub fn new(sector_size: f32, max_entries: usize) -> Self {
        let valid_size = if sector_size.is_finite() && sector_size >= 64.0 {
            sector_size
        } else {
            DEFAULT_SECTOR_SIZE
        };
        Self {
            sector_size: valid_size,
            max_entries: max_entries.max(16),
            nav_generation: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
            hits: 0,
            misses: 0,
        }
    }

    /// Quantize a Z-up world position into its XY sector coordinates.
    #[inline]
    #[must_use]
    pub fn sector_of(&self, pos: Vec3) -> (i32, i32) {
        (
            (pos.x / self.sector_size).floor() as i32,
            (pos.y / self.sector_size).floor() as i32,
        )
    }

    /// Clear all cached sector paths and reset counters.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    /// Number of cached sector-to-sector paths currently stored.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no cached paths are stored.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Cumulative cache hit count.
    #[inline]
    #[must_use]
    pub const fn hits(&self) -> u64 {
        self.hits
    }

    /// Cumulative cache miss count.
    #[inline]
    #[must_use]
    pub const fn misses(&self) -> u64 {
        self.misses
    }

    /// Look up a reusable path between `start`'s and `goal`'s sectors for `nav_generation`.
    ///
    /// Returns `None` when start and goal lie in the same local sector (so fine local A* runs),
    /// or when the cache generation is stale.
    pub fn lookup(
        &mut self,
        team: BotTeam,
        disguised_covert: bool,
        start: Vec3,
        goal: Vec3,
        nav_generation: u64,
    ) -> Option<NavPath> {
        if self.nav_generation != nav_generation {
            self.clear();
            self.nav_generation = nav_generation;
        }
        let start_sector = self.sector_of(start);
        let goal_sector = self.sector_of(goal);
        if start_sector == goal_sector {
            self.misses += 1;
            return None;
        }
        let key = SectorPathKey {
            team,
            disguised_covert,
            start_sector,
            goal_sector,
        };
        if let Some(cached) = self.entries.get(&key) {
            self.hits += 1;
            let mut adapted = cached.clone();
            if let Some(first) = adapted.waypoints.first_mut() {
                first.pos = start;
            }
            if let Some(last) = adapted.waypoints.last_mut() {
                last.pos = goal;
            }
            Some(adapted)
        } else {
            self.misses += 1;
            None
        }
    }

    /// Cache a complete sector-to-sector `path` for reuse by squadmates.
    pub fn insert(
        &mut self,
        team: BotTeam,
        disguised_covert: bool,
        start: Vec3,
        goal: Vec3,
        path: NavPath,
    ) {
        if path.partial {
            return;
        }
        if self.nav_generation != path.nav_generation {
            self.clear();
            self.nav_generation = path.nav_generation;
        }
        let start_sector = self.sector_of(start);
        let goal_sector = self.sector_of(goal);
        if start_sector == goal_sector {
            return;
        }
        let key = SectorPathKey {
            team,
            disguised_covert,
            start_sector,
            goal_sector,
        };
        if self.entries.contains_key(&key) {
            self.entries.insert(key, path);
            return;
        }
        while self.entries.len() >= self.max_entries {
            if let Some(evicted) = self.order.pop_front() {
                self.entries.remove(&evicted);
            } else {
                break;
            }
        }
        self.order.push_back(key);
        self.entries.insert(key, path);
    }
}

/// Bitflags classifying entries indexed in [`BotSpatialGrid`].
pub mod spatial_flags {
    pub const PLAYER_ALIVE: u32 = 1 << 0;
    pub const PLAYER_WOUNDED: u32 = 1 << 1;
    pub const HAZARD: u32 = 1 << 2;
    pub const PICKUP: u32 = 1 << 3;
    pub const VEHICLE: u32 = 1 << 4;
}

/// Lightweight entry stored in [`BotSpatialGrid`] for broadphase neighbor filtering.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpatialEntry {
    pub id: usize,
    pub team: BotTeam,
    pub pos: Vec3,
    pub flags: u32,
}

/// Uniform XY spatial hash grid broadphase (`O(1)` cell lookup) used before issuing LOS raycasts,
/// proximity hazard checks, or pickup/revive watches (#161).
#[derive(Debug, Clone)]
pub struct BotSpatialGrid {
    cell_size: f32,
    inv_cell_size: f32,
    cells: HashMap<(i32, i32), Vec<SpatialEntry>>,
    count: usize,
}

impl Default for BotSpatialGrid {
    fn default() -> Self {
        Self::new(DEFAULT_SPATIAL_GRID_CELL_SIZE)
    }
}

impl BotSpatialGrid {
    /// Create a spatial grid with XY cell width `cell_size` (clamped `>= 32.0` Quake units).
    #[must_use]
    pub fn new(cell_size: f32) -> Self {
        let valid = if cell_size.is_finite() && cell_size >= 32.0 {
            cell_size
        } else {
            DEFAULT_SPATIAL_GRID_CELL_SIZE
        };
        Self {
            cell_size: valid,
            inv_cell_size: 1.0 / valid,
            cells: HashMap::new(),
            count: 0,
        }
    }

    /// Configured XY cell size in Quake units.
    #[inline]
    #[must_use]
    pub const fn cell_size(&self) -> f32 {
        self.cell_size
    }

    /// Total number of indexed entries.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.count
    }

    /// Returns `true` if the grid contains no entries.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Clear all cells while preserving allocated buckets for reuse on the next tick.
    pub fn clear(&mut self) {
        for bucket in self.cells.values_mut() {
            bucket.clear();
        }
        self.count = 0;
    }

    #[inline]
    fn cell_coords(&self, x: f32, y: f32) -> (i32, i32) {
        (
            (x * self.inv_cell_size).floor() as i32,
            (y * self.inv_cell_size).floor() as i32,
        )
    }

    /// Insert `entry` into its XY cell (ignoring non-finite positions safely).
    pub fn insert(&mut self, entry: SpatialEntry) {
        if !entry.pos.is_finite() {
            return;
        }
        let cell = self.cell_coords(entry.pos.x, entry.pos.y);
        self.cells.entry(cell).or_default().push(entry);
        self.count += 1;
    }

    /// Populate `out` with all entries within 3D Euclidean distance `radius` of `center` whose
    /// `flags` contain all bits in `required_flags` (`0` matches all entries).
    pub fn query_radius(
        &self,
        center: Vec3,
        radius: f32,
        required_flags: u32,
        out: &mut Vec<SpatialEntry>,
    ) {
        out.clear();
        if !center.is_finite() || !radius.is_finite() || radius < 0.0 {
            return;
        }
        let radius_sq = radius * radius;
        let (min_cx, min_cy) = self.cell_coords(center.x - radius, center.y - radius);
        let (max_cx, max_cy) = self.cell_coords(center.x + radius, center.y + radius);
        for cx in min_cx..=max_cx {
            for cy in min_cy..=max_cy {
                let Some(bucket) = self.cells.get(&(cx, cy)) else {
                    continue;
                };
                for &entry in bucket {
                    if (entry.flags & required_flags) == required_flags
                        && entry.pos.distance_squared(center) <= radius_sq
                    {
                        out.push(entry);
                    }
                }
            }
        }
    }

    /// Return the closest entry within `radius` of `center` matching `pred` along with its
    /// Euclidean distance.
    #[must_use]
    pub fn query_nearest(
        &self,
        center: Vec3,
        radius: f32,
        mut pred: impl FnMut(&SpatialEntry) -> bool,
    ) -> Option<(SpatialEntry, f32)> {
        if !center.is_finite() || !radius.is_finite() || radius < 0.0 {
            return None;
        }
        let mut best: Option<(SpatialEntry, f32)> = None;
        let mut best_dist_sq = radius * radius;
        let (min_cx, min_cy) = self.cell_coords(center.x - radius, center.y - radius);
        let (max_cx, max_cy) = self.cell_coords(center.x + radius, center.y + radius);
        for cx in min_cx..=max_cx {
            for cy in min_cy..=max_cy {
                let Some(bucket) = self.cells.get(&(cx, cy)) else {
                    continue;
                };
                for &entry in bucket {
                    let dist_sq = entry.pos.distance_squared(center);
                    if dist_sq <= best_dist_sq && pred(&entry) {
                        best_dist_sq = dist_sq;
                        best = Some((entry, dist_sq.sqrt()));
                    }
                }
            }
        }
        best
    }
}

/// Scale-aware inverse-bot-count voice-chat throttle preventing radio spam at 64–256 players
/// (#161).
#[derive(Debug, Clone)]
pub struct BotVoiceThrottle {
    base_bot_cooldown_ms: u64,
    base_team_cooldown_ms: u64,
    last_bot_voice_ms: HashMap<usize, u64>,
    last_team_voice_ms: HashMap<BotTeam, u64>,
}

impl Default for BotVoiceThrottle {
    fn default() -> Self {
        Self::new(
            DEFAULT_VOICE_BASE_COOLDOWN_MS,
            DEFAULT_TEAM_VOICE_COOLDOWN_MS,
        )
    }
}

impl BotVoiceThrottle {
    /// Create a voice throttle with base per-bot and per-team cooldowns (ms).
    #[must_use]
    pub fn new(base_bot_cooldown_ms: u64, base_team_cooldown_ms: u64) -> Self {
        Self {
            base_bot_cooldown_ms: base_bot_cooldown_ms.max(250),
            base_team_cooldown_ms: base_team_cooldown_ms.max(250),
            last_bot_voice_ms: HashMap::new(),
            last_team_voice_ms: HashMap::new(),
        }
    }

    /// Compute the scaled per-bot cooldown (ms) inversely proportional to `team_bot_count`
    /// (frequency `~ 1 / team_bot_count`, clamped to `[base, 120_000 ms]`).
    #[must_use]
    pub fn scaled_bot_cooldown_ms(&self, team_bot_count: usize) -> u64 {
        let scale = (team_bot_count.max(8) as u64).div_ceil(8);
        self.base_bot_cooldown_ms.saturating_mul(scale).min(120_000)
    }

    /// Attempt to emit a team voice chat message (`vsay_team`) for `bot_slot` on `team`.
    ///
    /// Returns `true` and updates cooldown timestamps if permitted; returns `false` if throttled.
    pub fn try_emit(
        &mut self,
        team: BotTeam,
        bot_slot: usize,
        team_bot_count: usize,
        now_ms: u64,
    ) -> bool {
        let bot_cd = self.scaled_bot_cooldown_ms(team_bot_count);
        if self
            .last_bot_voice_ms
            .get(&bot_slot)
            .is_some_and(|&last| now_ms.saturating_sub(last) < bot_cd)
        {
            return false;
        }
        if self
            .last_team_voice_ms
            .get(&team)
            .is_some_and(|&last| now_ms.saturating_sub(last) < self.base_team_cooldown_ms)
        {
            return false;
        }
        self.last_bot_voice_ms.insert(bot_slot, now_ms);
        self.last_team_voice_ms.insert(team, now_ms);
        true
    }

    /// Reset all voice cooldowns (e.g. on map change).
    pub fn clear(&mut self) {
        self.last_bot_voice_ms.clear();
        self.last_team_voice_ms.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_debug_config_parses_keywords_and_bitmasks() {
        assert_eq!(
            BotDebugConfig::parse_command_arg("off").unwrap(),
            BotDebugConfig::from_mask(0)
        );
        assert_eq!(
            BotDebugConfig::parse_command_arg("all").unwrap(),
            BotDebugConfig::from_mask(BotDebugConfig::ALL)
        );
        let parsed = BotDebugConfig::parse_command_arg("budgets|stuck").unwrap();
        assert!(parsed.has(BotDebugConfig::BUDGETS));
        assert!(parsed.has(BotDebugConfig::STUCK));
        assert!(!parsed.has(BotDebugConfig::GOALS));
        assert!(BotDebugConfig::parse_command_arg("invalid_flag").is_err());
    }

    #[test]
    fn budget_config_cvars_roundtrip_and_clamp() {
        let mut cvars = CvarRegistry::new();
        let mut cfg = BotBudgetConfig::default();
        cfg.register_cvars(&mut cvars);
        assert_eq!(cvars.get_bool("bot_sleep_when_empty"), Some(true));

        let _ = cvars.set("bot_sleep_when_empty", "0");
        let _ = cvars.set("bot_debug", "5");
        let _ = cvars.set("bot_astar_budget", "10"); // clamps up to 64
        let _ = cvars.set("bot_los_budget", "1000"); // clamps down to 512
        cfg.sync_from_cvars(&cvars);
        assert!(!cfg.sleep_when_empty);
        assert_eq!(cfg.debug.mask, 5);
        assert_eq!(cfg.max_astar_expansions_per_tick, 64);
        assert_eq!(cfg.max_los_traces_per_tick, 512);
    }

    #[test]
    fn team_blackboard_enforces_in_progress_and_in_use_caps_plus_delay() {
        let mut bb = TeamBlackboard::new();
        let revive_goal = blackboard_goal_id("revive:slot_12");
        bb.set_goal_caps(BotTeam::Allies, revive_goal, GoalSlotCaps::new(2, 1));

        // First 2 medics can reserve InProgress; 3rd is rejected.
        assert!(bb.reserve(
            BotTeam::Allies,
            1,
            revive_goal,
            GoalReservationPhase::InProgress,
            1_000
        ));
        assert!(bb.reserve(
            BotTeam::Allies,
            2,
            revive_goal,
            GoalReservationPhase::InProgress,
            1_000
        ));
        assert!(!bb.reserve(
            BotTeam::Allies,
            3,
            revive_goal,
            GoalReservationPhase::InProgress,
            1_000
        ));
        assert_eq!(bb.users_in_progress(BotTeam::Allies, revive_goal), 2);

        // Medic 1 arrives and promotes to InUse; Medic 2 cannot also enter InUse.
        assert!(bb.reserve(
            BotTeam::Allies,
            1,
            revive_goal,
            GoalReservationPhase::InUse,
            1_200
        ));
        assert_eq!(bb.users_in_progress(BotTeam::Allies, revive_goal), 1);
        assert_eq!(bb.users_in_use(BotTeam::Allies, revive_goal), 1);
        assert!(!bb.reserve(
            BotTeam::Allies,
            2,
            revive_goal,
            GoalReservationPhase::InUse,
            1_200
        ));

        // BlackboardDelay blocks a bot from re-acquiring an unreachable goal until expiry.
        bb.release_all_for_bot(1);
        bb.set_delay(1, revive_goal, 5_000, 1_500);
        assert!(bb.is_delayed(1, revive_goal, 6_499));
        assert!(!bb.reserve(
            BotTeam::Allies,
            1,
            revive_goal,
            GoalReservationPhase::InProgress,
            6_499
        ));
        assert!(!bb.is_delayed(1, revive_goal, 6_500));
        bb.prune_expired_delays(6_500);
        assert!(bb.reserve(
            BotTeam::Allies,
            1,
            revive_goal,
            GoalReservationPhase::InProgress,
            6_500
        ));
    }

    #[test]
    fn spatial_grid_matches_bruteforce_radius_and_nearest_queries() {
        let mut grid = BotSpatialGrid::new(256.0);
        let mut entries = Vec::new();
        for i in 0..128_usize {
            let x = ((i * 197) % 4096) as f32 - 2048.0;
            let y = ((i * 353) % 4096) as f32 - 2048.0;
            let z = ((i * 29) % 128) as f32;
            let entry = SpatialEntry {
                id: i,
                team: if i.is_multiple_of(2) {
                    BotTeam::Axis
                } else {
                    BotTeam::Allies
                },
                pos: Vec3::new(x, y, z),
                flags: spatial_flags::PLAYER_ALIVE,
            };
            entries.push(entry);
            grid.insert(entry);
        }
        assert_eq!(grid.len(), 128);

        let probe = Vec3::new(100.0, -200.0, 32.0);
        let radius = 640.0;
        let mut grid_hits = Vec::new();
        grid.query_radius(probe, radius, spatial_flags::PLAYER_ALIVE, &mut grid_hits);
        let mut brute_ids: Vec<usize> = entries
            .iter()
            .filter(|e| e.pos.distance(probe) <= radius)
            .map(|e| e.id)
            .collect();
        let mut grid_ids: Vec<usize> = grid_hits.iter().map(|e| e.id).collect();
        brute_ids.sort_unstable();
        grid_ids.sort_unstable();
        assert_eq!(grid_ids, brute_ids);

        let nearest = grid
            .query_nearest(probe, 4096.0, |e| e.team == BotTeam::Allies)
            .expect("nearest ally");
        let brute_nearest = entries
            .iter()
            .filter(|e| e.team == BotTeam::Allies)
            .min_by(|a, b| {
                a.pos
                    .distance_squared(probe)
                    .total_cmp(&b.pos.distance_squared(probe))
            })
            .unwrap();
        assert_eq!(nearest.0.id, brute_nearest.id);
    }

    #[test]
    fn voice_throttle_scales_cooldown_inversely_with_team_bot_count() {
        let mut throttle = BotVoiceThrottle::default();
        let small_cd = throttle.scaled_bot_cooldown_ms(8);
        let large_cd = throttle.scaled_bot_cooldown_ms(128);
        assert!(large_cd >= small_cd * 10);

        // First bot emits; second teammate immediately after is blocked by team cooldown.
        assert!(throttle.try_emit(BotTeam::Axis, 0, 64, 10_000));
        assert!(!throttle.try_emit(BotTeam::Axis, 1, 64, 10_500));
        // Once team cooldown passes, teammate can speak while bot 0 remains on per-bot cooldown.
        assert!(throttle.try_emit(BotTeam::Axis, 1, 64, 12_000));
        assert!(!throttle.try_emit(BotTeam::Axis, 0, 64, 14_000));
    }
}
