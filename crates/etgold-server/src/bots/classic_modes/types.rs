use glam::Vec3;

use super::emplacements::EmplacementArcParams;
use super::roles::{BotRoleMask, DEFAULT_ROLE_PRIORITY_BONUS, RoleManager};
use super::routes::RouteTable;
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
/// Default MapGoal interaction/occupation radius in Quake units.
pub const DEFAULT_GOAL_RADIUS: f32 = 64.0;
/// Maximum alternate `UsePoints` stored on one [`ClassicGoal`].
pub const MAX_GOAL_USE_POINTS: usize = 16;

/// Convert a W:ET `WP_*` weapon ID (`0..64`) into its bit in a 64-bit weapon ownership mask.
#[inline]
#[must_use]
pub const fn weapon_bit(weapon_id: i32) -> u64 {
    if matches!(weapon_id, 0..64) {
        1u64 << (weapon_id as u32)
    } else {
        0
    }
}

/// Pack `PlayerState::weapons` (`[i32; 2]`) into a 64-bit weapon ownership mask.
#[inline]
#[must_use]
pub const fn weapons_mask_from_ps(weapons: [i32; 2]) -> u64 {
    (weapons[0] as u32 as u64) | ((weapons[1] as u32 as u64) << 32)
}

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

/// Desired body stance when occupying a positional MapGoal (`CAMP`, `DEFEND`, `SNIPE`,
/// `MOBILEMG42`, `MOBILEMORTAR`, etc.).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GoalStance {
    #[default]
    Stand,
    Crouch,
    Prone,
}

impl GoalStance {
    /// Parse `"stand"`, `"crouch"`, or `"prone"`.
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "stand" | "standing" => Some(Self::Stand),
            "crouch" | "crouched" | "duck" => Some(Self::Crouch),
            "prone" | "lying" => Some(Self::Prone),
            _ => None,
        }
    }
}

/// Interaction mode for an Omni-Bot `SWITCH` (`func_button`) MapGoal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SwitchMode {
    /// Single activation press triggers the switch.
    #[default]
    OneShot,
    /// Bot must hold the activate button for `hold_ms` milliseconds.
    PressAndHold { hold_ms: u32 },
    /// Switch is only operable by the currently permitted team(s) (e.g. gate toggle state).
    TeamConditional { active_for: GoalTeamMask },
}

/// Rich Omni-Bot MapGoal properties attached to every [`ClassicGoal`].
#[derive(Debug, Clone, PartialEq)]
pub struct GoalProperties {
    /// Preferred world-space aim direction vectors (native id Tech 3 Z-up) while occupying the
    /// goal (`AimVectors`).
    pub aim_vectors: Vec<Vec3>,
    /// Desired body posture (`Stance`).
    pub stance: GoalStance,
    /// Minimum dwell/camp time in milliseconds (`MinCampTime`).
    pub min_camp_time_ms: u32,
    /// Maximum dwell/camp time in milliseconds (`MaxCampTime`).
    pub max_camp_time_ms: u32,
    /// Alternate interaction/stand positions around the goal (`UsePoints`, Z-up).
    pub use_points: Vec<Vec3>,
    /// Occupation / interaction radius in Quake units (`Radius`).
    pub radius: f32,
    /// Optional global class restriction (`Util.LimitToClass`; empty = all classes permitted).
    pub class_allowlist: Vec<BotClass>,
    /// Optional per-team class restriction overrides (`[Axis, Allies]`).
    pub team_class_allowlist: [Option<Vec<BotClass>>; 2],
    /// Optional W:ET `WP_*` weapon restriction (`Util.LimitToWeapon`; empty = any weapon).
    pub weapon_allowlist: Vec<i32>,
    /// Required Omni-Bot `ROLE.*` bitmask (`NONE` = open to all roles).
    pub role_mask: BotRoleMask,
    /// Priority bonus added when a bot matches `role_mask` (`RolePriorityBonus`).
    pub role_priority_bonus: f32,
    /// Per-team runtime availability flags (`[Axis, Allies]`, `SetAvailableMapGoals`).
    pub team_available: [bool; 2],
    /// Per-team priority overrides (`[Axis, Allies]`, `SetGoalPriority`).
    pub team_priority: [Option<f32>; 2],
    /// Optional per-class priority overrides (`SetGoalPriority(pat, prio, team, Some(class))`).
    pub class_priorities: Vec<(GoalTeamMask, BotClass, f32)>,
    /// Optional per-team [`GoalSlotCaps`] overrides (`[Axis, Allies]`).
    pub team_slot_caps: [Option<GoalSlotCaps>; 2],
}

impl Default for GoalProperties {
    fn default() -> Self {
        Self {
            aim_vectors: Vec::new(),
            stance: GoalStance::Stand,
            min_camp_time_ms: 0,
            max_camp_time_ms: 0,
            use_points: Vec::new(),
            radius: DEFAULT_GOAL_RADIUS,
            class_allowlist: Vec::new(),
            team_class_allowlist: [None, None],
            weapon_allowlist: Vec::new(),
            role_mask: BotRoleMask::NONE,
            role_priority_bonus: DEFAULT_ROLE_PRIORITY_BONUS,
            team_available: [true, true],
            team_priority: [None, None],
            class_priorities: Vec::new(),
            team_slot_caps: [None, None],
        }
    }
}

impl GoalProperties {
    #[inline]
    const fn team_index(team: BotTeam) -> Option<usize> {
        match team {
            BotTeam::Axis => Some(0),
            BotTeam::Allies => Some(1),
            BotTeam::Spectator => None,
        }
    }

    /// Returns `true` if this goal is enabled for `team`.
    #[inline]
    #[must_use]
    pub const fn is_available_for(&self, team: BotTeam) -> bool {
        match Self::team_index(team) {
            Some(i) => self.team_available[i],
            None => false,
        }
    }

    /// Toggle runtime availability for `team`.
    #[inline]
    pub fn set_available_for(&mut self, team: BotTeam, available: bool) {
        if let Some(i) = Self::team_index(team) {
            self.team_available[i] = available;
        }
    }

    /// Returns `true` if at least one playing team has this goal available.
    #[inline]
    #[must_use]
    pub const fn any_team_available(&self) -> bool {
        self.team_available[0] || self.team_available[1]
    }

    /// Resolve effective goal priority for `(team, class)`, honoring class-specific and per-team
    /// overrides over `base_priority`.
    #[must_use]
    pub fn priority_for(&self, team: BotTeam, class: BotClass, base_priority: f32) -> f32 {
        for &(mask, cls, prio) in self.class_priorities.iter().rev() {
            if cls == class && mask.includes(team) {
                return prio;
            }
        }
        if let Some(i) = Self::team_index(team)
            && let Some(override_prio) = self.team_priority[i]
        {
            return override_prio;
        }
        base_priority
    }

    /// Override priority for `team`.
    #[inline]
    pub fn set_priority_for(&mut self, team: BotTeam, priority: f32) {
        if let Some(i) = Self::team_index(team) {
            self.team_priority[i] = Some(priority);
        }
    }

    /// Override priority for a specific `(team, class)` combination.
    pub fn set_class_priority(&mut self, team: GoalTeamMask, class: BotClass, priority: f32) {
        if let Some(existing) = self
            .class_priorities
            .iter_mut()
            .find(|(m, c, _)| *m == team && *c == class)
        {
            existing.2 = priority;
        } else {
            self.class_priorities.push((team, class, priority));
        }
    }

    /// Resolve effective [`GoalSlotCaps`] for `team`, falling back to `default_caps`.
    #[inline]
    #[must_use]
    pub const fn slot_caps_for(&self, team: BotTeam, default_caps: GoalSlotCaps) -> GoalSlotCaps {
        match Self::team_index(team) {
            Some(i) => match self.team_slot_caps[i] {
                Some(caps) => caps,
                None => default_caps,
            },
            None => default_caps,
        }
    }

    /// Configure the class allowlist for `team` (an empty slice clears the restriction).
    pub fn set_class_allowlist(&mut self, team: GoalTeamMask, classes: &[BotClass]) {
        match team {
            GoalTeamMask::Both => {
                self.class_allowlist = classes.to_vec();
                self.team_class_allowlist = [None, None];
            }
            GoalTeamMask::AxisOnly => {
                self.team_class_allowlist[0] = (!classes.is_empty()).then(|| classes.to_vec());
            }
            GoalTeamMask::AlliesOnly => {
                self.team_class_allowlist[1] = (!classes.is_empty()).then(|| classes.to_vec());
            }
        }
    }

    /// Returns `true` if an explicit class allowlist applies to `team`.
    #[must_use]
    pub fn has_class_allowlist(&self, team: BotTeam) -> bool {
        if let Some(i) = Self::team_index(team)
            && let Some(ref list) = self.team_class_allowlist[i]
            && !list.is_empty()
        {
            return true;
        }
        !self.class_allowlist.is_empty()
    }

    /// Returns `true` if `class` is allowed to select this goal on `team`.
    #[must_use]
    pub fn allows_class(&self, team: BotTeam, class: BotClass) -> bool {
        if let Some(i) = Self::team_index(team)
            && let Some(ref list) = self.team_class_allowlist[i]
        {
            return list.is_empty() || list.contains(&class);
        }
        self.class_allowlist.is_empty() || self.class_allowlist.contains(&class)
    }

    /// Returns `true` if a bot with `owned_weapons_mask` satisfies `weapon_allowlist`.
    #[must_use]
    pub fn allows_weapons(&self, owned_weapons_mask: u64) -> bool {
        if self.weapon_allowlist.is_empty() {
            return true;
        }
        self.weapon_allowlist
            .iter()
            .any(|&wid| (owned_weapons_mask & weapon_bit(wid)) != 0)
    }

    /// Returns `true` if a bot with `bot_role` satisfies `role_mask`.
    #[inline]
    #[must_use]
    pub const fn allows_role(&self, bot_role: BotRoleMask) -> bool {
        self.role_mask.is_empty() || bot_role.intersects(self.role_mask)
    }

    /// Pick a deterministic interaction position for `bot_slot`, spreading teammates across
    /// configured `use_points` when present.
    #[must_use]
    pub fn select_use_point(&self, default_pos: Vec3, bot_slot: usize) -> Vec3 {
        if self.use_points.is_empty() {
            default_pos
        } else {
            self.use_points[bot_slot % self.use_points.len()]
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

/// Typed classic W:ET goal archetype covering BSP auto-discovery, `.bot.toml` hints, and the
/// full 1:1 Omni-Bot ET MapGoal taxonomy.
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
    /// `func_button` interactive `SWITCH` (one-shot, press-and-hold, or team-conditional).
    InteractiveSwitch {
        target: String,
        is_tram_or_lift: bool,
        team_mask: GoalTeamMask,
        ready: bool,
        mode: SwitchMode,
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
    // --- Full 1:1 Omni-Bot ET MapGoal Taxonomy ---
    /// `ATTACK` offensive suppression / assault position.
    Attack { team_mask: GoalTeamMask },
    /// `DEFEND` defensive holding position.
    Defend { team_mask: GoalTeamMask },
    /// `CAMP` generic timed hold/overwatch position (`MinCampTime`/`MaxCampTime`, `AimVectors`).
    Camp { team_mask: GoalTeamMask },
    /// `SNIPE` long-range scoped overwatch position (defaults to `CovertOps`).
    Snipe { team_mask: GoalTeamMask },
    /// `PATROL` multi-waypoint sentry patrol circuit.
    Patrol {
        team_mask: GoalTeamMask,
        waypoints: Vec<Vec3>,
    },
    /// `MOBILEMG42` bipod heavy MG deployment spot (defaults to `Soldier`).
    MobileMg42 { team_mask: GoalTeamMask },
    /// `MOBILEMORTAR` mortar firing pad with target aim vector sets (defaults to `Soldier`).
    MobileMortar {
        team_mask: GoalTeamMask,
        target_vectors: Vec<Vec3>,
    },
    /// `CALLARTILLERY` spotter vantage paired with `ARTILLERY_S` / `ARTILLERY_D` target goals
    /// (defaults to `FieldOps`).
    CallArtillery {
        team_mask: GoalTeamMask,
        target_goal_ids: Vec<u64>,
    },
    /// `ARTILLERY_S` (`dynamic = false`) or `ARTILLERY_D` (`dynamic = true`) artillery target
    /// marker paired with [`ClassicGoalKind::CallArtillery`].
    ArtilleryTarget {
        team_mask: GoalTeamMask,
        dynamic: bool,
    },
    /// `AIRSTRIKE` smoke-marker throw vantage (defaults to `FieldOps`).
    Airstrike { team_mask: GoalTeamMask },
    /// `SMOKEBOMB` concealment smoke throw vantage (defaults to `CovertOps`).
    SmokeBomb { team_mask: GoalTeamMask },
    /// `GRENADE` timed/angled hand-grenade throw spot targeting a choke or emplacement.
    Grenade {
        team_mask: GoalTeamMask,
        target_pos: Vec3,
        prime_ms: u32,
    },
    /// `PLANTMINE` Engineer landmine zone with scatter radius and target mine count.
    PlantMine {
        team_mask: GoalTeamMask,
        mine_radius: f32,
        max_mines: u32,
        planted_mines: u32,
    },
    /// `SATCHEL` Covert Ops remote satchel sabotage goal.
    Satchel {
        team_mask: GoalTeamMask,
        target_pos: Vec3,
        detonated: bool,
    },
    /// `TRIPMINE` Engineer/mod tripwire mine placement goal.
    Tripmine {
        team_mask: GoalTeamMask,
        armed: bool,
    },
    /// `MOVER` / `RIDE` scripted transit rider goal (trams, trains, boats, lifts).
    MoverRide {
        team_mask: GoalTeamMask,
        board_pos: Vec3,
        exit_pos: Vec3,
        moving: bool,
        boardable: bool,
    },
    /// `ESCORT` multi-offset vehicle escort slots rotated by the vehicle's live yaw.
    Escort {
        escort_team: BotTeam,
        offsets: Vec<Vec3>,
        vehicle_pos: Vec3,
        vehicle_yaw_deg: f32,
        active_escort: bool,
    },
    /// `MOUNT` tank turret MG mounting goal.
    Mount {
        team_mask: GoalTeamMask,
        vehicle_goal_id: Option<u64>,
        occupied_by: Option<usize>,
    },
}

/// Auto-discovered, hint-augmented, or Omni-Bot MapGoal entry.
#[derive(Debug, Clone, PartialEq)]
pub struct ClassicGoal {
    /// Deterministic blackboard ID (`blackboard_goal_id`).
    pub id: u64,
    /// Human-readable goal identifier (`scriptname`, `targetname`, `track`, or MapGoal name).
    pub name: String,
    /// Source entity index in the BSP entity lump, if auto-discovered.
    pub entity_index: Option<usize>,
    /// Goal world position in native id Tech 3 Z-up Quake units.
    pub pos: Vec3,
    /// Base tactical priority (`0.0..=2.0`).
    pub base_priority: f32,
    /// Recommended concurrency caps for [`crate::bots::scheduler::TeamBlackboard`].
    pub slot_caps: GoalSlotCaps,
    /// `true` when this goal is currently active/enabled in the map script stage.
    pub active: bool,
    /// Typed goal payload and mutable runtime state.
    pub kind: ClassicGoalKind,
    /// Rich Omni-Bot MapGoal properties (aim vectors, stance, use points, role/class/weapon
    /// filters, per-team availability/priority overrides).
    pub props: GoalProperties,
}

impl ClassicGoal {
    /// Construct a [`ClassicGoal`] with default [`GoalProperties`].
    #[must_use]
    pub fn new(
        id: u64,
        name: impl Into<String>,
        pos: Vec3,
        base_priority: f32,
        slot_caps: GoalSlotCaps,
        kind: ClassicGoalKind,
    ) -> Self {
        Self {
            id,
            name: name.into(),
            entity_index: None,
            pos,
            base_priority,
            slot_caps,
            active: true,
            kind,
            props: GoalProperties::default(),
        }
    }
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

/// Complete classic W:ET goal graph synthesized from BSP entities, `.bot.toml` hints,
/// Omni-Bot MapGoals, team [`RoleManager`] quotas, and weighted [`RouteTable`] flanks.
#[derive(Debug, Clone, Default)]
pub struct ClassicMapGoals {
    pub goals: Vec<ClassicGoal>,
    pub spawns: Vec<ClassicSpawnPoint>,
    pub armed_dynamite: Vec<ArmedDynamite>,
    /// Fallback patrol / roam anchor positions extracted from spawns, checkpoints, and objectives
    /// for Last Man Standing (`LMS`) squad hunting.
    pub roam_anchors: Vec<Vec3>,
    /// Per-team Omni-Bot `ROLE.*` assignment manager.
    pub roles: RoleManager,
    /// Hierarchical weighted `ROUTE` flanking graph (`MapRoutes`).
    pub routes: RouteTable,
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
    /// Bot's assigned Omni-Bot `ROLE.*` bitmask (if `NONE`, falls back to `RoleManager::role_of`).
    pub role_mask: BotRoleMask,
    /// 64-bit bitmask of owned W:ET `WP_*` weapon IDs (`weapons_mask_from_ps`).
    pub owned_weapons_mask: u64,
    /// Number of active landmines currently deployed by this bot/team.
    pub active_landmines: u32,
}

impl ClassicBotContext {
    /// Returns `true` if `owned_weapons_mask` contains W:ET weapon ID `weapon_id`.
    #[inline]
    #[must_use]
    pub const fn has_weapon(&self, weapon_id: i32) -> bool {
        (self.owned_weapons_mask & weapon_bit(weapon_id)) != 0
    }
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
    // --- Expanded Omni-Bot MapGoal Actions ---
    AttackPosition,
    DefendPosition,
    CampPosition,
    SnipePosition,
    PatrolRoute,
    DeployMobileMg42,
    FireMobileMortar,
    CallArtillery,
    ThrowAirstrike,
    ThrowSmokeBomb,
    ThrowGrenade,
    PlantLandmine,
    PlantSatchel,
    PlantTripmine,
    RideMover,
    EscortSlot,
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
