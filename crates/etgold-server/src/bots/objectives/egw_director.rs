//! Strategic objective director and map metadata for non-territory `.egw` objective maps.

mod map;
mod planner;

use glam::Vec3;

pub use self::map::EgwObjectiveMap;
pub use self::planner::EgwObjectiveDirector;
use super::scoring::TacticalRole;
use crate::bots::classic_modes::BotHintSpotKind;
use crate::objectives::{ObjectiveEffect, ObjectiveKind, ObjectiveTeamRule};

/// High-level strategic posture derived for a team on a non-territory `.egw` objective map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObjectiveTeamPosture {
    /// Must complete win objectives (destroy enemy destructibles / construct attacker objectives).
    Attacker,
    /// Must prevent attackers from completing win objectives until timelimit (defend / rebuild /
    /// defuse).
    Defender,
    /// Symmetric or mixed-objective map where both teams balance offense and defense.
    Balanced,
}

/// Static metadata for one `egw_objective` combined with optional `egw_win_objectives` /
/// `.bot.toml` overrides.
#[derive(Debug, Clone, PartialEq)]
pub struct EgwObjectiveSpec {
    /// Declaration index inside [`EgwObjectiveMap::objectives`].
    pub index: usize,
    /// Unique `objective_id`.
    pub id: String,
    /// Human-readable display name (`objective_name`, else `id`).
    pub name: String,
    /// World origin in Z-up Quake units.
    pub origin: Vec3,
    /// Yaw in degrees.
    pub yaw_deg: f32,
    /// Server interaction radius.
    pub radius: f32,
    /// Construction / destruction archetype.
    pub kind: ObjectiveKind,
    /// Owning / building team rule.
    pub team: ObjectiveTeamRule,
    /// Whether destroyed destructibles can be rebuilt / built constructibles can be destroyed.
    pub rebuildable: bool,
    /// Whether Covert Ops satchels can destroy this objective.
    pub satchel: bool,
    /// Gameplay side-effect (`CommandPost`, `Bridge`, `VehicleDepot`, `RadarIntel`, `None`).
    pub effect: ObjectiveEffect,
    /// Local-space solid boxes (for surface proximity checks).
    pub solid_boxes: Vec<(Vec3, Vec3)>,
    /// `true` when listed in `egw_win_objectives` or promoted via `.bot.toml`.
    pub is_win_objective: bool,
    /// `true` when transitively listed in `requires_objectives` of a win objective (e.g. Stage 1/2
    /// breach objectives that unlock Stage 3 win objectives).
    pub is_stage_prerequisite: bool,
    /// Priority ordering index (lower numbers are prioritized first).
    pub order: usize,
    /// Priority weight multiplier from `.bot.toml` (default `1.0`).
    pub priority_weight: f32,
    /// Escort / defensive perimeter ring radius in Quake units.
    pub perimeter_radius: f32,
    /// `false` when explicitly disabled via `.bot.toml`.
    pub enabled: bool,
}

impl EgwObjectiveSpec {
    /// `true` for direct win objectives and mandatory earlier-stage prerequisites that unlock them.
    #[inline]
    #[must_use]
    pub const fn is_primary(&self) -> bool {
        self.is_win_objective || self.is_stage_prerequisite
    }
}

/// Concrete tactical directive emitted by [`EgwObjectiveDirector`] for one bot on a non-territory
/// `.egw` objective map.
#[derive(Debug, Clone, PartialEq)]
pub enum EgwObjectiveDirective {
    /// Engineer builds or rebuilds an active `egw_objective` (no 6000u range cap).
    BuildObjective {
        objective_id: String,
        objective_index: usize,
        work_pos: Vec3,
        is_win_objective: bool,
    },
    /// Engineer plants dynamite (or Covert Ops tosses satchel when `satchel_ok`) on an active
    /// `egw_objective` (no 6000u range cap).
    DestroyObjective {
        objective_id: String,
        objective_index: usize,
        work_pos: Vec3,
        is_win_objective: bool,
        satchel_ok: bool,
    },
    /// Engineer sprints across the map to defuse hostile armed dynamite.
    DefuseDynamite {
        dynamite_pos: Vec3,
        fuse_remaining_ms: u32,
    },
    /// Medic, Soldier, Field Ops, or Covert Ops escorts an attacking engineer pushing an active
    /// objective.
    EscortEngineer {
        engineer_client_num: i32,
        objective_id: String,
        objective_index: usize,
        target_pos: Vec3,
        is_win_objective: bool,
    },
    /// Non-engineer (or supporting engineer) pushes an active attack objective or guards friendly
    /// armed dynamite.
    AssaultObjective {
        objective_id: String,
        objective_index: usize,
        stand_pos: Vec3,
        objective_pos: Vec3,
        is_win_objective: bool,
    },
    /// Defender holds a spread defensive perimeter slot around an active defense objective.
    DefendObjective {
        objective_id: String,
        objective_index: usize,
        position: Vec3,
        watch_pos: Vec3,
        is_win_objective: bool,
    },
    /// Bot holds a declarative `.bot.toml` `[[spot]]` tactical position.
    HoldHintSpot {
        spot_name: String,
        kind: BotHintSpotKind,
        position: Vec3,
        aim_dir: Option<Vec3>,
    },
    /// Field Ops or Mortar Soldier calls fire support onto an enemy cluster near an objective.
    FireSupportObjective {
        objective_id: String,
        objective_index: usize,
        target_pos: Vec3,
        weapon: i32,
    },
    /// Bot pushes to capture a contested `egw_capture_flag` forward spawn.
    CaptureFlag { flag_id: String, position: Vec3 },
    /// Bot retrieves an unlocked `egw_carryable` (e.g. cipher books / documents / radar parts).
    CollectCarryable {
        carryable_id: String,
        pickup_pos: Vec3,
        is_win_objective: bool,
    },
    /// Bot carrying an `egw_carryable` delivers it to the matching `egw_dropoff_zone`.
    DeliverCarryable {
        carryable_id: String,
        dropoff_id: String,
        dropoff_pos: Vec3,
        is_win_objective: bool,
    },
    /// Defender intercepts an enemy carrier or touches a dropped `egw_carryable` to return it.
    ReturnCarryable {
        carryable_id: String,
        item_pos: Vec3,
        is_win_objective: bool,
    },
}

impl EgwObjectiveDirective {
    /// A runner has a timed pickup or is already carrying the objective.
    pub(crate) fn is_runner(&self, tasks: &[crate::objectives::BotCarryableTask]) -> bool {
        match self {
            Self::CollectCarryable { carryable_id, .. } => tasks
                .iter()
                .any(|task| task.dropped && task.id == *carryable_id),
            Self::DeliverCarryable { .. } => true,
            _ => false,
        }
    }

    /// World-space Z-up navigation destination for this directive.
    #[inline]
    #[must_use]
    pub const fn target_pos(&self) -> Vec3 {
        match self {
            Self::BuildObjective { work_pos, .. } | Self::DestroyObjective { work_pos, .. } => {
                *work_pos
            }
            Self::DefuseDynamite { dynamite_pos, .. } => *dynamite_pos,
            Self::EscortEngineer { target_pos, .. }
            | Self::FireSupportObjective { target_pos, .. } => *target_pos,
            Self::AssaultObjective { stand_pos, .. } => *stand_pos,
            Self::DefendObjective { position, .. }
            | Self::HoldHintSpot { position, .. }
            | Self::CaptureFlag { position, .. } => *position,
            Self::CollectCarryable { pickup_pos, .. } => *pickup_pos,
            Self::DeliverCarryable { dropoff_pos, .. } => *dropoff_pos,
            Self::ReturnCarryable { item_pos, .. } => *item_pos,
        }
    }

    /// Short diagnostic directive name for `bot_status`.
    #[inline]
    #[must_use]
    pub const fn label_prefix(&self) -> &'static str {
        match self {
            Self::BuildObjective { .. } => "ObjBuild",
            Self::DestroyObjective { .. } => "ObjDestroy",
            Self::DefuseDynamite { .. } => "ObjDefuse",
            Self::EscortEngineer { .. } => "ObjEscort",
            Self::AssaultObjective { .. } => "ObjAssault",
            Self::DefendObjective { .. } => "ObjDefend",
            Self::HoldHintSpot { .. } => "ObjSpot",
            Self::FireSupportObjective { .. } => "ObjFireSup",
            Self::CaptureFlag { .. } => "ObjFlag",
            Self::CollectCarryable { .. } => "ObjSteal",
            Self::DeliverCarryable { .. } => "ObjDeliver",
            Self::ReturnCarryable { .. } => "ObjReturn",
        }
    }

    /// Target identifier (objective ID or spot name) for `bot_status` and blackboard keys.
    #[inline]
    #[must_use]
    pub fn target_label(&self) -> &str {
        match self {
            Self::BuildObjective { objective_id, .. }
            | Self::DestroyObjective { objective_id, .. }
            | Self::EscortEngineer { objective_id, .. }
            | Self::AssaultObjective { objective_id, .. }
            | Self::DefendObjective { objective_id, .. }
            | Self::FireSupportObjective { objective_id, .. } => objective_id.as_str(),
            Self::DefuseDynamite { .. } => "dynamite",
            Self::HoldHintSpot { spot_name, .. } => spot_name.as_str(),
            Self::CaptureFlag { flag_id, .. } => flag_id.as_str(),
            Self::CollectCarryable { carryable_id, .. }
            | Self::ReturnCarryable { carryable_id, .. } => carryable_id.as_str(),
            Self::DeliverCarryable { dropoff_id, .. } => dropoff_id.as_str(),
        }
    }

    /// `true` when this directive targets an active win objective.
    #[inline]
    #[must_use]
    pub const fn is_win_objective(&self) -> bool {
        match self {
            Self::BuildObjective {
                is_win_objective, ..
            }
            | Self::DestroyObjective {
                is_win_objective, ..
            }
            | Self::EscortEngineer {
                is_win_objective, ..
            }
            | Self::AssaultObjective {
                is_win_objective, ..
            }
            | Self::DefendObjective {
                is_win_objective, ..
            }
            | Self::CollectCarryable {
                is_win_objective, ..
            }
            | Self::DeliverCarryable {
                is_win_objective, ..
            }
            | Self::ReturnCarryable {
                is_win_objective, ..
            } => *is_win_objective,
            Self::DefuseDynamite { .. } => true,
            Self::HoldHintSpot { .. }
            | Self::FireSupportObjective { .. }
            | Self::CaptureFlag { .. } => false,
        }
    }
}

/// Complete strategic assignment for one bot produced by [`EgwObjectiveDirector::plan_team`].
#[derive(Debug, Clone, PartialEq)]
pub struct EgwObjectiveAssignment {
    /// Server client slot.
    pub client_num: i32,
    /// Assigned high-level tactical role.
    pub role: TacticalRole,
    /// Derived team posture at the time of planning.
    pub posture: ObjectiveTeamPosture,
    /// Relative urgency score (`> 0.0`).
    pub priority: f32,
    /// Concrete objective directive.
    pub directive: EgwObjectiveDirective,
}
