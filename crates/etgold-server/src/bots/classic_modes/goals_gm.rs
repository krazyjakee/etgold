//! Bounded Omni-Bot `<map>_goals.gm` table parser populating [`ClassicMapGoals`] and
//! [`RouteTable`].
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed Z-up (`glam::Vec3`), supporting standard
//! Omni-Bot 0.7x–0.9x `_goals.gm` tactical goal tables (`CAMP`, `DEFEND`, `ATTACK`, `SNIPE`,
//! `MOBILEMG42`, `MOBILEMORTAR`, `CALLARTILLERY`, `ARTILLERY_S`, `ARTILLERY_D`, `AIRSTRIKE`,
//! `SMOKEBOMB`, `GRENADE`, `PLANTMINE`, `SWITCH`, `MOVER`, `PATROL`, `ROUTE`, plus `MapRoutes`
//! weighted flank definitions) under strict byte, token, nesting-depth, and goal count caps.

use std::collections::BTreeMap;

use etgold_bsp::EGW_HARD_COORD_BOUND;
use glam::Vec3;

use super::roles::{BotRoleMask, DEFAULT_ROLE_PRIORITY_BONUS};
use super::routes::{
    MAX_ROUTE_BRANCHES_PER_NODE, MAX_ROUTE_NODES, RouteBranch, RouteNode, RouteTable,
};
use super::types::{
    ClassicGoal, ClassicGoalKind, ClassicMapGoals, DEFAULT_GOAL_RADIUS, GoalProperties, GoalStance,
    GoalTeamMask, MAX_GOAL_USE_POINTS, SwitchMode,
};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::bots::scheduler::{GoalSlotCaps, blackboard_goal_id};

/// Hard upper bound on a `_goals.gm` script file in bytes (4 MiB).
pub const MAX_GOALS_GM_BYTES: usize = 4 * 1024 * 1024;
/// Maximum lexer tokens accepted from one `_goals.gm` file.
pub const MAX_GM_TOKENS: usize = 250_000;
/// Maximum nested `{ ... }` table depth allowed while parsing `_goals.gm`.
pub const MAX_GM_NESTING_DEPTH: usize = 24;
/// Maximum goal entries imported from one `_goals.gm` file.
pub const MAX_GM_GOALS: usize = 1_024;
/// Maximum `AimVectors` entries imported per goal.
pub const MAX_GM_AIM_VECTORS: usize = 16;

/// Errors returned while parsing an Omni-Bot `<map>_goals.gm` file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GoalsGmError {
    /// Input exceeded [`MAX_GOALS_GM_BYTES`].
    #[error("_goals.gm size {actual} exceeds maximum of {max} bytes")]
    TooLarge { actual: usize, max: usize },
    /// Lexer token count exceeded [`MAX_GM_TOKENS`].
    #[error("_goals.gm token count exceeds maximum ({MAX_GM_TOKENS})")]
    TooManyTokens,
    /// Table nesting depth exceeded [`MAX_GM_NESTING_DEPTH`].
    #[error("_goals.gm table nesting depth exceeds maximum ({MAX_GM_NESTING_DEPTH})")]
    NestingTooDeep,
    /// Syntax error in a table or expression.
    #[error("_goals.gm parse error: {0}")]
    Syntax(String),
}

/// Supported Omni-Bot MapGoal types parsed from `<map>_goals.gm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OmniBotGoalType {
    Build,
    Plant,
    Checkpoint,
    Escort,
    Flag,
    CapPoint,
    Camp,
    Defend,
    Attack,
    Snipe,
    MobileMg42,
    MobileMortar,
    CallArtillery,
    ArtilleryStatic,
    ArtilleryDynamic,
    Airstrike,
    SmokeBomb,
    Grenade,
    PlantMine,
    Switch,
    Mover,
    Patrol,
    Route,
    Satchel,
    Tripmine,
    Mount,
}

impl OmniBotGoalType {
    /// Parse an explicit `GoalType = "..."` token or infer from a goal entry key prefix.
    #[must_use]
    pub fn parse_type_or_prefix(token: &str) -> Option<Self> {
        let upper = token.trim().to_ascii_uppercase();
        match upper.as_str() {
            "ESCORT" => return Some(Self::Escort),
            "FLAG" => return Some(Self::Flag),
            "CAPPOINT" => return Some(Self::CapPoint),
            "BUILD" => return Some(Self::Build),
            "PLANT" => return Some(Self::Plant),
            "CHECKPOINT" => return Some(Self::Checkpoint),
            "CAMP" => return Some(Self::Camp),
            "DEFEND" => return Some(Self::Defend),
            "ATTACK" => return Some(Self::Attack),
            "SNIPE" => return Some(Self::Snipe),
            "MOBILEMG42" => return Some(Self::MobileMg42),
            "MOBILEMORTAR" => return Some(Self::MobileMortar),
            "CALLARTILLERY" => return Some(Self::CallArtillery),
            "ARTILLERY_S" => return Some(Self::ArtilleryStatic),
            "ARTILLERY_D" => return Some(Self::ArtilleryDynamic),
            "AIRSTRIKE" => return Some(Self::Airstrike),
            "SMOKEBOMB" => return Some(Self::SmokeBomb),
            "GRENADE" => return Some(Self::Grenade),
            "PLANTMINE" => return Some(Self::PlantMine),
            "SWITCH" => return Some(Self::Switch),
            "MOVER" | "RIDE" => return Some(Self::Mover),
            "PATROL" => return Some(Self::Patrol),
            "ROUTE" => return Some(Self::Route),
            "SATCHEL" => return Some(Self::Satchel),
            "TRIPMINE" => return Some(Self::Tripmine),
            "MOUNT" => return Some(Self::Mount),
            _ => {}
        }

        const PREFIXES: &[(&str, OmniBotGoalType)] = &[
            ("ARTILLERY_S_", OmniBotGoalType::ArtilleryStatic),
            ("ARTILLERY_D_", OmniBotGoalType::ArtilleryDynamic),
            ("CALLARTILLERY_", OmniBotGoalType::CallArtillery),
            ("MOBILEMORTAR_", OmniBotGoalType::MobileMortar),
            ("MOBILEMG42_", OmniBotGoalType::MobileMg42),
            ("SMOKEBOMB_", OmniBotGoalType::SmokeBomb),
            ("AIRSTRIKE_", OmniBotGoalType::Airstrike),
            ("PLANTMINE_", OmniBotGoalType::PlantMine),
            ("TRIPMINE_", OmniBotGoalType::Tripmine),
            ("GRENADE_", OmniBotGoalType::Grenade),
            ("SATCHEL_", OmniBotGoalType::Satchel),
            ("DEFEND_", OmniBotGoalType::Defend),
            ("ATTACK_", OmniBotGoalType::Attack),
            ("PATROL_", OmniBotGoalType::Patrol),
            ("SWITCH_", OmniBotGoalType::Switch),
            ("SNIPE_", OmniBotGoalType::Snipe),
            ("MOVER_", OmniBotGoalType::Mover),
            ("MOUNT_", OmniBotGoalType::Mount),
            ("ROUTE_", OmniBotGoalType::Route),
            ("RIDE_", OmniBotGoalType::Mover),
            ("ESCORT_", OmniBotGoalType::Escort),
            ("FLAG_", OmniBotGoalType::Flag),
            ("CAPPOINT_", OmniBotGoalType::CapPoint),
            ("BUILD_", OmniBotGoalType::Build),
            ("PLANT_", OmniBotGoalType::Plant),
            ("CHECKPOINT_", OmniBotGoalType::Checkpoint),
            ("CAMP_", OmniBotGoalType::Camp),
        ];
        for &(prefix, kind) in PREFIXES {
            if upper.starts_with(prefix) {
                return Some(kind);
            }
        }
        None
    }
}

/// Single parsed Omni-Bot goal record from `<map>_goals.gm`.
#[derive(Debug, Clone, PartialEq)]
pub struct GmGoalEntry {
    pub name: String,
    pub goal_type: OmniBotGoalType,
    pub tag_name: Option<String>,
    pub group_name: Option<String>,
    pub position: Vec3,
    pub radius: f32,
    pub aim_vectors: Vec<Vec3>,
    pub use_points: Vec<Vec3>,
    pub stance: GoalStance,
    pub min_camp_time_s: f32,
    pub max_camp_time_s: f32,
    pub role_mask: BotRoleMask,
    pub role_priority_bonus: f32,
    pub team_mask: GoalTeamMask,
    pub priority: Option<f32>,
    pub max_users: Option<usize>,
    pub enabled: bool,
    pub target_pos: Option<Vec3>,
    pub target_name: Option<String>,
    pub prime_ms: u32,
    pub board_pos: Option<Vec3>,
    pub exit_pos: Option<Vec3>,
    pub patrol_waypoints: Vec<Vec3>,
    pub max_mines: u32,
}

/// Single weighted branch parsed from an Omni-Bot `MapRoutes` table.
#[derive(Debug, Clone, PartialEq)]
pub struct GmRouteBranchDef {
    pub node_name: String,
    pub weight: f32,
    pub children: Vec<GmRouteBranchDef>,
}

/// Complete parsed contents of an Omni-Bot `<map>_goals.gm` file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedGoalsGm {
    pub map_name: Option<String>,
    pub goals: Vec<GmGoalEntry>,
    pub routes: Vec<RouteNode>,
    pub map_routes: BTreeMap<String, Vec<GmRouteBranchDef>>,
}

/// Summary counts returned by [`apply_goals_gm`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GoalsGmApplyReport {
    pub imported_goals: usize,
    pub updated_goals: usize,
    pub imported_route_nodes: usize,
    pub imported_route_branches: usize,
}

/// Parse an Omni-Bot `<map>_goals.gm` text payload with strict memory, token, and depth bounds.
pub fn parse_goals_gm(input: &str) -> Result<ParsedGoalsGm, GoalsGmError> {
    if input.len() > MAX_GOALS_GM_BYTES {
        return Err(GoalsGmError::TooLarge {
            actual: input.len(),
            max: MAX_GOALS_GM_BYTES,
        });
    }
    let tokens = tokenize_gm(input)?;
    let mut parser = GmParser::new(&tokens);
    let mut parsed = ParsedGoalsGm::default();

    while !parser.is_eof() {
        // Skip top-level `global` keyword and semicolons.
        if parser.eat_ident_ci("global") || parser.eat_punct(';') {
            continue;
        }
        // Look for `<ident> = { ... }` or bare top-level `{ ... }`.
        if parser.peek_punct('{') {
            let table = parser.parse_table(0)?;
            extract_top_level_table(&table, &mut parsed);
            let _ = parser.eat_punct(';');
            continue;
        }
        if let Some(ident) = parser.take_ident() {
            if parser.eat_punct('=') && parser.peek_punct('{') {
                let table = parser.parse_table(0)?;
                if ident.eq_ignore_ascii_case("MapRoutes") {
                    extract_map_routes_table(&table, &mut parsed.map_routes);
                } else {
                    extract_top_level_table(&table, &mut parsed);
                }
                let _ = parser.eat_punct(';');
                continue;
            }
            // Skip any non-table top-level statement safely.
            parser.skip_to_statement_end();
        } else {
            parser.advance();
        }
    }

    Ok(parsed)
}

/// Merge parsed Omni-Bot `_goals.gm` goals and routes into [`ClassicMapGoals`].
pub fn apply_goals_gm(
    map_goals: &mut ClassicMapGoals,
    parsed: &ParsedGoalsGm,
) -> GoalsGmApplyReport {
    let mut report = GoalsGmApplyReport::default();

    // 1. Register `ROUTE_*` nodes into `RouteTable`.
    for node in &parsed.routes {
        if map_goals.routes.add_node(node.clone()) {
            report.imported_route_nodes += 1;
        }
    }

    // 2. Register `MapRoutes` weighted branches and nested sub-routes.
    for (goal_key, branches) in &parsed.map_routes {
        for b in branches.iter().take(MAX_ROUTE_BRANCHES_PER_NODE) {
            map_goals
                .routes
                .add_goal_branch(goal_key.clone(), RouteBranch::new(&b.node_name, b.weight));
            report.imported_route_branches += 1;
            register_sub_branches(
                &mut map_goals.routes,
                &b.node_name,
                &b.children,
                &mut report,
            );
        }
    }

    // 3. Collect artillery target goal IDs first so `CALLARTILLERY` entries link cleanly.
    let mut artillery_targets: Vec<(u64, GoalTeamMask)> = Vec::new();
    for entry in &parsed.goals {
        if matches!(
            entry.goal_type,
            OmniBotGoalType::ArtilleryStatic | OmniBotGoalType::ArtilleryDynamic
        ) {
            let id = blackboard_goal_id(&format!("gm:{}", entry.name));
            artillery_targets.push((id, entry.team_mask));
        }
    }

    // 4. Convert every parsed goal into ETGold's native `ClassicGoalKind` + `GoalProperties`.
    for entry in &parsed.goals {
        if entry.goal_type == OmniBotGoalType::Route {
            continue;
        }
        let goal = build_classic_goal_from_gm(entry, &artillery_targets);
        map_goals.roam_anchors.push(goal.pos);

        if let Some(existing) = map_goals
            .goals
            .iter_mut()
            .find(|g| g.name.eq_ignore_ascii_case(&goal.name))
        {
            *existing = goal;
            report.updated_goals += 1;
        } else {
            map_goals.goals.push(goal);
            report.imported_goals += 1;
        }
    }

    let zones: Vec<_> = map_goals
        .goals
        .iter()
        .filter_map(|g| {
            if let ClassicGoalKind::FlagDropoff { delivery_team } = g.kind {
                Some((g.id, delivery_team, g.pos))
            } else {
                None
            }
        })
        .collect();
    for g in &mut map_goals.goals {
        if let ClassicGoalKind::CarryableFlag {
            owner_team,
            paired_dropoff_id,
            ..
        } = &mut g.kind
            && let Some(team) = owner_team.opposite()
            && paired_dropoff_id.is_none()
        {
            *paired_dropoff_id = zones
                .iter()
                .filter(|(_, mask, _)| mask.includes(team))
                .min_by(|a, b| {
                    a.2.distance_squared(g.pos)
                        .total_cmp(&b.2.distance_squared(g.pos))
                })
                .map(|z| z.0);
        }
    }
    report
}

fn register_sub_branches(
    routes: &mut RouteTable,
    parent_node: &str,
    children: &[GmRouteBranchDef],
    report: &mut GoalsGmApplyReport,
) {
    for child in children.iter().take(MAX_ROUTE_BRANCHES_PER_NODE) {
        if routes.add_sub_route(
            parent_node,
            RouteBranch::new(&child.node_name, child.weight),
        ) {
            report.imported_route_branches += 1;
        }
        register_sub_branches(routes, &child.node_name, &child.children, report);
    }
}

fn build_classic_goal_from_gm(
    entry: &GmGoalEntry,
    artillery_targets: &[(u64, GoalTeamMask)],
) -> ClassicGoal {
    let id = blackboard_goal_id(&format!("gm:{}", entry.name));
    let team_mask = entry.team_mask;
    let default_prio = match entry.goal_type {
        OmniBotGoalType::Checkpoint => 0.70,
        OmniBotGoalType::Plant => 0.80,
        OmniBotGoalType::Build
        | OmniBotGoalType::Flag
        | OmniBotGoalType::CapPoint
        | OmniBotGoalType::Escort => 0.9,
        OmniBotGoalType::Attack | OmniBotGoalType::Defend => 0.70,
        OmniBotGoalType::CallArtillery | OmniBotGoalType::Airstrike => 0.68,
        OmniBotGoalType::MobileMg42 | OmniBotGoalType::MobileMortar => 0.65,
        OmniBotGoalType::PlantMine | OmniBotGoalType::SmokeBomb | OmniBotGoalType::Grenade => 0.62,
        OmniBotGoalType::Switch | OmniBotGoalType::Mover => 0.72,
        OmniBotGoalType::Snipe | OmniBotGoalType::Camp | OmniBotGoalType::Patrol => 0.55,
        OmniBotGoalType::ArtilleryStatic | OmniBotGoalType::ArtilleryDynamic => 0.40,
        OmniBotGoalType::Satchel | OmniBotGoalType::Tripmine | OmniBotGoalType::Mount => 0.65,
        OmniBotGoalType::Route => 0.30,
    };
    let base_priority = entry.priority.unwrap_or(default_prio).clamp(0.05, 2.0);
    let max_users = entry.max_users.unwrap_or(1).clamp(1, 16);

    let mut props = GoalProperties {
        aim_vectors: entry.aim_vectors.clone(),
        stance: entry.stance,
        min_camp_time_ms: secs_to_ms(entry.min_camp_time_s),
        max_camp_time_ms: secs_to_ms(entry.max_camp_time_s),
        use_points: entry.use_points.clone(),
        radius: entry.radius.clamp(8.0, 1_024.0),
        role_mask: entry.role_mask,
        role_priority_bonus: entry.role_priority_bonus.clamp(0.0, 1.5),
        team_available: [
            team_mask.includes(BotTeam::Axis),
            team_mask.includes(BotTeam::Allies),
        ],
        ..GoalProperties::default()
    };

    let kind = match entry.goal_type {
        OmniBotGoalType::Flag => ClassicGoalKind::CarryableFlag {
            owner_team: if team_mask == GoalTeamMask::AxisOnly {
                BotTeam::Allies
            } else {
                BotTeam::Axis
            },
            home_pos: entry.position,
            state: crate::bots::classic_modes::CarryableState::AtHome,
            paired_dropoff_id: None,
        },
        OmniBotGoalType::CapPoint => ClassicGoalKind::FlagDropoff {
            delivery_team: team_mask,
        },
        OmniBotGoalType::Escort => ClassicGoalKind::EscortVehicle {
            escort_team: if team_mask == GoalTeamMask::AxisOnly {
                BotTeam::Axis
            } else {
                BotTeam::Allies
            },
            damaged: false,
            has_turret: false,
            escort_radius: crate::bots::classic_modes::DEFAULT_VEHICLE_ESCORT_RADIUS,
            gunner_slot: None,
            at_destination: false,
        },
        OmniBotGoalType::Build => ClassicGoalKind::BuildConstructible {
            owner_team: team_mask,
            is_command_post: false,
            is_mg_nest: false,
            built: false,
            destructible_when_built: false,
        },
        OmniBotGoalType::Plant => ClassicGoalKind::PlantExplosive {
            attacker_team: team_mask,
            covert_satchel_ok: false,
            destroyed: false,
        },
        OmniBotGoalType::Checkpoint => ClassicGoalKind::CheckpointFlag {
            owner: None,
            locked: false,
        },
        OmniBotGoalType::Camp => ClassicGoalKind::Camp { team_mask },
        OmniBotGoalType::Defend => ClassicGoalKind::Defend { team_mask },
        OmniBotGoalType::Attack => ClassicGoalKind::Attack { team_mask },
        OmniBotGoalType::Snipe => {
            props.class_allowlist = vec![BotClass::CovertOps];
            ClassicGoalKind::Snipe { team_mask }
        }
        OmniBotGoalType::MobileMg42 => {
            props.class_allowlist = vec![BotClass::Soldier];
            ClassicGoalKind::MobileMg42 { team_mask }
        }
        OmniBotGoalType::MobileMortar => {
            props.class_allowlist = vec![BotClass::Soldier];
            ClassicGoalKind::MobileMortar {
                team_mask,
                target_vectors: entry.aim_vectors.clone(),
            }
        }
        OmniBotGoalType::CallArtillery => {
            props.class_allowlist = vec![BotClass::FieldOps];
            let target_goal_ids = artillery_targets
                .iter()
                .filter(|(_, tm)| {
                    *tm == GoalTeamMask::Both || team_mask == GoalTeamMask::Both || *tm == team_mask
                })
                .map(|&(tid, _)| tid)
                .collect();
            ClassicGoalKind::CallArtillery {
                team_mask,
                target_goal_ids,
            }
        }
        OmniBotGoalType::ArtilleryStatic => ClassicGoalKind::ArtilleryTarget {
            team_mask,
            dynamic: false,
        },
        OmniBotGoalType::ArtilleryDynamic => ClassicGoalKind::ArtilleryTarget {
            team_mask,
            dynamic: true,
        },
        OmniBotGoalType::Airstrike => {
            props.class_allowlist = vec![BotClass::FieldOps];
            ClassicGoalKind::Airstrike { team_mask }
        }
        OmniBotGoalType::SmokeBomb => {
            props.class_allowlist = vec![BotClass::CovertOps];
            ClassicGoalKind::SmokeBomb { team_mask }
        }
        OmniBotGoalType::Grenade => {
            let target_pos = entry.target_pos.unwrap_or_else(|| {
                entry
                    .aim_vectors
                    .first()
                    .copied()
                    .map_or(entry.position + Vec3::X * 256.0, |d| {
                        entry.position + d * 256.0
                    })
            });
            ClassicGoalKind::Grenade {
                team_mask,
                target_pos,
                prime_ms: entry.prime_ms,
            }
        }
        OmniBotGoalType::PlantMine => {
            props.class_allowlist = vec![BotClass::Engineer];
            ClassicGoalKind::PlantMine {
                team_mask,
                mine_radius: entry.radius.clamp(24.0, 512.0),
                max_mines: entry.max_mines.clamp(1, 10),
                planted_mines: 0,
            }
        }
        OmniBotGoalType::Switch => {
            let target = entry
                .target_name
                .clone()
                .or_else(|| entry.tag_name.clone())
                .unwrap_or_else(|| entry.name.clone());
            let lower = target.to_ascii_lowercase();
            let is_tram_or_lift =
                lower.contains("tram") || lower.contains("lift") || lower.contains("elev");
            ClassicGoalKind::InteractiveSwitch {
                target,
                is_tram_or_lift,
                team_mask,
                ready: true,
                mode: SwitchMode::OneShot,
            }
        }
        OmniBotGoalType::Mover => ClassicGoalKind::MoverRide {
            team_mask,
            board_pos: entry.board_pos.unwrap_or(entry.position),
            exit_pos: entry.exit_pos.unwrap_or(entry.position),
            moving: false,
            boardable: true,
        },
        OmniBotGoalType::Patrol => {
            let waypoints = if entry.patrol_waypoints.is_empty() {
                vec![entry.position]
            } else {
                entry.patrol_waypoints.clone()
            };
            ClassicGoalKind::Patrol {
                team_mask,
                waypoints,
            }
        }
        OmniBotGoalType::Satchel => {
            props.class_allowlist = vec![BotClass::CovertOps];
            ClassicGoalKind::Satchel {
                team_mask,
                target_pos: entry.target_pos.unwrap_or(entry.position),
                detonated: false,
            }
        }
        OmniBotGoalType::Tripmine => {
            props.class_allowlist = vec![BotClass::Engineer];
            ClassicGoalKind::Tripmine {
                team_mask,
                armed: false,
            }
        }
        OmniBotGoalType::Mount => ClassicGoalKind::Mount {
            team_mask,
            vehicle_goal_id: None,
            occupied_by: None,
        },
        OmniBotGoalType::Route => ClassicGoalKind::Camp { team_mask },
    };

    let mut goal = ClassicGoal::new(
        id,
        entry.name.clone(),
        entry.position,
        base_priority,
        GoalSlotCaps::new(max_users, max_users),
        kind,
    );
    goal.active = entry.enabled;
    goal.props = props;
    goal
}

fn secs_to_ms(secs: f32) -> u32 {
    if !secs.is_finite() || secs <= 0.0 {
        return 0;
    }
    (secs * 1_000.0).round().clamp(0.0, 120_000.0) as u32
}

// --- Lightweight GameMonkey table AST & bounded recursive-descent parser ---

#[derive(Debug, Clone)]
enum GmValue {
    Number(f32),
    String(String),
    Ident(String),
    Vec3(Vec3),
    Table(GmTable),
}

#[derive(Debug, Clone, Default)]
struct GmTable {
    named: Vec<(String, GmValue)>,
    positional: Vec<GmValue>,
}

impl GmTable {
    fn get_ci(&self, key: &str) -> Option<&GmValue> {
        self.named
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    fn all_values(&self) -> impl Iterator<Item = &GmValue> {
        self.positional
            .iter()
            .chain(self.named.iter().map(|(_, v)| v))
    }
}

fn extract_top_level_table(table: &GmTable, out: &mut ParsedGoalsGm) {
    if let Some(GmValue::String(name)) = table.get_ci("MapName") {
        out.map_name = Some(name.clone());
    }
    for (key, val) in &table.named {
        let GmValue::Table(sub) = val else {
            continue;
        };
        if key.eq_ignore_ascii_case("MapRoutes") {
            extract_map_routes_table(sub, &mut out.map_routes);
            continue;
        }
        let goal_type = sub
            .get_ci("GoalType")
            .and_then(gm_val_as_str)
            .and_then(OmniBotGoalType::parse_type_or_prefix)
            .or_else(|| OmniBotGoalType::parse_type_or_prefix(key));
        let Some(goal_type) = goal_type else {
            continue;
        };
        let Some(position) = sub.get_ci("Position").and_then(gm_val_as_vec3) else {
            continue;
        };
        if !is_valid_coord_vec3(position) {
            continue;
        }
        let radius = sub
            .get_ci("Radius")
            .and_then(gm_val_as_f32)
            .filter(|r| r.is_finite() && *r > 0.0)
            .unwrap_or(DEFAULT_GOAL_RADIUS);

        if goal_type == OmniBotGoalType::Route {
            if out.routes.len() < MAX_ROUTE_NODES {
                out.routes
                    .push(RouteNode::new(key.clone(), position).with_radius(radius));
            }
            continue;
        }

        if out.goals.len() >= MAX_GM_GOALS {
            continue;
        }

        let tag_name = sub
            .get_ci("TagName")
            .and_then(gm_val_as_str)
            .map(str::to_owned);
        let group_name = sub
            .get_ci("GroupName")
            .and_then(gm_val_as_str)
            .map(str::to_owned);
        let aim_vectors = sub
            .get_ci("AimVectors")
            .map(extract_normalized_vec3_list)
            .unwrap_or_default();
        let use_points = sub
            .get_ci("UsePoints")
            .map(|v| extract_vec3_list(v, MAX_GOAL_USE_POINTS))
            .unwrap_or_default();
        let stance = sub
            .get_ci("Stance")
            .and_then(gm_val_as_str)
            .and_then(GoalStance::parse)
            .unwrap_or(GoalStance::Stand);
        let min_camp_time_s = sub
            .get_ci("MinCampTime")
            .and_then(gm_val_as_f32)
            .unwrap_or(0.0);
        let max_camp_time_s = sub
            .get_ci("MaxCampTime")
            .and_then(gm_val_as_f32)
            .unwrap_or(0.0);
        let role_priority_bonus = sub
            .get_ci("RolePriorityBonus")
            .and_then(gm_val_as_f32)
            .unwrap_or(DEFAULT_ROLE_PRIORITY_BONUS);
        let role_mask = sub
            .get_ci("Roles")
            .or_else(|| sub.get_ci("Role"))
            .map(extract_role_mask)
            .unwrap_or(BotRoleMask::NONE);
        let team_mask = sub
            .get_ci("Team")
            .or_else(|| sub.get_ci("Teams"))
            .and_then(extract_team_mask)
            .or_else(|| {
                // TeamAvailability is a bit mask (1 << team), unlike Team.
                match sub.get_ci("TeamAvailability").and_then(gm_val_as_f32)? as u32 & 6 {
                    2 => Some(GoalTeamMask::AxisOnly),
                    4 => Some(GoalTeamMask::AlliesOnly),
                    6 => Some(GoalTeamMask::Both),
                    _ => None,
                }
            })
            .unwrap_or_else(|| infer_team_from_name(key, group_name.as_deref()));
        let priority = sub.get_ci("Priority").and_then(gm_val_as_f32);
        let max_users = sub
            .get_ci("MaxUsers")
            .and_then(gm_val_as_f32)
            .map(|v| v.round().clamp(1.0, 16.0) as usize);
        let enabled = sub
            .get_ci("Disabled")
            .and_then(gm_val_as_bool)
            .is_none_or(|disabled| !disabled)
            && sub
                .get_ci("Enabled")
                .and_then(gm_val_as_bool)
                .unwrap_or(true);
        let target_pos = sub
            .get_ci("Target")
            .or_else(|| sub.get_ci("TargetPosition"))
            .and_then(gm_val_as_vec3)
            .filter(|&v| is_valid_coord_vec3(v));
        let target_name = sub
            .get_ci("TargetName")
            .or_else(|| sub.get_ci("EntityName"))
            .and_then(gm_val_as_str)
            .map(str::to_owned);
        let prime_ms = sub
            .get_ci("PrimeGrenade")
            .and_then(gm_val_as_f32)
            .map_or(0, secs_to_ms);
        let board_pos = sub
            .get_ci("BoardPosition")
            .and_then(gm_val_as_vec3)
            .filter(|&v| is_valid_coord_vec3(v));
        let exit_pos = sub
            .get_ci("ExitPosition")
            .and_then(gm_val_as_vec3)
            .filter(|&v| is_valid_coord_vec3(v));
        let patrol_waypoints = sub
            .get_ci("Waypoints")
            .or_else(|| sub.get_ci("PatrolPoints"))
            .map(|v| extract_vec3_list(v, 32))
            .unwrap_or_default();
        let max_mines = sub
            .get_ci("MaxMines")
            .and_then(gm_val_as_f32)
            .map_or(3, |v| v.round().clamp(1.0, 10.0) as u32);

        out.goals.push(GmGoalEntry {
            name: key.clone(),
            goal_type,
            tag_name,
            group_name,
            position,
            radius,
            aim_vectors,
            use_points,
            stance,
            min_camp_time_s,
            max_camp_time_s,
            role_mask,
            role_priority_bonus,
            team_mask,
            priority,
            max_users,
            enabled,
            target_pos,
            target_name,
            prime_ms,
            board_pos,
            exit_pos,
            patrol_waypoints,
            max_mines,
        });
    }
}

fn extract_map_routes_table(table: &GmTable, out: &mut BTreeMap<String, Vec<GmRouteBranchDef>>) {
    for (goal_name, val) in &table.named {
        let GmValue::Table(route_tbl) = val else {
            continue;
        };
        let branches = extract_route_branches(route_tbl, 0);
        if !branches.is_empty() {
            out.insert(goal_name.clone(), branches);
        }
    }
}

fn extract_route_branches(table: &GmTable, depth: usize) -> Vec<GmRouteBranchDef> {
    if depth >= 8 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (key, val) in &table.named {
        if key.eq_ignore_ascii_case("Weight") {
            continue;
        }
        if out.len() >= MAX_ROUTE_BRANCHES_PER_NODE {
            break;
        }
        if let GmValue::Table(sub) = val {
            let weight = sub
                .get_ci("Weight")
                .and_then(gm_val_as_f32)
                .filter(|w| w.is_finite() && *w > 0.0)
                .unwrap_or(1.0);
            let children = extract_route_branches(sub, depth + 1);
            out.push(GmRouteBranchDef {
                node_name: key.clone(),
                weight,
                children,
            });
        }
    }
    out
}

fn gm_val_as_str(v: &GmValue) -> Option<&str> {
    match v {
        GmValue::String(s) | GmValue::Ident(s) => Some(s.as_str()),
        _ => None,
    }
}

fn gm_val_as_f32(v: &GmValue) -> Option<f32> {
    match v {
        GmValue::Number(n) if n.is_finite() => Some(*n),
        _ => None,
    }
}

fn gm_val_as_bool(v: &GmValue) -> Option<bool> {
    match v {
        GmValue::Number(n) => Some(*n != 0.0),
        GmValue::Ident(s) | GmValue::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn gm_val_as_vec3(v: &GmValue) -> Option<Vec3> {
    match v {
        GmValue::Vec3(vec) if vec.is_finite() => Some(*vec),
        GmValue::Table(tbl) if tbl.positional.len() == 3 => {
            let x = gm_val_as_f32(&tbl.positional[0])?;
            let y = gm_val_as_f32(&tbl.positional[1])?;
            let z = gm_val_as_f32(&tbl.positional[2])?;
            Some(Vec3::new(x, y, z))
        }
        _ => None,
    }
}

fn extract_vec3_list(val: &GmValue, max_items: usize) -> Vec<Vec3> {
    let mut out = Vec::new();
    match val {
        GmValue::Vec3(v) if is_valid_coord_vec3(*v) => out.push(*v),
        GmValue::Table(tbl) => {
            for item in tbl.all_values() {
                if out.len() >= max_items {
                    break;
                }
                if let Some(v) = gm_val_as_vec3(item)
                    && is_valid_coord_vec3(v)
                {
                    out.push(v);
                }
            }
        }
        _ => {}
    }
    out
}

fn extract_normalized_vec3_list(val: &GmValue) -> Vec<Vec3> {
    extract_vec3_list(val, MAX_GM_AIM_VECTORS)
        .into_iter()
        .filter(|v| v.length_squared() > 1e-6)
        .map(Vec3::normalize)
        .collect()
}

fn extract_role_mask(val: &GmValue) -> BotRoleMask {
    let mut mask = BotRoleMask::NONE;
    match val {
        GmValue::Ident(s) | GmValue::String(s) => {
            if let Some(r) = BotRoleMask::parse(s) {
                mask |= r;
            }
        }
        GmValue::Table(tbl) => {
            for item in tbl.all_values() {
                if let Some(s) = gm_val_as_str(item)
                    && let Some(r) = BotRoleMask::parse(s)
                {
                    mask |= r;
                }
            }
        }
        _ => {}
    }
    mask
}

fn extract_team_mask(val: &GmValue) -> Option<GoalTeamMask> {
    let parse_one = |v: &GmValue| -> Option<(bool, bool)> {
        match v {
            GmValue::Number(n) => {
                let i = n.round() as i32;
                match i {
                    1 => Some((true, false)),
                    2 => Some((false, true)),
                    _ => None,
                }
            }
            GmValue::Ident(s) | GmValue::String(s) => {
                let lower = s.trim().to_ascii_lowercase();
                let clean = lower.strip_prefix("team.").unwrap_or(&lower);
                match clean {
                    "axis" | "1" | "r" | "red" => Some((true, false)),
                    "allies" | "allied" | "2" | "b" | "blue" => Some((false, true)),
                    "both" | "all" => Some((true, true)),
                    _ => None,
                }
            }
            _ => None,
        }
    };

    match val {
        GmValue::Table(tbl) => {
            let mut axis = false;
            let mut allies = false;
            for item in tbl.all_values() {
                if let Some((ax, al)) = parse_one(item) {
                    axis |= ax;
                    allies |= al;
                }
            }
            match (axis, allies) {
                (true, true) => Some(GoalTeamMask::Both),
                (true, false) => Some(GoalTeamMask::AxisOnly),
                (false, true) => Some(GoalTeamMask::AlliesOnly),
                (false, false) => None,
            }
        }
        other => match parse_one(other)? {
            (true, true) => Some(GoalTeamMask::Both),
            (true, false) => Some(GoalTeamMask::AxisOnly),
            (false, true) => Some(GoalTeamMask::AlliesOnly),
            (false, false) => None,
        },
    }
}

fn infer_team_from_name(name: &str, group: Option<&str>) -> GoalTeamMask {
    let check = |s: &str| -> Option<GoalTeamMask> {
        let lower = s.to_ascii_lowercase();
        let has_axis = lower.contains("axis");
        let has_allies = lower.contains("allies") || lower.contains("allied");
        match (has_axis, has_allies) {
            (true, false) => Some(GoalTeamMask::AxisOnly),
            (false, true) => Some(GoalTeamMask::AlliesOnly),
            _ => None,
        }
    };
    check(name)
        .or_else(|| group.and_then(check))
        .unwrap_or(GoalTeamMask::Both)
}

fn is_valid_coord_vec3(v: Vec3) -> bool {
    v.is_finite()
        && v.x.abs() <= EGW_HARD_COORD_BOUND
        && v.y.abs() <= EGW_HARD_COORD_BOUND
        && v.z.abs() <= EGW_HARD_COORD_BOUND
}

// --- Lexer & bounded recursive-descent parser ---

#[derive(Debug, Clone, PartialEq)]
enum GmToken {
    Ident(String),
    String(String),
    Number(f32),
    Punct(char),
}

fn tokenize_gm(input: &str) -> Result<Vec<GmToken>, GoalsGmError> {
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let mut tokens = Vec::new();

    while pos < bytes.len() {
        let b = bytes[pos];
        if b.is_ascii_whitespace() || b == 0 {
            pos += 1;
            continue;
        }
        // Line comment `// ...`
        if b == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'/' {
            pos += 2;
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'*' {
            pos += 2;
            while pos + 1 < bytes.len() && !(bytes[pos] == b'*' && bytes[pos + 1] == b'/') {
                pos += 1;
            }
            pos = (pos + 2).min(bytes.len());
            continue;
        }
        if tokens.len() >= MAX_GM_TOKENS {
            return Err(GoalsGmError::TooManyTokens);
        }

        if b == b'"' {
            pos += 1;
            let mut s = String::new();
            while pos < bytes.len() {
                let c = bytes[pos];
                if c == b'\\' && pos + 1 < bytes.len() {
                    pos += 1;
                    let esc = match bytes[pos] {
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        other => other as char,
                    };
                    if s.len() < 512 {
                        s.push(esc);
                    }
                    pos += 1;
                    continue;
                }
                if c == b'"' {
                    pos += 1;
                    break;
                }
                if s.len() < 512 {
                    s.push(c as char);
                }
                pos += 1;
            }
            tokens.push(GmToken::String(s));
            continue;
        }

        if b.is_ascii_digit()
            || ((b == b'-' || b == b'+')
                && pos + 1 < bytes.len()
                && (bytes[pos + 1].is_ascii_digit() || bytes[pos + 1] == b'.'))
            || (b == b'.' && pos + 1 < bytes.len() && bytes[pos + 1].is_ascii_digit())
        {
            let start = pos;
            pos += 1;
            while pos < bytes.len() {
                let c = bytes[pos];
                let is_exp_sign = (c == b'+' || c == b'-')
                    && matches!(bytes.get(pos.saturating_sub(1)), Some(b'e' | b'E'));
                if c.is_ascii_digit() || c == b'.' || c == b'e' || c == b'E' || is_exp_sign {
                    pos += 1;
                } else {
                    break;
                }
            }
            let slice = &input[start..pos];
            if let Ok(num) = slice.parse::<f32>()
                && num.is_finite()
            {
                tokens.push(GmToken::Number(num));
            }
            continue;
        }

        if b.is_ascii_alphabetic() || b == b'_' {
            let start = pos;
            pos += 1;
            while pos < bytes.len() {
                let c = bytes[pos];
                if c.is_ascii_alphanumeric() || c == b'_' || c == b'.' {
                    pos += 1;
                } else {
                    break;
                }
            }
            tokens.push(GmToken::Ident(input[start..pos].to_owned()));
            continue;
        }

        if matches!(
            b,
            b'{' | b'}' | b'[' | b']' | b'(' | b')' | b'=' | b',' | b';'
        ) {
            tokens.push(GmToken::Punct(b as char));
            pos += 1;
            continue;
        }

        pos += 1;
    }

    Ok(tokens)
}

struct GmParser<'a> {
    tokens: &'a [GmToken],
    pos: usize,
}

impl<'a> GmParser<'a> {
    const fn new(tokens: &'a [GmToken]) -> Self {
        Self { tokens, pos: 0 }
    }

    const fn is_eof(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek(&self) -> Option<&'a GmToken> {
        self.tokens.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&'a GmToken> {
        self.tokens.get(self.pos.saturating_add(offset))
    }

    fn advance(&mut self) -> Option<&'a GmToken> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn peek_punct(&self, ch: char) -> bool {
        matches!(self.peek(), Some(GmToken::Punct(c)) if *c == ch)
    }

    fn eat_punct(&mut self, ch: char) -> bool {
        if self.peek_punct(ch) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn eat_ident_ci(&mut self, target: &str) -> bool {
        if matches!(self.peek(), Some(GmToken::Ident(s)) if s.eq_ignore_ascii_case(target)) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn take_ident(&mut self) -> Option<String> {
        if let Some(GmToken::Ident(s)) = self.peek() {
            self.pos += 1;
            Some(s.clone())
        } else {
            None
        }
    }

    fn skip_to_statement_end(&mut self) {
        let mut depth = 0usize;
        while let Some(tok) = self.advance() {
            match tok {
                GmToken::Punct('{') | GmToken::Punct('(') | GmToken::Punct('[') => {
                    depth = depth.saturating_add(1);
                }
                GmToken::Punct('}') | GmToken::Punct(')') | GmToken::Punct(']') => {
                    depth = depth.saturating_sub(1);
                }
                GmToken::Punct(';') if depth == 0 => break,
                _ => {}
            }
        }
    }

    fn parse_table(&mut self, depth: usize) -> Result<GmTable, GoalsGmError> {
        if depth >= MAX_GM_NESTING_DEPTH {
            return Err(GoalsGmError::NestingTooDeep);
        }
        if !self.eat_punct('{') {
            return Err(GoalsGmError::Syntax("expected '{'".to_owned()));
        }
        let mut table = GmTable::default();
        while !self.is_eof() {
            if self.eat_punct('}') {
                return Ok(table);
            }
            if self.eat_punct(',') || self.eat_punct(';') {
                continue;
            }
            // Keyed entry: `[key] = val`
            if self.peek_punct('[') {
                self.advance();
                let key = match self.advance() {
                    Some(GmToken::String(s)) | Some(GmToken::Ident(s)) => s.clone(),
                    Some(GmToken::Number(n)) => format!("{}", *n as i64),
                    _ => String::new(),
                };
                let _ = self.eat_punct(']');
                if self.eat_punct('=')
                    && let Some(val) = self.parse_value(depth + 1)?
                {
                    if key.is_empty() {
                        table.positional.push(val);
                    } else {
                        table.named.push((key, val));
                    }
                }
                let _ = self.eat_punct(',');
                continue;
            }
            // Keyed entry: `ident = val` or `"str" = val` or `0 = val`
            if matches!(self.peek_at(1), Some(GmToken::Punct('='))) {
                let key = match self.advance() {
                    Some(GmToken::Ident(s)) | Some(GmToken::String(s)) => Some(s.clone()),
                    Some(GmToken::Number(n)) => Some(format!("{}", *n as i64)),
                    _ => None,
                };
                let _ = self.eat_punct('=');
                if let Some(val) = self.parse_value(depth + 1)? {
                    if let Some(k) = key {
                        table.named.push((k, val));
                    } else {
                        table.positional.push(val);
                    }
                }
                let _ = self.eat_punct(',');
                continue;
            }
            // Positional element
            if let Some(val) = self.parse_value(depth + 1)? {
                table.positional.push(val);
            } else {
                self.advance();
            }
            let _ = self.eat_punct(',');
        }
        Ok(table)
    }

    fn parse_value(&mut self, depth: usize) -> Result<Option<GmValue>, GoalsGmError> {
        if depth >= MAX_GM_NESTING_DEPTH {
            return Err(GoalsGmError::NestingTooDeep);
        }
        match self.peek().cloned() {
            Some(GmToken::Punct('{')) => Ok(Some(GmValue::Table(self.parse_table(depth)?))),
            Some(GmToken::Number(n)) => {
                self.advance();
                Ok(Some(GmValue::Number(n)))
            }
            Some(GmToken::String(s)) => {
                self.advance();
                Ok(Some(GmValue::String(s)))
            }
            Some(GmToken::Ident(id)) => {
                self.advance();
                if (id.eq_ignore_ascii_case("Vec3") || id.eq_ignore_ascii_case("Vector3"))
                    && self.eat_punct('(')
                {
                    let mut coords = [0.0f32; 3];
                    let mut count = 0usize;
                    while !self.is_eof() && !self.peek_punct(')') {
                        if let Some(&GmToken::Number(v)) = self.peek() {
                            self.advance();
                            if count < 3 {
                                coords[count] = v;
                                count += 1;
                            }
                        } else if !self.eat_punct(',') {
                            self.advance();
                        }
                    }
                    let _ = self.eat_punct(')');
                    if count == 3 {
                        return Ok(Some(GmValue::Vec3(Vec3::from_array(coords))));
                    }
                    return Ok(None);
                }
                // Skip unknown function calls cleanly without breaking enclosing tables.
                if self.eat_punct('(') {
                    let mut paren_depth = 1usize;
                    while let Some(tok) = self.advance() {
                        match tok {
                            GmToken::Punct('(') => paren_depth += 1,
                            GmToken::Punct(')') => {
                                paren_depth -= 1;
                                if paren_depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Ok(Some(GmValue::Ident(id)))
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_OASIS_GOALS_GM: &str = r#"
// Sample Omni-Bot _goals.gm covering all standard tactical MapGoal tables and MapRoutes
global _params =
{
    Version = 1,
    MapName = "oasis",

    CAMP_axis_wall_1 =
    {
        GoalType = "CAMP",
        TagName = "Axis Wall Overwatch",
        Position = Vec3(1200.0, -400.0, 128.0),
        Radius = 48.0,
        Stance = "crouch",
        MinCampTime = 12.0,
        MaxCampTime = 24.0,
        RolePriorityBonus = 0.35,
        Roles = { ROLE.DEFENDER1, ROLE.SNIPER },
        AimVectors = { Vec3(1.0, 0.0, 0.0), Vec3(0.0, 1.0, 0.0) },
    },
    DEFEND_south_pak_1 =
    {
        GoalType = "DEFEND",
        Team = TEAM.AXIS,
        Position = Vector3(2100.0, 400.0, 64.0),
        AimVectors = { Vector3(-1.0, 0.0, 0.0) },
    },
    ATTACK_allies_old_wall =
    {
        GoalType = "ATTACK",
        Position = Vec3(800.0, -200.0, 32.0),
    },
    SNIPE_tower_1 =
    {
        GoalType = "SNIPE",
        Position = Vec3(400.0, 900.0, 320.0),
        Stance = "prone",
        AimVectors = { Vec3(0.0, -1.0, 0.0) },
    },
    MOBILEMG42_garrison =
    {
        GoalType = "MOBILEMG42",
        Position = Vec3(1500.0, 100.0, 64.0),
        AimVectors = { Vec3(-1.0, 0.0, 0.0) },
    },
    MOBILEMORTAR_allies_1 =
    {
        GoalType = "MOBILEMORTAR",
        Position = Vec3(-600.0, -800.0, 48.0),
        AimVectors = { Vec3(0.5, 0.5, 0.7), Vec3(0.6, 0.4, 0.7) },
    },
    CALLARTILLERY_allies_courtyard =
    {
        GoalType = "CALLARTILLERY",
        Position = Vec3(950.0, -100.0, 128.0),
        AimVectors = { Vec3(1.0, 0.0, 0.0) },
    },
    ARTILLERY_S_allies_wall =
    {
        GoalType = "ARTILLERY_S",
        Position = Vec3(1400.0, -100.0, 64.0),
    },
    ARTILLERY_D_allies_tank =
    {
        GoalType = "ARTILLERY_D",
        Position = Vec3(1600.0, 0.0, 64.0),
    },
    AIRSTRIKE_axis_ramp =
    {
        GoalType = "AIRSTRIKE",
        Position = Vec3(1100.0, 200.0, 96.0),
        AimVectors = { Vec3(0.0, 1.0, 0.0) },
    },
    SMOKEBOMB_allies_mg =
    {
        GoalType = "SMOKEBOMB",
        Position = Vec3(1050.0, 50.0, 64.0),
    },
    GRENADE_bunker_window =
    {
        GoalType = "GRENADE",
        Position = Vec3(1300.0, 300.0, 64.0),
        Target = Vec3(1450.0, 300.0, 80.0),
        PrimeGrenade = 1.5,
    },
    PLANTMINE_axis_north_road =
    {
        GoalType = "PLANTMINE",
        Position = Vec3(1700.0, 500.0, 32.0),
        Radius = 128.0,
        MaxMines = 4,
    },
    SWITCH_main_gate =
    {
        GoalType = "SWITCH",
        Position = Vec3(1800.0, -50.0, 64.0),
        TagName = "Main Gate Switch",
    },
    MOVER_tram =
    {
        GoalType = "MOVER",
        Position = Vec3(200.0, 200.0, 32.0),
        BoardPosition = Vec3(200.0, 140.0, 32.0),
        ExitPosition = Vec3(2200.0, 200.0, 32.0),
    },
    PATROL_courtyard =
    {
        GoalType = "PATROL",
        Position = Vec3(500.0, 500.0, 32.0),
        Waypoints = { Vec3(500.0, 500.0, 32.0), Vec3(700.0, 500.0, 32.0) },
    },
    ROUTE_west_flank =
    {
        GoalType = "ROUTE",
        Position = Vec3(-300.0, 200.0, 32.0),
        Radius = 96.0,
    },
    ROUTE_tunnel =
    {
        GoalType = "ROUTE",
        Position = Vec3(-100.0, 350.0, 32.0),
        Radius = 64.0,
    },
};

global MapRoutes =
{
    ATTACK_allies_old_wall =
    {
        ROUTE_west_flank =
        {
            Weight = 3,
            ROUTE_tunnel = {},
        },
    },
};
"#;

    #[test]
    fn parses_all_standard_omnibot_goals_gm_tables_into_classic_map_goals_and_routes() {
        let parsed = parse_goals_gm(SAMPLE_OASIS_GOALS_GM).expect("parse _goals.gm");
        assert_eq!(parsed.map_name.as_deref(), Some("oasis"));
        assert_eq!(parsed.routes.len(), 2);
        assert_eq!(parsed.goals.len(), 16);

        let mut map_goals = ClassicMapGoals::default();
        let report = apply_goals_gm(&mut map_goals, &parsed);
        assert_eq!(report.imported_goals, 16);
        assert_eq!(report.imported_route_nodes, 2);
        assert_eq!(report.imported_route_branches, 2);

        // Verify CAMP metadata (`AimVectors`, `Stance`, `MinCampTime`/`MaxCampTime`, roles).
        let camp = map_goals
            .goals
            .iter()
            .find(|g| g.name == "CAMP_axis_wall_1")
            .expect("CAMP goal");
        assert!(matches!(
            camp.kind,
            ClassicGoalKind::Camp {
                team_mask: GoalTeamMask::AxisOnly
            }
        ));
        assert_eq!(camp.props.stance, GoalStance::Crouch);
        assert_eq!(camp.props.min_camp_time_ms, 12_000);
        assert_eq!(camp.props.max_camp_time_ms, 24_000);
        assert_eq!(camp.props.aim_vectors.len(), 2);
        assert!((camp.props.role_priority_bonus - 0.35).abs() < 1e-4);
        assert!(camp.props.role_mask.contains(BotRoleMask::DEFENDER1));
        assert!(camp.props.role_mask.contains(BotRoleMask::SNIPER));

        // Verify CALLARTILLERY automatically linked both ARTILLERY_S and ARTILLERY_D targets.
        let call_arty = map_goals
            .goals
            .iter()
            .find(|g| g.name == "CALLARTILLERY_allies_courtyard")
            .expect("CALLARTILLERY goal");
        match &call_arty.kind {
            ClassicGoalKind::CallArtillery {
                team_mask,
                target_goal_ids,
            } => {
                assert_eq!(*team_mask, GoalTeamMask::AlliesOnly);
                assert_eq!(target_goal_ids.len(), 2);
            }
            other => panic!("unexpected kind {other:?}"),
        }

        // Verify PLANTMINE radius and max_mines.
        let mine = map_goals
            .goals
            .iter()
            .find(|g| g.name == "PLANTMINE_axis_north_road")
            .expect("PLANTMINE goal");
        assert!(matches!(
            mine.kind,
            ClassicGoalKind::PlantMine {
                team_mask: GoalTeamMask::AxisOnly,
                max_mines: 4,
                ..
            }
        ));

        // Verify GRENADE target_pos & prime_ms.
        let nade = map_goals
            .goals
            .iter()
            .find(|g| g.name == "GRENADE_bunker_window")
            .expect("GRENADE goal");
        assert!(matches!(
            nade.kind,
            ClassicGoalKind::Grenade { prime_ms: 1500, .. }
        ));

        // Verify RouteTable populated with hierarchical ROUTE_west_flank -> ROUTE_tunnel.
        let route = map_goals.routes.select_route(
            "ATTACK_allies_old_wall",
            BotTeam::Allies,
            BotRoleMask::NONE,
            7,
        );
        assert_eq!(route.len(), 2);
        assert_eq!(route[0].0, "ROUTE_west_flank");
        assert_eq!(route[1].0, "ROUTE_tunnel");
    }

    #[test]
    fn rejects_deeply_nested_and_handles_truncated_or_corrupt_goals_gm_without_panicking() {
        let deep = "{".repeat(MAX_GM_NESTING_DEPTH + 4);
        assert!(matches!(
            parse_goals_gm(&deep),
            Err(GoalsGmError::NestingTooDeep)
        ));

        // Truncated / malformed inputs must never panic.
        for bad in [
            "",
            "global _params = {",
            "global _params = { CAMP_a = { Position = Vec3(1, 2",
            "/* unterminated comment",
            "CAMP_x = { TagName = \"unterminated",
        ] {
            let _ = parse_goals_gm(bad);
        }
    }
}
