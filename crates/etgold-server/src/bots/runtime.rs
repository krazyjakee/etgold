//! End-to-end runtime coordinator wiring all native Bot AI subsystems (#156–#162) into
//! [`crate::DedicatedServer`].
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`), combining:
//! - Lifecycle & locomotion ([`BotManager`], #156),
//! - Perception, LOS/smoke/disguise, hazard evasion, aiming & combat movement (#157),
//! - Class brains (Medic/Field Ops/Engineer/Soldier/Covert Ops), class/weapon balancing,
//!   pickups, voice chat, and native Fireteam coordination (#158),
//! - Territory / Frontline / Conquest strategic director (#159),
//! - Multi-crew drivable Tank & Transport Truck AI (#160),
//! - 128–256p staggered scheduler, A*/LOS budgets, team blackboard, sector path cache, spatial
//!   broadphase, voice throttle, and `bot_sleep_when_empty` hibernation (#161),
//! - Zero-script Classic W:ET Objective / Stopwatch / Campaign / LMS AI + `.bot.toml` hints (#162).

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use etgold_bsp::{EgwNavMesh, NAV_AREA_WALKABLE};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_net::{PlayerState, PlayerVehicleSeat, UserCmd, buttons, short2angle};
use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_BAZOOKA, WP_CARBINE, WP_COLT, WP_FG42, WP_FG42_SCOPE,
    WP_FLAMETHROWER, WP_GARAND, WP_GARAND_SCOPE, WP_GPG40, WP_GRENADE_LAUNCHER,
    WP_GRENADE_PINEAPPLE, WP_K43, WP_K43_SCOPE, WP_KAR98, WP_KNIFE, WP_KNIFE_KABAR, WP_LUGER,
    WP_M7, WP_MEDIC_ADRENALINE, WP_MOBILE_BROWNING, WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42,
    WP_MOBILE_MG42_SET, WP_MORTAR, WP_MORTAR_SET, WP_MORTAR2, WP_MORTAR2_SET, WP_MP34, WP_MP40,
    WP_PANZERFAUST, WP_SILENCED_COLT, WP_SILENCER, WP_SMOKE_BOMB, WP_SMOKE_MARKER, WP_STEN,
    WP_THOMPSON,
};
use etgold_physics::weapon::{WP_BINOCULARS, WP_DYNAMITE, WP_SATCHEL, WP_SATCHEL_DET};
use etgold_physics::{
    CollisionWorld, ENTITYNUM_NONE, EntityFlags, HOLDBREATHTIME, MASK_SHOT, MASK_WATER,
    MAX_SPRINT_TIME, PERS_TEAM, PW_ADRENALINE, PmFlags, PmType, STAT_AIRLEFT, STAT_HEALTH,
    STAT_PLAYER_CLASS, STAT_SPRINTTIME, SURF_NOIMPACT, SeatRole, WeaponState, owns_weapon,
    weapon_entry,
};
use etgold_vfs::Vfs;
use glam::Vec3;

use super::classes::{
    ActiveHeavyCounts, AmmoAllyInfo, ClassAction, CovertOpsBrain, CovertOpsTickInput,
    EnemyDynamiteInfo, EngineerBrain, EngineerTickInput, FieldOpsBrain, FieldOpsTickInput,
    FireSupportTarget, MedicAllyInfo, MedicBrain, MedicTickInput, PlantObjectiveInfo,
    RepairTargetInfo, SoldierBrain, SoldierTickInput, TeamRosterCounts, choose_balanced_class,
    select_bot_loadout,
};
use super::classic_modes::{
    ArmedDynamite, ClassicActionDecision, ClassicActionKind, ClassicBotContext, ClassicBotHints,
    ClassicGameMode, ClassicMapGoals, EmplacementArcParams, EmplacementController,
    EmplacementStepInput, discover_classic_goals,
};
use super::combat::{
    BotAimController, CombatMovementSuppress, OwnedWeaponAmmo, WeaponSelectContext,
    compute_combat_movement, select_best_weapon,
};
use super::lifecycle::{BotClass, BotConfig, BotMatchPhase, BotVitalInput, BotVitalState};
use super::locomotion::{
    BotDifficulty, BotLocomotionObservation, LocalObstacle, StuckRecoveryAction, look_angles_to,
};
use super::objectives::{
    BotObjectiveAssignment, BotStrategicProfile, EnemyClusterHint, ObjectiveDirectiveKind,
    SectorDefenseAsset, TerritoryStrategicDirector,
};
use super::path::{BotTeam, NavPath, NavWaypoint, PathFilter};
use super::perception::{
    BotPerception, BotPosture, CollisionWorldLos, LosChecker, PerceptionObserver, SensoryEvent,
    SmokeCloud, VisibleCandidate, WorldHazard, evaluate_hazard_avoidance,
};
use super::scheduler::{
    BotBudgetConfig, BotScheduler, BotSpatialGrid, BotVoiceThrottle, GoalReservationPhase,
    PathQueryRequest, SectorPathCache, SpatialEntry, TeamBlackboard, blackboard_goal_id,
    spatial_flags,
};
use super::squad::{
    BotFireteamState, DEFAULT_FIRETEAM_ORDER_DURATION_MS, FireteamOrder, HumanRequestAction,
    HumanSquadRequest, SustainNeed, VoiceChatLimiter, VoiceMacro, WorldPickup,
    evaluate_human_request_response, parse_human_chat_request, parse_human_voice_macro,
    select_sustain_pickup,
};
use super::vehicles::{
    AntiArmorDecision, BotVehicleSnapshot, TRUCK_DISMOUNT_DIST, VehicleDriverState,
    compute_tank_cannon_aim, compute_tank_top_mg_aim, evaluate_infantry_vs_vehicle,
    find_vehicle_repair_directive, select_vehicle_to_board, should_bail_out, step_vehicle_driver,
    vehicle_path_filter_for_spec,
};
use super::{BotManager, BotTickInput};
use crate::interest::EntityTeam;
use crate::territory::TerritoryEngine;

/// `PW_INVULNERABLE` index in `PlayerState::powerups[]`.
const PW_INVULNERABLE: usize = 1;
/// `team_maxLandmines` default limit per team.
const TEAM_MAX_LANDMINES: usize = 10;
/// Maximum number of queued sensory events kept between ticks.
const MAX_SENSORY_EVENTS: usize = 128;
/// Duration (ms) a bot prioritizes answering a human squad support request.
const HUMAN_ASSIST_DURATION_MS: i32 = 8_000;
/// Weapons checked when building a bot's [`OwnedWeaponAmmo`] inventory.
const COMBAT_WEAPON_IDS: &[i32] = &[
    WP_MP40,
    WP_THOMPSON,
    WP_STEN,
    WP_MP34,
    WP_FG42,
    WP_FG42_SCOPE,
    WP_KAR98,
    WP_CARBINE,
    WP_GARAND,
    WP_GARAND_SCOPE,
    WP_K43,
    WP_K43_SCOPE,
    WP_PANZERFAUST,
    WP_BAZOOKA,
    WP_FLAMETHROWER,
    WP_MOBILE_MG42,
    WP_MOBILE_MG42_SET,
    WP_MOBILE_BROWNING,
    WP_MOBILE_BROWNING_SET,
    WP_MORTAR,
    WP_MORTAR_SET,
    WP_MORTAR2,
    WP_MORTAR2_SET,
    WP_GPG40,
    WP_M7,
    WP_GRENADE_LAUNCHER,
    WP_GRENADE_PINEAPPLE,
    WP_AKIMBO_LUGER,
    WP_AKIMBO_COLT,
    WP_LUGER,
    WP_COLT,
    WP_SILENCER,
    WP_SILENCED_COLT,
    WP_KNIFE,
    WP_KNIFE_KABAR,
];

/// Quota fill strategy controlled by `bot_fill_mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum BotFillMode {
    /// Automatic backfill disabled (manual `addbot` still works while `bot_enable 1`).
    Off,
    /// Maintain at least `bot_minplayers` total players across Axis + Allies (default).
    #[default]
    MinPlayers,
    /// Maintain a fixed count of `bot_minplayers` bots regardless of human count (capped by
    /// `bot_maxbots` and `sv_maxclients`).
    Fixed,
}

impl BotFillMode {
    /// Parse `bot_fill_mode` string values (`"minplayers"`, `"fixed"`, `"off"`, `"0"`, `"1"`).
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "none" | "manual" => Self::Off,
            "fixed" | "2" => Self::Fixed,
            _ => Self::MinPlayers,
        }
    }

    /// Canonical string value for `bot_fill_mode`.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::MinPlayers => "minplayers",
            Self::Fixed => "fixed",
        }
    }
}

/// Lightweight per-client snapshot built once per server tick and shared across all bots.
#[derive(Debug, Clone)]
pub struct BotPlayerObservation {
    pub slot_idx: usize,
    pub is_bot: bool,
    pub team: BotTeam,
    pub class: BotClass,
    pub origin: Vec3,
    pub velocity: Vec3,
    pub view_angles: Vec3,
    pub delta_angles: Vec3,
    pub health: i32,
    pub max_health: i32,
    pub alive: bool,
    pub wounded: bool,
    pub limbo: bool,
    pub posture: BotPosture,
    pub zoomed: bool,
    pub on_ladder: bool,
    pub reloading: bool,
    pub deployed_heavy: bool,
    pub invulnerable: bool,
    pub disguised_covert: bool,
    pub weapon: u8,
    pub weapon_heat_frac: f32,
    pub sprint_time_ms: i32,
    pub air_left_ms: i32,
    pub water_level: i32,
    pub ammo_in_clip: i32,
    pub ammo_reserve: i32,
    pub ammo_fraction: f32,
    pub adrenaline_active: bool,
    pub seat: Option<PlayerVehicleSeat>,
    pub ps: PlayerState,
}

impl BotPlayerObservation {
    /// Derive a [`BotPlayerObservation`] from a live [`PlayerState`] and server slot metadata.
    #[must_use]
    pub fn from_player_state(
        slot_idx: usize,
        is_bot: bool,
        ps: PlayerState,
        seat: Option<PlayerVehicleSeat>,
        world: &dyn CollisionWorld,
    ) -> Self {
        let pm_flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
        let e_flags = EntityFlags::from_bits_truncate(ps.e_flags as u32);
        let team = BotTeam::from_et_team(i32::from(ps.persistant[PERS_TEAM]));
        let class = BotClass::from_et_class(i32::from(ps.stats[STAT_PLAYER_CLASS]));
        let health = i32::from(ps.stats[STAT_HEALTH]);
        let max_health = match class {
            BotClass::Medic => 125,
            _ => 100,
        };
        let limbo = pm_flags.contains(PmFlags::LIMBO);
        let dead = ps.pm_type == PmType::Dead as i32 || health <= 0;
        let alive = !dead && !limbo && ps.pm_type == PmType::Normal as i32;
        let wounded = dead && !limbo && ps.pm_type == PmType::Dead as i32;
        let posture = if e_flags.contains(EntityFlags::PRONE)
            || e_flags.contains(EntityFlags::PRONE_MOVING)
        {
            BotPosture::Prone
        } else if pm_flags.contains(PmFlags::DUCKED) {
            BotPosture::Crouched
        } else {
            BotPosture::Standing
        };
        let weapon = ps.weapon.clamp(0, 255) as u8;
        let wd = weapon_entry(ps.weapon);
        let clip_slot = usize::try_from(wd.clip_index)
            .ok()
            .filter(|&i| i < ps.ammoclip.len())
            .unwrap_or(0);
        let ammo_slot = usize::try_from(wd.ammo_index)
            .ok()
            .filter(|&i| i < ps.ammo.len())
            .unwrap_or(0);
        let ammo_in_clip = i32::from(ps.ammoclip[clip_slot]);
        let ammo_reserve = i32::from(ps.ammo[ammo_slot]);
        let max_ammo = wd.max_ammo.max(wd.max_clip).max(1);
        let ammo_fraction =
            ((ammo_in_clip + ammo_reserve).max(0) as f32 / max_ammo as f32).clamp(0.0, 1.0);
        let delta_angles = Vec3::new(
            short2angle(ps.delta_angles[0] as i16),
            short2angle(ps.delta_angles[1] as i16),
            short2angle(ps.delta_angles[2] as i16),
        );
        let sprint_raw = i32::from(ps.stats[STAT_SPRINTTIME]);
        let sprint_time_ms = if sprint_raw <= 0 && alive {
            MAX_SPRINT_TIME
        } else {
            sprint_raw.clamp(0, MAX_SPRINT_TIME)
        };
        let air_raw = i32::from(ps.stats[STAT_AIRLEFT]);
        let air_left_ms = if air_raw <= 0 {
            HOLDBREATHTIME
        } else {
            air_raw.clamp(0, HOLDBREATHTIME)
        };
        let water_level = sample_water_level(world, ps.origin, posture);
        let deployed_heavy = matches!(
            ps.weapon,
            WP_MOBILE_MG42_SET | WP_MOBILE_BROWNING_SET | WP_MORTAR_SET | WP_MORTAR2_SET
        ) || e_flags.contains(EntityFlags::MG42_ACTIVE);
        let zoomed = e_flags.contains(EntityFlags::ZOOMING)
            || matches!(
                ps.weapon,
                WP_GARAND_SCOPE | WP_K43_SCOPE | WP_FG42_SCOPE | WP_BINOCULARS
            );
        let reloading = ps.weaponstate == WeaponState::Reloading as i32
            || ps.weaponstate == WeaponState::DroppingToReload as i32
            || ps.weaponstate == WeaponState::RaisingToReload as i32;
        let invulnerable = ps.powerups.get(PW_INVULNERABLE).copied().unwrap_or(0) > 0;
        let adrenaline_active = ps.powerups.get(PW_ADRENALINE).copied().unwrap_or(0) > 0;
        // `PW_OPS_DISGUISED` is powerup index 7 in W:ET.
        let disguised_covert =
            class == BotClass::CovertOps && ps.powerups.get(7).copied().unwrap_or(0) > 0;

        Self {
            slot_idx,
            is_bot,
            team,
            class,
            origin: ps.origin,
            velocity: ps.velocity,
            view_angles: ps.viewangles,
            delta_angles,
            health,
            max_health,
            alive,
            wounded,
            limbo,
            posture,
            zoomed,
            on_ladder: pm_flags.contains(PmFlags::LADDER),
            reloading,
            deployed_heavy,
            invulnerable,
            disguised_covert,
            weapon,
            weapon_heat_frac: (ps.cur_weap_heat as f32 / 255.0).clamp(0.0, 1.0),
            sprint_time_ms,
            air_left_ms,
            water_level,
            ammo_in_clip,
            ammo_reserve,
            ammo_fraction,
            adrenaline_active,
            seat,
            ps,
        }
    }

    fn owned_weapons_ammo(&self) -> Vec<OwnedWeaponAmmo> {
        let mut out = Vec::with_capacity(8);
        for &wid in COMBAT_WEAPON_IDS {
            if owns_weapon(self.ps.weapons, wid) {
                let wd = weapon_entry(wid);
                let clip_idx = usize::try_from(wd.clip_index)
                    .ok()
                    .filter(|&i| i < self.ps.ammoclip.len())
                    .unwrap_or(0);
                let ammo_idx = usize::try_from(wd.ammo_index)
                    .ok()
                    .filter(|&i| i < self.ps.ammo.len())
                    .unwrap_or(0);
                out.push(OwnedWeaponAmmo {
                    weapon_id: wid as u8,
                    clip: i32::from(self.ps.ammoclip[clip_idx]),
                    reserve: i32::from(self.ps.ammo[ammo_idx]),
                });
            }
        }
        out
    }

    fn owned_weapon_ids(&self) -> Vec<i32> {
        let mut out = Vec::with_capacity(12);
        for &wid in COMBAT_WEAPON_IDS {
            if owns_weapon(self.ps.weapons, wid) {
                out.push(wid);
            }
        }
        for wid in [WP_DYNAMITE, WP_SATCHEL, WP_SMOKE_MARKER, WP_BINOCULARS] {
            if owns_weapon(self.ps.weapons, wid) {
                out.push(wid);
            }
        }
        out
    }

    fn has_weapon(&self, weapon: i32) -> bool {
        owns_weapon(self.ps.weapons, weapon)
    }
}

/// Engineer bots take on `.egw` map objectives within this squared distance (S2).
const BOT_OBJECTIVE_RANGE_SQ: f32 = 2_000.0 * 2_000.0;

/// Shared world observations passed into [`BotRuntime::step_tick`].
pub struct BotWorldContext<'a> {
    pub tick: u64,
    pub level_time_ms: i32,
    pub dt_ms: u32,
    pub sv_fps: u32,
    pub human_count: usize,
    pub friendly_fire: bool,
    pub world: &'a dyn CollisionWorld,
    pub navmesh: Option<&'a EgwNavMesh>,
    pub players: &'a [BotPlayerObservation],
    pub vehicles: &'a [BotVehicleSnapshot],
    pub smoke_clouds: &'a [SmokeCloud],
    pub hazards: &'a [WorldHazard],
    pub pickups: &'a [WorldPickup],
    pub armed_dynamite: &'a [ArmedDynamite],
    pub team_landmines: (usize, usize),
    /// `.egw` map objectives engineers can build or destroy (S2).
    pub map_objectives: &'a [crate::objectives::BotMapObjective],
}

/// Per-bot action emitted by [`BotRuntime::step_tick`] for [`crate::DedicatedServer`] to apply.
#[derive(Debug, Clone)]
pub struct BotStepAction {
    pub slot_idx: usize,
    pub cmd: UserCmd,
    pub client_commands: Vec<String>,
}

/// Output batch returned by [`BotRuntime::step_tick`].
#[derive(Debug, Clone, Default)]
pub struct BotTickBatch {
    pub hibernating: bool,
    pub actions: Vec<BotStepAction>,
    pub fireteams_changed: bool,
}

/// Per-bot stateful AI brains covering perception, aiming, class state machines, fireteams,
/// vehicles, emplacements, and active objective assignments (#157–#162).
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
    territory_assignment: Option<BotObjectiveAssignment>,
    classic_decision: Option<ClassicActionDecision>,
    reserved_goal_id: Option<u64>,
    pending_human_assist: Option<(Vec3, i32)>,
    last_spawn_cmd: Option<String>,
    last_health: i32,
    was_alive: bool,
    was_wounded: bool,
    last_damage_yaw: Option<f32>,
    last_damage_ms: i32,
    last_territory_cmd_ms: i32,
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
            territory_assignment: None,
            classic_decision: None,
            reserved_goal_id: None,
            pending_human_assist: None,
            last_spawn_cmd: None,
            last_health: 100,
            was_alive: false,
            was_wounded: false,
            last_damage_yaw: None,
            last_damage_ms: i32::MIN / 2,
            last_territory_cmd_ms: i32::MIN / 2,
        }
    }
}

/// Budgeted [`LosChecker`] capping per-bot traces to the count allocated by [`BotScheduler`].
struct BudgetedLos<'a> {
    inner: CollisionWorldLos<'a>,
    remaining: Cell<usize>,
}

impl<'a> BudgetedLos<'a> {
    fn new(world: &'a dyn CollisionWorld, pass_entity_num: i32, budget: usize) -> Self {
        Self {
            inner: CollisionWorldLos::with_pass_entity(world, pass_entity_num),
            remaining: Cell::new(budget),
        }
    }
}

impl LosChecker for BudgetedLos<'_> {
    fn has_clear_los(&self, start: Vec3, end: Vec3) -> bool {
        let left = self.remaining.get();
        if left == 0 {
            return false;
        }
        self.remaining.set(left - 1);
        self.inner.has_clear_los(start, end)
    }
}

/// Unified server-side Bot AI runtime coordinating all #156–#162 subsystems inside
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
    pub classic_goals: Option<ClassicMapGoals>,
    pub classic_mode: ClassicGameMode,
    pub fill_mode: BotFillMode,
    brains: HashMap<usize, BotBrainState>,
    sensory_events: Vec<SensoryEvent>,
    pending_human_requests: Vec<(BotTeam, HumanSquadRequest)>,
    spatial_scratch: Vec<SpatialEntry>,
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
            classic_goals: None,
            classic_mode: ClassicGameMode::Objective,
            fill_mode: BotFillMode::MinPlayers,
            brains: HashMap::new(),
            sensory_events: Vec::new(),
            pending_human_requests: Vec::new(),
            spatial_scratch: Vec::with_capacity(64),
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
        for brain in self.brains.values_mut() {
            *brain = BotBrainState::default();
        }
        self.classic_mode = ClassicGameMode::from_et_gametype(gametype);

        if has_territory_engine {
            self.classic_goals = None;
        } else {
            let parsed_entities = etgold_bsp::parse_entities(entity_string).unwrap_or_default();
            let mut goals = discover_classic_goals(&parsed_entities);
            if let Some(hints) = load_classic_bot_hints_from_vfs(vfs, map_name) {
                goals.apply_hints(&hints);
            }
            goals.configure_blackboard_caps(&mut self.blackboard);
            self.classic_goals = Some(goals);
        }
        self.quota_dirty = true;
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
        for brain in self.brains.values_mut() {
            *brain = BotBrainState::default();
        }
        if let Some(goals) = self.classic_goals.as_ref() {
            goals.configure_blackboard_caps(&mut self.blackboard);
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
    }

    /// Record a sensory event (gunfire, explosion, footstep, incoming damage) for perception
    /// (#157).
    pub fn record_sensory_event(&mut self, event: SensoryEvent) {
        if self.sensory_events.len() < MAX_SENSORY_EVENTS {
            self.sensory_events.push(event);
        }
    }

    /// Record a human `vsay_team` or `say_team` command for bot squad response & fireteam orders
    /// (#158).
    #[allow(clippy::too_many_arguments)]
    pub fn on_human_team_message(
        &mut self,
        is_vsay: bool,
        sender_slot: usize,
        sender_team: BotTeam,
        sender_pos: Vec3,
        text: &str,
        level_time_ms: i32,
        territory_engine: Option<&TerritoryEngine>,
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
        if let Some(engine) = territory_engine
            && let Some(ft) = engine.fireteams.fireteam_of(sender_cid)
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

    /// Sync bot fireteam tracking after a human invites/adds a bot to a native fireteam (#158).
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

    /// Pick a team-balanced class and loadout for an auto-backfilled bot accounting for both human
    /// and existing bot teammates (#158).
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

    /// Run one full scheduled Bot AI tick across all active bots (#156–#162).
    pub fn step_tick(
        &mut self,
        ctx: &BotWorldContext<'_>,
        mut territory_engine: Option<&mut TerritoryEngine>,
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

        // Index active player observations by slot for O(1) lookup.
        let mut player_by_slot: HashMap<usize, usize> = HashMap::with_capacity(ctx.players.len());
        for (idx, p) in ctx.players.iter().enumerate() {
            player_by_slot.insert(p.slot_idx, idx);
        }

        // 1. Rebuild spatial broadphase grid once per tick (#161).
        self.rebuild_spatial_grid(ctx);

        // 2. Strategic director pass @ 0.5-1 Hz (#159, #162) + Fireteam sync (#158).
        let mut fireteams_changed = false;
        if plan.run_strategic {
            if let Some(engine) = territory_engine.as_deref_mut() {
                self.run_territory_strategic_pass(ctx, engine, &player_by_slot);
                fireteams_changed = self.sync_bot_fireteams(ctx, engine);
            } else if let Some(goals) = self.classic_goals.as_mut() {
                goals.armed_dynamite.clear();
                goals.armed_dynamite.extend_from_slice(ctx.armed_dynamite);
            }
        }

        // 3. Process queued human team chat / voice requests (#158).
        let mut extra_commands: HashMap<usize, Vec<String>> = HashMap::new();
        self.process_human_requests(ctx, &player_by_slot, &mut extra_commands);

        // 4. Staggered perception pass @ 5-10 Hz with strict per-tick LOS budget (#157, #161).
        self.run_perception_pass(
            ctx,
            &plan.perception_bots,
            &player_by_slot,
            &mut extra_commands,
        );

        // 5. Staggered tactical pass @ 2-4 Hz + round-robin budgeted path queue (#158–#162).
        let engine_ref = territory_engine.as_deref();
        self.run_tactical_and_path_pass(
            ctx,
            &plan.tactical_bots,
            &player_by_slot,
            engine_ref,
            &mut extra_commands,
        );

        // 6. Lightweight every-tick steering, class brain, combat, vehicle & UserCmd synthesis.
        let mut actions = Vec::with_capacity(plan.steering_bots.len());
        for &slot in &plan.steering_bots {
            let Some(&p_idx) = player_by_slot.get(&slot) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            if let Some(mut action) =
                self.step_single_bot(slot, obs, ctx, &player_by_slot, engine_ref)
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

    fn rebuild_spatial_grid(&mut self, ctx: &BotWorldContext<'_>) {
        self.spatial_grid.clear();
        for p in ctx.players {
            let mut flags = 0u32;
            if p.alive {
                flags |= spatial_flags::PLAYER_ALIVE;
            } else if p.wounded {
                flags |= spatial_flags::PLAYER_WOUNDED;
            } else {
                continue;
            }
            self.spatial_grid.insert(SpatialEntry {
                id: p.slot_idx,
                team: p.team,
                pos: p.origin,
                flags,
            });
        }
        for (idx, v) in ctx.vehicles.iter().enumerate() {
            if !v.move_state.destroyed && v.health > 0 {
                self.spatial_grid.insert(SpatialEntry {
                    id: idx,
                    team: BotTeam::from_entity_team(v.team),
                    pos: v.move_state.origin,
                    flags: spatial_flags::VEHICLE,
                });
            }
        }
        for (idx, h) in ctx.hazards.iter().enumerate() {
            self.spatial_grid.insert(SpatialEntry {
                id: idx,
                team: BotTeam::Spectator,
                pos: h.origin,
                flags: spatial_flags::HAZARD,
            });
        }
        for (idx, pk) in ctx.pickups.iter().enumerate() {
            if pk.available {
                self.spatial_grid.insert(SpatialEntry {
                    id: idx,
                    team: BotTeam::Spectator,
                    pos: pk.origin,
                    flags: spatial_flags::PICKUP,
                });
            }
        }
    }

    fn run_territory_strategic_pass(
        &mut self,
        ctx: &BotWorldContext<'_>,
        engine: &TerritoryEngine,
        player_by_slot: &HashMap<usize, usize>,
    ) {
        let mut profiles = Vec::with_capacity(self.manager.bot_count());
        for agent in self.manager.agents() {
            let Some(&p_idx) = player_by_slot.get(&agent.client_num) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            let cid = agent.client_num as i32;
            let ft = engine.fireteams.fireteam_of(cid);
            let has_mortar = obs.has_weapon(WP_MORTAR) || obs.has_weapon(WP_MORTAR2);
            profiles.push(BotStrategicProfile {
                client_num: cid,
                team: agent.team,
                class: agent.class,
                origin: obs.origin,
                fireteam_id: ft.map(|f| f.id),
                is_fireteam_leader: ft.is_some_and(|f| f.leader_client_num == cid),
                has_mortar,
            });
        }

        for team in [BotTeam::Axis, BotTeam::Allies] {
            let Some(enemy_team) = team.opposite() else {
                continue;
            };
            let enemy_clusters = build_enemy_clusters(engine, enemy_team, ctx.players);
            let defense_assets: [SectorDefenseAsset; 0] = [];
            let assignments = self.territory_director.plan_team(
                engine,
                team,
                ctx.level_time_ms,
                &profiles,
                &defense_assets,
                &enemy_clusters,
            );
            for assignment in assignments {
                if let Ok(slot) = usize::try_from(assignment.client_num) {
                    let brain = self.brains.entry(slot).or_default();
                    brain.territory_assignment = Some(assignment);
                }
            }
        }
    }

    fn sync_bot_fireteams(
        &mut self,
        ctx: &BotWorldContext<'_>,
        engine: &mut TerritoryEngine,
    ) -> bool {
        let connected_humans: HashSet<i32> = ctx
            .players
            .iter()
            .filter(|p| !p.is_bot)
            .map(|p| p.slot_idx as i32)
            .collect();
        let mut changed = false;
        for (&slot, brain) in &mut self.brains {
            if brain.fireteam.fireteam_id.is_some() {
                let status =
                    brain
                        .fireteam
                        .sync_membership(&mut engine.fireteams, slot as i32, |cid| {
                            connected_humans.contains(&cid)
                        });
                if !matches!(
                    status,
                    super::squad::FireteamSyncStatus::NotInFireteam
                        | super::squad::FireteamSyncStatus::Active { .. }
                ) {
                    changed = true;
                }
            }
        }
        changed
    }

    fn process_human_requests(
        &mut self,
        ctx: &BotWorldContext<'_>,
        player_by_slot: &HashMap<usize, usize>,
        extra_commands: &mut HashMap<usize, Vec<String>>,
    ) {
        let requests = std::mem::take(&mut self.pending_human_requests);
        if requests.is_empty() {
            return;
        }
        let active_bots = self.manager.bot_count();
        let now_u64 = ctx.level_time_ms.max(0) as u64;

        for (team, req) in requests {
            let mut best_slot: Option<(f32, usize, HumanRequestAction)> = None;
            for agent in self.manager.agents() {
                if agent.team != team {
                    continue;
                }
                let Some(&p_idx) = player_by_slot.get(&agent.client_num) else {
                    continue;
                };
                let obs = &ctx.players[p_idx];
                if !obs.alive {
                    continue;
                }
                let allow_switch = !agent.manually_added;
                if let Some(action) =
                    evaluate_human_request_response(agent.class, obs.origin, &req, allow_switch)
                {
                    let dist = match action {
                        HumanRequestAction::AssistTeammate { target_pos, .. } => {
                            obs.origin.distance(target_pos)
                        }
                        HumanRequestAction::QueueClassSwitch { .. } => 0.0,
                    };
                    if best_slot.is_none_or(|(best_d, _, _)| dist < best_d) {
                        best_slot = Some((dist, agent.client_num, action));
                    }
                }
            }

            if let Some((_, slot, action)) = best_slot {
                match action {
                    HumanRequestAction::AssistTeammate {
                        target_pos,
                        ack_macro,
                        ..
                    } => {
                        let brain = self.brains.entry(slot).or_default();
                        brain.pending_human_assist = Some((
                            target_pos,
                            ctx.level_time_ms.saturating_add(HUMAN_ASSIST_DURATION_MS),
                        ));
                        self.try_queue_voice_macro(
                            slot,
                            team,
                            active_bots,
                            ack_macro,
                            ctx.level_time_ms,
                            now_u64,
                            false,
                            extra_commands,
                        );
                    }
                    HumanRequestAction::QueueClassSwitch {
                        target_class,
                        ack_macro,
                    } => {
                        if let Some(agent) = self.manager.agent_mut(slot) {
                            agent.class = target_class;
                            extra_commands
                                .entry(slot)
                                .or_default()
                                .push(format!("class {}", target_class.et_class_cmd_arg()));
                        }
                        self.try_queue_voice_macro(
                            slot,
                            team,
                            active_bots,
                            ack_macro,
                            ctx.level_time_ms,
                            now_u64,
                            false,
                            extra_commands,
                        );
                    }
                }
            }
        }
    }

    fn run_perception_pass(
        &mut self,
        ctx: &BotWorldContext<'_>,
        perception_bots: &[usize],
        player_by_slot: &HashMap<usize, usize>,
        extra_commands: &mut HashMap<usize, Vec<String>>,
    ) {
        if perception_bots.is_empty() {
            return;
        }
        let difficulty = self.manager.config.difficulty;
        let total_players = ctx.players.len();
        let active_bots = self.manager.bot_count();
        let now_u64 = ctx.level_time_ms.max(0) as u64;

        // First collect broadphase candidate counts so `BotScheduler::allocate_los_budgets`
        // distributes the per-tick LOS raycast budget fairly without starving any bot.
        let mut candidate_lists: Vec<(usize, Vec<VisibleCandidate>)> =
            Vec::with_capacity(perception_bots.len());
        let mut los_requests: Vec<(usize, usize)> = Vec::with_capacity(perception_bots.len());

        for &slot in perception_bots {
            let Some(&p_idx) = player_by_slot.get(&slot) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            if !obs.alive {
                continue;
            }
            let view_range = if obs.zoomed { 5_200.0 } else { 2_400.0 };
            self.spatial_grid.query_radius(
                obs.origin,
                view_range,
                spatial_flags::PLAYER_ALIVE,
                &mut self.spatial_scratch,
            );

            let mut cands = Vec::with_capacity(self.spatial_scratch.len() + 2);
            for entry in &self.spatial_scratch {
                if entry.id == slot || entry.team == obs.team || entry.team == BotTeam::Spectator {
                    continue;
                }
                let Some(&other_idx) = player_by_slot.get(&entry.id) else {
                    continue;
                };
                let other = &ctx.players[other_idx];
                if !other.alive {
                    continue;
                }
                cands.push(VisibleCandidate {
                    entity_id: other.slot_idx as i32,
                    team: other.team,
                    origin: other.origin,
                    velocity: other.velocity,
                    posture: other.posture,
                    is_vehicle: false,
                    disguised_as_friendly: other.disguised_covert,
                    suspicious_action: other.ps.weaponstate == WeaponState::Firing as i32,
                    carrying_objective: false,
                    near_primary_objective: false,
                    invulnerable: other.invulnerable,
                    fired_since_spawn: !other.invulnerable,
                    health: other.health,
                });
            }

            // Include nearby enemy vehicles as perception candidates (#160).
            self.spatial_grid.query_radius(
                obs.origin,
                view_range,
                spatial_flags::VEHICLE,
                &mut self.spatial_scratch,
            );
            for entry in &self.spatial_scratch {
                if entry.team == obs.team || entry.team == BotTeam::Spectator {
                    continue;
                }
                if let Some(v) = ctx.vehicles.get(entry.id)
                    && !v.move_state.destroyed
                    && v.health > 0
                {
                    cands.push(VisibleCandidate {
                        entity_id: v.entity_num,
                        team: entry.team,
                        origin: v.move_state.origin,
                        velocity: v.move_state.velocity,
                        posture: BotPosture::Standing,
                        is_vehicle: true,
                        disguised_as_friendly: false,
                        suspicious_action: true,
                        carrying_objective: false,
                        near_primary_objective: false,
                        invulnerable: false,
                        fired_since_spawn: true,
                        health: v.health,
                    });
                }
            }

            los_requests.push((slot, cands.len()));
            candidate_lists.push((slot, cands));
        }

        let granted = self.scheduler.allocate_los_budgets(&los_requests);
        let budget_by_slot: HashMap<usize, usize> = granted.into_iter().collect();

        for (slot, cands) in candidate_lists {
            let Some(&p_idx) = player_by_slot.get(&slot) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            let los_budget = budget_by_slot.get(&slot).copied().unwrap_or(0);
            let los = BudgetedLos::new(ctx.world, slot as i32, los_budget);
            let perc_obs = PerceptionObserver {
                server_time_ms: ctx.level_time_ms,
                team: obs.team,
                origin: obs.origin,
                view_angles: obs.view_angles,
                posture: obs.posture,
                zoomed: obs.zoomed,
                difficulty,
                total_players,
            };
            // Deterministic pseudo-random roll in [0.0, 1.0) without global RNG state.
            let hash = (ctx.tick.wrapping_mul(6364136223846793005))
                ^ ((slot as u64).wrapping_mul(1442695040888963407));
            let disguise_roll = ((hash >> 40) as f32) / ((1u32 << 24) as f32);

            let prev_blown_count = self
                .brains
                .get(&slot)
                .map_or(0, |b| b.perception.targets().len());
            let brain = self.brains.entry(slot).or_default();
            let best = brain.perception.update(
                &perc_obs,
                &cands,
                ctx.smoke_clouds,
                &self.sensory_events,
                &los,
                disguise_roll,
            );
            if let Some(target) = best
                && brain.perception.is_disguise_blown(target.entity_id)
                && brain.perception.targets().len() > prev_blown_count
            {
                self.try_queue_voice_macro(
                    slot,
                    obs.team,
                    active_bots,
                    VoiceMacro::EnemyDisguised,
                    ctx.level_time_ms,
                    now_u64,
                    true,
                    extra_commands,
                );
            }
        }
    }

    fn run_tactical_and_path_pass(
        &mut self,
        ctx: &BotWorldContext<'_>,
        tactical_bots: &[usize],
        player_by_slot: &HashMap<usize, usize>,
        territory_engine: Option<&TerritoryEngine>,
        extra_commands: &mut HashMap<usize, Vec<String>>,
    ) {
        let now_u64 = ctx.level_time_ms.max(0) as u64;
        let dyn_gen = self.manager.dynamic_nav.generation();

        for &slot in tactical_bots {
            let Some(&p_idx) = player_by_slot.get(&slot) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            let Some(agent) = self.manager.agent(slot) else {
                continue;
            };
            let agent_team = agent.team;
            let agent_class = agent.class;
            let disguised = agent.disguised_covert;
            let current_path_stale = agent
                .locomotion
                .path()
                .is_none_or(|p| p.nav_generation != dyn_gen);
            let prev_goal = agent.goal;

            // 1. Apply optimal spawn choice in Territory (#159) or Classic (#162) mode.
            if let Some(brain) = self.brains.get_mut(&slot) {
                if let Some(ref assign) = brain.territory_assignment
                    && let Some(ref spawn_sel) = assign.recommended_spawn
                    && brain.last_spawn_cmd.as_deref() != Some(spawn_sel.command.as_str())
                {
                    brain.last_spawn_cmd = Some(spawn_sel.command.clone());
                    extra_commands
                        .entry(slot)
                        .or_default()
                        .push(spawn_sel.command.clone());
                } else if territory_engine.is_none()
                    && let Some(goals) = self.classic_goals.as_ref()
                    && let Some(spawn) = goals.select_optimal_spawn(agent_team)
                {
                    let cmd = format!("setspawnpt {}", spawn.entity_index);
                    if brain.last_spawn_cmd.as_deref() != Some(cmd.as_str()) {
                        brain.last_spawn_cmd = Some(cmd);
                    }
                }
            }

            if !obs.alive {
                continue;
            }

            // 2. Classic W:ET objective selection with TeamBlackboard slot caps (#162).
            let mut desired_goal: Option<(Vec3, Option<u64>)> = None;
            if territory_engine.is_none()
                && let Some(goals) = self.classic_goals.as_ref()
            {
                let squad_anchor = find_squad_anchor(slot, agent_team, ctx.players);
                let classic_ctx = ClassicBotContext {
                    client_num: slot,
                    team: agent_team,
                    class: agent_class,
                    origin: obs.origin,
                    health: obs.health,
                    max_health: obs.max_health,
                    ammo_fraction: obs.ammo_fraction,
                    carrying_goal_id: None,
                    has_dynamite: obs.has_weapon(WP_DYNAMITE),
                    has_satchel: obs.has_weapon(WP_SATCHEL),
                    squad_anchor,
                    now_ms: now_u64,
                };
                if let Some(decision) =
                    goals.select_goal(&classic_ctx, &self.blackboard, self.classic_mode)
                {
                    let prev_reserved = self.brains.get(&slot).and_then(|b| b.reserved_goal_id);
                    if prev_reserved != Some(decision.goal_id) {
                        if let Some(old_id) = prev_reserved {
                            self.blackboard.release(agent_team, slot, old_id);
                        }
                        if self.blackboard.reserve(
                            agent_team,
                            slot,
                            decision.goal_id,
                            decision.reservation_phase,
                            now_u64,
                        ) {
                            let brain = self.brains.entry(slot).or_default();
                            brain.reserved_goal_id = Some(decision.goal_id);
                            brain.classic_decision = Some(decision);
                        }
                    } else if let Some(brain) = self.brains.get_mut(&slot) {
                        brain.classic_decision = Some(decision);
                    }
                    desired_goal = Some((decision.target_pos, Some(decision.goal_id)));
                }
            } else if let Some(assign) = self
                .brains
                .get(&slot)
                .and_then(|b| b.territory_assignment.as_ref())
            {
                let pos = directive_target_pos(&assign.directive);
                let gid = blackboard_goal_id(&format!("terr:{}:{}", assign.region_index, slot));
                desired_goal = Some((pos, Some(gid)));
            }

            // 3. Vehicle boarding & repair evaluation when drivable vehicles are present (#160).
            if obs.seat.is_none() && !ctx.vehicles.is_empty() {
                if let Some(rep) = find_vehicle_repair_directive(
                    obs.origin,
                    agent_team,
                    agent_class,
                    None,
                    ctx.vehicles,
                    1_200.0,
                ) {
                    let gid = blackboard_goal_id(&format!("veh_rep:{}", rep.vehicle_entity));
                    if self.blackboard.can_reserve(
                        agent_team,
                        slot,
                        gid,
                        GoalReservationPhase::InProgress,
                        now_u64,
                    ) {
                        desired_goal = Some((rep.stand_pos, Some(gid)));
                    }
                } else if let Some(board) = select_vehicle_to_board(
                    obs.origin,
                    agent_team,
                    agent_class,
                    ctx.vehicles,
                    900.0,
                ) {
                    let gid = blackboard_goal_id(&format!(
                        "veh_seat:{}:{}",
                        board.vehicle_entity, board.seat_index
                    ));
                    if self.blackboard.can_reserve(
                        agent_team,
                        slot,
                        gid,
                        GoalReservationPhase::InProgress,
                        now_u64,
                    ) {
                        desired_goal = Some((board.approach_pos, Some(gid)));
                    }
                }
            }

            // 4. Enqueue budgeted navmesh path query (or direct-waypoint fallback when no navmesh).
            if let Some((goal_pos, goal_id)) = desired_goal {
                let goal_moved =
                    prev_goal.is_none_or(|g| g.distance_squared(goal_pos) > 32.0 * 32.0);
                if current_path_stale || goal_moved {
                    if let Some(agent) = self.manager.agent_mut(slot) {
                        agent.goal = Some(goal_pos);
                    }
                    if ctx.navmesh.is_some() {
                        let filter = if let Some(seat) = obs.seat
                            && seat.seat_index == 0
                            && let Some(veh) = ctx
                                .vehicles
                                .iter()
                                .find(|v| v.entity_num == seat.vehicle_entity_num)
                        {
                            vehicle_path_filter_for_spec(agent_team, &veh.spec)
                        } else {
                            PathFilter::infantry(agent_team, disguised)
                        };
                        self.scheduler.enqueue_path_query(PathQueryRequest {
                            client_num: slot,
                            start: obs.origin,
                            goal: goal_pos,
                            filter,
                            goal_id,
                        });
                    } else if let Some(agent) = self.manager.agent_mut(slot) {
                        agent
                            .locomotion
                            .set_path(direct_fallback_path(obs.origin, goal_pos, dyn_gen));
                    }
                }
            }
        }

        // Drain the round-robin path queue within this tick's hard A* expansion budget (#161).
        if let Some(nav) = ctx.navmesh {
            let results = self.scheduler.process_path_queue(
                nav,
                &self.manager.dynamic_nav,
                Some(&mut self.sector_cache),
            );
            for res in results {
                if let Some(path) = res.path {
                    if let Some(agent) = self.manager.agent_mut(res.client_num) {
                        agent.locomotion.set_path(path);
                    }
                } else if let Some(gid) = res.goal_id {
                    self.blackboard
                        .set_delay(res.client_num, gid, 5_000, now_u64);
                }
            }
        }
    }

    fn step_single_bot(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
        player_by_slot: &HashMap<usize, usize>,
        territory_engine: Option<&TerritoryEngine>,
    ) -> Option<BotStepAction> {
        let difficulty = self.manager.config.difficulty;
        let dyn_gen = self.manager.dynamic_nav.generation();
        let active_bot_count = self.manager.bot_count();
        let now_u64 = ctx.level_time_ms.max(0) as u64;

        // Track respawn / revive transitions and incoming damage.
        {
            let brain = self.brains.entry(slot).or_default();
            if obs.alive && !brain.was_alive {
                let was_revived = brain.was_wounded;
                brain.medic.on_spawn();
                brain.field_ops.on_spawn(was_revived);
                brain.perception.reset();
                brain.aim.reset();
                brain.vehicle_driver.reset();
                brain.immobilized_ms = 0;
                brain.prev_vehicle_pos = None;
            }
            if obs.alive && obs.health < brain.last_health {
                brain.last_damage_ms = ctx.level_time_ms;
                brain.last_damage_yaw = Some(obs.view_angles.y + 180.0);
            }
            brain.last_health = obs.health;
            brain.was_alive = obs.alive;
            brain.was_wounded = obs.wounded;
            if brain
                .pending_human_assist
                .is_some_and(|(_, exp)| ctx.level_time_ms >= exp)
            {
                brain.pending_human_assist = None;
            }
        }

        // 1. Seated multi-crew vehicle AI (#160).
        if obs.alive
            && let Some(seat) = obs.seat
            && let Some(vehicle) = ctx
                .vehicles
                .iter()
                .find(|v| v.entity_num == seat.vehicle_entity_num)
        {
            return Some(self.step_seated_vehicle_bot(slot, obs, seat, vehicle, ctx));
        }

        let agent_team = self.manager.agent(slot)?.team;
        let agent_class = self.manager.agent(slot)?.class;
        let mut extra_cmds: Vec<String> = Vec::new();

        // 2. Hazard evasion (#157).
        let hazard_avoid = evaluate_hazard_avoidance(obs.origin, ctx.hazards);

        // 3. Class behavior brain (#158).
        let best_target = self
            .brains
            .get(&slot)
            .and_then(|b| b.perception.best_target());
        let class_action = if obs.alive {
            self.evaluate_class_brain(
                slot,
                obs,
                agent_team,
                agent_class,
                best_target.as_ref(),
                ctx,
            )
        } else {
            ClassAction::None
        };

        // 4. Fireteam order evaluation (#158).
        let fireteam_dir = if obs.alive
            && let Some(engine) = territory_engine
            && let Some(brain) = self.brains.get(&slot)
            && let Some(leader_cid) = brain.fireteam.human_leader_client_num
            && let Ok(leader_slot) = usize::try_from(leader_cid)
            && let Some(&l_idx) = player_by_slot.get(&leader_slot)
        {
            let leader = &ctx.players[l_idx];
            brain.fireteam.evaluate_order(
                &engine.fireteams,
                slot as i32,
                leader.origin,
                leader.view_angles.y,
                ctx.level_time_ms,
            )
        } else {
            None
        };

        // 5. Sustain pickup / cabinet detour (#158).
        let pickup_sel = if obs.alive {
            let need = SustainNeed {
                origin: obs.origin,
                health: obs.health,
                max_health: obs.max_health,
                ammo_low: obs.ammo_fraction < 0.25,
                wants_better_weapon: false,
                in_combat: best_target.is_some_and(|t| t.currently_visible),
            };
            select_sustain_pickup(&need, ctx.pickups)
        } else {
            None
        };

        // 6. Vehicle boarding check (#160) & Territory objective action commands (#159).
        let board_decision = if obs.alive && !ctx.vehicles.is_empty() {
            select_vehicle_to_board(obs.origin, agent_team, agent_class, ctx.vehicles, 900.0)
        } else {
            None
        };
        let mut territory_goal: Option<Vec3> = None;
        if obs.alive
            && let Some(brain) = self.brains.get_mut(&slot)
            && let Some(ref assign) = brain.territory_assignment
        {
            let pos = directive_target_pos(&assign.directive);
            territory_goal = Some(pos);
            let dist = obs.origin.distance(pos);
            let can_cmd = ctx
                .level_time_ms
                .saturating_sub(brain.last_territory_cmd_ms)
                >= 1_000;
            if can_cmd {
                match assign.directive {
                    ObjectiveDirectiveKind::BuildOrRepairForwardSpawn { .. } if dist <= 220.0 => {
                        extra_cmds.push("construct_spawn".to_owned());
                        brain.last_territory_cmd_ms = ctx.level_time_ms;
                    }
                    ObjectiveDirectiveKind::DeploySquadRally { .. } if dist <= 160.0 => {
                        extra_cmds.push("rally".to_owned());
                        brain.last_territory_cmd_ms = ctx.level_time_ms;
                    }
                    ObjectiveDirectiveKind::DestroyHostileSpawn { .. } if dist <= 200.0 => {
                        extra_cmds.push("sabotage".to_owned());
                        brain.last_territory_cmd_ms = ctx.level_time_ms;
                    }
                    _ => {}
                }
            }
        }

        let classic_decision = self.brains.get(&slot).and_then(|b| b.classic_decision);
        let assist_goal = self
            .brains
            .get(&slot)
            .and_then(|b| b.pending_human_assist.map(|(p, _)| p));

        // Resolve prioritized movement goal.
        let mut goal_override: Option<Vec3> = None;
        let mut urgent = false;
        let mut class_weapon_override: Option<u8> = None;
        let mut class_crouch = false;
        let mut class_prone = false;
        let mut class_attack = false;
        let mut class_activate = false;
        let mut class_aim_override: Option<Vec3> = None;
        let mut disable_rifle_nade = false;
        let mut hold_fire_stealth = false;

        if let Some(avoid) = hazard_avoid {
            goal_override = Some(avoid.safe_point);
            urgent = avoid.should_sprint;
            class_crouch = avoid.should_crouch;
        } else {
            match class_action {
                ClassAction::MoveAndUse {
                    target_pos,
                    weapon_id,
                    crouch,
                    prone,
                    attack,
                    activate,
                    aim_override,
                    disable_rifle_nade: drn,
                } => {
                    goal_override = Some(target_pos);
                    class_weapon_override = Some(weapon_id);
                    class_crouch = crouch;
                    class_prone = prone;
                    class_attack = attack;
                    class_activate = activate;
                    class_aim_override = aim_override;
                    disable_rifle_nade = drn;
                    urgent = true;
                }
                ClassAction::RetreatAndGuard {
                    safe_pos,
                    watch_pos,
                    disable_rifle_nade: drn,
                } => {
                    goal_override = Some(safe_pos);
                    class_aim_override = Some(watch_pos);
                    disable_rifle_nade = drn;
                    urgent = true;
                }
                ClassAction::ActivateAdrenaline => {
                    class_weapon_override = Some(WP_MEDIC_ADRENALINE as u8);
                    class_attack = true;
                    urgent = true;
                }
                ClassAction::DetonateSatchel => {
                    class_weapon_override = Some(WP_SATCHEL_DET as u8);
                    class_attack = true;
                }
                ClassAction::UndeployAndStand => {
                    class_activate = true;
                }
                ClassAction::HoldFireStealth => {
                    hold_fire_stealth = true;
                }
                ClassAction::None => {}
            }
        }

        if goal_override.is_none() {
            if let Some(pos) = assist_goal {
                goal_override = Some(pos);
                urgent = true;
            } else if let Some(board) = board_decision {
                goal_override = Some(board.approach_pos);
                if board.in_enter_reach {
                    class_activate = true;
                }
            } else if let Some(pk) = pickup_sel {
                goal_override = Some(pk.target_pos);
            } else if let Some(ft_dir) = fireteam_dir {
                goal_override = Some(ft_dir.target_pos);
                urgent = ft_dir.urgent_sprint;
            } else if let Some(t_goal) = territory_goal {
                goal_override = Some(t_goal);
            } else if let Some(c_dec) = classic_decision {
                goal_override = Some(c_dec.target_pos);
                if matches!(
                    c_dec.action,
                    ClassicActionKind::ActivateSwitch
                        | ClassicActionKind::MountEmplacement
                        | ClassicActionKind::MountVehicleTurret
                ) && obs.origin.distance(c_dec.target_pos) <= 96.0
                {
                    class_activate = true;
                }
            }
        }

        // If no navmesh is loaded, maintain a direct-waypoint fallback path so locomotion moves.
        if ctx.navmesh.is_none()
            && let Some(goal) = goal_override
            && let Some(agent) = self.manager.agent_mut(slot)
        {
            let needs_direct = agent.locomotion.path().is_none()
                || agent
                    .goal
                    .is_none_or(|g| g.distance_squared(goal) > 24.0 * 24.0);
            if needs_direct {
                agent.goal = Some(goal);
                agent
                    .locomotion
                    .set_path(direct_fallback_path(obs.origin, goal, dyn_gen));
            }
        }

        // Collect nearby local obstacles (blocking/prone teammates) via broadphase spatial grid.
        let obstacles = self.collect_local_obstacles(slot, obs, player_by_slot, ctx.players);

        // Compute nearest friendly medic for authentic W:ET wounded/limbo tapout logic (#156).
        let nearest_friendly_medic_dist = if obs.wounded {
            ctx.players
                .iter()
                .filter(|p| {
                    p.slot_idx != slot
                        && p.alive
                        && p.team == agent_team
                        && p.class == BotClass::Medic
                })
                .map(|p| p.origin.distance(obs.origin))
                .min_by(f32::total_cmp)
        } else {
            None
        };
        let reinforce_remaining_ms =
            15_000_u32.saturating_sub((ctx.level_time_ms.max(0) as u32) % 15_000);

        let loco_obs = BotLocomotionObservation {
            server_time_ms: ctx.level_time_ms,
            dt_ms: ctx.dt_ms,
            origin: obs.origin,
            velocity: obs.velocity,
            view_angles: obs.view_angles,
            delta_angles: obs.delta_angles,
            water_level: obs.water_level,
            air_left_ms: obs.air_left_ms,
            sprint_time_ms: obs.sprint_time_ms,
            on_ladder: obs.on_ladder,
            is_crouched: obs.posture == BotPosture::Crouched,
            is_prone: obs.posture == BotPosture::Prone,
            weapon: class_weapon_override.unwrap_or(obs.weapon),
            ammo_in_clip: obs.ammo_in_clip,
            ammo_reserve: obs.ammo_reserve,
            in_combat: best_target.is_some_and(|t| t.currently_visible),
            urgent,
            post_revive_grace_ms: 0,
            match_active: self.manager.match_phase() == BotMatchPhase::Active,
        };
        let vital_input = BotVitalInput {
            is_wounded: obs.wounded,
            is_in_limbo: obs.limbo,
            nearest_friendly_medic_dist,
            friendly_medic_approaching: nearest_friendly_medic_dist.is_some_and(|d| d <= 512.0),
            reinforce_remaining_ms,
            dt_ms: ctx.dt_ms,
        };
        let tick_input = BotTickInput {
            locomotion: loco_obs,
            vital: vital_input,
            obstacles: &obstacles,
            disguised_covert: obs.disguised_covert,
            // Pass `goal_override` only when navmesh is absent so `tick_bot` never bypasses
            // `BotScheduler`'s budgeted A* path queue.
            goal_override: if ctx.navmesh.is_none() {
                goal_override
            } else {
                None
            },
        };

        // Pass `nav = None` into `tick_bot`: budgeted A* is owned by `BotScheduler` (#161).
        let mut tick_out = self.manager.tick_bot(slot, None, &tick_input)?;
        tick_out.client_commands.extend(extra_cmds);

        // Log stuck events & enqueue budgeted repath on Tier-2 recovery (#161).
        match tick_out.stuck_action {
            StuckRecoveryAction::JumpAndStrafe { .. } => {
                self.scheduler
                    .record_stuck_event(ctx.tick, now_u64, slot, obs.origin, 1);
            }
            StuckRecoveryAction::Repath => {
                self.scheduler
                    .record_stuck_event(ctx.tick, now_u64, slot, obs.origin, 2);
                if ctx.navmesh.is_some()
                    && let Some(goal) = goal_override.or_else(|| self.manager.agent(slot)?.goal)
                {
                    let filter = PathFilter::infantry(agent_team, obs.disguised_covert);
                    self.scheduler.enqueue_path_query(PathQueryRequest {
                        client_num: slot,
                        start: obs.origin,
                        goal,
                        filter,
                        goal_id: self.brains.get(&slot).and_then(|b| b.reserved_goal_id),
                    });
                }
            }
            StuckRecoveryAction::KillFallback => {
                self.scheduler
                    .record_stuck_event(ctx.tick, now_u64, slot, obs.origin, 3);
            }
            StuckRecoveryAction::None => {}
        }

        // Skip combat/class overrides while incapacitated or in limbo.
        if !obs.alive
            || matches!(
                tick_out.vital_state,
                BotVitalState::Wounded { .. } | BotVitalState::Limbo
            )
        {
            return Some(BotStepAction {
                slot_idx: slot,
                cmd: tick_out.cmd,
                client_commands: tick_out.client_commands,
            });
        }

        // 7. Static MG42 emplacement controller (#162) when mounted.
        if EntityFlags::from_bits_truncate(obs.ps.e_flags as u32).contains(EntityFlags::MG42_ACTIVE)
        {
            let visible_enemies: Vec<Vec3> = self
                .brains
                .get(&slot)
                .map(|b| {
                    b.perception
                        .targets()
                        .values()
                        .filter(|t| t.currently_visible)
                        .map(|t| t.last_known_pos + Vec3::new(0.0, 0.0, t.posture.torso_height()))
                        .collect()
                })
                .unwrap_or_default();
            let emp_in = EmplacementStepInput {
                gunner_pos: obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height()),
                dt_ms: ctx.dt_ms,
                barrel_heat: obs.weapon_heat_frac,
                intact: true,
                health_fraction: (obs.health as f32 / obs.max_health.max(1) as f32).clamp(0.0, 1.0),
                visible_enemies: &visible_enemies,
                incoming_damage_dir: None,
            };
            let brain = self.brains.entry(slot).or_default();
            let emp_out = brain.emplacement.step(&emp_in);
            tick_out.cmd.set_view_angles(
                emp_out.aim_angles_deg[0] - obs.delta_angles.x,
                emp_out.aim_angles_deg[1] - obs.delta_angles.y,
                -obs.delta_angles.z,
            );
            if emp_out.fire {
                tick_out.cmd.buttons |= buttons::BUTTON_ATTACK;
            }
            if emp_out.dismount {
                tick_out.cmd.buttons |= buttons::BUTTON_ACTIVATE;
            }
            return Some(BotStepAction {
                slot_idx: slot,
                cmd: tick_out.cmd,
                client_commands: tick_out.client_commands,
            });
        }

        // 8. Combat aiming, weapon selection, anti-armor discipline & combat strafing (#157, #160).
        if class_crouch {
            tick_out.cmd.up_move = -127;
        }
        if class_prone {
            tick_out.cmd.wbuttons |= buttons::WBUTTON_PRONE;
        }
        if class_activate {
            tick_out.cmd.buttons |= buttons::BUTTON_ACTIVATE;
        }
        if let Some(wp) = class_weapon_override {
            tick_out.cmd.weapon = wp;
        }

        if let Some(aim_pos) = class_aim_override {
            let eye = obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height());
            let (pitch, yaw) = look_angles_to(eye, aim_pos);
            tick_out.cmd.set_view_angles(
                pitch - obs.delta_angles.x,
                yaw - obs.delta_angles.y,
                -obs.delta_angles.z,
            );
            if class_attack {
                tick_out.cmd.buttons |= buttons::BUTTON_ATTACK;
            }
        } else if !hold_fire_stealth && let Some(mut target) = best_target {
            // Anti-armor discipline against enemy vehicles (#160).
            let mut engage_target = true;
            if target.is_vehicle
                && let Some(enemy_veh) = ctx
                    .vehicles
                    .iter()
                    .find(|v| v.entity_num == target.entity_id)
            {
                let owned_ids = obs.owned_weapon_ids();
                match evaluate_infantry_vs_vehicle(obs.origin, agent_class, &owned_ids, enemy_veh) {
                    AntiArmorDecision::EngageHull { weapon, aim_point } => {
                        tick_out.cmd.weapon = weapon as u8;
                        target.last_known_pos = aim_point - Vec3::new(0.0, 0.0, 48.0);
                    }
                    AntiArmorDecision::TargetExposedOccupant { aim_point, .. } => {
                        target.is_vehicle = false;
                        target.last_known_pos = aim_point - Vec3::new(0.0, 0.0, 30.0);
                    }
                    AntiArmorDecision::AvoidArmoredHull => {
                        engage_target = false;
                    }
                }
            }

            if engage_target {
                let inventory = obs.owned_weapons_ammo();
                let wp_ctx = WeaponSelectContext {
                    target_distance: target.distance,
                    target_is_vehicle: target.is_vehicle,
                    target_is_shielded: target.is_shielded,
                    water_level: obs.water_level,
                    current_weapon: tick_out.cmd.weapon,
                    in_mid_duel: target.currently_visible && target.distance < 800.0,
                    disable_rifle_nade,
                    is_deployed_heavy: obs.deployed_heavy,
                };
                if let Some(best_wp) = select_best_weapon(&inventory, &wp_ctx) {
                    tick_out.cmd.weapon = best_wp;
                }

                let friendly_positions: Vec<Vec3> = ctx
                    .players
                    .iter()
                    .filter(|p| p.slot_idx != slot && p.alive && p.team == agent_team)
                    .map(|p| p.origin)
                    .collect();
                let eye = obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height());
                let aim_out = {
                    let brain = self.brains.entry(slot).or_default();
                    brain.aim.update(
                        ctx.level_time_ms,
                        ctx.dt_ms,
                        eye,
                        obs.view_angles,
                        obs.delta_angles,
                        tick_out.cmd.weapon,
                        obs.weapon_heat_frac,
                        obs.water_level,
                        &target,
                        difficulty,
                        &friendly_positions,
                        ctx.friendly_fire,
                    )
                };
                tick_out.cmd.angles = aim_out.quantized_cmd_angles;
                tick_out.cmd.buttons |= aim_out.buttons;
                tick_out.cmd.wbuttons |= aim_out.wbuttons;

                let suppress = CombatMovementSuppress {
                    reviving: matches!(class_action, ClassAction::MoveAndUse { .. }),
                    zoomed: obs.zoomed,
                    deployed_heavy: obs.deployed_heavy,
                    on_ladder: obs.on_ladder,
                    swimming: obs.water_level >= 2,
                    prone: obs.posture == BotPosture::Prone,
                };
                let cm = compute_combat_movement(
                    ctx.level_time_ms,
                    obs.health,
                    obs.reloading,
                    obs.sprint_time_ms,
                    target.distance,
                    difficulty,
                    suppress,
                );
                if target.currently_visible && hazard_avoid.is_none() {
                    if cm.right_move != 0 {
                        tick_out.cmd.right_move = cm.right_move;
                    }
                    if cm.retreat_to_cover {
                        tick_out.cmd.forward_move = cm.forward_move;
                    }
                    if cm.up_move != 0 {
                        tick_out.cmd.up_move = cm.up_move;
                    }
                    if cm.sprint {
                        tick_out.cmd.buttons |= buttons::BUTTON_SPRINT;
                    }
                }
            }
        } else if class_attack {
            tick_out.cmd.buttons |= buttons::BUTTON_ATTACK;
        }

        // Occasional rate-throttled sustain callouts (`NeedMedic` / `NeedAmmo`, #158, #161).
        if obs.health > 0 && obs.health < (obs.max_health * 45) / 100 {
            let mut voice_cmds = HashMap::new();
            self.try_queue_voice_macro(
                slot,
                agent_team,
                active_bot_count,
                VoiceMacro::NeedMedic,
                ctx.level_time_ms,
                now_u64,
                false,
                &mut voice_cmds,
            );
            if let Some(cmds) = voice_cmds.remove(&slot) {
                tick_out.client_commands.extend(cmds);
            }
        } else if obs.ammo_fraction < 0.15 {
            let mut voice_cmds = HashMap::new();
            self.try_queue_voice_macro(
                slot,
                agent_team,
                active_bot_count,
                VoiceMacro::NeedAmmo,
                ctx.level_time_ms,
                now_u64,
                false,
                &mut voice_cmds,
            );
            if let Some(cmds) = voice_cmds.remove(&slot) {
                tick_out.client_commands.extend(cmds);
            }
        }

        Some(BotStepAction {
            slot_idx: slot,
            cmd: tick_out.cmd,
            client_commands: tick_out.client_commands,
        })
    }

    fn step_seated_vehicle_bot(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        seat: PlayerVehicleSeat,
        vehicle: &BotVehicleSnapshot,
        ctx: &BotWorldContext<'_>,
    ) -> BotStepAction {
        let difficulty = self.manager.config.difficulty;
        let spec = &vehicle.spec;
        let seat_spec = spec.seats.get(usize::from(seat.seat_index));
        let role = seat_spec.map(|s| s.role);

        let (best_target, bailout_reason) = {
            let brain = self.brains.entry(slot).or_default();
            let veh_pos = vehicle.move_state.origin;
            if let Some(prev) = brain.prev_vehicle_pos {
                if prev.distance_squared(veh_pos) < 4.0 {
                    brain.immobilized_ms = brain.immobilized_ms.saturating_add(ctx.dt_ms);
                } else {
                    brain.immobilized_ms = 0;
                    brain.prev_vehicle_pos = Some(veh_pos);
                }
            } else {
                brain.prev_vehicle_pos = Some(veh_pos);
            }
            let target = brain.perception.best_target();
            let bail = should_bail_out(vehicle, brain.immobilized_ms);
            (target, bail)
        };

        if bailout_reason.is_some() {
            let mut cmd = UserCmd {
                server_time: ctx.level_time_ms,
                weapon: obs.weapon,
                ..UserCmd::default()
            };
            cmd.buttons |= buttons::BUTTON_ACTIVATE;
            cmd.set_view_angles(
                obs.view_angles.x - obs.delta_angles.x,
                obs.view_angles.y - obs.delta_angles.y,
                -obs.delta_angles.z,
            );
            return BotStepAction {
                slot_idx: slot,
                cmd,
                client_commands: Vec::new(),
            };
        }

        let final_goal = self
            .brains
            .get(&slot)
            .and_then(|b| {
                b.territory_assignment
                    .as_ref()
                    .map(|a| directive_target_pos(&a.directive))
                    .or_else(|| b.classic_decision.map(|d| d.target_pos))
            })
            .or_else(|| self.manager.agent(slot).and_then(|a| a.goal))
            .unwrap_or(vehicle.move_state.origin);

        match role {
            Some(SeatRole::Driver | SeatRole::DriverGunner) => {
                let next_wp = self
                    .manager
                    .agent(slot)
                    .and_then(|a| a.locomotion.current_waypoint())
                    .map_or(final_goal, |wp| wp.pos);
                let nearby_allies: Vec<Vec3> = ctx
                    .players
                    .iter()
                    .filter(|p| {
                        p.slot_idx != slot && p.alive && p.team == obs.team && p.seat.is_none()
                    })
                    .map(|p| p.origin)
                    .collect();

                let (desired_aim, fire_cannon) = if role == Some(SeatRole::DriverGunner)
                    && let Some(target) = best_target.filter(|t| t.currently_visible)
                {
                    let sol = compute_tank_cannon_aim(
                        vehicle,
                        target.last_known_pos + Vec3::new(0.0, 0.0, 24.0),
                        target.velocity,
                        target.is_vehicle,
                        difficulty,
                    );
                    (sol.aim_angles_deg, sol.should_fire)
                } else {
                    (Vec3::new(0.0, vehicle.move_state.hull_angles.y, 0.0), false)
                };

                let brain = self.brains.entry(slot).or_default();
                let mut drive = step_vehicle_driver(
                    &mut brain.vehicle_driver,
                    vehicle,
                    ctx.level_time_ms,
                    ctx.dt_ms,
                    next_wp,
                    final_goal,
                    best_target.is_some_and(|t| t.currently_visible),
                    &nearby_allies,
                    desired_aim,
                    fire_cannon,
                );
                drive.cmd.set_view_angles(
                    desired_aim.x - obs.delta_angles.x,
                    desired_aim.y - obs.delta_angles.y,
                    -obs.delta_angles.z,
                );
                BotStepAction {
                    slot_idx: slot,
                    cmd: drive.cmd,
                    client_commands: Vec::new(),
                }
            }
            Some(SeatRole::Gunner) => {
                let mut cmd = UserCmd {
                    server_time: ctx.level_time_ms,
                    weapon: obs.weapon,
                    ..UserCmd::default()
                };
                if let Some(target) = best_target.filter(|t| t.currently_visible) {
                    let brain = self.brains.entry(slot).or_default();
                    let sol = compute_tank_top_mg_aim(
                        vehicle,
                        target.last_known_pos + Vec3::new(0.0, 0.0, target.posture.torso_height()),
                        target.velocity,
                        &mut brain.top_mg_cooling,
                    );
                    cmd.set_view_angles(
                        sol.aim_angles_deg.x - obs.delta_angles.x,
                        sol.aim_angles_deg.y - obs.delta_angles.y,
                        -obs.delta_angles.z,
                    );
                    if sol.should_fire {
                        cmd.buttons |= buttons::BUTTON_ATTACK;
                    }
                } else {
                    let idle_yaw = if spec.turret_slew_deg_per_sec > 0.0 {
                        vehicle.move_state.turret_yaw
                    } else {
                        vehicle.move_state.hull_angles.y
                    };
                    cmd.set_view_angles(
                        -obs.delta_angles.x,
                        idle_yaw - obs.delta_angles.y,
                        -obs.delta_angles.z,
                    );
                }
                BotStepAction {
                    slot_idx: slot,
                    cmd,
                    client_commands: Vec::new(),
                }
            }
            Some(SeatRole::Passenger) | None => {
                let mut cmd = UserCmd {
                    server_time: ctx.level_time_ms,
                    weapon: obs.weapon,
                    ..UserCmd::default()
                };
                let can_fire_personal = seat_spec.is_some_and(|s| s.can_fire_personal_weapon);
                let dist_to_goal = vehicle.move_state.origin.distance(final_goal);
                if dist_to_goal <= TRUCK_DISMOUNT_DIST
                    && vehicle.move_state.velocity.length() < 80.0
                {
                    cmd.buttons |= buttons::BUTTON_ACTIVATE;
                } else if can_fire_personal
                    && let Some(target) = best_target.filter(|t| t.currently_visible)
                {
                    let eye = obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height());
                    let brain = self.brains.entry(slot).or_default();
                    let aim = brain.aim.update(
                        ctx.level_time_ms,
                        ctx.dt_ms,
                        eye,
                        obs.view_angles,
                        obs.delta_angles,
                        obs.weapon,
                        obs.weapon_heat_frac,
                        obs.water_level,
                        &target,
                        difficulty,
                        &[],
                        ctx.friendly_fire,
                    );
                    cmd.angles = aim.quantized_cmd_angles;
                    cmd.buttons |= aim.buttons;
                } else {
                    cmd.set_view_angles(
                        obs.view_angles.x - obs.delta_angles.x,
                        obs.view_angles.y - obs.delta_angles.y,
                        -obs.delta_angles.z,
                    );
                }
                BotStepAction {
                    slot_idx: slot,
                    cmd,
                    client_commands: Vec::new(),
                }
            }
        }
    }

    fn evaluate_class_brain(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        team: BotTeam,
        class: BotClass,
        best_target: Option<&super::perception::PerceivedTarget>,
        ctx: &BotWorldContext<'_>,
    ) -> ClassAction {
        let enemy_nearby = best_target.is_some_and(|t| t.currently_visible && t.distance <= 800.0);
        match class {
            BotClass::Medic => {
                let allies: Vec<MedicAllyInfo> = ctx
                    .players
                    .iter()
                    .filter(|p| p.slot_idx != slot && p.team == team && (p.alive || p.wounded))
                    .map(|p| MedicAllyInfo {
                        entity_id: p.slot_idx as i32,
                        pos: p.origin,
                        health: p.health,
                        max_health: p.max_health,
                        is_downed: p.wounded,
                    })
                    .collect();
                let input = MedicTickInput {
                    origin: obs.origin,
                    health: obs.health,
                    max_health: obs.max_health,
                    has_adrenaline_unlock: obs.has_weapon(WP_MEDIC_ADRENALINE),
                    adrenaline_active: obs.adrenaline_active,
                    under_heavy_fire_or_push: enemy_nearby && obs.health < obs.max_health,
                    enemy_nearby,
                    allies: &allies,
                };
                self.brains.entry(slot).or_default().medic.step(&input)
            }
            BotClass::FieldOps => {
                let allies: Vec<AmmoAllyInfo> = ctx
                    .players
                    .iter()
                    .filter(|p| p.slot_idx != slot && p.alive && p.team == team)
                    .map(|p| AmmoAllyInfo {
                        entity_id: p.slot_idx as i32,
                        pos: p.origin,
                        needs_ammo: p.ammo_fraction < 0.35,
                        requested_ammo: false,
                    })
                    .collect();
                let friendly_positions: Vec<Vec3> = allies.iter().map(|a| a.pos).collect();
                let fire_support_target = self
                    .brains
                    .get(&slot)
                    .and_then(|b| b.territory_assignment.as_ref())
                    .and_then(|a| match a.directive {
                        ObjectiveDirectiveKind::FireSupportStrike {
                            target_pos, weapon, ..
                        } => Some(FireSupportTarget {
                            pos: target_pos,
                            has_sky_clearance: has_open_sky_above(ctx.world, target_pos),
                            prefer_artillery: weapon == WP_BINOCULARS,
                        }),
                        _ => None,
                    });
                let input = FieldOpsTickInput {
                    origin: obs.origin,
                    self_ammo_low: obs.ammo_fraction < 0.25,
                    charge_ready: obs.ps.class_weapon_time <= ctx.level_time_ms,
                    allies: &allies,
                    friendly_positions: &friendly_positions,
                    fire_support_target,
                };
                self.brains.entry(slot).or_default().field_ops.step(&input)
            }
            BotClass::Engineer => {
                let enemy_dynamite = ctx
                    .armed_dynamite
                    .iter()
                    .filter(|d| d.planter_team != team)
                    .min_by(|a, b| {
                        a.pos
                            .distance_squared(obs.origin)
                            .total_cmp(&b.pos.distance_squared(obs.origin))
                    })
                    .map(|d| EnemyDynamiteInfo {
                        pos: d.pos,
                        fuse_remaining_ms: d.fuse_remaining_ms,
                    });
                let repair_target = find_vehicle_repair_directive(
                    obs.origin,
                    team,
                    class,
                    best_target.map(|t| t.last_known_pos),
                    ctx.vehicles,
                    1_200.0,
                )
                .map(|rep| RepairTargetInfo {
                    pos: rep.stand_pos,
                    is_vehicle_hull: true,
                })
                .or_else(|| {
                    self.brains
                        .get(&slot)
                        .and_then(|b| b.territory_assignment.as_ref())
                        .and_then(|a| match a.directive {
                            ObjectiveDirectiveKind::BuildOrRepairForwardSpawn {
                                position, ..
                            } => Some(RepairTargetInfo {
                                pos: position,
                                is_vehicle_hull: false,
                            }),
                            _ => None,
                        })
                })
                .or_else(|| {
                    // Build / rebuild the team's `.egw` map objectives (S2).
                    let my_team = team.to_entity_team();
                    ctx.map_objectives
                        .iter()
                        .filter(|o| o.buildable_by == my_team)
                        .map(|o| o.pos)
                        .filter(|p| p.distance_squared(obs.origin) <= BOT_OBJECTIVE_RANGE_SQ)
                        .min_by(|a, b| {
                            a.distance_squared(obs.origin)
                                .total_cmp(&b.distance_squared(obs.origin))
                        })
                        .map(|pos| RepairTargetInfo {
                            pos,
                            is_vehicle_hull: false,
                        })
                });
                let plant_objective = self
                    .brains
                    .get(&slot)
                    .and_then(|b| b.territory_assignment.as_ref())
                    .and_then(|a| match a.directive {
                        ObjectiveDirectiveKind::DestroyHostileSpawn { position, .. } => {
                            Some(PlantObjectiveInfo {
                                pos: position,
                                unarmed_charge_pos: None,
                                armed_charge_pos: None,
                            })
                        }
                        _ => None,
                    })
                    .or_else(|| {
                        // Dynamite enemy `.egw` map objectives (S2).
                        let slot_idx = match team {
                            BotTeam::Axis => 0,
                            BotTeam::Allies => 1,
                            BotTeam::Spectator => return None,
                        };
                        ctx.map_objectives
                            .iter()
                            .filter(|o| o.destroyable_by[slot_idx])
                            .map(|o| o.pos)
                            .filter(|p| p.distance_squared(obs.origin) <= BOT_OBJECTIVE_RANGE_SQ)
                            .min_by(|a, b| {
                                a.distance_squared(obs.origin)
                                    .total_cmp(&b.distance_squared(obs.origin))
                            })
                            .map(|pos| PlantObjectiveInfo {
                                pos,
                                unarmed_charge_pos: None,
                                armed_charge_pos: None,
                            })
                    });
                let team_active_mines = match team {
                    BotTeam::Axis => ctx.team_landmines.0,
                    BotTeam::Allies => ctx.team_landmines.1,
                    BotTeam::Spectator => 0,
                };
                let input = EngineerTickInput {
                    origin: obs.origin,
                    charge_ready: obs.ps.class_weapon_time <= ctx.level_time_ms,
                    team_active_mines,
                    team_max_landmines: TEAM_MAX_LANDMINES,
                    enemy_dynamite,
                    plant_objective,
                    repair_target,
                    landmine: None,
                };
                self.brains.entry(slot).or_default().engineer.step(&input)
            }
            BotClass::Soldier => {
                let (dmg_yaw, mortar_target) = {
                    let brain = self.brains.get(&slot);
                    let dyaw = brain.and_then(|b| {
                        (ctx.level_time_ms.saturating_sub(b.last_damage_ms) <= 1_000)
                            .then_some(b.last_damage_yaw)
                            .flatten()
                    });
                    let mtarget = brain
                        .and_then(|b| b.territory_assignment.as_ref())
                        .and_then(|a| match a.directive {
                            ObjectiveDirectiveKind::FireSupportStrike { target_pos, .. } => {
                                Some(target_pos)
                            }
                            _ => None,
                        });
                    (dyaw, mtarget)
                };
                let enemy_vehicle_pos = best_target
                    .filter(|t| t.currently_visible && t.is_vehicle)
                    .map(|t| t.last_known_pos);
                let close_enemy_pos = best_target
                    .filter(|t| t.currently_visible && !t.is_vehicle && t.distance < 500.0)
                    .map(|t| t.last_known_pos);
                let input = SoldierTickInput {
                    team,
                    origin: obs.origin,
                    view_yaw_deg: obs.view_angles.y,
                    water_level: obs.water_level,
                    primary_weapon: obs.weapon,
                    primary_ammo: obs.ammo_in_clip + obs.ammo_reserve,
                    is_deployed: obs.deployed_heavy,
                    has_sky_clearance: has_open_sky_above(ctx.world, obs.origin),
                    nearest_enemy_dist: best_target
                        .filter(|t| t.currently_visible)
                        .map(|t| t.distance),
                    damage_source_yaw: dmg_yaw,
                    enemy_vehicle_pos,
                    overwatch_pos: None,
                    overwatch_aim: None,
                    mortar_target_pos: mortar_target,
                    close_enemy_pos,
                };
                self.brains.entry(slot).or_default().soldier.step(&input)
            }
            BotClass::CovertOps => {
                let took_damage_recently = self
                    .brains
                    .get(&slot)
                    .is_some_and(|b| ctx.level_time_ms.saturating_sub(b.last_damage_ms) <= 1_500);
                let satchel_target_pos = self
                    .brains
                    .get(&slot)
                    .and_then(|b| b.territory_assignment.as_ref())
                    .and_then(|a| match a.directive {
                        ObjectiveDirectiveKind::DestroyHostileSpawn { position, .. } => {
                            Some(position)
                        }
                        _ => None,
                    });
                let input = CovertOpsTickInput {
                    team,
                    origin: obs.origin,
                    is_disguised: obs.disguised_covert,
                    took_damage_recently,
                    enemy_watching_close: best_target
                        .is_some_and(|t| t.currently_visible && t.distance <= 450.0),
                    smoke_charge_ready: obs.has_weapon(WP_SMOKE_BOMB)
                        && obs.ps.class_weapon_time <= ctx.level_time_ms,
                    enemy_corpse: None,
                    satchel_target_pos,
                    active_satchel_pos: None,
                    smoke_screen_pos: None,
                    mine_scan_pos: None,
                };
                self.brains.entry(slot).or_default().covert_ops.step(&input)
            }
        }
    }

    fn collect_local_obstacles(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        player_by_slot: &HashMap<usize, usize>,
        players: &[BotPlayerObservation],
    ) -> Vec<LocalObstacle> {
        self.spatial_grid.query_radius(
            obs.origin,
            128.0,
            spatial_flags::PLAYER_ALIVE,
            &mut self.spatial_scratch,
        );
        let mut out = Vec::new();
        for entry in &self.spatial_scratch {
            if entry.id == slot {
                continue;
            }
            let Some(&other_idx) = player_by_slot.get(&entry.id) else {
                continue;
            };
            let other = &players[other_idx];
            if other.posture == BotPosture::Prone {
                out.push(LocalObstacle::PronePlayer {
                    pos: other.origin,
                    radius: 24.0,
                });
            } else if other.team == obs.team {
                out.push(LocalObstacle::BlockingTeammate {
                    pos: other.origin,
                    radius: 18.0,
                });
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn try_queue_voice_macro(
        &mut self,
        slot: usize,
        team: BotTeam,
        active_bots: usize,
        macro_kind: VoiceMacro,
        now_ms: i32,
        now_u64: u64,
        urgent: bool,
        out: &mut HashMap<usize, Vec<String>>,
    ) {
        let team_bots = match team {
            BotTeam::Axis => self.manager.team_counts().0,
            BotTeam::Allies => self.manager.team_counts().1,
            BotTeam::Spectator => 0,
        };
        if !self.voice_throttle.try_emit(team, slot, team_bots, now_u64) {
            return;
        }
        if let Some(cmd) =
            self.voice_limiter
                .try_emit(slot, team, active_bots, macro_kind, now_ms, urgent)
        {
            out.entry(slot).or_default().push(cmd.to_owned());
        }
    }
}

/// Attempt to load an `ENAV1` navigation mesh for `map_name` from `vfs`, checking both
/// `maps/<name>.egwnav` (canonical) and `maps/<name>.enav` (alternate extension) cleanly (#156).
#[must_use]
pub fn load_navmesh_from_vfs(vfs: &Vfs, map_name: &str) -> Option<EgwNavMesh> {
    if map_name.trim().is_empty() {
        return None;
    }
    if let Some(res) = EgwNavMesh::load_from_vfs(vfs, map_name) {
        match res {
            Ok(nav) => return Some(nav),
            Err(err) => {
                tracing::warn!(map = map_name, %err, "invalid .egwnav navmesh; falling back");
                return None;
            }
        }
    }
    for path in [
        EgwNavMesh::vfs_path(map_name),
        format!("maps/{map_name}.enav"),
    ] {
        if let Ok(bytes) = vfs
            .read_bytes(&path)
            .or_else(|_| vfs.read_discoverable_bytes(&path))
        {
            match EgwNavMesh::decode(&bytes) {
                Ok(nav) => return Some(nav),
                Err(err) => {
                    tracing::warn!(path, %err, "failed to decode ENAV1 navmesh; falling back");
                }
            }
        }
    }
    None
}

/// Attempt to load optional declarative `maps/<name>.bot.toml` hints from `vfs` (#162).
#[must_use]
pub fn load_classic_bot_hints_from_vfs(vfs: &Vfs, map_name: &str) -> Option<ClassicBotHints> {
    if map_name.trim().is_empty() {
        return None;
    }
    let path = format!("maps/{map_name}.bot.toml");
    let bytes = vfs
        .read_bytes(&path)
        .or_else(|_| vfs.read_discoverable_bytes(&path))
        .ok()?;
    let text = etgold_vfs::decode_et_text(&bytes);
    match ClassicBotHints::parse_toml(&text) {
        Ok(hints) => Some(hints),
        Err(err) => {
            tracing::warn!(path, %err, "ignoring invalid .bot.toml hints");
            None
        }
    }
}

fn direct_fallback_path(start: Vec3, goal: Vec3, nav_generation: u64) -> NavPath {
    NavPath {
        waypoints: vec![
            NavWaypoint {
                pos: start,
                area_flags: NAV_AREA_WALKABLE,
                poly: None,
                offmesh_link: None,
                is_offmesh_exit: false,
            },
            NavWaypoint {
                pos: goal,
                area_flags: NAV_AREA_WALKABLE,
                poly: None,
                offmesh_link: None,
                is_offmesh_exit: false,
            },
        ],
        corridor: Vec::new(),
        total_cost: start.distance(goal),
        partial: false,
        expansions: 0,
        nav_generation,
    }
}

fn directive_target_pos(directive: &ObjectiveDirectiveKind) -> Vec3 {
    match *directive {
        ObjectiveDirectiveKind::CapturePoint { stand_pos, .. } => stand_pos,
        ObjectiveDirectiveKind::DefendSector { position, .. }
        | ObjectiveDirectiveKind::BuildOrRepairForwardSpawn { position, .. }
        | ObjectiveDirectiveKind::DeploySquadRally { position, .. }
        | ObjectiveDirectiveKind::DestroyHostileSpawn { position, .. } => position,
        ObjectiveDirectiveKind::FireSupportStrike { target_pos, .. } => target_pos,
    }
}

fn build_enemy_clusters(
    engine: &TerritoryEngine,
    enemy_team: BotTeam,
    players: &[BotPlayerObservation],
) -> Vec<EnemyClusterHint> {
    let mut by_region: HashMap<usize, (Vec3, usize)> = HashMap::new();
    for p in players {
        if !p.alive || p.team != enemy_team {
            continue;
        }
        if let Some(region_idx) = engine.region_at_position(p.origin) {
            let entry = by_region.entry(region_idx).or_insert((Vec3::ZERO, 0));
            entry.0 += p.origin;
            entry.1 += 1;
        }
    }
    by_region
        .into_iter()
        .map(|(region_index, (sum, enemy_count))| EnemyClusterHint {
            region_index,
            center: sum / (enemy_count.max(1) as f32),
            enemy_count,
        })
        .collect()
}

fn find_squad_anchor(slot: usize, team: BotTeam, players: &[BotPlayerObservation]) -> Option<Vec3> {
    players
        .iter()
        .filter(|p| p.slot_idx != slot && p.alive && p.team == team)
        .min_by_key(|p| (p.is_bot, p.slot_idx))
        .map(|p| p.origin)
}

fn compute_team_roster_and_heavy(
    team: BotTeam,
    players: &[BotPlayerObservation],
) -> (TeamRosterCounts, ActiveHeavyCounts, usize) {
    let mut roster = TeamRosterCounts::default();
    let mut heavy = ActiveHeavyCounts::default();
    let mut team_size = 0usize;
    for p in players {
        if p.team != team {
            continue;
        }
        roster.record(p.class);
        team_size += 1;
        if p.has_weapon(WP_PANZERFAUST) || p.has_weapon(WP_BAZOOKA) {
            heavy.panzer_bazooka += 1;
        }
        if p.has_weapon(WP_MOBILE_MG42) || p.has_weapon(WP_MOBILE_BROWNING) {
            heavy.mobile_mg += 1;
        }
        if p.has_weapon(WP_MORTAR) || p.has_weapon(WP_MORTAR2) {
            heavy.mortar += 1;
        }
        if p.has_weapon(WP_FLAMETHROWER) {
            heavy.flamethrower += 1;
        }
        if p.has_weapon(WP_GARAND) || p.has_weapon(WP_K43) {
            heavy.scoped_sniper += 1;
        }
    }
    (roster, heavy, team_size)
}

fn sample_water_level(world: &dyn CollisionWorld, origin: Vec3, posture: BotPosture) -> i32 {
    if !origin.is_finite() {
        return 0;
    }
    let feet = world
        .point_contents_world_and_entities(origin + Vec3::new(0.0, 0.0, -20.0), ENTITYNUM_NONE);
    if (feet & MASK_WATER) == 0 {
        return 0;
    }
    let waist =
        world.point_contents_world_and_entities(origin + Vec3::new(0.0, 0.0, 4.0), ENTITYNUM_NONE);
    if (waist & MASK_WATER) == 0 {
        return 1;
    }
    let eye = world.point_contents_world_and_entities(
        origin + Vec3::new(0.0, 0.0, posture.eye_height()),
        ENTITYNUM_NONE,
    );
    if (eye & MASK_WATER) == 0 { 2 } else { 3 }
}

fn has_open_sky_above(world: &dyn CollisionWorld, point: Vec3) -> bool {
    if !point.is_finite() {
        return false;
    }
    let start = point + Vec3::new(0.0, 0.0, 16.0);
    let tr = world.trace_world_and_entities(
        start,
        start + Vec3::new(0.0, 0.0, 8_192.0),
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_SHOT,
        false,
    );
    !tr.start_solid && (tr.fraction >= 1.0 || (tr.surface_flags & SURF_NOIMPACT) != 0)
}

fn parse_fireteam_order_text(text: &str, leader_pos: Vec3) -> Option<FireteamOrder> {
    let lower = text.trim().to_ascii_lowercase();
    if lower.contains("followme") || lower.contains("follow me") || lower.contains("ftfallin") {
        Some(FireteamOrder::FollowMe)
    } else if lower.contains("hold") || lower.contains("camp") || lower.contains("defend") {
        Some(FireteamOrder::HoldPosition {
            position: leader_pos,
        })
    } else if lower.contains("attack") || lower.contains("push") || lower.contains("move") {
        Some(FireteamOrder::AttackPosition {
            position: leader_pos,
        })
    } else if lower.contains("fallback") || lower.contains("fall back") || lower.contains("retreat")
    {
        Some(FireteamOrder::Fallback {
            position: leader_pos,
        })
    } else if lower.contains("release") || lower.contains("free") {
        Some(FireteamOrder::Release)
    } else {
        None
    }
}

/// Convert an [`EntityTeam`] into a [`BotTeam`].
#[inline]
#[must_use]
pub const fn bot_team_from_entity(team: EntityTeam) -> BotTeam {
    BotTeam::from_entity_team(team)
}
