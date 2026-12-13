//! Server administration bot subcommands (`maxbotsperteam`, `balanceteams`, `minclass`,
//! `maxclass`, `weapon_restrict`, and live bot slot lookup).

use std::fmt::Write as _;
use std::time::Instant;

use etgold_cvar::{CmdArgs, strip_colors};
use etgold_physics::bg_classes::{
    WP_BAZOOKA, WP_GARAND, WP_GPG40, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_K43,
    WP_LANDMINE, WP_M7, WP_MOBILE_BROWNING, WP_MOBILE_MG42, WP_MORTAR, WP_MORTAR2, WP_PANZERFAUST,
};
use etgold_physics::weapon::{WP_DYNAMITE, WP_SATCHEL};

use super::commands::parse_bool_toggle;
use crate::bots::{
    BOT_NAME_TAG, BotTeam, MAX_BOT_SLOTS, canonical_weapon_name_to_et_id, parse_omnibot_class_token,
};
use crate::server::DedicatedServer;
use crate::server::engine_bridge::ServerState;

/// Parse a team selector for admin commands (`axis`/`r`/`1`, `allies`/`b`/`2`, `both`/`all`/`0`).
fn parse_admin_team_scope(token: &str) -> Option<Option<BotTeam>> {
    match token.trim().to_ascii_lowercase().as_str() {
        "both" | "all" | "any" | "0" => Some(None),
        other => match BotTeam::parse(other) {
            Some(BotTeam::Axis) => Some(Some(BotTeam::Axis)),
            Some(BotTeam::Allies) => Some(Some(BotTeam::Allies)),
            _ => None,
        },
    }
}

fn format_team_scope(team: Option<BotTeam>) -> &'static str {
    match team {
        Some(BotTeam::Axis) => "Axis",
        Some(BotTeam::Allies) => "Allies",
        _ => "Both",
    }
}

/// Resolve a weapon name, Omni-Bot `WEAPON.*` token, or numeric `WP_*` ID to one or more
/// canonical ETGold weapon IDs for `bot weapon_restrict`.
fn resolve_weapon_restrict_ids(raw: &str, team: Option<BotTeam>) -> Vec<u8> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let token = trimmed.strip_prefix("weapon.").unwrap_or(&trimmed);
    let mut ids: Vec<u8> = Vec::new();
    let mut push_unique = |id: i32| {
        if let Ok(u) = u8::try_from(id)
            && !ids.contains(&u)
        {
            ids.push(u);
        }
    };

    if let Ok(num) = token.parse::<u8>()
        && (1..64).contains(&num)
    {
        ids.push(num);
        return ids;
    }

    match token {
        "landmine" | "mine" | "mines" => push_unique(WP_LANDMINE),
        "satchel" => push_unique(WP_SATCHEL),
        "dynamite" | "dyno" => push_unique(WP_DYNAMITE),
        "grenade" | "nade" => {
            push_unique(WP_GRENADE_LAUNCHER);
            push_unique(WP_GRENADE_PINEAPPLE);
        }
        "panzer" | "panzerfaust" | "rocket" => match team {
            Some(BotTeam::Axis) => push_unique(WP_PANZERFAUST),
            Some(BotTeam::Allies) => {
                push_unique(WP_BAZOOKA);
                push_unique(WP_PANZERFAUST);
            }
            _ => {
                push_unique(WP_PANZERFAUST);
                push_unique(WP_BAZOOKA);
            }
        },
        "mortar" => match team {
            Some(BotTeam::Axis) => {
                push_unique(WP_MORTAR2);
                push_unique(WP_MORTAR);
            }
            Some(BotTeam::Allies) => push_unique(WP_MORTAR),
            _ => {
                push_unique(WP_MORTAR);
                push_unique(WP_MORTAR2);
            }
        },
        "mobile_mg42" | "mg42" | "mobile_mg" => match team {
            Some(BotTeam::Axis) => push_unique(WP_MOBILE_MG42),
            Some(BotTeam::Allies) => {
                push_unique(WP_MOBILE_BROWNING);
                push_unique(WP_MOBILE_MG42);
            }
            _ => {
                push_unique(WP_MOBILE_MG42);
                push_unique(WP_MOBILE_BROWNING);
            }
        },
        "riflegrenade" | "riflenade" => match team {
            Some(BotTeam::Axis) => push_unique(WP_GPG40),
            Some(BotTeam::Allies) => push_unique(WP_M7),
            _ => {
                push_unique(WP_GPG40);
                push_unique(WP_M7);
            }
        },
        "sniper" => match team {
            Some(BotTeam::Axis) => push_unique(WP_K43),
            Some(BotTeam::Allies) => push_unique(WP_GARAND),
            _ => {
                push_unique(WP_K43);
                push_unique(WP_GARAND);
            }
        },
        _ => match team {
            Some(t) => {
                if let Some(id) = canonical_weapon_name_to_et_id(token, t) {
                    ids.push(id);
                }
            }
            None => {
                for t in [BotTeam::Axis, BotTeam::Allies] {
                    if let Some(id) = canonical_weapon_name_to_et_id(token, t)
                        && !ids.contains(&id)
                    {
                        ids.push(id);
                    }
                }
            }
        },
    }
    ids
}

impl DedicatedServer {
    pub(super) fn find_live_bot_slot(&self, target_trimmed: &str) -> Option<(usize, String)> {
        let target_clean = strip_colors(target_trimmed).to_ascii_lowercase();
        let target_untagged = target_clean
            .strip_prefix(&BOT_NAME_TAG.to_ascii_lowercase())
            .unwrap_or(&target_clean)
            .trim()
            .to_owned();
        let slot_match = target_trimmed.parse::<usize>().ok().filter(|&slot| {
            self.state
                .clients
                .get(slot)
                .and_then(Option::as_ref)
                .is_some_and(|c| c.is_bot && ServerState::is_live_client_state(c.state))
        });
        slot_match
            .and_then(|slot| {
                let name = self.state.clients[slot].as_ref()?.name().to_owned();
                Some((slot, name))
            })
            .or_else(|| {
                self.state
                    .clients
                    .iter()
                    .enumerate()
                    .find_map(|(idx, slot)| {
                        let c = slot.as_ref()?;
                        if !c.is_bot || !ServerState::is_live_client_state(c.state) {
                            return None;
                        }
                        let clean = strip_colors(c.name()).to_ascii_lowercase();
                        let untagged = clean
                            .strip_prefix(&BOT_NAME_TAG.to_ascii_lowercase())
                            .unwrap_or(&clean)
                            .trim();
                        (clean == target_clean
                            || untagged == target_untagged
                            || (!target_untagged.is_empty() && untagged.contains(&target_untagged)))
                        .then(|| (idx, c.name().to_owned()))
                    })
            })
    }

    pub(super) fn handle_maxbotsperteam(&mut self, args: &CmdArgs, now: Instant) -> String {
        if args.argc() < 3 {
            let display = self.bot_runtime.max_bots_per_team.map_or(-1, |n| n as i32);
            return format!("MaxBotsPerTeam is {display}\n");
        }
        let Ok(val) = args.argv(2).trim().parse::<i32>() else {
            return "Usage: bot maxbotsperteam <n|-1>\n".to_owned();
        };
        self.state.bot_cvar_overrides.max_bots = true;
        if val < 0 {
            self.bot_runtime.max_bots_per_team = None;
            self.bot_runtime.manager.config.max_bots = MAX_BOT_SLOTS;
            let _ = self
                .state
                .cvars
                .force_set("bot_maxbots", &MAX_BOT_SLOTS.to_string());
            self.bot_runtime.quota_dirty = true;
            self.reconcile_bot_quota(now);
            return "MaxBotsPerTeam set to -1 (unlimited)\n".to_owned();
        }
        let per_team = (val as usize).min(MAX_BOT_SLOTS / 2);
        let total_cap = per_team.saturating_mul(2).min(MAX_BOT_SLOTS);
        self.bot_runtime.max_bots_per_team = Some(per_team);
        self.bot_runtime.manager.config.max_bots = total_cap;
        let _ = self
            .state
            .cvars
            .force_set("bot_maxbots", &total_cap.to_string());

        // Immediately trim any team that exceeds the newly lowered per-team cap.
        let mut kicked = 0usize;
        for team in [BotTeam::Axis, BotTeam::Allies] {
            let team_slots: Vec<usize> = self
                .bot_runtime
                .manager
                .agents()
                .filter(|a| a.team == team)
                .map(|a| a.client_num)
                .collect();
            if team_slots.len() > per_team {
                for &slot in team_slots.iter().rev().take(team_slots.len() - per_team) {
                    if self.drop_client_slot(slot, "MaxBotsPerTeam limit", now) {
                        kicked += 1;
                    }
                }
            }
        }
        self.bot_runtime.quota_dirty = true;
        self.reconcile_bot_quota(now);
        if kicked > 0 {
            self.sync_native_serverinfo_status();
        }
        format!("MaxBotsPerTeam set to {per_team} (max_bots={total_cap}, kicked={kicked})\n")
    }

    pub(super) fn handle_balanceteams(&mut self, args: &CmdArgs, now: Instant) -> String {
        if args.argc() >= 3 {
            let Some(enabled) = parse_bool_toggle(args.argv(2)) else {
                return "Usage: bot balanceteams [0|1]\n".to_owned();
            };
            self.bot_runtime.balance_teams = enabled;
            if enabled {
                let moved = self.rebalance_bot_teams_now(now);
                return format!("BalanceTeams set to 1 (rebalanced {moved} bot(s)).\n");
            }
            return "BalanceTeams set to 0.\n".to_owned();
        }
        let moved = self.rebalance_bot_teams_now(now);
        let (bot_ax, bot_al) = self.bot_runtime.manager.team_counts();
        format!(
            "BalanceTeams is {} (rebalanced {moved} bot(s); axis={bot_ax} allies={bot_al}).\n",
            u8::from(self.bot_runtime.balance_teams)
        )
    }

    fn rebalance_bot_teams_now(&mut self, now: Instant) -> usize {
        let (human_ax, human_al) = self.count_human_teams();
        let (mut bot_ax, mut bot_al) = self.bot_runtime.manager.team_counts();
        let mut moved = 0usize;

        loop {
            let ax_total = human_ax + bot_ax;
            let al_total = human_al + bot_al;
            let (from_team, to_team) = if ax_total >= al_total + 2 && bot_ax > 0 {
                (BotTeam::Axis, BotTeam::Allies)
            } else if al_total >= ax_total + 2 && bot_al > 0 {
                (BotTeam::Allies, BotTeam::Axis)
            } else {
                break;
            };
            let Some(slot) = self
                .bot_runtime
                .manager
                .agents()
                .filter(|a| a.team == from_team)
                .map(|a| a.client_num)
                .last()
            else {
                break;
            };
            if let Some(agent) = self.bot_runtime.manager.agent_mut(slot) {
                agent.team = to_team;
                agent.team_class_synced = false;
                agent.locomotion.clear_path();
            }
            self.bot_runtime.blackboard.release_all_for_bot(slot);
            self.sync_bot_team_and_class(slot, now);
            if from_team == BotTeam::Axis {
                bot_ax -= 1;
                bot_al += 1;
            } else {
                bot_al -= 1;
                bot_ax += 1;
            }
            moved += 1;
        }
        if moved > 0 {
            self.sync_native_serverinfo_status();
        }
        moved
    }

    pub(super) fn handle_class_limit_command(&mut self, args: &CmdArgs, is_min: bool) -> String {
        let cmd_name = if is_min { "minclass" } else { "maxclass" };
        if args.argc() < 4 {
            return format!(
                "Usage: bot {cmd_name} <axis|allies|both> <class> <{}>\n",
                if is_min { "n" } else { "n|-1" }
            );
        }
        let Some(team_scope) = parse_admin_team_scope(args.argv(2)) else {
            return format!(
                "unknown team '{}' (expected axis/1, allies/2, or both/0)\n",
                args.argv(2)
            );
        };
        let Some(class) = parse_omnibot_class_token(args.argv(3)) else {
            return format!(
                "unknown class '{}' (expected 1..5 or soldier/medic/engineer/fieldops/covertops)\n",
                args.argv(3)
            );
        };
        let teams: &[BotTeam] = match team_scope {
            Some(BotTeam::Axis) => &[BotTeam::Axis],
            Some(BotTeam::Allies) => &[BotTeam::Allies],
            _ => &[BotTeam::Axis, BotTeam::Allies],
        };

        if args.argc() < 5 {
            let mut out = String::new();
            for &team in teams {
                let rule = match team {
                    BotTeam::Axis => self.bot_runtime.class_manager.axis_limits.rule(class),
                    BotTeam::Allies => self.bot_runtime.class_manager.allies_limits.rule(class),
                    BotTeam::Spectator => continue,
                };
                if is_min {
                    let _ = writeln!(out, "MinClass {team:?} {class:?} is {}", rule.min);
                } else {
                    let max_disp = rule.max.map_or(-1, |m| m as i32);
                    let _ = writeln!(out, "MaxClass {team:?} {class:?} is {max_disp}");
                }
            }
            return out;
        }

        let Ok(raw) = args.argv(4).trim().parse::<i32>() else {
            return format!(
                "Usage: bot {cmd_name} <axis|allies|both> <class> <{}>\n",
                if is_min { "n" } else { "n|-1" }
            );
        };
        if is_min {
            if raw < 0 {
                return "MinClass count must be >= 0.\n".to_owned();
            }
            let min_val = (raw as usize).min(MAX_BOT_SLOTS);
            for &team in teams {
                self.bot_runtime
                    .class_manager
                    .set_min_class_count(team, class, min_val);
            }
            format!(
                "MinClass {} {class:?} set to {min_val}\n",
                format_team_scope(team_scope)
            )
        } else {
            let max_opt = if raw < 0 {
                None
            } else {
                Some((raw as usize).min(MAX_BOT_SLOTS))
            };
            for &team in teams {
                self.bot_runtime
                    .class_manager
                    .set_max_class_count(team, class, max_opt);
            }
            let disp = max_opt.map_or(-1, |m| m as i32);
            format!(
                "MaxClass {} {class:?} set to {disp}\n",
                format_team_scope(team_scope)
            )
        }
    }

    pub(super) fn handle_weapon_restrict(&mut self, args: &CmdArgs) -> String {
        if args.argc() < 5 {
            return "Usage: bot weapon_restrict <axis|allies|both> <weapon> <0|1>\n".to_owned();
        }
        let Some(team_scope) = parse_admin_team_scope(args.argv(2)) else {
            return format!(
                "unknown team '{}' (expected axis/1, allies/2, or both/0)\n",
                args.argv(2)
            );
        };
        let weapon_tok = args.argv(3);
        let ids = resolve_weapon_restrict_ids(weapon_tok, team_scope);
        if ids.is_empty() {
            return format!(
                "unknown weapon '{}' (expected e.g. panzer, bazooka, mortar, flamer, mg42, \
                 riflenade, sniper, landmine, mp40, thompson, or numeric WP_* id)\n",
                weapon_tok
            );
        }
        let Some(restricted) = parse_bool_toggle(args.argv(4)) else {
            return "Usage: bot weapon_restrict <axis|allies|both> <weapon> <0|1>\n".to_owned();
        };
        for &wid in &ids {
            if restricted {
                self.bot_runtime
                    .weapon_restrictions
                    .disable_weapon(team_scope, None, wid);
            } else if team_scope.is_none() {
                self.bot_runtime
                    .weapon_restrictions
                    .enable_weapon(None, None, wid);
                self.bot_runtime
                    .weapon_restrictions
                    .enable_weapon(Some(BotTeam::Axis), None, wid);
                self.bot_runtime.weapon_restrictions.enable_weapon(
                    Some(BotTeam::Allies),
                    None,
                    wid,
                );
            } else {
                self.bot_runtime
                    .weapon_restrictions
                    .enable_weapon(team_scope, None, wid);
            }
        }
        let verb = if restricted { "restricted" } else { "allowed" };
        format!(
            "Weapon '{weapon_tok}' (ids={ids:?}) {verb} for {}.\n",
            format_team_scope(team_scope)
        )
    }
}
