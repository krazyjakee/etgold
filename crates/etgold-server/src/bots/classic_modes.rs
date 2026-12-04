//! Zero-script classic Wolfenstein: Enemy Territory bot AI for Objective, Stopwatch, Campaign,
//! and Last Man Standing gametypes (#162).
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed Z-up (`glam::Vec3`):
//! - **Zero-script entity auto-discovery** ([`discover_classic_goals`]): synthesizes typed team
//!   goals directly from standard W:ET BSP entities (`trigger_objective_info`,
//!   `func_constructible`, `func_explosive`, `team_WOLF_checkpoint`, `team_WOLF_objective`,
//!   `team_CTF_redflag` / `team_CTF_blueflag`, `trigger_flagonly_multiple`, `misc_mg42` /
//!   `misc_aagun`, `trigger_heal` / `trigger_ammo`, `func_button`, `script_mover`) without
//!   mandatory per-map scripts.
//! - **Optional declarative hints** ([`ClassicBotHints`]): lightweight `.bot.toml` augmentation
//!   for custom camp, snipe, mortar, airstrike, or defense spots without breaking zero-config
//!   maps.
//! - **Classic W:ET state machines & utility scoring**: carryables (pickup/escort/deliver/return),
//!   constructibles & destructibles (build/plant/guard/defuse), forward checkpoints & optimal
//!   `team_WOLF_objective` spawn selection, static MG42/AA gun arc scanning & heat/flank
//!   discipline ([`EmplacementController`]), health/ammo cabinets, interactive switches/trams,
//!   scripted rail vehicle escort/repair/mount/anti-vehicle, and Last Man Standing squad roaming.

use std::collections::HashMap;

use etgold_bsp::{BspEntity, parse_vec3};
use glam::Vec3;

use super::lifecycle::BotClass;
use super::locomotion::look_angles_to;
use super::path::BotTeam;
use super::scheduler::{GoalReservationPhase, GoalSlotCaps, TeamBlackboard, blackboard_goal_id};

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
        match (self, team) {
            (Self::AxisOnly, BotTeam::Axis)
            | (Self::AlliesOnly, BotTeam::Allies)
            | (Self::Both, BotTeam::Axis | BotTeam::Allies) => true,
            _ => false,
        }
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
    /// Recommended concurrency caps for [`TeamBlackboard`].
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

/// Single tactical spot loaded from an optional `.bot.toml` declarative map hint file.
#[derive(Debug, Clone, PartialEq)]
pub struct BotHintSpot {
    pub name: String,
    pub kind: BotHintSpotKind,
    pub team: GoalTeamMask,
    pub pos: Vec3,
    pub aim_dir: Option<Vec3>,
    pub preferred_class: Option<BotClass>,
    pub priority: f32,
    pub max_users: usize,
}

/// Lightweight declarative `.bot.toml` hints augmenting zero-script entity auto-discovery (#162).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClassicBotHints {
    pub spots: Vec<BotHintSpot>,
}

impl ClassicBotHints {
    /// Parse a lightweight `.bot.toml` declarative hint document containing `[[spot]]` blocks.
    ///
    /// Supported keys per `[[spot]]`:
    /// - `name = "hill_snipe"`
    /// - `kind = "camp" | "snipe" | "mortar" | "airstrike" | "defense"`
    /// - `team = "axis" | "allies" | "both"`
    /// - `pos = [x, y, z]`
    /// - `aim = [x, y, z]` (optional)
    /// - `class = "soldier" | "medic" | "engineer" | "fieldops" | "covertops"` (optional)
    /// - `priority = 0.75` (optional, clamped `0.1..=1.5`)
    /// - `max_users = 1` (optional, clamped `1..=8`)
    pub fn parse_toml(input: &str) -> Result<Self, String> {
        #[derive(Default)]
        struct PartialSpot {
            name: Option<String>,
            kind: Option<BotHintSpotKind>,
            team: Option<GoalTeamMask>,
            pos: Option<Vec3>,
            aim: Option<Vec3>,
            class: Option<BotClass>,
            priority: Option<f32>,
            max_users: Option<usize>,
        }

        fn flush_spot(
            current: &mut Option<PartialSpot>,
            out: &mut Vec<BotHintSpot>,
            line_no: usize,
        ) -> Result<(), String> {
            let Some(p) = current.take() else {
                return Ok(());
            };
            let kind = p
                .kind
                .ok_or_else(|| format!("line {line_no}: [[spot]] missing 'kind'"))?;
            let pos = p
                .pos
                .ok_or_else(|| format!("line {line_no}: [[spot]] missing 'pos'"))?;
            if !pos.is_finite() {
                return Err(format!("line {line_no}: [[spot]] has non-finite 'pos'"));
            }
            let name = p
                .name
                .unwrap_or_else(|| format!("hint_spot_{}", out.len() + 1));
            let team = p.team.unwrap_or(GoalTeamMask::Both);
            let priority = p.priority.unwrap_or(0.55).clamp(0.1, 1.5);
            let max_users = p.max_users.unwrap_or(1).clamp(1, 8);
            let aim_dir = p.aim.filter(|v| v.is_finite() && v.length_squared() > 1e-6);
            out.push(BotHintSpot {
                name,
                kind,
                team,
                pos,
                aim_dir: aim_dir.map(|v| v.normalize()),
                preferred_class: p.class,
                priority,
                max_users,
            });
            Ok(())
        }

        let mut spots = Vec::new();
        let mut current: Option<PartialSpot> = None;
        let mut in_spot_section = false;

        for (idx, raw_line) in input.lines().enumerate() {
            let line_no = idx + 1;
            let line = strip_toml_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with("[[") && line.ends_with("]]") {
                flush_spot(&mut current, &mut spots, line_no)?;
                let section = line[2..line.len() - 2].trim().to_ascii_lowercase();
                if section == "spot" {
                    current = Some(PartialSpot::default());
                    in_spot_section = true;
                } else {
                    in_spot_section = false;
                }
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                flush_spot(&mut current, &mut spots, line_no)?;
                in_spot_section = false;
                continue;
            }
            if !in_spot_section {
                continue;
            }
            let Some((raw_key, raw_val)) = line.split_once('=') else {
                return Err(format!("line {line_no}: expected 'key = value'"));
            };
            let key = raw_key.trim().to_ascii_lowercase();
            let val = raw_val.trim();
            let Some(spot) = current.as_mut() else {
                continue;
            };
            match key.as_str() {
                "name" => spot.name = Some(parse_toml_string(val, line_no)?),
                "kind" => {
                    let s = parse_toml_string(val, line_no)?;
                    spot.kind = Some(
                        BotHintSpotKind::parse(&s)
                            .ok_or_else(|| format!("line {line_no}: invalid spot kind '{s}'"))?,
                    );
                }
                "team" => {
                    let s = parse_toml_string(val, line_no)?;
                    spot.team = Some(
                        GoalTeamMask::parse(&s)
                            .ok_or_else(|| format!("line {line_no}: invalid team '{s}'"))?,
                    );
                }
                "class" => {
                    let s = parse_toml_string(val, line_no)?;
                    spot.class = Some(
                        BotClass::parse(&s)
                            .ok_or_else(|| format!("line {line_no}: invalid class '{s}'"))?,
                    );
                }
                "pos" => spot.pos = Some(parse_toml_vec3(val, line_no)?),
                "aim" => spot.aim = Some(parse_toml_vec3(val, line_no)?),
                "priority" => {
                    let p = val
                        .parse::<f32>()
                        .map_err(|_| format!("line {line_no}: invalid float '{val}'"))?;
                    if !p.is_finite() {
                        return Err(format!("line {line_no}: non-finite priority"));
                    }
                    spot.priority = Some(p);
                }
                "max_users" => {
                    let u = val
                        .parse::<usize>()
                        .map_err(|_| format!("line {line_no}: invalid integer '{val}'"))?;
                    spot.max_users = Some(u);
                }
                _ => {}
            }
        }
        flush_spot(&mut current, &mut spots, input.lines().count())?;
        Ok(Self { spots })
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (i, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..i],
            _ => {}
        }
    }
    line
}

fn parse_toml_string(val: &str, line_no: usize) -> Result<String, String> {
    let trimmed = val.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        Ok(trimmed[1..trimmed.len() - 1].to_owned())
    } else if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        Ok(trimmed[1..trimmed.len() - 1].to_owned())
    } else {
        Err(format!(
            "line {line_no}: expected quoted string, got '{val}'"
        ))
    }
}

fn parse_toml_vec3(val: &str, line_no: usize) -> Result<Vec3, String> {
    let trimmed = val.trim();
    if !(trimmed.starts_with('[') && trimmed.ends_with(']')) {
        return Err(format!(
            "line {line_no}: expected [x, y, z] array, got '{val}'"
        ));
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() != 3 {
        return Err(format!("line {line_no}: expected 3 floats in [x, y, z]"));
    }
    let x = parts[0]
        .parse::<f32>()
        .map_err(|_| format!("line {line_no}: invalid x float"))?;
    let y = parts[1]
        .parse::<f32>()
        .map_err(|_| format!("line {line_no}: invalid y float"))?;
    let z = parts[2]
        .parse::<f32>()
        .map_err(|_| format!("line {line_no}: invalid z float"))?;
    Ok(Vec3::new(x, y, z))
}

/// Auto-discover classic W:ET goals, selectable forward spawns, and LMS roam anchors directly
/// from a BSP entity lump with zero mandatory per-map scripting (#162).
#[must_use]
pub fn discover_classic_goals(entities: &[BspEntity]) -> ClassicMapGoals {
    let mut out = ClassicMapGoals::default();

    // First pass: index `trigger_objective_info` metadata by `target` and collect entity origins
    // so brush entities without explicit `origin` can inherit their linked TOI origin.
    struct ToiInfo {
        origin: Option<Vec3>,
        spawnflags: u32,
        label: String,
    }
    let mut toi_by_target: HashMap<String, ToiInfo> = HashMap::new();
    for ent in entities {
        if ent.classname() == Some("trigger_objective_info")
            && let Some(target) = ent.get("target")
        {
            let label = ent
                .get("track")
                .or_else(|| ent.get("shortname"))
                .or_else(|| ent.get("message"))
                .or_else(|| ent.get("targetname"))
                .unwrap_or(target)
                .to_owned();
            toi_by_target.insert(
                target.to_ascii_lowercase(),
                ToiInfo {
                    origin: entity_position(ent),
                    spawnflags: entity_spawnflags(ent),
                    label,
                },
            );
        }
    }

    let mut dropoffs: Vec<(u64, GoalTeamMask, Vec3)> = Vec::new();

    for (idx, ent) in entities.iter().enumerate() {
        let Some(classname) = ent.classname() else {
            continue;
        };
        let targetname = ent.get("targetname").unwrap_or("");
        let scriptname = ent.get("scriptname").unwrap_or("");
        let toi = toi_by_target.get(&targetname.to_ascii_lowercase());
        let pos = entity_position(ent).or_else(|| toi.and_then(|t| t.origin));
        let spawnflags = entity_spawnflags(ent);

        match classname {
            "team_WOLF_objective" => {
                if let Some(origin) = pos {
                    let owner = if (spawnflags & 1) != 0 {
                        BotTeam::Axis
                    } else if (spawnflags & 2) != 0 {
                        BotTeam::Allies
                    } else {
                        infer_team_from_text(ent.get("description").unwrap_or(targetname))
                            .unwrap_or(BotTeam::Allies)
                    };
                    let name = ent
                        .get("description")
                        .or_else(|| non_empty(targetname))
                        .unwrap_or("spawn")
                        .to_owned();
                    out.roam_anchors.push(origin);
                    out.spawns.push(ClassicSpawnPoint {
                        id: blackboard_goal_id(&format!("spawn:{idx}:{name}")),
                        entity_index: idx,
                        name,
                        origin,
                        owner,
                        active: (spawnflags & 1) != 0 || (spawnflags & 2) != 0,
                    });
                }
            }
            "team_WOLF_checkpoint" => {
                if let Some(origin) = pos {
                    let owner = if (spawnflags & 1) != 0 {
                        Some(BotTeam::Axis)
                    } else if (spawnflags & 2) != 0 {
                        Some(BotTeam::Allies)
                    } else {
                        None
                    };
                    let name = non_empty(scriptname)
                        .or_else(|| non_empty(targetname))
                        .or_else(|| ent.get("message"))
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("checkpoint_{idx}"));
                    out.roam_anchors.push(origin);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("checkpoint:{idx}:{name}")),
                        name,
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 0.90,
                        slot_caps: GoalSlotCaps::new(4, 2),
                        active: true,
                        kind: ClassicGoalKind::CheckpointFlag {
                            owner,
                            locked: false,
                        },
                    });
                }
            }
            "func_constructible" => {
                if let Some(origin) = pos {
                    let toi_flags = toi.map_or(0, |t| t.spawnflags);
                    let label = toi
                        .map(|t| t.label.as_str())
                        .or_else(|| non_empty(scriptname))
                        .or_else(|| non_empty(targetname))
                        .unwrap_or("constructible");
                    let lower = label.to_ascii_lowercase();
                    let is_command_post = (toi_flags & toi_spawnflags::IS_COMMANDPOST) != 0
                        || lower.contains("command_post")
                        || lower.contains("command post")
                        || lower.contains("_cp");
                    let is_mg_nest = lower.contains("mg42") || lower.contains("mg_nest");
                    let owner_team = if is_command_post {
                        GoalTeamMask::Both
                    } else if (toi_flags & toi_spawnflags::AXIS_OBJECTIVE) != 0
                        || (spawnflags & 4) != 0
                    {
                        GoalTeamMask::AxisOnly
                    } else if (toi_flags & toi_spawnflags::ALLIED_OBJECTIVE) != 0
                        || (spawnflags & 8) != 0
                    {
                        GoalTeamMask::AlliesOnly
                    } else {
                        infer_team_from_text(&lower)
                            .map_or(GoalTeamMask::Both, GoalTeamMask::from_team)
                    };
                    let start_built = (spawnflags & 1) != 0;
                    out.roam_anchors.push(origin);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("build:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: if is_command_post { 0.85 } else { 0.88 },
                        slot_caps: GoalSlotCaps::new(2, 1),
                        active: true,
                        kind: ClassicGoalKind::BuildConstructible {
                            owner_team,
                            is_command_post,
                            is_mg_nest,
                            built: start_built,
                            destructible_when_built: true,
                        },
                    });
                }
            }
            "func_explosive" => {
                if let Some(origin) = pos {
                    let toi_flags = toi.map_or(0, |t| t.spawnflags);
                    let label = toi
                        .map(|t| t.label.as_str())
                        .or_else(|| non_empty(scriptname))
                        .or_else(|| non_empty(targetname))
                        .unwrap_or("explosive");
                    let lower = label.to_ascii_lowercase();
                    // In W:ET, AXIS_OBJECTIVE means Axis defends it (so Allies attack), and
                    // ALLIED_OBJECTIVE means Allies defend it (so Axis attacks).
                    let attacker_team = if (toi_flags & toi_spawnflags::AXIS_OBJECTIVE) != 0
                        && (toi_flags & toi_spawnflags::ALLIED_OBJECTIVE) == 0
                    {
                        GoalTeamMask::AlliesOnly
                    } else if (toi_flags & toi_spawnflags::ALLIED_OBJECTIVE) != 0
                        && (toi_flags & toi_spawnflags::AXIS_OBJECTIVE) == 0
                    {
                        GoalTeamMask::AxisOnly
                    } else {
                        GoalTeamMask::Both
                    };
                    let dynamite_only = (spawnflags & explosive_spawnflags::DYNAMITE_ONLY) != 0;
                    let covert_satchel_ok = !dynamite_only
                        && ((spawnflags & explosive_spawnflags::COVERT_SATCHEL_OK) != 0
                            || lower.contains("radar")
                            || lower.contains("generator")
                            || lower.contains("command"));
                    out.roam_anchors.push(origin);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("plant:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 0.92,
                        slot_caps: GoalSlotCaps::new(2, 1),
                        active: true,
                        kind: ClassicGoalKind::PlantExplosive {
                            attacker_team,
                            covert_satchel_ok,
                            destroyed: false,
                        },
                    });
                }
            }
            "team_CTF_redflag" | "team_CTF_blueflag" => {
                if let Some(origin) = pos {
                    let owner_team = if classname == "team_CTF_redflag" {
                        BotTeam::Axis
                    } else {
                        BotTeam::Allies
                    };
                    let label = ent
                        .get("message")
                        .or_else(|| non_empty(scriptname))
                        .or_else(|| non_empty(targetname))
                        .unwrap_or(classname);
                    out.roam_anchors.push(origin);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("flag:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 1.0,
                        slot_caps: GoalSlotCaps::new(3, 1),
                        active: true,
                        kind: ClassicGoalKind::CarryableFlag {
                            owner_team,
                            home_pos: origin,
                            state: CarryableState::AtHome,
                            paired_dropoff_id: None,
                        },
                    });
                }
            }
            "trigger_flagonly_multiple" => {
                if let Some(origin) = pos {
                    let delivery_team = if (spawnflags & 1) != 0 && (spawnflags & 2) == 0 {
                        GoalTeamMask::AxisOnly
                    } else if (spawnflags & 2) != 0 && (spawnflags & 1) == 0 {
                        GoalTeamMask::AlliesOnly
                    } else {
                        GoalTeamMask::Both
                    };
                    let label = non_empty(scriptname)
                        .or_else(|| non_empty(targetname))
                        .unwrap_or("flag_dropoff");
                    let id = blackboard_goal_id(&format!("dropoff:{idx}:{label}"));
                    dropoffs.push((id, delivery_team, origin));
                    out.goals.push(ClassicGoal {
                        id,
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 1.05,
                        slot_caps: GoalSlotCaps::new(4, 2),
                        active: true,
                        kind: ClassicGoalKind::FlagDropoff { delivery_team },
                    });
                }
            }
            "misc_mg42" | "misc_aagun" => {
                if let Some(origin) = pos {
                    let kind = if classname == "misc_aagun" {
                        EmplacementKind::AaGun
                    } else {
                        EmplacementKind::Mg42
                    };
                    let center_yaw_deg = ent.angles().map_or(0.0, |a| a.y);
                    let half_h_arc_deg = ent
                        .get_f32("harc")
                        .filter(|v| v.is_finite() && *v > 5.0)
                        .unwrap_or(DEFAULT_MG42_HALF_HARC_DEG);
                    let varc = ent
                        .get_f32("varc")
                        .filter(|v| v.is_finite() && *v > 5.0)
                        .unwrap_or(DEFAULT_MG42_VARC_DEG);
                    let label = non_empty(targetname)
                        .or_else(|| non_empty(scriptname))
                        .unwrap_or(classname);
                    let team_mask = infer_team_from_text(label)
                        .map_or(GoalTeamMask::Both, GoalTeamMask::from_team);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("mg42:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 0.62,
                        slot_caps: GoalSlotCaps::new(1, 1),
                        active: true,
                        kind: ClassicGoalKind::StaticEmplacement {
                            kind,
                            team_mask,
                            arc: EmplacementArcParams {
                                center_yaw_deg,
                                half_h_arc_deg,
                                min_pitch_deg: -varc,
                                max_pitch_deg: varc,
                            },
                            intact: true,
                            gunner_slot: None,
                        },
                    });
                }
            }
            "trigger_heal" | "trigger_ammo" => {
                if let Some(origin) = pos {
                    let kind = if classname == "trigger_heal" {
                        CabinetKind::Health
                    } else {
                        CabinetKind::Ammo
                    };
                    let max_stock = ent
                        .get_f32("healthtotal")
                        .or_else(|| ent.get_f32("ammototal"))
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .map_or(20, |v| v.round() as u32);
                    let label = non_empty(targetname).unwrap_or(classname);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("cabinet:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 0.58,
                        slot_caps: GoalSlotCaps::new(2, 1),
                        active: true,
                        kind: ClassicGoalKind::Cabinet {
                            kind,
                            stock: max_stock,
                            max_stock,
                        },
                    });
                }
            }
            "func_button" => {
                if let Some(origin) = pos {
                    let target = ent.get("target").unwrap_or("").to_owned();
                    let label = non_empty(targetname)
                        .or_else(|| non_empty(scriptname))
                        .or_else(|| non_empty(&target))
                        .unwrap_or("switch");
                    let combined = format!("{label} {target}").to_ascii_lowercase();
                    let is_tram_or_lift = combined.contains("tram")
                        || combined.contains("lift")
                        || combined.contains("elev")
                        || combined.contains("tug");
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("switch:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 0.65,
                        slot_caps: GoalSlotCaps::new(1, 1),
                        active: true,
                        kind: ClassicGoalKind::InteractiveSwitch {
                            target,
                            is_tram_or_lift,
                            team_mask: GoalTeamMask::Both,
                            ready: true,
                        },
                    });
                }
            }
            "script_mover" => {
                let label = toi
                    .map(|t| t.label.as_str())
                    .or_else(|| non_empty(scriptname))
                    .or_else(|| non_empty(targetname))
                    .unwrap_or("");
                let lower = label.to_ascii_lowercase();
                let toi_flags = toi.map_or(0, |t| t.spawnflags);
                let is_vehicle = (toi_flags & toi_spawnflags::IS_TANK) != 0
                    || lower.contains("tank")
                    || lower.contains("truck")
                    || lower.contains("tug")
                    || lower.contains("train")
                    || lower.contains("apc");
                if is_vehicle && let Some(origin) = pos {
                    let escort_team = if (toi_flags & toi_spawnflags::AXIS_OBJECTIVE) != 0 {
                        BotTeam::Axis
                    } else if (toi_flags & toi_spawnflags::ALLIED_OBJECTIVE) != 0 {
                        BotTeam::Allies
                    } else {
                        infer_team_from_text(&lower).unwrap_or(BotTeam::Allies)
                    };
                    let has_turret =
                        lower.contains("tank") || (toi_flags & toi_spawnflags::IS_TANK) != 0;
                    out.roam_anchors.push(origin);
                    out.goals.push(ClassicGoal {
                        id: blackboard_goal_id(&format!("escort:{idx}:{label}")),
                        name: label.to_owned(),
                        entity_index: Some(idx),
                        pos: origin,
                        base_priority: 0.94,
                        slot_caps: GoalSlotCaps::new(4, 3),
                        active: true,
                        kind: ClassicGoalKind::EscortVehicle {
                            escort_team,
                            damaged: false,
                            has_turret,
                            escort_radius: DEFAULT_VEHICLE_ESCORT_RADIUS,
                            gunner_slot: None,
                            at_destination: false,
                        },
                    });
                }
            }
            "info_player_deathmatch" | "team_CTF_redspawn" | "team_CTF_bluespawn" => {
                if let Some(origin) = pos {
                    out.roam_anchors.push(origin);
                }
            }
            _ => {}
        }
    }

    // Pair each carryable flag with its nearest eligible `trigger_flagonly_multiple` dropoff.
    for goal in &mut out.goals {
        if let ClassicGoalKind::CarryableFlag {
            owner_team,
            home_pos,
            paired_dropoff_id,
            ..
        } = &mut goal.kind
            && let Some(thief_team) = owner_team.opposite()
        {
            *paired_dropoff_id = dropoffs
                .iter()
                .filter(|(_, mask, _)| mask.includes(thief_team))
                .min_by(|a, b| {
                    a.2.distance_squared(*home_pos)
                        .total_cmp(&b.2.distance_squared(*home_pos))
                })
                .map(|(id, _, _)| *id);
        }
    }

    out
}

fn non_empty(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn entity_spawnflags(ent: &BspEntity) -> u32 {
    ent.get("spawnflags")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

fn entity_position(ent: &BspEntity) -> Option<Vec3> {
    if let Some(origin) = ent.origin()
        && origin.is_finite()
    {
        return Some(origin);
    }
    if let (Some(mins), Some(maxs)) = (
        ent.get("mins").and_then(parse_vec3),
        ent.get("maxs").and_then(parse_vec3),
    ) && mins.is_finite()
        && maxs.is_finite()
    {
        return Some((mins + maxs) * 0.5);
    }
    None
}

fn infer_team_from_text(text: &str) -> Option<BotTeam> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("axis") || lower.contains("red") {
        Some(BotTeam::Axis)
    } else if lower.contains("allied") || lower.contains("allies") || lower.contains("blue") {
        Some(BotTeam::Allies)
    } else {
        None
    }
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

impl ClassicMapGoals {
    /// Augment auto-discovered BSP goals with optional `.bot.toml` declarative hints without
    /// modifying or breaking existing auto-discovered goals (#162).
    pub fn apply_hints(&mut self, hints: &ClassicBotHints) {
        for (idx, spot) in hints.spots.iter().enumerate() {
            let id = blackboard_goal_id(&format!("hint:{idx}:{}", spot.name));
            self.roam_anchors.push(spot.pos);
            self.goals.push(ClassicGoal {
                id,
                name: spot.name.clone(),
                entity_index: None,
                pos: spot.pos,
                base_priority: spot.priority,
                slot_caps: GoalSlotCaps::new(spot.max_users, spot.max_users),
                active: true,
                kind: ClassicGoalKind::TacticalSpot {
                    kind: spot.kind,
                    team_mask: spot.team,
                    aim_dir: spot.aim_dir,
                    preferred_class: spot.preferred_class,
                },
            });
        }
    }

    /// Install recommended per-goal `MaxUsers_InProgress` / `MaxUsers_InUse` caps into
    /// `blackboard` for both teams.
    pub fn configure_blackboard_caps(&self, blackboard: &mut TeamBlackboard) {
        for goal in &self.goals {
            blackboard.set_goal_caps(BotTeam::Axis, goal.id, goal.slot_caps);
            blackboard.set_goal_caps(BotTeam::Allies, goal.id, goal.slot_caps);
        }
    }

    /// Look up a goal by its deterministic blackboard `goal_id`.
    #[must_use]
    pub fn goal(&self, goal_id: u64) -> Option<&ClassicGoal> {
        self.goals.iter().find(|g| g.id == goal_id)
    }

    /// Mutably look up a goal by its deterministic blackboard `goal_id`.
    #[must_use]
    pub fn goal_mut(&mut self, goal_id: u64) -> Option<&mut ClassicGoal> {
        self.goals.iter_mut().find(|g| g.id == goal_id)
    }

    /// Select the optimal active `team_WOLF_objective` forward spawn for `team` closest to the
    /// team's highest-priority active objective (#162).
    #[must_use]
    pub fn select_optimal_spawn(&self, team: BotTeam) -> Option<&ClassicSpawnPoint> {
        let team_spawns: Vec<&ClassicSpawnPoint> = self
            .spawns
            .iter()
            .filter(|s| s.active && s.owner == team)
            .collect();
        if team_spawns.is_empty() {
            return None;
        }
        let primary_pos = self
            .goals
            .iter()
            .filter(|g| g.active && goal_relevant_to_team(g, team))
            .max_by(|a, b| a.base_priority.total_cmp(&b.base_priority))
            .map(|g| g.pos);

        let Some(anchor) = primary_pos else {
            return team_spawns.first().copied();
        };
        team_spawns.into_iter().min_by(|a, b| {
            a.origin
                .distance_squared(anchor)
                .total_cmp(&b.origin.distance_squared(anchor))
        })
    }

    /// Evaluate all active classic W:ET goals (plus armed dynamite, cabinets, emplacements,
    /// vehicles, `.bot.toml` hints, and LMS roaming) and pick the highest-utility action for `ctx`
    /// while respecting [`TeamBlackboard`] slot caps and `BlackboardDelay` cooldowns (#162).
    #[must_use]
    pub fn select_goal(
        &self,
        ctx: &ClassicBotContext,
        blackboard: &TeamBlackboard,
        mode: ClassicGameMode,
    ) -> Option<ClassicActionDecision> {
        if !matches!(ctx.team, BotTeam::Axis | BotTeam::Allies) {
            return None;
        }

        // Last Man Standing has no map objectives: immediately use cohesive squad roaming/hunting.
        if mode == ClassicGameMode::LastManStanding {
            return self.select_lms_roam_target(ctx);
        }

        let mut best: Option<ClassicActionDecision> = None;
        let mut consider = |decision: ClassicActionDecision| {
            let can_take = blackboard.can_reserve(
                ctx.team,
                ctx.client_num,
                decision.goal_id,
                decision.reservation_phase,
                ctx.now_ms,
            );
            if !can_take {
                return;
            }
            if best.is_none_or(|prev| decision.score > prev.score) {
                best = Some(decision);
            }
        };

        // 1. If the bot is currently carrying a flag/documents/gold, delivering it is top priority.
        if let Some(carry_id) = ctx.carrying_goal_id
            && let Some(ClassicGoal {
                kind:
                    ClassicGoalKind::CarryableFlag {
                        paired_dropoff_id: Some(dropoff_id),
                        ..
                    },
                ..
            }) = self.goal(carry_id)
            && let Some(dropoff) = self.goal(*dropoff_id)
        {
            return Some(ClassicActionDecision {
                action: ClassicActionKind::DeliverCarryable,
                goal_id: dropoff.id,
                target_pos: dropoff.pos,
                score: 2.0,
                reservation_phase: GoalReservationPhase::InProgress,
            });
        }

        // 2. Armed dynamite: Engineers rush to defuse hostile dynamite; teammates guard friendly.
        for dyna in &self.armed_dynamite {
            let dist_penalty = distance_falloff(ctx.origin, dyna.pos, 2_500.0);
            if dyna.planter_team != ctx.team {
                if ctx.class == BotClass::Engineer {
                    let urgency = if dyna.fuse_remaining_ms <= 12_000 {
                        0.35
                    } else {
                        0.15
                    };
                    consider(ClassicActionDecision {
                        action: ClassicActionKind::DefuseHostileDynamite,
                        goal_id: dyna.goal_id,
                        target_pos: dyna.pos,
                        score: 1.35 + urgency - dist_penalty,
                        reservation_phase: GoalReservationPhase::InProgress,
                    });
                }
            } else {
                consider(ClassicActionDecision {
                    action: ClassicActionKind::GuardArmedDynamite,
                    goal_id: dyna.goal_id,
                    target_pos: dyna.pos,
                    score: 0.92 - dist_penalty,
                    reservation_phase: GoalReservationPhase::InProgress,
                });
            }
        }

        // 3. Score every active discovered / hint-augmented goal.
        let health_frac = if ctx.max_health > 0 {
            (ctx.health as f32 / ctx.max_health as f32).clamp(0.0, 1.0)
        } else {
            1.0
        };

        for goal in &self.goals {
            if !goal.active {
                continue;
            }
            let dist_pen = distance_falloff(ctx.origin, goal.pos, 3_500.0);
            match &goal.kind {
                ClassicGoalKind::CarryableFlag {
                    owner_team,
                    home_pos,
                    state,
                    ..
                } => match *state {
                    CarryableState::AtHome if *owner_team != ctx.team => {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::PickupCarryable,
                            goal_id: goal.id,
                            target_pos: *home_pos,
                            score: goal.base_priority + 0.15 - dist_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    }
                    CarryableState::Carried {
                        carrier_slot,
                        carrier_team,
                        pos,
                    } if carrier_slot != ctx.client_num => {
                        let d_pen = distance_falloff(ctx.origin, pos, 3_000.0);
                        let (action, bonus) = if carrier_team == ctx.team {
                            (ClassicActionKind::EscortCarrier, 0.12)
                        } else {
                            (ClassicActionKind::ReturnDroppedCarryable, 0.25)
                        };
                        consider(ClassicActionDecision {
                            action,
                            goal_id: goal.id,
                            target_pos: pos,
                            score: goal.base_priority + bonus - d_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    }
                    CarryableState::Dropped { pos, .. } => {
                        let d_pen = distance_falloff(ctx.origin, pos, 3_000.0);
                        let action = if *owner_team == ctx.team {
                            ClassicActionKind::ReturnDroppedCarryable
                        } else {
                            ClassicActionKind::PickupCarryable
                        };
                        consider(ClassicActionDecision {
                            action,
                            goal_id: goal.id,
                            target_pos: pos,
                            score: goal.base_priority + 0.28 - d_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    }
                    _ => {}
                },
                ClassicGoalKind::BuildConstructible {
                    owner_team,
                    is_command_post,
                    built,
                    destructible_when_built,
                    ..
                } => {
                    if !*built && owner_team.includes(ctx.team) && ctx.class == BotClass::Engineer {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::BuildConstructible,
                            goal_id: goal.id,
                            target_pos: goal.pos,
                            score: goal.base_priority + 0.20 - dist_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    } else if *built
                        && *destructible_when_built
                        && !owner_team.includes(ctx.team)
                        && ((ctx.class == BotClass::Engineer && ctx.has_dynamite)
                            || (*is_command_post
                                && ctx.class == BotClass::CovertOps
                                && ctx.has_satchel))
                    {
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::PlantExplosive,
                            goal_id: goal.id,
                            target_pos: goal.pos,
                            score: goal.base_priority + 0.16 - dist_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    }
                }
                ClassicGoalKind::PlantExplosive {
                    attacker_team,
                    covert_satchel_ok,
                    destroyed,
                } => {
                    if !*destroyed && attacker_team.includes(ctx.team) {
                        let can_plant = (ctx.class == BotClass::Engineer && ctx.has_dynamite)
                            || (*covert_satchel_ok
                                && ctx.class == BotClass::CovertOps
                                && ctx.has_satchel);
                        if can_plant {
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::PlantExplosive,
                                goal_id: goal.id,
                                target_pos: goal.pos,
                                score: goal.base_priority + 0.22 - dist_pen,
                                reservation_phase: GoalReservationPhase::InProgress,
                            });
                        }
                    }
                }
                ClassicGoalKind::CheckpointFlag { owner, locked } => {
                    if !*locked {
                        if *owner != Some(ctx.team) {
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::CaptureCheckpoint,
                                goal_id: goal.id,
                                target_pos: goal.pos,
                                score: goal.base_priority + 0.12 - dist_pen,
                                reservation_phase: GoalReservationPhase::InProgress,
                            });
                        } else {
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::DefendCheckpoint,
                                goal_id: goal.id,
                                target_pos: goal.pos,
                                score: goal.base_priority * 0.58 - dist_pen,
                                reservation_phase: GoalReservationPhase::InProgress,
                            });
                        }
                    }
                }
                ClassicGoalKind::StaticEmplacement {
                    team_mask,
                    intact,
                    gunner_slot,
                    ..
                } => {
                    if team_mask.includes(ctx.team) {
                        if !*intact && ctx.class == BotClass::Engineer {
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::RepairEmplacement,
                                goal_id: goal.id,
                                target_pos: goal.pos,
                                score: goal.base_priority + 0.16 - dist_pen,
                                reservation_phase: GoalReservationPhase::InProgress,
                            });
                        } else if *intact && gunner_slot.is_none_or(|s| s == ctx.client_num) {
                            let class_bonus = if ctx.class == BotClass::Soldier {
                                0.12
                            } else {
                                0.0
                            };
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::MountEmplacement,
                                goal_id: goal.id,
                                target_pos: goal.pos,
                                score: goal.base_priority + class_bonus - dist_pen,
                                reservation_phase: GoalReservationPhase::InProgress,
                            });
                        }
                    }
                }
                ClassicGoalKind::Cabinet { kind, stock, .. } => {
                    if *stock > 0 {
                        match kind {
                            CabinetKind::Health if health_frac < 0.65 => {
                                let need = (1.0 - health_frac) * 0.6;
                                consider(ClassicActionDecision {
                                    action: ClassicActionKind::UseHealthCabinet,
                                    goal_id: goal.id,
                                    target_pos: goal.pos,
                                    score: goal.base_priority + need - dist_pen,
                                    reservation_phase: GoalReservationPhase::InProgress,
                                });
                            }
                            CabinetKind::Ammo if ctx.ammo_fraction < 0.35 => {
                                let need = (1.0 - ctx.ammo_fraction) * 0.55;
                                consider(ClassicActionDecision {
                                    action: ClassicActionKind::UseAmmoCabinet,
                                    goal_id: goal.id,
                                    target_pos: goal.pos,
                                    score: goal.base_priority + need - dist_pen,
                                    reservation_phase: GoalReservationPhase::InProgress,
                                });
                            }
                            _ => {}
                        }
                    }
                }
                ClassicGoalKind::InteractiveSwitch {
                    is_tram_or_lift,
                    team_mask,
                    ready,
                    ..
                } => {
                    if *ready && team_mask.includes(ctx.team) {
                        let action = if *is_tram_or_lift {
                            ClassicActionKind::RideLiftOrTram
                        } else {
                            ClassicActionKind::ActivateSwitch
                        };
                        consider(ClassicActionDecision {
                            action,
                            goal_id: goal.id,
                            target_pos: goal.pos,
                            score: goal.base_priority - dist_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    }
                }
                ClassicGoalKind::EscortVehicle {
                    escort_team,
                    damaged,
                    has_turret,
                    gunner_slot,
                    at_destination,
                    ..
                } => {
                    if !*at_destination {
                        if *escort_team == ctx.team {
                            if *damaged && ctx.class == BotClass::Engineer {
                                consider(ClassicActionDecision {
                                    action: ClassicActionKind::RepairVehicle,
                                    goal_id: goal.id,
                                    target_pos: goal.pos,
                                    score: goal.base_priority + 0.32 - dist_pen,
                                    reservation_phase: GoalReservationPhase::InProgress,
                                });
                            } else if !*damaged
                                && *has_turret
                                && gunner_slot.is_none_or(|s| s == ctx.client_num)
                                && ctx.class == BotClass::Soldier
                            {
                                consider(ClassicActionDecision {
                                    action: ClassicActionKind::MountVehicleTurret,
                                    goal_id: goal.id,
                                    target_pos: goal.pos,
                                    score: goal.base_priority + 0.14 - dist_pen,
                                    reservation_phase: GoalReservationPhase::InProgress,
                                });
                            } else if !*damaged {
                                consider(ClassicActionDecision {
                                    action: ClassicActionKind::EscortVehicle,
                                    goal_id: goal.id,
                                    target_pos: goal.pos,
                                    score: goal.base_priority + 0.10 - dist_pen,
                                    reservation_phase: GoalReservationPhase::InProgress,
                                });
                            }
                        } else if !*damaged {
                            let av_bonus = match ctx.class {
                                BotClass::Soldier | BotClass::FieldOps => 0.18,
                                BotClass::Engineer => 0.10,
                                _ => 0.0,
                            };
                            consider(ClassicActionDecision {
                                action: ClassicActionKind::AttackEnemyVehicle,
                                goal_id: goal.id,
                                target_pos: goal.pos,
                                score: goal.base_priority + av_bonus - dist_pen,
                                reservation_phase: GoalReservationPhase::InProgress,
                            });
                        }
                    }
                }
                ClassicGoalKind::TacticalSpot {
                    team_mask,
                    preferred_class,
                    ..
                } => {
                    if team_mask.includes(ctx.team)
                        && preferred_class.is_none_or(|c| c == ctx.class)
                    {
                        let class_match = if *preferred_class == Some(ctx.class) {
                            0.12
                        } else {
                            0.0
                        };
                        consider(ClassicActionDecision {
                            action: ClassicActionKind::HoldTacticalSpot,
                            goal_id: goal.id,
                            target_pos: goal.pos,
                            score: goal.base_priority + class_match - dist_pen,
                            reservation_phase: GoalReservationPhase::InProgress,
                        });
                    }
                }
                ClassicGoalKind::FlagDropoff { .. } => {}
            }
        }

        // Fallback to squad roaming when no map objective is currently active/available.
        best.or_else(|| self.select_lms_roam_target(ctx))
    }

    /// Cohesive squad roaming/hunting target selection for Last Man Standing (`LMS`) or maps with
    /// no currently active objectives (#162).
    #[must_use]
    pub fn select_lms_roam_target(&self, ctx: &ClassicBotContext) -> Option<ClassicActionDecision> {
        if self.roam_anchors.is_empty() {
            return None;
        }
        // Stay cohesive with squad_anchor when far away; otherwise cycle deterministically across
        // roam anchors so squads sweep the map instead of camping spawn.
        if let Some(anchor) = ctx.squad_anchor
            && ctx.origin.distance(anchor) > 640.0
        {
            return Some(ClassicActionDecision {
                action: ClassicActionKind::LmsSquadRoam,
                goal_id: blackboard_goal_id("lms:squad_regroup"),
                target_pos: anchor,
                score: 0.45,
                reservation_phase: GoalReservationPhase::InProgress,
            });
        }
        let phase = (ctx.now_ms / 15_000) as usize;
        let team_offset = usize::from(ctx.team == BotTeam::Allies) * 3;
        let idx = (phase + team_offset) % self.roam_anchors.len();
        let target = self.roam_anchors[idx];
        Some(ClassicActionDecision {
            action: ClassicActionKind::LmsSquadRoam,
            goal_id: blackboard_goal_id(&format!("lms:roam:{idx}")),
            target_pos: target,
            score: 0.40,
            reservation_phase: GoalReservationPhase::InProgress,
        })
    }
}

fn goal_relevant_to_team(goal: &ClassicGoal, team: BotTeam) -> bool {
    match &goal.kind {
        ClassicGoalKind::BuildConstructible {
            owner_team, built, ..
        } => (!*built && owner_team.includes(team)) || (*built && !owner_team.includes(team)),
        ClassicGoalKind::PlantExplosive {
            attacker_team,
            destroyed,
            ..
        } => !*destroyed && attacker_team.includes(team),
        ClassicGoalKind::CheckpointFlag { owner, locked } => !*locked && *owner != Some(team),
        ClassicGoalKind::CarryableFlag { owner_team, .. } => *owner_team != team,
        ClassicGoalKind::EscortVehicle {
            escort_team,
            at_destination,
            ..
        } => !*at_destination && *escort_team == team,
        _ => false,
    }
}

fn distance_falloff(a: Vec3, b: Vec3, scale: f32) -> f32 {
    if !a.is_finite() || !b.is_finite() || scale <= 1.0 {
        return 0.0;
    }
    (a.distance(b) / scale).clamp(0.0, 0.35)
}

/// Horizontal and vertical firing arc limits of a static `misc_mg42` / `misc_aagun` emplacement
/// (equivalent to Omni-bot `ParamsMG42Info`, #162).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EmplacementArcParams {
    pub center_yaw_deg: f32,
    pub half_h_arc_deg: f32,
    pub min_pitch_deg: f32,
    pub max_pitch_deg: f32,
}

impl Default for EmplacementArcParams {
    fn default() -> Self {
        Self {
            center_yaw_deg: 0.0,
            half_h_arc_deg: DEFAULT_MG42_HALF_HARC_DEG,
            min_pitch_deg: -DEFAULT_MG42_VARC_DEG,
            max_pitch_deg: DEFAULT_MG42_VARC_DEG,
        }
    }
}

impl EmplacementArcParams {
    /// Returns `true` if a `(pitch, yaw)` look angle lies within the emplacement's firing cone.
    #[must_use]
    pub fn contains_angles(&self, pitch_deg: f32, yaw_deg: f32) -> bool {
        let dyaw = shortest_angle_delta_deg(self.center_yaw_deg, yaw_deg).abs();
        dyaw <= self.half_h_arc_deg
            && pitch_deg >= self.min_pitch_deg
            && pitch_deg <= self.max_pitch_deg
    }

    /// Returns `true` if a world direction vector `dir` lies inside the horizontal firing arc.
    #[must_use]
    pub fn contains_direction(&self, dir: Vec3) -> bool {
        if !dir.is_finite() || dir.length_squared() < 1e-6 {
            return false;
        }
        let (pitch, yaw) = look_angles_to(Vec3::ZERO, dir);
        self.contains_angles(pitch, yaw)
    }
}

/// Reason a bot chooses to dismount a static MG42 / AA gun emplacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EmplacementDismountReason {
    EmplacementBroken,
    FlankedOutsideArc,
    LowHealth,
}

/// Per-tick observation passed into [`EmplacementController::step`].
#[derive(Debug, Clone, Copy)]
pub struct EmplacementStepInput<'a> {
    pub gunner_pos: Vec3,
    pub dt_ms: u32,
    /// Current barrel heat fraction (`0.0..=1.0`).
    pub barrel_heat: f32,
    /// `false` if the emplacement was destroyed/disabled.
    pub intact: bool,
    /// Current bot health fraction (`0.0..=1.0`).
    pub health_fraction: f32,
    /// Visible hostile positions in Z-up world coordinates.
    pub visible_enemies: &'a [Vec3],
    /// Direction from gunner toward the attacker of recent incoming damage, if any.
    pub incoming_damage_dir: Option<Vec3>,
}

/// Per-tick aiming, burst-fire, and dismount output from [`EmplacementController::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EmplacementStepOutput {
    /// Desired `[pitch_deg, yaw_deg]` look angles inside the emplacement arc.
    pub aim_angles_deg: [f32; 2],
    /// `true` when trigger should be held this tick.
    pub fire: bool,
    /// `true` when the bot should press `+activate` to dismount and return to foot combat.
    pub dismount: bool,
    pub dismount_reason: Option<EmplacementDismountReason>,
}

/// Stateful controller for static `misc_mg42` / `misc_aagun` gunners handling left/center/right
/// arc scanning, barrel heat discipline, and flanked dismounts (#162).
#[derive(Debug, Clone, Copy)]
pub struct EmplacementController {
    pub arc: EmplacementArcParams,
    scan_phase: f32,
    scan_dir: f32,
    cooling_barrel: bool,
}

impl EmplacementController {
    /// Create a controller bound to `arc`.
    #[must_use]
    pub const fn new(arc: EmplacementArcParams) -> Self {
        Self {
            arc,
            scan_phase: 0.0,
            scan_dir: 1.0,
            cooling_barrel: false,
        }
    }

    /// Advance one tick of static emplacement gunnery.
    pub fn step(&mut self, input: &EmplacementStepInput<'_>) -> EmplacementStepOutput {
        if !input.intact {
            return EmplacementStepOutput {
                aim_angles_deg: [0.0, self.arc.center_yaw_deg],
                fire: false,
                dismount: true,
                dismount_reason: Some(EmplacementDismountReason::EmplacementBroken),
            };
        }
        if input.health_fraction < 0.28 {
            return EmplacementStepOutput {
                aim_angles_deg: [0.0, self.arc.center_yaw_deg],
                fire: false,
                dismount: true,
                dismount_reason: Some(EmplacementDismountReason::LowHealth),
            };
        }
        if let Some(dmg_dir) = input.incoming_damage_dir
            && !self.arc.contains_direction(dmg_dir)
        {
            return EmplacementStepOutput {
                aim_angles_deg: [0.0, self.arc.center_yaw_deg],
                fire: false,
                dismount: true,
                dismount_reason: Some(EmplacementDismountReason::FlankedOutsideArc),
            };
        }

        // Hysteresis barrel-heat discipline so the MG42 never locks up overheated.
        if input.barrel_heat >= MG42_OVERHEAT_PAUSE_THRESHOLD {
            self.cooling_barrel = true;
        } else if input.barrel_heat <= MG42_OVERHEAT_RESUME_THRESHOLD {
            self.cooling_barrel = false;
        }

        // Engage the nearest visible enemy strictly inside the horizontal + vertical firing arc.
        let mut best_target: Option<([f32; 2], f32)> = None;
        for &enemy_pos in input.visible_enemies {
            if !enemy_pos.is_finite() {
                continue;
            }
            let (pitch, yaw) = look_angles_to(input.gunner_pos, enemy_pos);
            if !self.arc.contains_angles(pitch, yaw) {
                continue;
            }
            let dist_sq = input.gunner_pos.distance_squared(enemy_pos);
            if best_target.is_none_or(|(_, prev_sq)| dist_sq < prev_sq) {
                best_target = Some(([pitch, yaw], dist_sq));
            }
        }

        if let Some((aim_angles_deg, _)) = best_target {
            return EmplacementStepOutput {
                aim_angles_deg,
                fire: !self.cooling_barrel,
                dismount: false,
                dismount_reason: None,
            };
        }

        // No target inside arc: smoothly sweep left -> center -> right within 80% of half_h_arc.
        let dt_secs = (input.dt_ms as f32) * 0.001;
        self.scan_phase += self.scan_dir * dt_secs * 0.65;
        if self.scan_phase >= 1.0 {
            self.scan_phase = 1.0;
            self.scan_dir = -1.0;
        } else if self.scan_phase <= -1.0 {
            self.scan_phase = -1.0;
            self.scan_dir = 1.0;
        }
        let offset_yaw = self.scan_phase * self.arc.half_h_arc_deg * 0.8;
        let sweep_yaw = normalize_angle_deg(self.arc.center_yaw_deg + offset_yaw);

        EmplacementStepOutput {
            aim_angles_deg: [0.0, sweep_yaw],
            fire: false,
            dismount: false,
            dismount_reason: None,
        }
    }
}

fn normalize_angle_deg(mut deg: f32) -> f32 {
    deg %= 360.0;
    if deg < 0.0 {
        deg += 360.0;
    }
    deg
}

fn shortest_angle_delta_deg(from: f32, to: f32) -> f32 {
    let mut diff = (to - from) % 360.0;
    if diff > 180.0 {
        diff -= 360.0;
    } else if diff < -180.0 {
        diff += 360.0;
    }
    diff
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ent(pairs: &[(&str, &str)]) -> BspEntity {
        let mut properties = HashMap::new();
        for &(k, v) in pairs {
            properties.insert(k.to_owned(), v.to_owned());
        }
        BspEntity { properties }
    }

    fn base_ctx(team: BotTeam, class: BotClass) -> ClassicBotContext {
        ClassicBotContext {
            client_num: 1,
            team,
            class,
            origin: Vec3::ZERO,
            health: 100,
            max_health: 100,
            ammo_fraction: 1.0,
            carrying_goal_id: None,
            has_dynamite: true,
            has_satchel: true,
            squad_anchor: None,
            now_ms: 10_000,
        }
    }

    #[test]
    fn zero_script_discovery_synthesizes_goldrush_and_radar_style_entities() {
        let entities = vec![
            ent(&[
                ("classname", "trigger_objective_info"),
                ("target", "tank_body"),
                ("track", "Allied Tank"),
                ("spawnflags", "18"), // ALLIED_OBJECTIVE | IS_TANK
                ("origin", "200 0 0"),
            ]),
            ent(&[
                ("classname", "script_mover"),
                ("targetname", "tank_body"),
                ("scriptname", "tank"),
            ]),
            ent(&[
                ("classname", "trigger_objective_info"),
                ("target", "allied_cp"),
                ("track", "Command Post"),
                ("spawnflags", "4"), // IS_COMMANDPOST
                ("origin", "400 100 0"),
            ]),
            ent(&[
                ("classname", "func_constructible"),
                ("targetname", "allied_cp"),
            ]),
            ent(&[
                ("classname", "trigger_objective_info"),
                ("target", "main_radar"),
                ("track", "West Radar"),
                ("spawnflags", "1"), // AXIS_OBJECTIVE (Allies attack)
                ("origin", "900 300 0"),
            ]),
            ent(&[
                ("classname", "func_explosive"),
                ("targetname", "main_radar"),
                ("spawnflags", "16"), // COVERT_SATCHEL_OK
            ]),
            ent(&[
                ("classname", "team_WOLF_checkpoint"),
                ("targetname", "forward_flag"),
                ("spawnflags", "1"), // Axis starts owning it
                ("origin", "500 -200 0"),
            ]),
            ent(&[
                ("classname", "team_WOLF_objective"),
                ("description", "Allied Base"),
                ("spawnflags", "2"),
                ("origin", "-1000 0 0"),
            ]),
            ent(&[
                ("classname", "team_WOLF_objective"),
                ("description", "Forward Bunker"),
                ("spawnflags", "2"),
                ("origin", "480 -180 0"),
            ]),
            ent(&[
                ("classname", "team_CTF_redflag"),
                ("message", "Gold Crate"),
                ("origin", "1200 0 0"),
            ]),
            ent(&[
                ("classname", "trigger_flagonly_multiple"),
                ("targetname", "truck_dropoff"),
                ("spawnflags", "2"), // Allies deliver
                ("origin", "1500 0 0"),
            ]),
            ent(&[
                ("classname", "misc_mg42"),
                ("targetname", "axis_mg42"),
                ("origin", "700 400 64"),
                ("angle", "180"),
                ("harc", "60"),
            ]),
            ent(&[
                ("classname", "trigger_heal"),
                ("targetname", "health_cab"),
                ("origin", "100 100 0"),
                ("healthtotal", "25"),
            ]),
            ent(&[
                ("classname", "trigger_ammo"),
                ("targetname", "ammo_cab"),
                ("origin", "140 100 0"),
                ("ammototal", "25"),
            ]),
            ent(&[
                ("classname", "func_button"),
                ("target", "depot_gate"),
                ("origin", "300 -100 32"),
            ]),
        ];

        let map_goals = discover_classic_goals(&entities);
        assert_eq!(map_goals.spawns.len(), 2);
        assert!(
            map_goals
                .goals
                .iter()
                .any(|g| matches!(g.kind, ClassicGoalKind::EscortVehicle { .. }))
        );
        assert!(map_goals.goals.iter().any(|g| matches!(
            g.kind,
            ClassicGoalKind::BuildConstructible {
                is_command_post: true,
                ..
            }
        )));
        assert!(map_goals.goals.iter().any(|g| matches!(
            g.kind,
            ClassicGoalKind::PlantExplosive {
                covert_satchel_ok: true,
                ..
            }
        )));
        assert!(map_goals.goals.iter().any(|g| matches!(
            g.kind,
            ClassicGoalKind::CarryableFlag {
                paired_dropoff_id: Some(_),
                ..
            }
        )));
        assert!(
            map_goals
                .goals
                .iter()
                .any(|g| matches!(g.kind, ClassicGoalKind::StaticEmplacement { .. }))
        );
        assert!(map_goals.goals.iter().any(|g| matches!(
            g.kind,
            ClassicGoalKind::Cabinet {
                kind: CabinetKind::Health,
                ..
            }
        )));
        assert!(
            map_goals
                .goals
                .iter()
                .any(|g| matches!(g.kind, ClassicGoalKind::InteractiveSwitch { .. }))
        );

        // Optimal spawn selector picks Forward Bunker over distant Allied Base.
        let spawn = map_goals
            .select_optimal_spawn(BotTeam::Allies)
            .expect("allied spawn");
        assert_eq!(spawn.name, "Forward Bunker");
    }

    #[test]
    fn bot_toml_hints_augment_zero_script_goals_cleanly() {
        let toml = r#"
            # Custom hints for a community map
            [[spot]]
            name = "church_snipe"
            kind = "snipe"
            team = "axis"
            class = "covertops"
            pos = [128.0, 256.0, 96.0]
            aim = [1.0, 0.0, 0.0]
            priority = 0.95
            max_users = 1

            [[spot]]
            name = "bridge_mortar"
            kind = "mortar"
            team = "allies"
            class = "soldier"
            pos = [-512.0, 64.0, 32.0]
            priority = 0.80
        "#;
        let hints = ClassicBotHints::parse_toml(toml).expect("parse .bot.toml");
        assert_eq!(hints.spots.len(), 2);
        assert_eq!(hints.spots[0].kind, BotHintSpotKind::Snipe);
        assert_eq!(hints.spots[0].preferred_class, Some(BotClass::CovertOps));

        let mut map_goals = ClassicMapGoals::default();
        map_goals.apply_hints(&hints);
        let mut bb = TeamBlackboard::new();
        map_goals.configure_blackboard_caps(&mut bb);

        let ctx = base_ctx(BotTeam::Axis, BotClass::CovertOps);
        let decision = map_goals
            .select_goal(&ctx, &bb, ClassicGameMode::Objective)
            .expect("snipe spot decision");
        assert_eq!(decision.action, ClassicActionKind::HoldTacticalSpot);
        assert_eq!(decision.target_pos, Vec3::new(128.0, 256.0, 96.0));
    }

    #[test]
    fn carryable_lifecycle_pickup_deliver_escort_and_return() {
        let entities = vec![
            ent(&[
                ("classname", "team_CTF_redflag"),
                ("message", "Secret Docs"),
                ("origin", "100 0 0"),
            ]),
            ent(&[
                ("classname", "trigger_flagonly_multiple"),
                ("targetname", "transmitter"),
                ("spawnflags", "2"),
                ("origin", "800 0 0"),
            ]),
        ];
        let mut map_goals = discover_classic_goals(&entities);
        let bb = TeamBlackboard::new();

        // 1. Allies pick up Axis docs at home.
        let allied_ctx = base_ctx(BotTeam::Allies, BotClass::Medic);
        let pick = map_goals
            .select_goal(&allied_ctx, &bb, ClassicGameMode::Objective)
            .expect("pickup");
        assert_eq!(pick.action, ClassicActionKind::PickupCarryable);

        // 2. Carrier delivers to paired dropoff.
        let mut carrier_ctx = allied_ctx;
        carrier_ctx.carrying_goal_id = Some(pick.goal_id);
        let deliver = map_goals
            .select_goal(&carrier_ctx, &bb, ClassicGameMode::Objective)
            .expect("deliver");
        assert_eq!(deliver.action, ClassicActionKind::DeliverCarryable);
        assert_eq!(deliver.target_pos, Vec3::new(800.0, 0.0, 0.0));

        // 3. Teammate escorts carrier while Axis chases carrier.
        if let Some(goal) = map_goals.goal_mut(pick.goal_id)
            && let ClassicGoalKind::CarryableFlag { state, .. } = &mut goal.kind
        {
            *state = CarryableState::Carried {
                carrier_slot: 1,
                carrier_team: BotTeam::Allies,
                pos: Vec3::new(400.0, 0.0, 0.0),
            };
        }
        let mut teammate_ctx = base_ctx(BotTeam::Allies, BotClass::Soldier);
        teammate_ctx.client_num = 2;
        let escort = map_goals
            .select_goal(&teammate_ctx, &bb, ClassicGameMode::Objective)
            .expect("escort");
        assert_eq!(escort.action, ClassicActionKind::EscortCarrier);

        let axis_ctx = base_ctx(BotTeam::Axis, BotClass::Soldier);
        let chase = map_goals
            .select_goal(&axis_ctx, &bb, ClassicGameMode::Objective)
            .expect("chase");
        assert_eq!(chase.action, ClassicActionKind::ReturnDroppedCarryable);
    }

    #[test]
    fn engineer_defuses_hostile_dynamite_repairs_tank_and_uses_cabinets() {
        let entities = vec![
            ent(&[
                ("classname", "trigger_objective_info"),
                ("target", "tank_body"),
                ("track", "Allied Tank"),
                ("spawnflags", "18"),
                ("origin", "200 0 0"),
            ]),
            ent(&[
                ("classname", "script_mover"),
                ("targetname", "tank_body"),
                ("scriptname", "tank"),
            ]),
            ent(&[
                ("classname", "trigger_heal"),
                ("origin", "50 0 0"),
                ("healthtotal", "20"),
            ]),
        ];
        let mut map_goals = discover_classic_goals(&entities);
        let bb = TeamBlackboard::new();

        // Damaged Allied tank -> Allied Engineer repairs it.
        let tank_id = map_goals
            .goals
            .iter_mut()
            .find_map(|g| {
                if let ClassicGoalKind::EscortVehicle { damaged, .. } = &mut g.kind {
                    *damaged = true;
                    Some(g.id)
                } else {
                    None
                }
            })
            .expect("tank");
        let eng_ctx = base_ctx(BotTeam::Allies, BotClass::Engineer);
        let repair = map_goals
            .select_goal(&eng_ctx, &bb, ClassicGameMode::Stopwatch)
            .expect("repair");
        assert_eq!(repair.action, ClassicActionKind::RepairVehicle);

        // Armed hostile dynamite overrides tank repair for nearby Engineer.
        map_goals.armed_dynamite.push(ArmedDynamite {
            goal_id: tank_id,
            planter_team: BotTeam::Axis,
            pos: Vec3::new(150.0, 0.0, 0.0),
            fuse_remaining_ms: 8_000,
        });
        let defuse = map_goals
            .select_goal(&eng_ctx, &bb, ClassicGameMode::Stopwatch)
            .expect("defuse");
        assert_eq!(defuse.action, ClassicActionKind::DefuseHostileDynamite);

        // Low-health Axis Medic uses health cabinet when tank is damaged (inactive for Axis AV).
        map_goals.armed_dynamite.clear();
        let mut hurt_axis = base_ctx(BotTeam::Axis, BotClass::Medic);
        hurt_axis.health = 25;
        let cab = map_goals
            .select_goal(&hurt_axis, &bb, ClassicGameMode::Campaign)
            .expect("health cabinet");
        assert_eq!(cab.action, ClassicActionKind::UseHealthCabinet);
    }

    #[test]
    fn mg42_controller_scans_arc_manages_heat_and_dismounts_when_flanked() {
        let mut ctrl = EmplacementController::new(EmplacementArcParams {
            center_yaw_deg: 0.0,
            half_h_arc_deg: 55.0,
            min_pitch_deg: -30.0,
            max_pitch_deg: 30.0,
        });

        // Idle scan sweeps yaw within firing arc without firing.
        let idle = ctrl.step(&EmplacementStepInput {
            gunner_pos: Vec3::ZERO,
            dt_ms: 500,
            barrel_heat: 0.0,
            intact: true,
            health_fraction: 1.0,
            visible_enemies: &[],
            incoming_damage_dir: None,
        });
        assert!(!idle.fire);
        assert!(!idle.dismount);
        assert!(
            ctrl.arc
                .contains_angles(idle.aim_angles_deg[0], idle.aim_angles_deg[1])
        );

        // Enemy inside arc -> fire while barrel is cool.
        let engage = ctrl.step(&EmplacementStepInput {
            gunner_pos: Vec3::ZERO,
            dt_ms: 50,
            barrel_heat: 0.4,
            intact: true,
            health_fraction: 1.0,
            visible_enemies: &[Vec3::new(400.0, 50.0, 0.0)],
            incoming_damage_dir: None,
        });
        assert!(engage.fire);
        assert!(!engage.dismount);

        // Overheated barrel pauses firing until cooled below resume threshold.
        let hot = ctrl.step(&EmplacementStepInput {
            gunner_pos: Vec3::ZERO,
            dt_ms: 50,
            barrel_heat: 0.90,
            intact: true,
            health_fraction: 1.0,
            visible_enemies: &[Vec3::new(400.0, 50.0, 0.0)],
            incoming_damage_dir: None,
        });
        assert!(!hot.fire);
        assert!(!hot.dismount);

        // Flanked from behind (outside arc) triggers immediate dismount.
        let flanked = ctrl.step(&EmplacementStepInput {
            gunner_pos: Vec3::ZERO,
            dt_ms: 50,
            barrel_heat: 0.2,
            intact: true,
            health_fraction: 0.8,
            visible_enemies: &[],
            incoming_damage_dir: Some(Vec3::new(-1.0, 0.0, 0.0)),
        });
        assert!(flanked.dismount);
        assert_eq!(
            flanked.dismount_reason,
            Some(EmplacementDismountReason::FlankedOutsideArc)
        );
    }

    #[test]
    fn lms_mode_uses_cohesive_squad_roaming() {
        let map_goals = ClassicMapGoals {
            roam_anchors: vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(1024.0, 0.0, 0.0),
                Vec3::new(1024.0, 1024.0, 0.0),
            ],
            ..ClassicMapGoals::default()
        };
        let bb = TeamBlackboard::new();
        let mut ctx = base_ctx(BotTeam::Axis, BotClass::Soldier);
        ctx.squad_anchor = Some(Vec3::new(900.0, 0.0, 0.0));

        let regroup = map_goals
            .select_goal(&ctx, &bb, ClassicGameMode::LastManStanding)
            .expect("lms regroup");
        assert_eq!(regroup.action, ClassicActionKind::LmsSquadRoam);
        assert_eq!(regroup.target_pos, Vec3::new(900.0, 0.0, 0.0));

        // Once near squad anchor, roams across map anchors.
        ctx.origin = Vec3::new(850.0, 0.0, 0.0);
        let roam = map_goals
            .select_goal(&ctx, &bb, ClassicGameMode::LastManStanding)
            .expect("lms roam");
        assert_eq!(roam.action, ClassicActionKind::LmsSquadRoam);
        assert!(map_goals.roam_anchors.contains(&roam.target_pos));
    }
}
