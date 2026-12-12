//! Bounded Omni-Bot `<map>_goals.gm` table parser populating [`ClassicMapGoals`] and
//! [`RouteTable`].
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed Z-up (`glam::Vec3`), supporting standard
//! Omni-Bot 0.7x–0.9x `_goals.gm` tactical goal tables (`CAMP`, `DEFEND`, `ATTACK`, `SNIPE`,
//! `MOBILEMG42`, `MOBILEMORTAR`, `CALLARTILLERY`, `ARTILLERY_S`, `ARTILLERY_D`, `AIRSTRIKE`,
//! `SMOKEBOMB`, `GRENADE`, `PLANTMINE`, `SWITCH`, `MOVER`, `PATROL`, `ROUTE`, plus `MapRoutes`
//! weighted flank definitions) under strict byte, token, nesting-depth, and goal count caps.

use std::collections::BTreeMap;

use glam::Vec3;

use super::roles::BotRoleMask;
use super::routes::RouteNode;
use super::types::{GoalStance, GoalTeamMask};

mod convert;
mod extract;

#[cfg(test)]
mod tests;

pub use convert::{apply_goals_gm, classic_goal_defaults_for_omnibot};
pub use etgold_nav::goals_gm::{
    GmParseError as GoalsGmError, MAX_GM_NESTING_DEPTH, MAX_GM_TOKENS, MAX_GOALS_GM_BYTES,
};

/// Maximum goal entries imported from one `_goals.gm` file.
pub const MAX_GM_GOALS: usize = 1_024;
/// Maximum `AimVectors` entries imported per goal.
pub const MAX_GM_AIM_VECTORS: usize = 16;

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
    let tables = etgold_nav::goals_gm::parse_top_level_tables(input)?;
    let mut parsed = ParsedGoalsGm::default();
    for top in tables {
        if top
            .name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case("MapRoutes"))
        {
            extract::extract_map_routes_table(&top.table, &mut parsed.map_routes);
        } else {
            extract::extract_top_level_table(&top.table, &mut parsed);
        }
    }
    Ok(parsed)
}

fn secs_to_ms(secs: f32) -> u32 {
    if !secs.is_finite() || secs <= 0.0 {
        return 0;
    }
    (secs * 1_000.0).round().clamp(0.0, 120_000.0) as u32
}
