//! Interactive live MapGoal & RouteTable authoring commands executed at the inspecting admin's
//! camera pose.

use etgold_net::bot_debug::{BotGoalAuthorAction, MAX_DEBUG_TEXT_LEN, truncate_utf8};

use super::BotDebugCamera;
use crate::bots::classic_modes::{
    ClassicGoal, ClassicGoalKind, ClassicMapGoals, GoalTeamMask, RouteBranch, RouteNode,
};
use crate::bots::scheduler::{GoalSlotCaps, blackboard_goal_id};

/// Apply an interactive [`BotGoalAuthorAction`] directly to the live [`ClassicMapGoals`] graph at
/// the inspecting admin's camera pose.
pub fn apply_goal_author_action(
    action: &BotGoalAuthorAction,
    camera: BotDebugCamera,
    goals: &mut ClassicMapGoals,
) -> Result<String, String> {
    let pos = if camera.origin.is_finite() {
        camera.origin
    } else {
        return Err("camera origin is not finite".to_owned());
    };
    let aim = if camera.forward.is_finite() && camera.forward.length_squared() > 1e-6 {
        Some(camera.forward.normalize())
    } else {
        None
    };

    match action {
        BotGoalAuthorAction::AddGoal { kind, name, radius } => {
            let clean_name = truncate_utf8(name.trim(), MAX_DEBUG_TEXT_LEN);
            if clean_name.is_empty() {
                return Err("goal name cannot be empty".to_owned());
            }
            let kind_val = match kind.trim().to_ascii_lowercase().as_str() {
                "camp" => ClassicGoalKind::Camp {
                    team_mask: GoalTeamMask::Both,
                },
                "defend" => ClassicGoalKind::Defend {
                    team_mask: GoalTeamMask::Both,
                },
                "attack" => ClassicGoalKind::Attack {
                    team_mask: GoalTeamMask::Both,
                },
                "snipe" => ClassicGoalKind::Snipe {
                    team_mask: GoalTeamMask::Both,
                },
                "mobilemg42" | "mg42" => ClassicGoalKind::MobileMg42 {
                    team_mask: GoalTeamMask::Both,
                },
                "airstrike" => ClassicGoalKind::Airstrike {
                    team_mask: GoalTeamMask::Both,
                },
                "smokebomb" | "smoke" => ClassicGoalKind::SmokeBomb {
                    team_mask: GoalTeamMask::Both,
                },
                "plantmine" | "mine" => ClassicGoalKind::PlantMine {
                    team_mask: GoalTeamMask::Both,
                    mine_radius: radius.clamp(16.0, 256.0),
                    max_mines: 3,
                    planted_mines: 0,
                },
                other => {
                    return Err(format!("unsupported goal kind for live authoring: {other}"));
                }
            };
            let id = blackboard_goal_id(clean_name);
            let mut goal =
                ClassicGoal::new(id, clean_name, pos, 0.70, GoalSlotCaps::new(2, 1), kind_val);
            goal.props.radius = if radius.is_finite() {
                radius.clamp(8.0, 512.0)
            } else {
                64.0
            };
            if let Some(dir) = aim {
                goal.props.aim_vectors.push(dir);
            }
            if let Some(existing) = goals
                .goals
                .iter_mut()
                .find(|g| g.name.eq_ignore_ascii_case(clean_name))
            {
                *existing = goal;
                Ok(format!(
                    "updated goal '{clean_name}' at ({:.0},{:.0},{:.0})",
                    pos.x, pos.y, pos.z
                ))
            } else {
                goals.goals.push(goal);
                Ok(format!(
                    "added goal '{clean_name}' at ({:.0},{:.0},{:.0})",
                    pos.x, pos.y, pos.z
                ))
            }
        }
        BotGoalAuthorAction::ToggleGoal { name, enable } => {
            let Some(goal) = goals
                .goals
                .iter_mut()
                .find(|g| g.name.eq_ignore_ascii_case(name.trim()))
            else {
                return Err(format!("goal '{name}' not found"));
            };
            goal.active = *enable;
            goal.props.team_available = [*enable, *enable];
            Ok(format!(
                "goal '{}' {}",
                goal.name,
                if *enable { "enabled" } else { "disabled" }
            ))
        }
        BotGoalAuthorAction::SetPriority { name, priority } => {
            let Some(goal) = goals
                .goals
                .iter_mut()
                .find(|g| g.name.eq_ignore_ascii_case(name.trim()))
            else {
                return Err(format!("goal '{name}' not found"));
            };
            let clamped = if priority.is_finite() {
                priority.clamp(0.0, 2.0)
            } else {
                0.5
            };
            goal.base_priority = clamped;
            Ok(format!("goal '{}' priority set to {clamped:.2}", goal.name))
        }
        BotGoalAuthorAction::AddRouteNode { name } => {
            let clean = truncate_utf8(name.trim(), MAX_DEBUG_TEXT_LEN);
            if clean.is_empty() {
                return Err("route node name cannot be empty".to_owned());
            }
            if !goals.routes.add_node(RouteNode::new(clean, pos)) {
                return Err(format!("failed to add route node '{clean}' (table full)"));
            }
            Ok(format!(
                "added route node '{clean}' at ({:.0},{:.0},{:.0})",
                pos.x, pos.y, pos.z
            ))
        }
        BotGoalAuthorAction::LinkRoute { from, to, weight } => {
            let w = if weight.is_finite() {
                weight.clamp(0.05, 100.0)
            } else {
                1.0
            };
            let branch = RouteBranch::new(to.trim(), w);
            if goals.routes.node(from.trim()).is_some() {
                if !goals.routes.add_sub_route(from.trim(), branch) {
                    return Err(format!("failed to add sub-route '{from}' -> '{to}'"));
                }
            } else {
                goals.routes.add_goal_branch(from.trim(), branch);
            }
            Ok(format!("linked route '{from}' -> '{to}' (weight {w:.2})"))
        }
    }
}
