use glam::Vec3;

use super::emplacements::EmplacementArcParams;
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::bots::scheduler::{GoalReservationPhase, GoalSlotCaps};

/// W:ET `trigger_objective_info` spawnflag bits (`g_spawn.c`).
pub mod toi_spawnflags {
    pub const AXIS_OBJECTIVE: u32 = 1 << 0;
    pub const ALLIED_OBJECTIVE: u32 = 1 << 1;
    pub const IS_COMMANDPOST: u32 = 1 << 2;
    pub const IS_HEALTHAMMOCABINET: u32 = 1 << 3;
    pub const IS_TANK: u32 = 1 << 4;
    pub const IS_DYNAMIC: u32 = 1 << 5;
}

/// W:ET `func_explosive` spawnflag bits (`g_mover.c`).
pub mod explosive_spawnflags {
    /// Only Engineer dynamite can destroy the target (Covert Ops satchel blocked).
    pub const DYNAMITE_ONLY: u32 = 1 << 2;
    /// Explicitly permits Covert Ops satchel charges in addition to dynamite.
    pub const COVERT_SATCHEL_OK: u32 = 1 << 4;
}

/// Default W:ET `misc_mg42` half horizontal firing arc in degrees (`harc`).
pub const DEFAULT_MG42_HALF_HARC_DEG: f32 = 57.5;
/// Default W:ET `misc_mg42` vertical firing arc half-span in degrees (`varc`).
pub const DEFAULT_MG42_VARC_DEG: f32 = 45.0;
/// Barrel heat fraction at which an MG42 gunner pauses bursts to avoid overheating.
pub const MG42_OVERHEAT_PAUSE_THRESHOLD: f32 = 0.82;
/// Barrel heat fraction below which an MG42 gunner resumes firing after cooling.
pub const MG42_OVERHEAT_RESUME_THRESHOLD: f32 = 0.45;
/// Default escort proximity radius (Quake units) around a scripted rail vehicle (`script_mover`).
pub const DEFAULT_VEHICLE_ESCORT_RADIUS: f32 = 220.0;

/// Classic W:ET gametype (`g_gametype`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ClassicGameMode {
    /// Standard multi-stage W:ET Objective (`g_gametype 2`).
    #[default]
    Objective,
    /// Two-round timed Stopwatch (`g_gametype 3`).
    Stopwatch,
    /// Multi-map Campaign (`g_gametype 4`).
    Campaign,
    /// Last Man Standing (`g_gametype 5`, squad elimination with no map objectives).
    LastManStanding,
}

impl ClassicGameMode {
    /// Convert from W:ET `g_gametype` integer (`2 = Objective`, `3 = Stopwatch`, `4 = Campaign`,
    /// `5 = LMS`).
    #[inline]
    #[must_use]
    pub const fn from_et_gametype(gametype: i32) -> Self {
        match gametype {
            3 => Self::Stopwatch,
            4 => Self::Campaign,
            5 => Self::LastManStanding,
            _ => Self::Objective,
        }
    }
}

/// Team ownership / targeting scope for classic goals and declarative map hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GoalTeamMask {
    AxisOnly,
    AlliesOnly,
    Both,
}

impl GoalTeamMask {
    /// Returns `true` if `team` is eligible for goals carrying this mask.
    #[inline]
    #[must_use]
    pub const fn includes(self, team: BotTeam) -> bool {
        matches!(
            (self, team),
            (Self::AxisOnly, BotTeam::Axis)
                | (Self::AlliesOnly, BotTeam::Allies)
                | (Self::Both, BotTeam::Axis | BotTeam::Allies)
        )
    }

    /// Convert a [`BotTeam`] to a single-team mask (`Spectator` maps to `Both`).
    #[inline]
    #[must_use]
    pub const fn from_team(team: BotTeam) -> Self {
        match team {
            BotTeam::Axis => Self::AxisOnly,
            BotTeam::Allies => Self::AlliesOnly,
            BotTeam::Spectator => Self::Both,
        }
    }

    /// Parse `"axis"`, `"allies"`, or `"both"` from `.bot.toml` hint files.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "axis" | "r" | "red" => Some(Self::AxisOnly),
            "allies" | "allied" | "b" | "blue" => Some(Self::AlliesOnly),
            "both" | "any" | "all" => Some(Self::Both),
            _ => None,
        }
    }
}

/// Runtime state of a classic carryable objective (gold bars, radar parts, secret documents).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CarryableState {
    AtHome,
    Carried {
        carrier_slot: usize,
        carrier_team: BotTeam,
        pos: Vec3,
    },
    Dropped {
        pos: Vec3,
        return_deadline_ms: u64,
    },
}

/// Static heavy weapon emplacement type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmplacementKind {
    Mg42,
    AaGun,
}

/// Health or Ammo supply cabinet type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CabinetKind {
    Health,
    Ammo,
}

/// Tactical spot kind imported from optional `.bot.toml` hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BotHintSpotKind {
    Camp,
    Snipe,
    Mortar,
    Airstrike,
    Defense,
}

impl BotHintSpotKind {
    /// Parse a tactical hint kind string from `.bot.toml`.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "camp" => Some(Self::Camp),
            "snipe" | "sniper" => Some(Self::Snipe),
            "mortar" => Some(Self::Mortar),
            "airstrike" | "artillery" | "arty" => Some(Self::Airstrike),
            "defense" | "defend" => Some(Self::Defense),
            _ => None,
        }
    }
}

/// Typed classic W:ET goal archetype auto-discovered from BSP entities or `.bot.toml` hints.
#[derive(Debug, Clone, PartialEq)]
pub enum ClassicGoalKind {
    /// `func_constructible` (Command Post, bridge, ramp, barrier, MG nest).
    BuildConstructible {
        owner_team: GoalTeamMask,
        is_command_post: bool,
        is_mg_nest: bool,
        built: bool,
        destructible_when_built: bool,
    },
    /// `func_explosive` (gates, generators, radars, walls, destructible objectives).
    PlantExplosive {
        attacker_team: GoalTeamMask,
        covert_satchel_ok: bool,
        destroyed: bool,
    },
    /// `team_WOLF_checkpoint` forward spawn flag.
    CheckpointFlag {
        owner: Option<BotTeam>,
        locked: bool,
    },
    /// `team_CTF_redflag` / `team_CTF_blueflag` carryable objective (documents, gold, radar parts).
    CarryableFlag {
        /// Team that owns/defends the item at its home stand (opposing team steals & delivers it).
        owner_team: BotTeam,
        home_pos: Vec3,
        state: CarryableState,
        paired_dropoff_id: Option<u64>,
    },
    /// `trigger_flagonly_multiple` objective delivery dropoff zone.
    FlagDropoff { delivery_team: GoalTeamMask },
    /// `misc_mg42` / `misc_aagun` static emplacement.
    StaticEmplacement {
        kind: EmplacementKind,
        team_mask: GoalTeamMask,
        arc: EmplacementArcParams,
        intact: bool,
        gunner_slot: Option<usize>,
    },
    /// `trigger_heal` / `trigger_ammo` cabinet.
    Cabinet {
        kind: CabinetKind,
        stock: u32,
        max_stock: u32,
    },
    /// `func_button` interactive door/gate switch or lift/tram call button.
    InteractiveSwitch {
        target: String,
        is_tram_or_lift: bool,
        team_mask: GoalTeamMask,
        ready: bool,
    },
    /// Objective `script_mover` rail vehicle (tank/truck/train escort).
    EscortVehicle {
        escort_team: BotTeam,
        damaged: bool,
        has_turret: bool,
        escort_radius: f32,
        gunner_slot: Option<usize>,
        at_destination: bool,
    },
    /// Declarative tactical spot from optional `.bot.toml` map hints.
    TacticalSpot {
        kind: BotHintSpotKind,
        team_mask: GoalTeamMask,
        aim_dir: Option<Vec3>,
        preferred_class: Option<BotClass>,
    },
}

/// Auto-discovered or hint-augmented classic W:ET goal.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassicGoal {
    /// Deterministic blackboard ID (`blackboard_goal_id`).
    pub id: u64,
    /// Human-readable goal identifier (`scriptname`, `targetname`, `track`, or synthetic name).
    pub name: String,
    /// Source entity index in the BSP entity lump, if auto-discovered.
    pub entity_index: Option<usize>,
    /// Goal world position in native id Tech 3 Z-up Quake units.
    pub pos: Vec3,
    /// Base tactical priority (`0.1..=1.5`).
    pub base_priority: f32,
    /// Recommended concurrency caps for [`crate::bots::scheduler::TeamBlackboard`].
    pub slot_caps: GoalSlotCaps,
    /// `true` when this goal is currently active/enabled in the map script stage.
    pub active: bool,
    /// Typed goal payload and mutable runtime state.
    pub kind: ClassicGoalKind,
}

/// Selectable `team_WOLF_objective` spawn point used by
/// [`ClassicMapGoals::select_optimal_spawn`].
#[derive(Debug, Clone, PartialEq)]
pub struct ClassicSpawnPoint {
    pub id: u64,
    pub entity_index: usize,
    pub name: String,
    pub origin: Vec3,
    pub owner: BotTeam,
    pub active: bool,
}

/// Live armed dynamite tracked in the world for Engineer defuse / team guard scoring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArmedDynamite {
    pub goal_id: u64,
    pub planter_team: BotTeam,
    pub pos: Vec3,
    pub fuse_remaining_ms: u32,
}

/// Complete classic W:ET goal graph synthesized directly from BSP entities + optional hints.
#[derive(Debug, Clone, Default)]
pub struct ClassicMapGoals {
    pub goals: Vec<ClassicGoal>,
    pub spawns: Vec<ClassicSpawnPoint>,
    pub armed_dynamite: Vec<ArmedDynamite>,
    /// Fallback patrol / roam anchor positions extracted from spawns, checkpoints, and objectives
    /// for Last Man Standing (`LMS`) squad hunting.
    pub roam_anchors: Vec<Vec3>,
}

/// Snapshot of one bot's state passed into [`ClassicMapGoals::select_goal`].
#[derive(Debug, Clone, Copy)]
pub struct ClassicBotContext {
    pub client_num: usize,
    pub team: BotTeam,
    pub class: BotClass,
    pub origin: Vec3,
    pub health: i32,
    pub max_health: i32,
    /// Remaining reserve ammo ratio (`0.0..=1.0`).
    pub ammo_fraction: f32,
    /// `Some(goal_id)` if this bot is currently carrying a `team_CTF_*flag` objective.
    pub carrying_goal_id: Option<u64>,
    pub has_dynamite: bool,
    pub has_satchel: bool,
    /// Optional squad anchor or leader position used for cohesive LMS roaming.
    pub squad_anchor: Option<Vec3>,
    pub now_ms: u64,
}

/// High-level classic W:ET tactical action selected for a bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClassicActionKind {
    PickupCarryable,
    DeliverCarryable,
    EscortCarrier,
    ReturnDroppedCarryable,
    BuildConstructible,
    PlantExplosive,
    GuardArmedDynamite,
    DefuseHostileDynamite,
    CaptureCheckpoint,
    DefendCheckpoint,
    MountEmplacement,
    RepairEmplacement,
    UseHealthCabinet,
    UseAmmoCabinet,
    ActivateSwitch,
    RideLiftOrTram,
    EscortVehicle,
    RepairVehicle,
    MountVehicleTurret,
    AttackEnemyVehicle,
    HoldTacticalSpot,
    LmsSquadRoam,
}

/// Scored tactical decision returned by [`ClassicMapGoals::select_goal`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClassicActionDecision {
    pub action: ClassicActionKind,
    pub goal_id: u64,
    pub target_pos: Vec3,
    pub score: f32,
    pub reservation_phase: GoalReservationPhase,
}
