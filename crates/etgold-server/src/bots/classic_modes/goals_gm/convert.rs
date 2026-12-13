use glam::Vec3;

use super::{
    GmGoalEntry, GmRouteBranchDef, GoalsGmApplyReport, OmniBotGoalType, ParsedGoalsGm, secs_to_ms,
};
use crate::bots::classic_modes::routes::{MAX_ROUTE_BRANCHES_PER_NODE, RouteBranch, RouteTable};
use crate::bots::classic_modes::types::{
    CarryableState, ClassicGoal, ClassicGoalKind, ClassicMapGoals, DEFAULT_GOAL_RADIUS,
    DEFAULT_VEHICLE_ESCORT_RADIUS, GoalProperties, GoalTeamMask, SwitchMode,
};
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::bots::scheduler::{GoalSlotCaps, blackboard_goal_id};

/// Construct the default priority, [`ClassicGoalKind`], and class allowlist for an
/// [`OmniBotGoalType`] placed at `pos` with `name` and `team_mask`.
#[must_use]
pub fn classic_goal_defaults_for_omnibot(
    goal_type: OmniBotGoalType,
    name: &str,
    pos: Vec3,
    team_mask: GoalTeamMask,
) -> (f32, ClassicGoalKind, Vec<BotClass>) {
    let default_prio = match goal_type {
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

    let mut class_allowlist = Vec::new();
    let kind = match goal_type {
        OmniBotGoalType::Flag => ClassicGoalKind::CarryableFlag {
            owner_team: if team_mask == GoalTeamMask::AxisOnly {
                BotTeam::Allies
            } else {
                BotTeam::Axis
            },
            home_pos: pos,
            state: CarryableState::AtHome,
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
            escort_radius: DEFAULT_VEHICLE_ESCORT_RADIUS,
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
            class_allowlist.push(BotClass::CovertOps);
            ClassicGoalKind::Snipe { team_mask }
        }
        OmniBotGoalType::MobileMg42 => {
            class_allowlist.push(BotClass::Soldier);
            ClassicGoalKind::MobileMg42 { team_mask }
        }
        OmniBotGoalType::MobileMortar => {
            class_allowlist.push(BotClass::Soldier);
            ClassicGoalKind::MobileMortar {
                team_mask,
                target_vectors: Vec::new(),
            }
        }
        OmniBotGoalType::CallArtillery => {
            class_allowlist.push(BotClass::FieldOps);
            ClassicGoalKind::CallArtillery {
                team_mask,
                target_goal_ids: Vec::new(),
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
            class_allowlist.push(BotClass::FieldOps);
            ClassicGoalKind::Airstrike { team_mask }
        }
        OmniBotGoalType::SmokeBomb => {
            class_allowlist.push(BotClass::CovertOps);
            ClassicGoalKind::SmokeBomb { team_mask }
        }
        OmniBotGoalType::Grenade => ClassicGoalKind::Grenade {
            team_mask,
            target_pos: pos + Vec3::X * 256.0,
            prime_ms: 0,
        },
        OmniBotGoalType::PlantMine => {
            class_allowlist.push(BotClass::Engineer);
            ClassicGoalKind::PlantMine {
                team_mask,
                mine_radius: DEFAULT_GOAL_RADIUS,
                max_mines: 3,
                planted_mines: 0,
            }
        }
        OmniBotGoalType::Switch => ClassicGoalKind::InteractiveSwitch {
            target: name.to_owned(),
            is_tram_or_lift: false,
            team_mask,
            ready: true,
            mode: SwitchMode::OneShot,
        },
        OmniBotGoalType::Mover => ClassicGoalKind::MoverRide {
            team_mask,
            board_pos: pos,
            exit_pos: pos,
            moving: false,
            boardable: true,
        },
        OmniBotGoalType::Patrol => ClassicGoalKind::Patrol {
            team_mask,
            waypoints: vec![pos],
        },
        OmniBotGoalType::Satchel => {
            class_allowlist.push(BotClass::CovertOps);
            ClassicGoalKind::Satchel {
                team_mask,
                target_pos: pos,
                detonated: false,
            }
        }
        OmniBotGoalType::Tripmine => {
            class_allowlist.push(BotClass::Engineer);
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

    (default_prio, kind, class_allowlist)
}

/// Merge parsed Omni-Bot `_goals.gm` goals and routes into [`ClassicMapGoals`].
pub fn apply_goals_gm(
    map_goals: &mut ClassicMapGoals,
    parsed: &ParsedGoalsGm,
) -> GoalsGmApplyReport {
    let mut report = GoalsGmApplyReport::default();

    for node in &parsed.routes {
        if map_goals.routes.add_node(node.clone()) {
            report.imported_route_nodes += 1;
        }
    }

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

    // Collect artillery target goal IDs first so `CALLARTILLERY` entries link cleanly.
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
    let (default_prio, mut kind, class_allowlist) =
        classic_goal_defaults_for_omnibot(entry.goal_type, &entry.name, entry.position, team_mask);
    let base_priority = entry.priority.unwrap_or(default_prio).clamp(0.05, 2.0);
    let max_users = entry.max_users.unwrap_or(1).clamp(1, 16);

    let props = GoalProperties {
        aim_vectors: entry.aim_vectors.clone(),
        stance: entry.stance,
        min_camp_time_ms: secs_to_ms(entry.min_camp_time_s),
        max_camp_time_ms: secs_to_ms(entry.max_camp_time_s),
        use_points: entry.use_points.clone(),
        radius: entry.radius.clamp(8.0, 1_024.0),
        class_allowlist,
        role_mask: entry.role_mask,
        role_priority_bonus: entry.role_priority_bonus.clamp(0.0, 1.5),
        team_available: [
            team_mask.includes(BotTeam::Axis),
            team_mask.includes(BotTeam::Allies),
        ],
        ..GoalProperties::default()
    };

    match &mut kind {
        ClassicGoalKind::MobileMortar { target_vectors, .. } => {
            *target_vectors = entry.aim_vectors.clone();
        }
        ClassicGoalKind::CallArtillery {
            target_goal_ids, ..
        } => {
            *target_goal_ids = artillery_targets
                .iter()
                .filter(|(_, tm)| {
                    *tm == GoalTeamMask::Both || team_mask == GoalTeamMask::Both || *tm == team_mask
                })
                .map(|&(tid, _)| tid)
                .collect();
        }
        ClassicGoalKind::Grenade {
            target_pos,
            prime_ms,
            ..
        } => {
            *target_pos = entry.target_pos.unwrap_or_else(|| {
                entry
                    .aim_vectors
                    .first()
                    .copied()
                    .map_or(entry.position + Vec3::X * 256.0, |d| {
                        entry.position + d * 256.0
                    })
            });
            *prime_ms = entry.prime_ms;
        }
        ClassicGoalKind::PlantMine {
            mine_radius,
            max_mines,
            ..
        } => {
            *mine_radius = entry.radius.clamp(24.0, 512.0);
            *max_mines = entry.max_mines.clamp(1, 10);
        }
        ClassicGoalKind::InteractiveSwitch {
            target,
            is_tram_or_lift,
            ..
        } => {
            let resolved = entry
                .target_name
                .clone()
                .or_else(|| entry.tag_name.clone())
                .unwrap_or_else(|| entry.name.clone());
            let lower = resolved.to_ascii_lowercase();
            *is_tram_or_lift =
                lower.contains("tram") || lower.contains("lift") || lower.contains("elev");
            *target = resolved;
        }
        ClassicGoalKind::MoverRide {
            board_pos,
            exit_pos,
            ..
        } => {
            *board_pos = entry.board_pos.unwrap_or(entry.position);
            *exit_pos = entry.exit_pos.unwrap_or(entry.position);
        }
        ClassicGoalKind::Patrol { waypoints, .. } if !entry.patrol_waypoints.is_empty() => {
            *waypoints = entry.patrol_waypoints.clone();
        }
        ClassicGoalKind::Satchel { target_pos, .. } => {
            *target_pos = entry.target_pos.unwrap_or(entry.position);
        }
        _ => {}
    }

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
