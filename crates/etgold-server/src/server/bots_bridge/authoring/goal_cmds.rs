//! Live goal authoring commands (`bot goal_create`, `goal_edit`, `goal_addaim`, `goal_delete`,
//! `goal_list`, `goal_save`, and `show_goals` table formatting).

use std::fmt::Write as _;

use etgold_cvar::CmdArgs;
use glam::Vec3;

use super::toml_io::{
    format_role_mask, goal_kind_label, goal_stance_str, goal_team_str, parse_role_mask_expr,
    serialize_goals_to_bot_toml, write_text_atomic,
};
use super::{is_valid_world_pos, parse_vec3_tokens};
use crate::bots::classic_modes::goals_gm::classic_goal_defaults_for_omnibot;
use crate::bots::classic_modes::{DEFAULT_GOAL_RADIUS, MAX_GM_AIM_VECTORS};
use crate::bots::{
    BotClass, BotTeam, ClassicGoal, ClassicGoalKind, ClassicMapGoals, GoalProperties, GoalSlotCaps,
    GoalStance, GoalTeamMask, OmniBotGoalType, RouteNode, blackboard_goal_id,
    goal_name_matches_pattern,
};
use crate::server::DedicatedServer;
use crate::server::bots_bridge::commands::{BotCommandCaller, parse_bool_toggle};

/// Maximum allowed length of an authored goal name.
const MAX_GOAL_NAME_LEN: usize = 128;

fn validate_goal_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("goal name cannot be empty".to_owned());
    }
    if trimmed.len() > MAX_GOAL_NAME_LEN {
        return Err(format!(
            "goal name exceeds maximum length ({MAX_GOAL_NAME_LEN})"
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c == '"' || c == '\\' || c == ';')
    {
        return Err("goal name contains forbidden characters".to_owned());
    }
    Ok(trimmed.to_owned())
}

fn apply_team_mask_to_goal(goal: &mut ClassicGoal, mask: GoalTeamMask) {
    goal.props
        .set_available_for(BotTeam::Axis, mask.includes(BotTeam::Axis));
    goal.props
        .set_available_for(BotTeam::Allies, mask.includes(BotTeam::Allies));
    goal.active = goal.props.any_team_available();
    match &mut goal.kind {
        ClassicGoalKind::BuildConstructible { owner_team, .. } => *owner_team = mask,
        ClassicGoalKind::PlantExplosive { attacker_team, .. } => *attacker_team = mask,
        ClassicGoalKind::FlagDropoff { delivery_team } => *delivery_team = mask,
        ClassicGoalKind::StaticEmplacement { team_mask, .. }
        | ClassicGoalKind::InteractiveSwitch { team_mask, .. }
        | ClassicGoalKind::TacticalSpot { team_mask, .. }
        | ClassicGoalKind::Attack { team_mask }
        | ClassicGoalKind::Defend { team_mask }
        | ClassicGoalKind::Camp { team_mask }
        | ClassicGoalKind::Snipe { team_mask }
        | ClassicGoalKind::Patrol { team_mask, .. }
        | ClassicGoalKind::MobileMg42 { team_mask }
        | ClassicGoalKind::MobileMortar { team_mask, .. }
        | ClassicGoalKind::CallArtillery { team_mask, .. }
        | ClassicGoalKind::ArtilleryTarget { team_mask, .. }
        | ClassicGoalKind::Airstrike { team_mask }
        | ClassicGoalKind::SmokeBomb { team_mask }
        | ClassicGoalKind::Grenade { team_mask, .. }
        | ClassicGoalKind::PlantMine { team_mask, .. }
        | ClassicGoalKind::Satchel { team_mask, .. }
        | ClassicGoalKind::Tripmine { team_mask, .. }
        | ClassicGoalKind::MoverRide { team_mask, .. }
        | ClassicGoalKind::Mount { team_mask, .. } => *team_mask = mask,
        ClassicGoalKind::EscortVehicle { escort_team, .. }
        | ClassicGoalKind::Escort { escort_team, .. } => {
            if mask == GoalTeamMask::AxisOnly {
                *escort_team = BotTeam::Axis;
            } else if mask == GoalTeamMask::AlliesOnly {
                *escort_team = BotTeam::Allies;
            }
        }
        ClassicGoalKind::CheckpointFlag { .. }
        | ClassicGoalKind::CarryableFlag { .. }
        | ClassicGoalKind::Cabinet { .. } => {}
    }
}

fn build_authored_goal(goal_type: OmniBotGoalType, name: String, pos: Vec3) -> ClassicGoal {
    let id = blackboard_goal_id(&format!("authored:{name}"));
    let team_mask = GoalTeamMask::Both;
    let (default_prio, kind, class_allowlist) =
        classic_goal_defaults_for_omnibot(goal_type, &name, pos, team_mask);

    let props = GoalProperties {
        radius: DEFAULT_GOAL_RADIUS,
        class_allowlist,
        ..GoalProperties::default()
    };

    let mut goal = ClassicGoal::new(id, name, pos, default_prio, GoalSlotCaps::new(1, 1), kind);
    goal.props = props;
    goal
}

impl DedicatedServer {
    pub(in crate::server::bots_bridge) fn handle_goal_create(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        if args.argc() < 3 {
            return "Usage: bot goal_create <type> [name] [x y z]\n".to_owned();
        }
        let type_tok = args.argv(2);
        let is_escort = type_tok.eq_ignore_ascii_case("escort");
        let parsed_type = if is_escort {
            None
        } else {
            match OmniBotGoalType::parse_type_or_prefix(type_tok) {
                Some(t) => Some(t),
                None => {
                    return format!(
                        "Unknown goal type '{type_tok}' (expected CAMP, DEFEND, ATTACK, SNIPE, \
                         MOBILEMG42, MOBILEMORTAR, CALLARTILLERY, ARTILLERY_S, ARTILLERY_D, \
                         AIRSTRIKE, SMOKEBOMB, GRENADE, PLANTMINE, SWITCH, MOVER, PATROL, ROUTE, \
                         SATCHEL, TRIPMINE, MOUNT, or ESCORT).\n"
                    );
                }
            }
        };

        let default_pos = caller.default_origin();
        let (explicit_name, pos) = match args.argc() {
            3 => (None, default_pos),
            4 => (Some(args.argv(3).to_owned()), default_pos),
            6 => {
                if let Some(p) = parse_vec3_tokens(args.argv(3), args.argv(4), args.argv(5)) {
                    (None, p)
                } else {
                    return "Usage: bot goal_create <type> [name] [x y z]\n".to_owned();
                }
            }
            7 => {
                let Some(p) = parse_vec3_tokens(args.argv(4), args.argv(5), args.argv(6)) else {
                    return "Invalid coordinates for goal_create (expected finite x y z).\n"
                        .to_owned();
                };
                (Some(args.argv(3).to_owned()), p)
            }
            _ => return "Usage: bot goal_create <type> [name] [x y z]\n".to_owned(),
        };

        if !is_valid_world_pos(pos) {
            return "Coordinates out of valid world bounds.\n".to_owned();
        }

        let goals = self
            .bot_runtime
            .classic_goals
            .get_or_insert_with(ClassicMapGoals::default);

        let prefix = if is_escort {
            "ESCORT".to_owned()
        } else {
            type_tok.trim().to_ascii_uppercase()
        };
        let raw_name = match explicit_name {
            Some(n) => n,
            None => {
                let mut idx = goals.goals.len() + 1;
                loop {
                    let candidate = format!("{prefix}_{idx}");
                    let exists = goals
                        .goals
                        .iter()
                        .any(|g| g.name.eq_ignore_ascii_case(&candidate))
                        || goals.routes.node(&candidate).is_some();
                    if !exists {
                        break candidate;
                    }
                    idx += 1;
                }
            }
        };
        let name = match validate_goal_name(&raw_name) {
            Ok(n) => n,
            Err(err) => return format!("Invalid goal name: {err}\n"),
        };

        if parsed_type == Some(OmniBotGoalType::Route) {
            let node = RouteNode::new(name.clone(), pos);
            if !goals.routes.add_node(node) {
                return format!("Failed to add route node '{name}' (route table full).\n");
            }
            if !self
                .bot_runtime
                .active_script_summary
                .loaded_route_nodes
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&name))
            {
                self.bot_runtime
                    .active_script_summary
                    .loaded_route_nodes
                    .push(name.clone());
            }
            return format!(
                "Created ROUTE node '{name}' at ({:.1}, {:.1}, {:.1}).\n",
                pos.x, pos.y, pos.z
            );
        }

        if goals
            .goals
            .iter()
            .any(|g| g.name.eq_ignore_ascii_case(&name))
        {
            return format!("Goal '{name}' already exists.\n");
        }

        let goal = if is_escort {
            ClassicGoal::new(
                blackboard_goal_id(&format!("authored:{name}")),
                name.clone(),
                pos,
                0.75,
                GoalSlotCaps::new(2, 2),
                ClassicGoalKind::Escort {
                    escort_team: BotTeam::Allies,
                    offsets: vec![Vec3::new(-96.0, 0.0, 0.0)],
                    vehicle_pos: pos,
                    vehicle_yaw_deg: 0.0,
                    active_escort: true,
                },
            )
        } else {
            build_authored_goal(
                parsed_type.expect("non-escort parsed goal type"),
                name.clone(),
                pos,
            )
        };
        let kind_label = goal_kind_label(&goal.kind);
        let prio = goal.base_priority;
        goals.roam_anchors.push(pos);
        goals.add_goal(goal);
        goals.configure_blackboard_caps(&mut self.bot_runtime.blackboard);
        format!(
            "Created goal '{name}' ({kind_label}) at ({:.1}, {:.1}, {:.1}) priority={prio:.2}.\n",
            pos.x, pos.y, pos.z
        )
    }

    pub(in crate::server::bots_bridge) fn handle_goal_edit(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        if args.argc() < 5 {
            return "Usage: bot goal_edit <name> <priority|radius|stance|team|mincamptime|\
                    maxcamptime|role|enabled|maxusers|tag|class|pos> <val>\n"
                .to_owned();
        }
        let target_name = args.argv(2);
        let prop = args.argv(3).trim().to_ascii_lowercase();
        let val = args.args_from(4);
        let val_trimmed = val.trim();

        let Some(goals) = self.bot_runtime.classic_goals.as_mut() else {
            return "No classic map goals loaded.\n".to_owned();
        };
        let Some(goal_idx) = goals
            .goals
            .iter()
            .position(|g| g.name.eq_ignore_ascii_case(target_name))
        else {
            return format!("Goal '{target_name}' not found.\n");
        };

        if prop == "tag" || prop == "name" {
            let new_name = match validate_goal_name(val_trimmed) {
                Ok(n) => n,
                Err(err) => return format!("Invalid tag/name: {err}\n"),
            };
            let duplicate = goals
                .goals
                .iter()
                .enumerate()
                .any(|(i, g)| i != goal_idx && g.name.eq_ignore_ascii_case(&new_name));
            if duplicate {
                return format!("Goal '{new_name}' already exists.\n");
            }
            let old_name = std::mem::replace(&mut goals.goals[goal_idx].name, new_name.clone());
            return format!("Renamed goal '{old_name}' to '{new_name}'.\n");
        }

        let goal = &mut goals.goals[goal_idx];
        let canonical_name = goal.name.clone();
        let mut refresh_caps = false;

        let msg = match prop.as_str() {
            "priority" => {
                let Ok(p) = val_trimmed.parse::<f32>() else {
                    return "Invalid priority (expected float 0.0..=2.0).\n".to_owned();
                };
                if !p.is_finite() {
                    return "Invalid priority (must be finite).\n".to_owned();
                }
                let clamped = p.clamp(0.0, 2.0);
                goal.base_priority = clamped;
                goal.props.team_priority = [None, None];
                format!("Goal '{canonical_name}' priority set to {clamped:.2}.\n")
            }
            "radius" => {
                let Ok(r) = val_trimmed.parse::<f32>() else {
                    return "Invalid radius (expected float 8.0..=1024.0).\n".to_owned();
                };
                if !r.is_finite() {
                    return "Invalid radius (must be finite).\n".to_owned();
                }
                let clamped = r.clamp(8.0, 1_024.0);
                goal.props.radius = clamped;
                if let ClassicGoalKind::PlantMine { mine_radius, .. } = &mut goal.kind {
                    *mine_radius = clamped.clamp(24.0, 512.0);
                }
                format!("Goal '{canonical_name}' radius set to {clamped:.1}.\n")
            }
            "stance" => {
                let Some(stance) = GoalStance::parse(val_trimmed) else {
                    return format!(
                        "Invalid stance '{val_trimmed}' (expected stand, crouch, or prone).\n"
                    );
                };
                goal.props.stance = stance;
                format!(
                    "Goal '{canonical_name}' stance set to {}.\n",
                    goal_stance_str(stance)
                )
            }
            "team" => {
                let Some(mask) = GoalTeamMask::parse(val_trimmed) else {
                    return format!(
                        "Invalid team '{val_trimmed}' (expected axis, allies, or both).\n"
                    );
                };
                apply_team_mask_to_goal(goal, mask);
                format!(
                    "Goal '{canonical_name}' team set to {}.\n",
                    goal_team_str(goal)
                )
            }
            "mincamptime" => {
                let Ok(secs) = val_trimmed.parse::<f32>() else {
                    return "Invalid mincamptime (expected seconds >= 0.0).\n".to_owned();
                };
                if !secs.is_finite() || secs < 0.0 {
                    return "Invalid mincamptime (must be finite and >= 0.0).\n".to_owned();
                }
                let ms = (secs * 1_000.0).round().clamp(0.0, 120_000.0) as u32;
                goal.props.min_camp_time_ms = ms;
                if goal.props.max_camp_time_ms > 0 && goal.props.max_camp_time_ms < ms {
                    goal.props.max_camp_time_ms = ms;
                }
                format!(
                    "Goal '{canonical_name}' mincamptime set to {:.2}s.\n",
                    (ms as f32) / 1_000.0
                )
            }
            "maxcamptime" => {
                let Ok(secs) = val_trimmed.parse::<f32>() else {
                    return "Invalid maxcamptime (expected seconds >= 0.0).\n".to_owned();
                };
                if !secs.is_finite() || secs < 0.0 {
                    return "Invalid maxcamptime (must be finite and >= 0.0).\n".to_owned();
                }
                let ms = (secs * 1_000.0).round().clamp(0.0, 120_000.0) as u32;
                goal.props.max_camp_time_ms = ms;
                format!(
                    "Goal '{canonical_name}' maxcamptime set to {:.2}s.\n",
                    (ms as f32) / 1_000.0
                )
            }
            "role" => {
                let Some(mask) = parse_role_mask_expr(val_trimmed) else {
                    return format!(
                        "Invalid role '{val_trimmed}' (expected NONE or Omni-Bot ROLE.* names).\n"
                    );
                };
                goal.props.role_mask = mask;
                format!(
                    "Goal '{canonical_name}' role set to {}.\n",
                    format_role_mask(mask)
                )
            }
            "enabled" => {
                let Some(enabled) = parse_bool_toggle(val_trimmed) else {
                    return format!("Invalid enabled value '{val_trimmed}' (expected 0 or 1).\n");
                };
                goal.active = enabled;
                if !enabled {
                    goal.props.team_available = [false, false];
                } else if !goal.props.any_team_available() {
                    goal.props.team_available = [true, true];
                }
                format!(
                    "Goal '{canonical_name}' enabled set to {}.\n",
                    u8::from(enabled)
                )
            }
            "maxusers" => {
                let Ok(n) = val_trimmed.parse::<usize>() else {
                    return "Invalid maxusers (expected integer 1..=16).\n".to_owned();
                };
                let clamped = n.clamp(1, 16);
                goal.slot_caps = GoalSlotCaps::new(clamped, clamped);
                refresh_caps = true;
                format!("Goal '{canonical_name}' maxusers set to {clamped}.\n")
            }
            "class" => {
                if val_trimmed.eq_ignore_ascii_case("any")
                    || val_trimmed.eq_ignore_ascii_case("all")
                    || val_trimmed.eq_ignore_ascii_case("none")
                {
                    goal.props.set_class_allowlist(GoalTeamMask::Both, &[]);
                    format!("Goal '{canonical_name}' class restriction cleared.\n")
                } else {
                    let mut classes = Vec::new();
                    for tok in val_trimmed.split(['|', ',']) {
                        let Some(cls) = BotClass::parse(tok.trim()) else {
                            return format!("Unknown class '{tok}'.\n");
                        };
                        if !classes.contains(&cls) {
                            classes.push(cls);
                        }
                    }
                    goal.props.set_class_allowlist(GoalTeamMask::Both, &classes);
                    format!("Goal '{canonical_name}' classes set to {classes:?}.\n")
                }
            }
            "pos" => {
                if args.argc() < 7 {
                    return "Usage: bot goal_edit <name> pos <x> <y> <z>\n".to_owned();
                }
                let Some(p) = parse_vec3_tokens(args.argv(4), args.argv(5), args.argv(6)) else {
                    return "Invalid coordinates for pos.\n".to_owned();
                };
                if !is_valid_world_pos(p) {
                    return "Coordinates out of valid world bounds.\n".to_owned();
                }
                goal.pos = p;
                format!(
                    "Goal '{canonical_name}' pos set to ({:.1}, {:.1}, {:.1}).\n",
                    p.x, p.y, p.z
                )
            }
            other => {
                return format!(
                    "Unknown goal property '{other}' (expected priority, radius, stance, team, \
                     mincamptime, maxcamptime, role, enabled, maxusers, tag, class, pos).\n"
                );
            }
        };

        if refresh_caps && let Some(g) = self.bot_runtime.classic_goals.as_ref() {
            g.configure_blackboard_caps(&mut self.bot_runtime.blackboard);
        }
        msg
    }

    pub(in crate::server::bots_bridge) fn handle_goal_addaim(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        if args.argc() < 3 {
            return "Usage: bot goal_addaim <name> [x y z]\n".to_owned();
        }
        let target_name = args.argv(2);
        let raw_dir = if args.argc() >= 6 {
            let Some(v) = parse_vec3_tokens(args.argv(3), args.argv(4), args.argv(5)) else {
                return "Invalid aim vector (expected finite x y z).\n".to_owned();
            };
            v
        } else if args.argc() == 3 {
            caller.default_aim_dir()
        } else {
            return "Usage: bot goal_addaim <name> [x y z]\n".to_owned();
        };

        if raw_dir.length_squared() <= 1e-6 {
            return "Aim vector cannot be zero.\n".to_owned();
        }
        let dir = raw_dir.normalize();

        let Some(goals) = self.bot_runtime.classic_goals.as_mut() else {
            return "No classic map goals loaded.\n".to_owned();
        };
        let Some(goal) = goals
            .goals
            .iter_mut()
            .find(|g| g.name.eq_ignore_ascii_case(target_name))
        else {
            return format!("Goal '{target_name}' not found.\n");
        };

        if goal.props.aim_vectors.len() >= MAX_GM_AIM_VECTORS {
            return format!(
                "Goal '{}' already has maximum aim vectors ({MAX_GM_AIM_VECTORS}).\n",
                goal.name
            );
        }
        goal.props.aim_vectors.push(dir);
        if let ClassicGoalKind::TacticalSpot { aim_dir, .. } = &mut goal.kind {
            *aim_dir = Some(dir);
        } else if let ClassicGoalKind::MobileMortar { target_vectors, .. } = &mut goal.kind {
            target_vectors.push(dir);
        }
        let idx = goal.props.aim_vectors.len();
        format!(
            "Added aim vector #{idx} ({:.3}, {:.3}, {:.3}) to goal '{}'.\n",
            dir.x, dir.y, dir.z, goal.name
        )
    }

    pub(in crate::server::bots_bridge) fn handle_goal_delete(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        if args.argc() < 3 {
            return "Usage: bot goal_delete <name>\n".to_owned();
        }
        let target_name = args.argv(2);
        let removed = if let Some(goals) = self.bot_runtime.classic_goals.as_mut() {
            goals
                .goals
                .iter()
                .position(|g| g.name.eq_ignore_ascii_case(target_name))
                .map(|idx| goals.goals.remove(idx))
        } else {
            return "No classic map goals loaded.\n".to_owned();
        };
        let Some(goal) = removed else {
            return format!("Goal '{target_name}' not found.\n");
        };
        self.bot_runtime.clear_bot_goal_decisions(Some(goal.id));
        format!("Deleted goal '{}'.\n", goal.name)
    }

    pub(in crate::server::bots_bridge) fn handle_goal_list(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        let pattern = if args.argc() >= 3 { args.argv(2) } else { "*" };
        self.format_goals_table(pattern)
    }

    pub(in crate::server::bots_bridge) fn handle_goal_save(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
    ) -> String {
        if let Err(msg) = self.check_authoring_permission(caller) {
            return msg;
        }
        let raw_map = if args.argc() >= 3 {
            args.argv(2).to_owned()
        } else {
            self.state.world.map_name.clone()
        };
        let (stem, target_path) = match self.resolve_safe_maps_write_path(&raw_map, ".bot.toml") {
            Ok(pair) => pair,
            Err(err) => return format!("Failed to save goals: {err}\n"),
        };

        let goals_slice: &[ClassicGoal] = self
            .bot_runtime
            .classic_goals
            .as_ref()
            .map_or(&[], |g| g.goals.as_slice());
        let saved_count = goals_slice
            .iter()
            .filter(|g| g.entity_index.is_none())
            .count();
        let toml_text = serialize_goals_to_bot_toml(&stem, goals_slice);
        if let Err(err) = write_text_atomic(&target_path, &toml_text) {
            return format!("Failed to save goals: {err}\n");
        }
        self.bot_runtime.active_script_summary.bot_toml_path =
            Some(target_path.to_string_lossy().into_owned());
        self.bot_runtime.active_script_summary.bot_toml_spots = saved_count;
        format!(
            "Saved {saved_count} authored goal(s) for '{stem}' to {}.\n",
            target_path.display()
        )
    }

    /// Format a filtered goal table shared by `bot show_goals` and `bot goal_list`.
    pub(in crate::server::bots_bridge) fn format_goals_table(&self, pattern: &str) -> String {
        let Some(goals) = self.bot_runtime.classic_goals.as_ref() else {
            if self.territory_engine.is_some() {
                return "Territory mode active (no classic map goals table).\n".to_owned();
            }
            return "No classic map goals loaded.\n".to_owned();
        };
        let mut out = String::new();
        let mut matched = 0usize;
        for goal in &goals.goals {
            if !goal_name_matches_pattern(&goal.name, pattern) {
                continue;
            }
            matched += 1;
            let teams = match (
                goal.props.is_available_for(BotTeam::Axis),
                goal.props.is_available_for(BotTeam::Allies),
            ) {
                (true, true) => "AX+AL",
                (true, false) => "AX",
                (false, true) => "AL",
                (false, false) => "OFF",
            };
            let _ = writeln!(
                out,
                "  {:<28} type={:<13} active={} team={:<5} prio={:.2} pos=({:.0},{:.0},{:.0}) \
                 rad={:.0} stance={} aims={} maxu={} role={}",
                goal.name,
                goal_kind_label(&goal.kind),
                u8::from(goal.active),
                teams,
                goal.base_priority,
                goal.pos.x,
                goal.pos.y,
                goal.pos.z,
                goal.props.radius,
                goal_stance_str(goal.props.stance),
                goal.props.aim_vectors.len(),
                goal.slot_caps.max_in_use,
                format_role_mask(goal.props.role_mask),
            );
        }
        let header = format!(
            "Goals: showing {matched}/{} (pattern='{pattern}')\n",
            goals.goals.len()
        );
        format!("{header}{out}")
    }
}
