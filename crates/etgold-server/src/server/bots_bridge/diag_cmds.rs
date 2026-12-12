//! Bot diagnostic and live script inspection/reload subcommands (`debugbot`, `show_routes`,
//! `show_scripts`, `reload_scripts`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use etgold_cvar::CmdArgs;

use crate::bots::runtime::BotDebugFlags;
use crate::bots::{BotRoleMask, BotTeam};
use crate::server::DedicatedServer;

impl DedicatedServer {
    pub(super) fn handle_debugbot(&mut self, args: &CmdArgs) -> String {
        if args.argc() < 4 {
            return "Usage: bot debugbot <slot|name|all> <info|aim|path|goals|fpinfo|all|off>\n"
                .to_owned();
        }
        let target_tok = args.argv(2).trim();
        let mode_tok = args.argv(3).trim();
        let Some(flag) = BotDebugFlags::parse(mode_tok) else {
            return format!(
                "Unknown debugbot mode '{mode_tok}' (expected info, aim, path, goals, fpinfo, \
                 all, or off).\n"
            );
        };

        let slots: Vec<usize> = if target_tok.eq_ignore_ascii_case("all") || target_tok == "*" {
            self.bot_runtime
                .manager
                .agents()
                .map(|a| a.client_num)
                .collect()
        } else if let Some((slot, _)) = self.find_live_bot_slot(target_tok) {
            vec![slot]
        } else if let Ok(slot) = target_tok.parse::<usize>()
            && self.bot_runtime.manager.agent(slot).is_some()
        {
            vec![slot]
        } else {
            return format!("Bot '{target_tok}' is not on the server.\n");
        };

        if slots.is_empty() {
            return "No active bots on the server.\n".to_owned();
        }

        if flag.is_empty() {
            for &slot in &slots {
                self.bot_runtime.debug_bot_flags.remove(&slot);
            }
            return format!("Cleared debugbot flags for {} bot(s).\n", slots.len());
        }

        let mut out = String::new();
        for &slot in &slots {
            self.bot_runtime
                .debug_bot_flags
                .entry(slot)
                .or_default()
                .insert(flag);
            let ps = self.hosts.active().client_player_state(slot as i32);
            if let Some(report) = self.bot_runtime.format_debug_bot_report(
                slot,
                flag,
                ps.origin,
                ps.viewangles,
                i32::from(ps.stats[0]),
                ps.weapon.clamp(0, 255) as u8,
            ) {
                out.push_str(&report);
            }
        }
        out
    }

    pub(super) fn handle_show_routes(&self) -> String {
        let Some(goals) = self.bot_runtime.classic_goals.as_ref() else {
            return "Routes: no classic map goals loaded.\n".to_owned();
        };
        let routes = &goals.routes;
        let summary = &self.bot_runtime.active_script_summary;
        let mut known_nodes: BTreeSet<String> = BTreeSet::new();
        for n in &summary.loaded_route_nodes {
            known_nodes.insert(n.clone());
        }

        let mut probed_goal_routes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for goal in &goals.goals {
            for team in [BotTeam::Axis, BotTeam::Allies] {
                for seed in 0..16u64 {
                    let steps = routes.select_route(&goal.name, team, BotRoleMask::ALL, seed);
                    for (node_name, _) in steps {
                        known_nodes.insert(node_name.clone());
                        probed_goal_routes
                            .entry(goal.name.clone())
                            .or_default()
                            .insert(node_name);
                    }
                }
            }
        }

        let mut out = format!(
            "Routes: {} node(s), goal_routes={}\n",
            routes.node_count(),
            if routes.is_empty() { "none" } else { "active" }
        );
        for name in &known_nodes {
            if let Some(node) = routes.node(name) {
                let branches: Vec<String> = node
                    .branches
                    .iter()
                    .map(|b| {
                        let target = if b.target_node.is_empty() {
                            "DIRECT"
                        } else {
                            b.target_node.as_str()
                        };
                        format!("{target}(w={:.1},en={})", b.weight, u8::from(b.enabled))
                    })
                    .collect();
                let _ = writeln!(
                    out,
                    "  node {:<26} pos=({:.0},{:.0},{:.0}) rad={:.0} enabled={} branches=[{}]",
                    node.name,
                    node.pos.x,
                    node.pos.y,
                    node.pos.z,
                    node.radius,
                    u8::from(node.enabled),
                    branches.join(", ")
                );
            }
        }
        let mut printed_goals: BTreeSet<String> = BTreeSet::new();
        for (goal_key, branches) in &summary.loaded_goal_routes {
            printed_goals.insert(goal_key.to_ascii_lowercase());
            let b_str: Vec<String> = branches
                .iter()
                .map(|(n, w)| format!("{n}(w={w:.1})"))
                .collect();
            let _ = writeln!(out, "  route {goal_key} -> [{}]", b_str.join(", "));
        }
        for (goal_name, targets) in probed_goal_routes {
            if printed_goals.contains(&goal_name.to_ascii_lowercase()) {
                continue;
            }
            let list: Vec<&str> = targets.iter().map(String::as_str).collect();
            let _ = writeln!(out, "  route {goal_name} -> [{}]", list.join(", "));
        }
        out
    }

    pub(super) fn handle_show_scripts(&mut self) -> String {
        let map_name = self.state.world.map_name.clone();
        let home_game_dir = self.state.home_game_dir();
        self.bot_runtime.refresh_script_summary_metadata(
            &map_name,
            &self.state.vfs,
            home_game_dir.as_deref(),
        );
        let s = &self.bot_runtime.active_script_summary;
        let mut out = format!(
            "Bot scripts for map '{}':\n",
            if s.map_name.is_empty() {
                "(none)"
            } else {
                s.map_name.as_str()
            }
        );
        let _ = writeln!(
            out,
            "  .bot.toml:      {} (spots={} stages={} triggers={})",
            s.bot_toml_path.as_deref().unwrap_or("none"),
            s.bot_toml_spots,
            s.bot_toml_stages,
            s.bot_toml_triggers,
        );
        let _ = writeln!(
            out,
            "  _goals.gm:      {} (imported={} updated={} route_nodes={} branches={})",
            s.goals_gm_path.as_deref().unwrap_or("none"),
            s.goals_gm_imported,
            s.goals_gm_updated,
            s.goals_gm_routes,
            s.goals_gm_branches,
        );
        let _ = writeln!(
            out,
            "  .script:        {}",
            s.map_script_path.as_deref().unwrap_or("none"),
        );
        let _ = writeln!(
            out,
            "  .gm:            {} (running={} triggers={} stage={})",
            s.map_gm_path.as_deref().unwrap_or("none"),
            s.gm_running,
            s.gm_triggers,
            s.stage_index,
        );
        let _ = writeln!(
            out,
            "  .way:           {} (waypoints={})",
            s.way_path.as_deref().unwrap_or("none"),
            s.waypoint_count,
        );
        let _ = writeln!(
            out,
            "  .navlinks.toml: {} (links={})",
            s.navlinks_override_path.as_deref().unwrap_or("none"),
            s.navlinks_override_count,
        );
        out
    }

    pub(super) fn handle_reload_scripts(&mut self) -> String {
        let map_name = self.state.world.map_name.clone();
        if map_name.trim().is_empty() {
            return "Cannot reload scripts: no active map loaded.\n".to_owned();
        }
        let entity_string = self.state.world.collision().entity_string().to_owned();
        let gametype = self.state.config.gametype;
        let has_territory = self.territory_engine.is_some();
        let home_game_dir = self.state.home_game_dir();
        let summary = self.bot_runtime.reload_bot_scripts_with_world(
            &map_name,
            &entity_string,
            gametype,
            has_territory,
            &self.state.vfs,
            home_game_dir.as_deref(),
            Some(self.state.world.collision()),
        );
        let navlinks_added = self.load_and_apply_navlinks_override(&map_name);
        let total_goals = self
            .bot_runtime
            .classic_goals
            .as_ref()
            .map_or(0, |g| g.goals.len());
        let total_routes = self
            .bot_runtime
            .classic_goals
            .as_ref()
            .map_or(0, |g| g.routes.node_count());
        format!(
            "Reloaded bot scripts for '{map_name}': {total_goals} goal(s) \
             (.bot.toml spots={}, _goals.gm imported={}/updated={}), {total_routes} route node(s), \
             {navlinks_added} custom navlink(s).\n",
            summary.bot_toml_spots, summary.goals_gm_imported, summary.goals_gm_updated,
        )
    }
}
