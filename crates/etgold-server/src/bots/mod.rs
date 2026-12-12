//! Native server-hosted Bot AI foundation for `etgold-server`.
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed Z-up (`glam::Vec3`), designed to scale up
//! to 256 client slots cleanly without Classic `MAX_CLIENTS = 64` or C++ Omni-Bot ABI limits:
//! - [`path`]: Tiled A* polygon search + Simple Stupid Funnel Algorithm (SSFA) string-pulling over
//!   `ENAV1` [`EgwNavMesh`] with runtime [`DynamicNavState`] gates (constructible bridges,
//!   explosive barricades, team doors with disguised Covert Ops support).
//! - [`locomotion`]: Physics-true [`UserCmd`] synthesis fed directly into `etgold_physics::pmove`,
//!   handling smooth difficulty-scaled steering, sprint stamina conservation, crouch/ladder/water/
//!   door traversal, local obstacle avoidance, and tiered stuck recovery.
//! - [`lifecycle`]: `bot_*` cvars, `addbot`/`kickbots` command parsing, Axis/Allies team
//!   balancing, human-join slot yielding, warmup auto-ready, and the authentic W:ET Wounded /
//!   Limbo / Reinforce-Wave state machine.

pub mod classes;
pub mod classic_modes;
pub mod combat;
pub mod debug_overlay;
pub mod lifecycle;
pub mod locomotion;
pub mod mg42;
pub mod mod_compat;
pub mod objectives;
pub mod omnibot_compat;
pub mod path;
pub mod perception;
pub mod profiles;
pub mod runtime;
pub mod scheduler;
pub mod squad;
pub mod traversal;
pub mod vehicles;
pub mod weapon_restrictions;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet};

use etgold_bsp::EgwNavMesh;
use etgold_cvar::InfoString;
use etgold_net::UserCmd;
use glam::Vec3;

pub use classes::{
    ActiveHeavyCounts, AirstrikeSpot, AmmoAllyInfo, ArtillerySpot, ArtilleryTargetKind,
    BotLoadoutSelection, ClassAction, ClassManager, ClassQuotaRule, CovertOpsBrain,
    CovertOpsSkillInput, CovertOpsTickInput, DynamitePhase, EnemyCorpseInfo, EnemyDynamiteInfo,
    EngineerBrain, EngineerSkillInput, EngineerTickInput, FieldOpsBrain, FieldOpsSkillInput,
    FieldOpsTickInput, FireSupportTarget, FlamerTarget, HitboxBounds, LandmineOpportunity,
    MedicAllyInfo, MedicAllyRole, MedicBrain, MedicSkillInput, MedicTickInput, MobileMgSpot,
    MortarFireMission, PanzerTarget, PlantObjectiveInfo, PocketMedicAllyInfo, PriorityAmmoAlly,
    RepairTargetInfo, RepairTargetKind, RifleGrenadeTarget, SatchelPhase, SmokeZoneTarget,
    SnipeSpot, SnipeStance, SoldierBrain, SoldierSkillInput, SoldierTickInput,
    StageObjectiveDemand, TeamClassLimits, TeamDoorTarget, TeamRosterCounts, TeamWeaponLimits,
    choose_balanced_class, compute_hitbox_work_aim, compute_panzer_precharge_aim,
    scoped_variant_for_sniper, select_bot_loadout, solve_airstrike_throw_aim,
    solve_rifle_grenade_aim, solve_smoke_throw_aim,
};
pub use classic_modes::{
    ArmedDynamite, BotHintSpot, BotHintSpotKind, BotRoleMask, BotTriggerBus, BotTriggerEvent,
    CabinetKind, CarryableState, ClassicActionDecision, ClassicActionKind, ClassicBotContext,
    ClassicBotHints, ClassicConfigstringState, ClassicGameMode, ClassicGoal, ClassicGoalKind,
    ClassicMapGoals, ClassicSpawnPoint, ClassicWorldObserver, DEFAULT_ROLE_PRIORITY_BONUS,
    DefendingTeamOverride, EmplacementArcParams, EmplacementController, EmplacementDismountReason,
    EmplacementKind, EmplacementStepInput, EmplacementStepOutput, GmCommand, GmError,
    GmRegionEntity, GmRuntime, GmTriggerInfo, GoalProperties, GoalStance, GoalTeamMask,
    GoalsGmApplyReport, GoalsGmError, InferredStageTransition, MapScriptAnalysis,
    MapScriptEntityState, NavGateTargetSpec, NavGateUpdate, ObjectiveHintOverride,
    ObjectiveMapHints, OmniBotGoalType, ParsedGoalsGm, RoleManager, RoleQuota, RouteBranch,
    RouteNode, RouteTable, RouteTriggerRule, SpawnAssignment, SpawnTargetSpec, StageApplyTargets,
    StageEntityObservation, StageFrameEffects, StageHintRule, StageProgressionEngine, SwitchMode,
    TriggerAction, TriggerEntityState, TriggerEventKind, TriggerHintRule, TriggerMatcher,
    apply_goals_gm, discover_classic_goals, goal_name_matches_pattern, parse_goals_gm,
};
pub use combat::{
    ADJUST_AIM_MAX_OFFSET, AdjustAimState, AimStepOutput, BotAimController, CombatMovementOutput,
    CombatMovementSuppress, DEFAULT_SPLASH_SAFETY_RADIUS, DifficultyCombatProfile, ET_GRAVITY,
    HEAT_FEATHER_HIGH, HEAT_FEATHER_LOW, OwnedWeaponAmmo, WeaponCategory, WeaponCombatSpec,
    WeaponSelectContext, compute_ballistic_aim_point, compute_combat_movement,
    compute_combat_movement_with_skill, friendly_in_line_of_fire, select_best_weapon,
    weapon_combat_spec,
};
pub use debug_overlay::{
    BotDebugAuthContext, BotDebugBotInput, BotDebugCamera, BotDebugPublisher, BotDebugWorldView,
};
pub use lifecycle::{
    BOT_NAME_TAG, BOT_STATUS_PING_MS, BOT_USERINFO_FLAG_KEY, BotClass, BotCommand, BotConfig,
    BotMatchPhase, BotQuotaPlan, BotVitalDecision, BotVitalInput, BotVitalState,
    DEFAULT_BOT_DIFFICULTY, DEFAULT_BOT_MAXBOTS, DEFAULT_BOT_MINPLAYERS, DEFAULT_BOT_MOVESKILL,
    DEFAULT_BOT_NAMES, MAX_BOT_SLOTS, MEDIC_APPROACH_RADIUS, POST_REVIVE_GRACE_MS,
    TAPOUT_REINFORCE_WINDOW_MS, allocate_bot_name, build_bot_userinfo, compute_quota_plan,
    is_bot_userinfo, parse_bot_command, sanitize_bot_name,
};
pub use locomotion::{
    BotDifficulty, BotDifficultyMode, BotLocomotionObservation, BotLocomotionState, BotMoveSkill,
    BotStuckDetector, DOOR_ACTIVATE_RADIUS, LocalObstacle, LocomotionStepResult,
    MAX_BOT_DIFFICULTY_TIER, MIN_BOT_DIFFICULTY_TIER, MoveSkillProfile, OFFMESH_REACH_RADIUS,
    SPRINT_RESUME_STAMINA_MS, SPRINT_STOP_STAMINA_MS, STUCK_TIER1_MS, STUCK_TIER2_MS,
    STUCK_TIER3_KILL_MS, StuckRecoveryAction, WATER_SURFACE_AIR_THRESHOLD_MS,
    WAYPOINT_REACH_RADIUS, look_angles_to, weapon_can_fire_underwater,
};
pub use mod_compat::{EtModKind, ModBotCompat, ModCvarKey};
pub use objectives::{
    BotObjectiveAssignment, BotStrategicProfile, DefenseAssetKind, EgwObjectiveAssignment,
    EgwObjectiveDirective, EgwObjectiveDirector, EgwObjectiveMap, EgwObjectiveSpec,
    EnemyClusterHint, FIRE_SUPPORT_MIN_CLUSTER, HostileSpawnKind, ObjectiveDirectiveKind,
    ObjectiveTeamPosture, SectorDefenseAsset, SectorPriority, SpawnSelection, SupplyChokeInfo,
    TacticalRole, TerritoryStrategicDirector, compute_capture_spread_slot, compute_offense_ratio,
    detect_supply_choke_sectors, detect_supply_reconnection_targets, score_team_sectors,
    select_optimal_spawn,
};
pub use omnibot_compat::{
    BotCvarOverrides, BotEngine, OmniBotCombatMovementConfig, OmniBotFileConfig,
    OmniBotHeavyWeaponsConfig, OmniBotXpConfig, bot_class_to_omnibot_id, load_omnibot_cfg,
    omnibot_cfg_candidates, omnibot_difficulty_to_native, omnibot_max_bots_per_team_cap,
    parse_omnibot_cfg, parse_omnibot_class_token,
};
pub use path::{
    AreaCostWeights, BotTeam, DEFAULT_INFANTRY_CLEARANCE, DEFAULT_MAX_PATH_EXPANSIONS,
    DEFAULT_NAV_SNAP_DISTANCE, DEFAULT_VEHICLE_CLEARANCE, DynamicGateKind, DynamicNavState,
    NavPath, NavWaypoint, PathFilter, find_nearest_passable_poly, find_path,
    find_path_allowing_partial, find_routed_path, find_routed_path_with_index,
};
pub use perception::{
    BLOWN_DISGUISE_MEMORY_MS, BotPerception, BotPosture, CollisionWorldLos, DEFAULT_FOV_DEG,
    DEFAULT_VIEW_RANGE, DISGUISE_MAX_DETECT_DIST, DifficultyPerceptionProfile, EYE_HEIGHT_CROUCHED,
    EYE_HEIGHT_PRONE, EYE_HEIGHT_STANDING, HazardAvoidance, HazardKind, LosChecker,
    PerceivedTarget, PerceptionObserver, SensoryEvent, SensoryEventKind, SmokeCloud,
    TARGET_MEMORY_MS, VisibleCandidate, WorldHazard, ZOOMED_FOV_DEG, ZOOMED_VIEW_RANGE,
    blocked_by_smoke, disguise_detection_probability, evaluate_hazard_avoidance,
    evaluate_hazard_avoidance_with_skill, segment_intersects_sphere,
};
pub use profiles::{
    BotProfile, BotProfileRoster, DEFAULT_CHAT_FREQUENCY, DEFAULT_VOICE_FREQUENCY,
    MAX_BOT_PROFILES, canonical_weapon_name_to_et_id, load_bot_profiles,
};
pub use runtime::{
    BotFillMode, BotPlayerObservation, BotRuntime, BotStepAction, BotTickBatch, BotWorldContext,
    load_classic_bot_hints_from_vfs, load_navmesh_from_vfs, load_or_bake_bsp_navmesh_cached,
    load_or_bake_navmesh_from_vfs, navcache_path_for_map,
};
pub use scheduler::{
    BotBudgetConfig, BotDebugConfig, BotScheduler, BotSpatialGrid, BotTickPlan, BotTickTelemetry,
    BotVoiceThrottle, GoalReservationPhase, GoalSlotCaps, PathQueryRequest, ScheduledPathResult,
    SectorPathCache, SpatialEntry, StuckEventLog, TeamBlackboard, blackboard_goal_id,
    spatial_flags,
};
pub use squad::{
    BASE_BOT_VOICE_COOLDOWN_MS, BASE_SAME_MACRO_COOLDOWN_MS, BASE_TEAM_VOICE_COOLDOWN_MS,
    BotFireteamState, CABINET_DETOUR_RADIUS, DEFAULT_FIRETEAM_ORDER_DURATION_MS,
    FireteamInviteDecision, FireteamMovementDirective, FireteamOrder, FireteamSyncStatus,
    HUMAN_SUPPORT_RESPONSE_RANGE, HumanRequestAction, HumanSquadRequest, PICKUP_DETOUR_RADIUS,
    PickupKind, PickupSelection, SustainNeed, VoiceChatLimiter, VoiceMacro, WorldPickup,
    evaluate_human_request_response, formation_follow_pos, parse_human_chat_request,
    parse_human_voice_macro, select_sustain_pickup,
};
pub use traversal::{
    BREAKABLE_CLEAR_TIMEOUT_MS, BREAKABLE_DETECT_RANGE, BREAKABLE_MELEE_RANGE, BotTraversalState,
    BreakableClearState, BreakableObstacle, DoorAccessSpec, DoorInteractionDecision, DuctPosture,
    EscortSlotPlan, LADDER_BOTTOM_DISMOUNT_Z, LADDER_CLIMB_PITCH_DEG, LADDER_DESCEND_PITCH_DEG,
    LADDER_DISMOUNT_COOLDOWN_MS, LADDER_TOP_DISMOUNT_Z, LadderPhase, LadderStepInput,
    LadderStepOutput, LadderTraversalState, MOVER_CRUSH_MARGIN, MOVER_FORWARD_CRUSH_LEAD_SEC,
    MOVER_MAX_LEAD_DIST, OffMeshMoveKind, OffMeshStepInput, OffMeshStepOutput,
    OffMeshTraversalState, PRONE_TOGGLE_COOLDOWN_MS, RIDE_CALL_RETRY_MS, RIDE_MAX_BOARD_SPEED,
    RIDE_STATION_ARRIVE_RADIUS, RIDE_WAIT_TIMEOUT_MS, RideMoverCommand, RideMoverController,
    RideMoverObservation, RideMoverPhase, RideMoverSpec, SWITCH_ACTIVATE_RADIUS,
    SWITCH_AIM_TOLERANCE_DEG, SWITCH_MAX_RETRIES, SWITCH_SHOOT_RADIUS, SWITCH_VERIFY_WAIT_MS,
    ScriptMoverKinematics, SwitchInteractionController, SwitchKind, SwitchObservation, SwitchPhase,
    SwitchSpec, SwitchStepOutput, TANK_TOP_MG_DISMOUNT_COOLDOWN_MS, TANK_TOP_MG_HEAT_PAUSE,
    TANK_TOP_MG_HEAT_RESUME, TANK_TOP_MG_MOUNT_RADIUS, TankMountController,
    TankMountDismountReason, TankMountSpec, TankMountStepInput, TankMountStepOutput,
    WATER_SURFACE_RESUME_AIR_MS, WaterNavMode, WaterStepInput, WaterStepOutput,
    WaterTraversalState, classify_offmesh_link, detect_blocking_breakable,
    duct_posture_for_area_flags, evaluate_door_interaction, is_point_in_mover_crush_zone,
    probe_ladder_normal, segment_intersects_aabb_3d, select_breakable_weapon,
    solve_script_mover_escort_pos, within_aim_tolerance,
};
pub use vehicles::{
    AntiArmorDecision, BailoutReason, BotVehicleSnapshot, TANK_NAV_CLEARANCE, TANK_STANDOFF_MAX,
    TANK_STANDOFF_MIN, TOP_MG_HEAT_RESUME, TOP_MG_HEAT_STOP, TRUCK_DISMOUNT_DIST,
    TRUCK_NAV_CLEARANCE, TRUCK_PICKUP_PAUSE_MS, TRUCK_PICKUP_RADIUS, VEHICLE_CRITICAL_HEALTH_PCT,
    VEHICLE_IMMOBILIZED_BAILOUT_MS, VEHICLE_REVERSE_MANEUVER_MS, VEHICLE_STUCK_TRIGGER_MS,
    VehicleAimSolution, VehicleBoardDecision, VehicleDriveContext, VehicleDriveOutput,
    VehicleDriverState, VehicleRepairDirective, VehicleSeatOccupant, compute_tank_cannon_aim,
    compute_tank_top_mg_aim, evaluate_infantry_vs_vehicle, find_vehicle_repair_directive,
    select_vehicle_to_board, should_bail_out, should_truck_pause_for_allies, step_vehicle_driver,
    step_vehicle_driver_with_context,
};

pub use weapon_restrictions::{
    DEFAULT_TEAM_MAX_LANDMINES, EffectiveWeaponLimits, RestrictedHeavyCounts, WeaponLimitValue,
    WeaponRestrictions,
};

/// One host snapshot. Only armed entities count as hazards or guard/defuse tasks.
#[derive(Debug, Default)]
pub struct BotDynamite {
    pub armed: Vec<ArmedDynamite>,
    pub unarmed: Vec<(BotTeam, Vec3)>,
}

/// Active runtime state of one server-hosted bot occupying client slot `client_num`.
#[derive(Debug, Clone)]
pub struct BotAgent {
    /// Server client slot index (`0..MAX_BOT_SLOTS`).
    pub client_num: usize,
    /// Display name assigned to this bot's userinfo.
    pub name: String,
    /// Assigned combat team (`Axis` or `Allies`).
    pub team: BotTeam,
    /// Assigned W:ET player class (`PC_*`).
    pub class: BotClass,
    /// `true` when this bot is a Covert Ops wearing an enemy uniform disguise.
    pub disguised_covert: bool,
    /// Authentic W:ET Wounded / Limbo / Post-Revive stand-up state machine.
    pub vital: BotVitalState,
    /// Path-following, steering, stamina, and stuck-recovery state.
    pub locomotion: BotLocomotionState,
    /// Current navigation destination in Z-up world coordinates, if any.
    pub goal: Option<Vec3>,
    /// `true` once `"ready"` was queued during the current warmup phase.
    pub ready_sent: bool,
    /// `true` once initial `team`/`class` commands were sent (or after a team rebalance).
    pub team_class_synced: bool,
    /// `true` when explicitly spawned via `addbot` rather than automatic `bot_minplayers` backfill.
    pub manually_added: bool,
}

/// Per-tick world & physics snapshot supplied to [`BotManager::tick_bot`].
#[derive(Debug, Clone)]
pub struct BotTickInput<'a> {
    /// Physics and posture observation for [`UserCmd`] synthesis.
    pub locomotion: BotLocomotionObservation,
    /// W:ET vital/incapacitation observation (wounded/limbo/medic proximity/reinforce timer).
    pub vital: BotVitalInput,
    /// Nearby dynamic obstacles detected by the server spatial query.
    pub obstacles: &'a [LocalObstacle],
    /// Whether this bot currently holds an enemy Covert Ops disguise.
    pub disguised_covert: bool,
    /// Optional updated navigation goal in Z-up world coordinates.
    pub goal_override: Option<Vec3>,
}

/// Output produced by [`BotManager::tick_bot`] for the server loop to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotTickOutput {
    /// Physics-true [`UserCmd`] to feed through the normal server `bg_pmove` step.
    pub cmd: UserCmd,
    /// Reliable client commands to dispatch on behalf of this bot (e.g. `"ready"`, `"limbo"`,
    /// `"kill"`, `"team r m"`, `"class m"`).
    pub client_commands: Vec<String>,
    /// Current stuck-recovery action.
    pub stuck_action: StuckRecoveryAction,
    /// `true` if the bot arrived at its current navigation goal this tick.
    pub reached_goal: bool,
    /// Updated W:ET vital state.
    pub vital_state: BotVitalState,
}

/// Spawn descriptor returned when [`BotManager`] allocates a new bot slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnedBotSlot {
    pub client_num: usize,
    pub name: String,
    pub team: BotTeam,
    pub class: BotClass,
    pub userinfo: InfoString,
}

/// Reconciliation actions emitted by [`BotManager::reconcile_quota`] for the server host to apply
/// to its `clients` array.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuotaApplyResult {
    pub added: Vec<SpawnedBotSlot>,
    pub kicked: Vec<usize>,
    pub team_changed: Vec<(usize, BotTeam)>,
}

/// Server-side coordinator owning all native bot slots, configuration, and dynamic navmesh state.
#[derive(Debug, Clone, Default)]
pub struct BotManager {
    /// Live bot configuration synced from `bot_*` cvars.
    pub config: BotConfig,
    /// Runtime dynamic navmesh gates (bridges, barricades, team doors).
    pub dynamic_nav: DynamicNavState,
    match_phase: BotMatchPhase,
    agents: BTreeMap<usize, BotAgent>,
    name_cursor: usize,
    class_cursor: usize,
}

impl BotManager {
    /// Create a new [`BotManager`] with `config`.
    #[must_use]
    pub fn new(config: BotConfig) -> Self {
        Self {
            config,
            dynamic_nav: DynamicNavState::new(),
            match_phase: BotMatchPhase::Active,
            agents: BTreeMap::new(),
            name_cursor: 0,
            class_cursor: 0,
        }
    }

    /// Current match phase (`Warmup`, `Active`, or `Intermission`).
    #[inline]
    #[must_use]
    pub const fn match_phase(&self) -> BotMatchPhase {
        self.match_phase
    }

    /// Update the active match phase. Entering [`BotMatchPhase::Warmup`] resets `ready_sent` so
    /// bots automatically ready up for the new round; leaving active play pauses stuck detection.
    pub fn set_match_phase(&mut self, phase: BotMatchPhase) {
        if self.match_phase == phase {
            return;
        }
        self.match_phase = phase;
        if phase == BotMatchPhase::Warmup {
            for agent in self.agents.values_mut() {
                agent.ready_sent = false;
            }
        }
        if phase != BotMatchPhase::Active {
            for agent in self.agents.values_mut() {
                agent.locomotion.clear_path();
            }
        }
    }

    /// Reset transient per-map state across map changes while preserving the active bot roster
    /// so bots cleanly rejoin and rebalance on the next map.
    pub fn on_map_change(&mut self) {
        self.dynamic_nav.clear();
        for agent in self.agents.values_mut() {
            agent.vital = BotVitalState::Alive;
            agent.locomotion.clear_path();
            agent.goal = None;
            agent.disguised_covert = false;
            agent.ready_sent = false;
            agent.team_class_synced = false;
        }
    }

    /// Number of currently active bot slots.
    #[inline]
    #[must_use]
    pub fn bot_count(&self) -> usize {
        self.agents.len()
    }

    /// Count of active bots on `(Axis, Allies)`.
    #[must_use]
    pub fn team_counts(&self) -> (usize, usize) {
        let mut axis = 0usize;
        let mut allies = 0usize;
        for agent in self.agents.values() {
            match agent.team {
                BotTeam::Axis => axis += 1,
                BotTeam::Allies => allies += 1,
                BotTeam::Spectator => {}
            }
        }
        (axis, allies)
    }

    /// Read-only access to a managed bot agent by slot index.
    #[inline]
    #[must_use]
    pub fn agent(&self, client_num: usize) -> Option<&BotAgent> {
        self.agents.get(&client_num)
    }

    /// Mutable access to a managed bot agent by slot index.
    #[inline]
    #[must_use]
    pub fn agent_mut(&mut self, client_num: usize) -> Option<&mut BotAgent> {
        self.agents.get_mut(&client_num)
    }

    /// Iterate all managed bot agents in ascending `client_num` order.
    pub fn agents(&self) -> impl Iterator<Item = &BotAgent> {
        self.agents.values()
    }

    /// Allocate a bot into free slot `client_num`, returning its [`SpawnedBotSlot`] descriptor.
    pub fn register_bot_slot(
        &mut self,
        client_num: usize,
        team: BotTeam,
        class: Option<BotClass>,
        custom_name: Option<String>,
        manually_added: bool,
    ) -> Result<SpawnedBotSlot, String> {
        if client_num >= MAX_BOT_SLOTS {
            return Err(format!(
                "bot client slot {client_num} exceeds MAX_BOT_SLOTS ({MAX_BOT_SLOTS})"
            ));
        }
        if self.agents.contains_key(&client_num) {
            return Err(format!("client slot {client_num} already holds a bot"));
        }
        let combat_team = match team {
            BotTeam::Axis | BotTeam::Allies => team,
            BotTeam::Spectator => {
                let (ax, al) = self.team_counts();
                if ax <= al {
                    BotTeam::Axis
                } else {
                    BotTeam::Allies
                }
            }
        };
        let chosen_class = class.unwrap_or_else(|| {
            let c = BotClass::ALL[self.class_cursor % BotClass::ALL.len()];
            self.class_cursor = self.class_cursor.wrapping_add(1);
            c
        });

        let in_use: HashSet<String> = self.agents.values().map(|a| a.name.clone()).collect();
        let name = match custom_name
            .as_deref()
            .map(sanitize_bot_name)
            .filter(|n| !n.is_empty() && !in_use.contains(n))
        {
            Some(clean) => clean,
            None => allocate_bot_name(&self.config.name_pool, &in_use, &mut self.name_cursor),
        };

        let userinfo = build_bot_userinfo(&name, combat_team, chosen_class);
        self.agents.insert(
            client_num,
            BotAgent {
                client_num,
                name: name.clone(),
                team: combat_team,
                class: chosen_class,
                disguised_covert: false,
                vital: BotVitalState::Alive,
                locomotion: BotLocomotionState::new(),
                goal: None,
                ready_sent: false,
                team_class_synced: false,
                manually_added,
            },
        );
        Ok(SpawnedBotSlot {
            client_num,
            name,
            team: combat_team,
            class: chosen_class,
            userinfo,
        })
    }

    /// Remove and return the bot occupying `client_num`, if present.
    pub fn remove_bot_slot(&mut self, client_num: usize) -> Option<BotAgent> {
        self.agents.remove(&client_num)
    }

    /// Remove all managed bots and transient navigation gate state (e.g. when switching to a
    /// Classic map handled by Omni-Bot).
    pub fn clear_bots(&mut self) {
        self.agents.clear();
        self.dynamic_nav.clear();
    }

    /// Select the best bot slot to vacate (preferring auto-backfill bots on `preferred_team`,
    /// falling back to any bot so a connecting human player is never blocked).
    #[must_use]
    pub fn pick_yield_candidate(&self, preferred_team: Option<BotTeam>) -> Option<usize> {
        // 1. Prefer an auto-backfilled bot on the preferred (larger) team.
        if let Some(team) = preferred_team
            && let Some(slot) = self
                .agents
                .values()
                .rev()
                .find(|a| !a.manually_added && a.team == team)
                .map(|a| a.client_num)
        {
            return Some(slot);
        }
        // 2. Any auto-backfilled bot.
        if let Some(slot) = self
            .agents
            .values()
            .rev()
            .find(|a| !a.manually_added)
            .map(|a| a.client_num)
        {
            return Some(slot);
        }
        // 3. Any bot on the preferred team.
        if let Some(team) = preferred_team
            && let Some(slot) = self
                .agents
                .values()
                .rev()
                .find(|a| a.team == team)
                .map(|a| a.client_num)
        {
            return Some(slot);
        }
        // 4. Highest-indexed bot slot.
        self.agents.keys().next_back().copied()
    }

    /// Compute the [`BotQuotaPlan`] for the current server population without mutating state.
    #[must_use]
    pub fn plan_quota(
        &self,
        max_clients: usize,
        human_axis: usize,
        human_allies: usize,
        reserve_for_incoming_human: bool,
    ) -> BotQuotaPlan {
        let (bot_axis, bot_allies) = self.team_counts();
        compute_quota_plan(
            &self.config,
            max_clients,
            human_axis,
            human_allies,
            bot_axis,
            bot_allies,
            reserve_for_incoming_human,
        )
    }

    /// Reconcile managed bot slots against `bot_minplayers`, `bot_maxbots`, `max_clients`,
    /// human-join yield, and team balance.
    ///
    /// `occupied_slots[i]` must be `true` for every slot currently occupied by a human or bot
    /// client (`occupied_slots.len() <= MAX_BOT_SLOTS`).
    pub fn reconcile_quota(
        &mut self,
        max_clients: usize,
        human_axis: usize,
        human_allies: usize,
        occupied_slots: &[bool],
        reserve_for_incoming_human: bool,
    ) -> QuotaApplyResult {
        let plan = self.plan_quota(
            max_clients,
            human_axis,
            human_allies,
            reserve_for_incoming_human,
        );
        let mut result = QuotaApplyResult::default();
        if plan.is_noop() {
            return result;
        }

        let capped_max = max_clients.min(MAX_BOT_SLOTS).min(occupied_slots.len());
        let mut occupied = occupied_slots[..capped_max].to_vec();

        // 1. Kick surplus bots.
        for (team, count) in [
            (BotTeam::Axis, plan.kick_axis),
            (BotTeam::Allies, plan.kick_allies),
        ] {
            for _ in 0..count {
                if let Some(slot) = self.pick_yield_candidate(Some(team)) {
                    self.agents.remove(&slot);
                    if let Some(flag) = occupied.get_mut(slot) {
                        *flag = false;
                    }
                    result.kicked.push(slot);
                }
            }
        }

        // 2. Rebalance existing bots between Axis and Allies.
        for (from_team, to_team, count) in [
            (BotTeam::Axis, BotTeam::Allies, plan.move_axis_to_allies),
            (BotTeam::Allies, BotTeam::Axis, plan.move_allies_to_axis),
        ] {
            for _ in 0..count {
                if let Some(slot) = self
                    .agents
                    .values()
                    .rev()
                    .find(|a| a.team == from_team)
                    .map(|a| a.client_num)
                    && let Some(agent) = self.agents.get_mut(&slot)
                {
                    agent.team = to_team;
                    agent.team_class_synced = false;
                    agent.locomotion.clear_path();
                    result.team_changed.push((slot, to_team));
                }
            }
        }

        // 3. Backfill new bots into free slots.
        for (team, count) in [
            (BotTeam::Axis, plan.add_axis),
            (BotTeam::Allies, plan.add_allies),
        ] {
            for _ in 0..count {
                let Some(free_slot) = occupied.iter().position(|&used| !used) else {
                    break;
                };
                if let Ok(spawned) = self.register_bot_slot(free_slot, team, None, None, false) {
                    occupied[free_slot] = true;
                    result.added.push(spawned);
                }
            }
        }

        result
    }

    /// Execute a parsed [`BotCommand`] (`addbot` / `kickbots`) against free slots in
    /// `occupied_slots`.
    pub fn execute_command(
        &mut self,
        command: BotCommand,
        max_clients: usize,
        human_axis: usize,
        human_allies: usize,
        occupied_slots: &[bool],
    ) -> Result<QuotaApplyResult, String> {
        let mut out = QuotaApplyResult::default();
        match command {
            BotCommand::AddBot { team, class, name } => {
                if !self.config.enable {
                    return Err("bot_enable is 0; enable bots before running addbot".to_owned());
                }
                if self.agents.len() >= self.config.max_bots.min(MAX_BOT_SLOTS) {
                    return Err(format!(
                        "bot_maxbots ({}) reached",
                        self.config.max_bots.min(MAX_BOT_SLOTS)
                    ));
                }
                let capped_max = max_clients.min(MAX_BOT_SLOTS).min(occupied_slots.len());
                let Some(free_slot) = occupied_slots[..capped_max].iter().position(|&used| !used)
                else {
                    return Err("no free client slots available for addbot".to_owned());
                };
                let chosen_team = team.unwrap_or_else(|| {
                    let (bot_ax, bot_al) = self.team_counts();
                    if human_axis + bot_ax <= human_allies + bot_al {
                        BotTeam::Axis
                    } else {
                        BotTeam::Allies
                    }
                });
                let spawned = self.register_bot_slot(free_slot, chosen_team, class, name, true)?;
                out.added.push(spawned);
                Ok(out)
            }
            BotCommand::KickBots { team } => {
                let to_kick: Vec<usize> = self
                    .agents
                    .values()
                    .filter(|a| team.is_none_or(|t| a.team == t))
                    .map(|a| a.client_num)
                    .collect();
                for slot in to_kick {
                    self.agents.remove(&slot);
                    out.kicked.push(slot);
                }
                Ok(out)
            }
        }
    }

    /// Run one authoritative simulation tick for bot `client_num`, advancing its W:ET vital state
    /// machine, replanning if dynamic navmesh gates changed, and synthesizing a physics-true
    /// [`UserCmd`] plus any reliable commands (`ready`, `limbo`, `kill`, `team`, `class`).
    pub fn tick_bot(
        &mut self,
        client_num: usize,
        nav: Option<&EgwNavMesh>,
        input: &BotTickInput<'_>,
    ) -> Option<BotTickOutput> {
        let difficulty = self.config.difficulty;
        let allow_kill = self.config.allow_kill_stuck_fallback;
        let match_phase = self.match_phase;
        let dynamic_gen = self.dynamic_nav.generation();

        let agent = self.agents.get_mut(&client_num)?;
        agent.disguised_covert = input.disguised_covert;

        let mut client_commands: Vec<String> = Vec::new();
        if !agent.team_class_synced {
            // Class rides with the team join (`team <t> <class>`); a separate `class` command
            // after the join spawn would only latch until the next respawn.
            client_commands.push(format!(
                "team {} {}",
                agent.team.et_team_cmd_arg(),
                agent.class.et_class_cmd_arg()
            ));
            agent.team_class_synced = true;
        }
        if match_phase == BotMatchPhase::Warmup && !agent.ready_sent {
            client_commands.push("ready".to_owned());
            agent.ready_sent = true;
        }

        // Advance W:ET Wounded / Limbo / Post-Revive stand-up state machine.
        let vital_decision = agent.vital.step(input.vital);
        agent.vital = vital_decision.state;
        if vital_decision.tap_out_to_limbo {
            client_commands.push("limbo".to_owned());
        }

        // While wounded or in limbo, emit a clean idle UserCmd and clear active path.
        if matches!(
            agent.vital,
            BotVitalState::Wounded { .. } | BotVitalState::Limbo
        ) {
            agent.locomotion.clear_path();
            let mut idle_cmd = UserCmd {
                server_time: input.locomotion.server_time_ms,
                weapon: input.locomotion.weapon,
                ..UserCmd::default()
            };
            idle_cmd.set_view_angles(
                input.locomotion.view_angles.x - input.locomotion.delta_angles.x,
                input.locomotion.view_angles.y - input.locomotion.delta_angles.y,
                -input.locomotion.delta_angles.z,
            );
            return Some(BotTickOutput {
                cmd: idle_cmd,
                client_commands,
                stuck_action: StuckRecoveryAction::None,
                reached_goal: false,
                vital_state: agent.vital,
            });
        }

        // Replan if goal changed or dynamic navmesh gates updated since the current path was built.
        let goal_changed = input.goal_override.is_some() && input.goal_override != agent.goal;
        if let Some(new_goal) = input.goal_override {
            agent.goal = Some(new_goal);
        }
        let nav_stale = agent
            .locomotion
            .path()
            .is_some_and(|p| p.nav_generation != dynamic_gen);
        let needs_plan = agent.goal.is_some()
            && (agent.locomotion.path().is_none() || goal_changed || nav_stale);
        if needs_plan && let (Some(nav), Some(goal)) = (nav, agent.goal) {
            let filter = PathFilter::infantry(agent.team, agent.disguised_covert);
            let planned = find_path(
                nav,
                input.locomotion.origin,
                goal,
                &filter,
                &self.dynamic_nav,
            );
            if let Some(path) = planned {
                agent.locomotion.set_path(path);
            } else {
                agent.locomotion.clear_path();
            }
        }

        // Feed exact post-revive grace and match-active flags into locomotion & stuck detector.
        let mut obs = input.locomotion;
        obs.post_revive_grace_ms = obs
            .post_revive_grace_ms
            .max(agent.vital.post_revive_grace_ms());
        obs.match_active = obs.match_active && match_phase == BotMatchPhase::Active;

        let step = agent
            .locomotion
            .step(&obs, difficulty, input.obstacles, allow_kill);

        // Tier-2 repath recovery: immediately attempt a fresh path from current position without
        // wiping accumulated stuck time so permanently trapped bots still reach Tier-3 recovery.
        if step.repath_requested
            && let (Some(nav), Some(goal)) = (nav, agent.goal)
        {
            let filter = PathFilter::infantry(agent.team, agent.disguised_covert);
            if let Some(path) = find_path(nav, obs.origin, goal, &filter, &self.dynamic_nav) {
                agent.locomotion.set_path_keeping_stuck(path);
            }
        }

        // Tier-3 unrecoverable stuck fallback: issue `/kill` cleanly.
        if step.stuck_action == StuckRecoveryAction::KillFallback {
            client_commands.push("kill".to_owned());
        }

        Some(BotTickOutput {
            cmd: step.cmd,
            client_commands,
            stuck_action: step.stuck_action,
            reached_goal: step.reached_goal,
            vital_state: agent.vital,
        })
    }
}
