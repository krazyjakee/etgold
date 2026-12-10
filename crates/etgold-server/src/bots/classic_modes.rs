//! Zero-script classic Wolfenstein: Enemy Territory bot AI for Objective, Stopwatch, Campaign,
//! and Last Man Standing gametypes.
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed Z-up (`glam::Vec3`), combining zero-script
//! BSP entity auto-discovery ([`discover_classic_goals`]), optional `.bot.toml` declarative hints
//! ([`ClassicBotHints`]), utility scoring over classic W:ET goals, and [`EmplacementController`]
//! static MG42/AA gunnery.

pub mod configstrings;
mod discovery;
mod emplacements;
pub mod events;
pub mod gm_runtime;
pub mod goals_gm;
mod hints;
pub mod map_script;
pub mod mutations;
pub mod observer;
pub mod roles;
pub mod routes;
mod scoring;
pub mod stage_engine;
mod types;

#[cfg(test)]
mod tests;

pub use configstrings::{
    CS_CONSTRUCTION_NAMES, CS_MAIN_ALLIES_OBJECTIVE, CS_MAIN_AXIS_OBJECTIVE, CS_MODELS,
    CS_MULTI_INFO, CS_MULTI_MAPWINNER, CS_MULTI_OBJECTIVE, CS_MULTI_SPAWNTARGETS, CS_OID_DATA,
    CS_OID_TRIGGERS, CS_PLAYERS, CS_REINFSEEDS, CS_SCRIPT_MOVER_NAMES, CS_WOLFINFO,
    ClassicConfigstringState, ClassicObjectiveStatus, ClassicOidData, ClassicPlayerCs,
    ClassicSpawnTargetCs,
};
pub use discovery::discover_classic_goals;
pub use emplacements::{
    EmplacementArcParams, EmplacementController, EmplacementDismountReason, EmplacementStepInput,
    EmplacementStepOutput,
};
pub use events::{
    BotTriggerBus, BotTriggerEvent, MAX_BOT_TRIGGER_EVENTS, ServerCommandChannel,
    classify_announcement_trigger, parse_server_command_to_triggers,
};
pub use gm_runtime::{
    GmCommand, GmError, GmMaxUsersMode, GmRegionEntity, GmRuntime, GmTriggerInfo,
    MAX_COMMANDS_PER_STEP, MAX_GM_AST_DEPTH, MAX_GM_AST_NODES, MAX_GM_SCRIPT_BYTES,
    MAX_HEAP_VALUES, MAX_STACK_DEPTH, MAX_STRING_BYTES, MAX_THREADS, MAX_TRIGGER_REGIONS,
    MAX_TRIGGERS, MAX_VM_STEPS,
};
pub use goals_gm::{
    GmGoalEntry, GmRouteBranchDef, GoalsGmApplyReport, GoalsGmError, MAX_GM_AIM_VECTORS,
    MAX_GM_GOALS, MAX_GM_NESTING_DEPTH, MAX_GM_TOKENS, MAX_GOALS_GM_BYTES, OmniBotGoalType,
    ParsedGoalsGm, apply_goals_gm, parse_goals_gm,
};
pub use hints::{
    BotHintSpot, ClassicBotHints, DefendingTeamOverride, MAX_ACTIONS_PER_TRIGGER, MAX_HINT_STAGES,
    MAX_HINT_TRIGGERS, NavGateTargetSpec, ObjectiveHintOverride, ObjectiveMapHints,
    SpawnTargetSpec, StageHintRule, TriggerAction, TriggerEntityState, TriggerEventKind,
    TriggerHintRule, TriggerMatcher,
};
pub use map_script::{
    InferredStageTransition, MAX_COMMANDS_PER_HANDLER, MAX_HANDLERS_PER_BLOCK, MAX_INFERRED_STAGES,
    MAX_MAP_SCRIPT_BYTES, MAX_SCRIPT_BLOCKS, MAX_TRIGGER_CHAIN_DEPTH, MapScriptAnalysis,
    MapScriptBlock, MapScriptCommand, MapScriptEntityState, MapScriptHandler,
};
pub use mutations::goal_name_matches_pattern;
pub use observer::{
    BspInlineEntityKind, BspInlineModelEntry, ClassicWorldObserver, ObservedSharedEntity,
    TrackedBrushEntity,
};
pub use roles::{BotRoleMask, DEFAULT_ROLE_PRIORITY_BONUS, RoleManager, RoleQuota};
pub use routes::{
    MAX_ROUTE_BRANCHES_PER_NODE, MAX_ROUTE_DEPTH, MAX_ROUTE_NODES, MAX_ROUTE_WAYPOINTS,
    RouteBranch, RouteNode, RouteTable, RouteTriggerRule,
};
pub use stage_engine::{
    NavGateUpdate, SpawnAssignment, StageApplyTargets, StageEntityObservation, StageFrameEffects,
    StageProgressionEngine,
};
pub use types::{
    ArmedDynamite, BotHintSpotKind, CabinetKind, CarryableState, ClassicActionDecision,
    ClassicActionKind, ClassicBotContext, ClassicGameMode, ClassicGoal, ClassicGoalKind,
    ClassicMapGoals, ClassicSpawnPoint, DEFAULT_GOAL_RADIUS, DEFAULT_MG42_HALF_HARC_DEG,
    DEFAULT_MG42_VARC_DEG, DEFAULT_VEHICLE_ESCORT_RADIUS, EmplacementKind, GoalProperties,
    GoalStance, GoalTeamMask, MAX_GOAL_USE_POINTS, MG42_OVERHEAT_PAUSE_THRESHOLD,
    MG42_OVERHEAT_RESUME_THRESHOLD, SwitchMode, explosive_spawnflags, toi_spawnflags, weapon_bit,
    weapons_mask_from_ps,
};
