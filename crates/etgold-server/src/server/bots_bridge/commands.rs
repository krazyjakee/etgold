//! Native bot console/RCON command dispatch, Omni-Bot command parity, and caller authorization.

use std::fmt::Write as _;
use std::time::Instant;

use etgold_cvar::{CmdArgs, CvarFlags};
use glam::Vec3;

use super::authoring::forward_dir_from_angles;
use crate::bots::{
    BotCommand, BotDifficultyMode, BotFillMode, BotMoveSkill, BotTeam, MAX_BOT_SLOTS,
    omnibot_difficulty_to_native, parse_omnibot_class_token, sanitize_bot_name,
};
use crate::client::ClientSlotState;
use crate::server::DedicatedServer;

/// Caller identity and privilege context for `bot <subcmd>` execution.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::server) enum BotCommandCaller {
    /// Local dedicated server console or authenticated RCON session.
    ConsoleOrRcon,
    /// In-game connected client slot (authoring requires `sv_cheats 1` or `is_admin = true`;
    /// server administration requires `is_admin = true`).
    Client {
        slot_idx: usize,
        origin: Vec3,
        view_angles: Vec3,
        is_admin: bool,
    },
}

impl BotCommandCaller {
    #[inline]
    pub(super) const fn default_origin(self) -> Vec3 {
        match self {
            Self::ConsoleOrRcon => Vec3::ZERO,
            Self::Client { origin, .. } => origin,
        }
    }

    pub(super) fn default_aim_dir(self) -> Vec3 {
        match self {
            Self::ConsoleOrRcon => Vec3::X,
            Self::Client { view_angles, .. } => forward_dir_from_angles(view_angles),
        }
    }
}

/// Parse a standard `0|1` / `true|false` / `on|off` boolean console toggle.
pub(super) fn parse_bool_toggle(token: &str) -> Option<bool> {
    match token.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" | "enable" | "enabled" => Some(true),
        "0" | "false" | "off" | "no" | "disable" | "disabled" => Some(false),
        _ => None,
    }
}

impl DedicatedServer {
    fn check_admin_permission(&self, caller: BotCommandCaller) -> Result<(), String> {
        match caller {
            BotCommandCaller::ConsoleOrRcon | BotCommandCaller::Client { is_admin: true, .. } => {
                Ok(())
            }
            BotCommandCaller::Client {
                slot_idx,
                is_admin: false,
                ..
            } => {
                tracing::debug!(
                    slot_idx,
                    "rejected unauthorized client bot administration command"
                );
                Err(
                    "Permission denied: bot administration requires server console/RCON \
                     authorization.\n"
                        .to_owned(),
                )
            }
        }
    }

    /// Execute a parsed native [`BotCommand`] (`AddBot` / `KickBots`) and return human-readable
    /// console output.
    pub(in crate::server) fn execute_native_bot_command(
        &mut self,
        parsed: BotCommand,
        now: Instant,
    ) -> String {
        let max_clients = self.state.effective_max_clients();
        let occupied: Vec<bool> = (0..max_clients)
            .map(|i| {
                self.state
                    .clients
                    .get(i)
                    .and_then(Option::as_ref)
                    .is_some_and(|c| c.state != ClientSlotState::Free)
            })
            .collect();
        let (human_axis, human_allies) = self.count_human_teams();
        let is_add = matches!(parsed, BotCommand::AddBot { .. });
        match self.bot_runtime.manager.execute_command(
            parsed,
            max_clients,
            human_axis,
            human_allies,
            &occupied,
        ) {
            Ok(res) => {
                if is_add {
                    let mut lines = String::new();
                    for spawned in res.added {
                        let name = spawned.name.clone();
                        let slot = spawned.client_num;
                        let team = spawned.team;
                        let class = spawned.class;
                        match self.spawn_bot_slot(spawned, now) {
                            Ok(()) => {
                                let _ = writeln!(
                                    lines,
                                    "Added bot '{name}' in slot {slot} ({team:?}/{class:?})."
                                );
                            }
                            Err(err) => {
                                let _ = writeln!(lines, "Failed to add bot '{name}': {err}");
                            }
                        }
                    }
                    self.sync_native_serverinfo_status();
                    return lines;
                }
                let mut count = 0usize;
                for slot in res.kicked {
                    if self.drop_client_slot(slot, "Bot kicked", now) {
                        count += 1;
                    }
                }
                if count > 0 {
                    self.sync_native_serverinfo_status();
                }
                format!("Kicked {count} bot(s).\n")
            }
            Err(err) => format!("{err}\n"),
        }
    }

    /// Handle standard Omni-Bot `bot <subcmd>` console / RCON commands whenever ETGold's
    /// built-in bot runtime owns the active map (Classic or Native), so server admins can manage
    /// bots identically across all maps.
    pub(in crate::server) fn execute_omnibot_console_command(
        &mut self,
        args: &CmdArgs,
        now: Instant,
    ) -> String {
        self.execute_omnibot_command_with_caller(args, BotCommandCaller::ConsoleOrRcon, now)
    }

    /// Execute a `bot <subcmd>` command sent by a connected client slot, enforcing client
    /// permission and `sv_cheats` checks via [`BotCommandCaller::Client`].
    pub(in crate::server) fn execute_client_bot_command(
        &mut self,
        slot_idx: usize,
        args: &CmdArgs,
        now: Instant,
    ) -> String {
        let is_admin = self
            .state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .is_some_and(|c| !c.is_bot && c.addr.ip().is_loopback());
        let ps = self.hosts.active().client_player_state(slot_idx as i32);
        let caller = BotCommandCaller::Client {
            slot_idx,
            origin: ps.origin,
            view_angles: ps.viewangles,
            is_admin,
        };
        self.execute_omnibot_command_with_caller(args, caller, now)
    }

    /// Execute a `bot <subcmd>` command with explicit caller authorization & spatial context
    /// (server console/RCON vs connected in-game client).
    pub(in crate::server) fn execute_omnibot_command_with_caller(
        &mut self,
        args: &CmdArgs,
        caller: BotCommandCaller,
        now: Instant,
    ) -> String {
        if args.argc() < 2 {
            return Self::format_bot_help();
        }
        let sub = args.argv(1);

        if sub.eq_ignore_ascii_case("goal_create") {
            return self.handle_goal_create(args, caller);
        }
        if sub.eq_ignore_ascii_case("goal_edit") {
            return self.handle_goal_edit(args, caller);
        }
        if sub.eq_ignore_ascii_case("goal_addaim") {
            return self.handle_goal_addaim(args, caller);
        }
        if sub.eq_ignore_ascii_case("goal_delete") {
            return self.handle_goal_delete(args, caller);
        }
        if sub.eq_ignore_ascii_case("goal_list") {
            return self.handle_goal_list(args, caller);
        }
        if sub.eq_ignore_ascii_case("goal_save") {
            return self.handle_goal_save(args, caller);
        }
        if sub.eq_ignore_ascii_case("nav_rebake") {
            return self.handle_nav_rebake(caller);
        }
        if sub.eq_ignore_ascii_case("nav_link_add") {
            return self.handle_nav_link_add(args, caller);
        }
        if sub.eq_ignore_ascii_case("nav_link_remove") {
            return self.handle_nav_link_remove(args, caller);
        }

        if sub.eq_ignore_ascii_case("debugbot") {
            if let Err(msg) = self.check_authoring_permission(caller) {
                return msg;
            }
            return self.handle_debugbot(args);
        }
        if sub.eq_ignore_ascii_case("show_goals") {
            let pattern = if args.argc() >= 3 { args.argv(2) } else { "*" };
            return self.format_goals_table(pattern);
        }
        if sub.eq_ignore_ascii_case("show_routes") {
            return self.handle_show_routes();
        }
        if sub.eq_ignore_ascii_case("show_scripts") {
            return self.handle_show_scripts();
        }
        if sub.eq_ignore_ascii_case("reload_scripts") {
            if let Err(msg) = self.check_authoring_permission(caller) {
                return msg;
            }
            return self.handle_reload_scripts();
        }

        if sub.eq_ignore_ascii_case("rollcall")
            || sub.eq_ignore_ascii_case("version")
            || sub.eq_ignore_ascii_case("status")
            || sub.eq_ignore_ascii_case("info")
        {
            return self.format_bot_status();
        }
        if sub.eq_ignore_ascii_case("help") {
            return Self::format_bot_help();
        }

        if let Err(msg) = self.check_admin_permission(caller) {
            return msg;
        }

        if sub.eq_ignore_ascii_case("maxbots") {
            if args.argc() < 3 {
                let cur = self.bot_runtime.manager.config.min_players;
                let display = if cur == 0 { -1 } else { cur as i32 };
                return format!("MaxBots is {display}\n");
            }
            let Ok(val) = args.argv(2).trim().parse::<i32>() else {
                return "Usage: bot maxbots <count|-1>\n".to_owned();
            };
            let target = if val <= 0 {
                0
            } else {
                (val as usize).min(MAX_BOT_SLOTS)
            };
            self.state.bot_cvar_overrides.min_players = true;
            self.state.bot_cvar_overrides.fill_mode = true;
            self.bot_runtime.manager.config.min_players = target;
            self.bot_runtime.fill_mode = BotFillMode::MinPlayers;
            if target > 0 {
                self.state.bot_cvar_overrides.enable = true;
                self.bot_runtime.manager.config.enable = true;
                let _ = self.state.cvars.force_set("bot_enable", "1");
            }
            let target_str = target.to_string();
            let _ = self.state.cvars.force_set("bot_minplayers", &target_str);
            let mode_str = BotFillMode::MinPlayers.as_str();
            let _ = self.state.cvars.force_set("bot_fill_mode", mode_str);
            self.bot_runtime.quota_dirty = true;
            self.reconcile_bot_quota(now);
            self.state
                .sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
            return format!(
                "MaxBots set to {}\n",
                if target == 0 { -1 } else { target as i32 }
            );
        }
        if sub.eq_ignore_ascii_case("minbots") {
            if args.argc() < 3 {
                let cur = self.bot_runtime.omnibot_min_bots;
                let display = if cur == 0 { -1 } else { cur as i32 };
                return format!("MinBots is {display}\n");
            }
            let Ok(val) = args.argv(2).trim().parse::<i32>() else {
                return "Usage: bot minbots <count|-1>\n".to_owned();
            };
            let floor = if val <= 0 {
                0
            } else {
                (val as usize).min(MAX_BOT_SLOTS)
            };
            self.state.bot_cvar_overrides.min_players = true;
            self.bot_runtime.omnibot_min_bots = floor;
            if floor > 0 && self.bot_runtime.manager.config.min_players == 0 {
                self.state.bot_cvar_overrides.enable = true;
                self.bot_runtime.manager.config.enable = true;
                let _ = self.state.cvars.force_set("bot_enable", "1");
            }
            self.bot_runtime.quota_dirty = true;
            self.reconcile_bot_quota(now);
            return format!(
                "MinBots set to {}\n",
                if floor == 0 { -1 } else { floor as i32 }
            );
        }
        if sub.eq_ignore_ascii_case("maxbotsperteam") {
            return self.handle_maxbotsperteam(args, now);
        }
        if sub.eq_ignore_ascii_case("difficulty") {
            if args.argc() < 3 {
                return match self.bot_runtime.manager.config.difficulty_mode {
                    BotDifficultyMode::PerBotRandom => {
                        "Difficulty is -1 (PerBotRandom)\n".to_owned()
                    }
                    BotDifficultyMode::Fixed(d) => {
                        format!("Difficulty is {} ({d:?})\n", d.as_i32())
                    }
                };
            }
            let Ok(raw) = args.argv(2).trim().parse::<i32>() else {
                return "Usage: bot difficulty <-1|0..6>\n".to_owned();
            };
            self.state.bot_cvar_overrides.difficulty = true;
            let mode = BotDifficultyMode::from_i32(raw);
            self.bot_runtime.manager.config.difficulty_mode = mode;
            if let Some(diff) = omnibot_difficulty_to_native(raw) {
                self.bot_runtime.manager.config.difficulty = diff;
            }
            let diff_str = mode.as_i32().to_string();
            let _ = self.state.cvars.force_set("bot_difficulty", &diff_str);
            let _ = self.state.cvars.force_set("bot_skill", &diff_str);
            self.state
                .sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
            return match mode {
                BotDifficultyMode::PerBotRandom => {
                    "Difficulty set to -1 (PerBotRandom)\n".to_owned()
                }
                BotDifficultyMode::Fixed(diff) => {
                    format!("Difficulty set to {} ({diff:?})\n", diff.as_i32())
                }
            };
        }
        if sub.eq_ignore_ascii_case("moveskill") {
            if args.argc() < 3 {
                let ms = self.bot_runtime.move_skill();
                return format!("MoveSkill is {} ({ms:?})\n", ms.as_i32());
            }
            let Ok(raw) = args.argv(2).trim().parse::<i32>() else {
                return "Usage: bot moveskill <0..4>\n".to_owned();
            };
            if !(0..=4).contains(&raw) {
                return "Usage: bot moveskill <0..4>\n".to_owned();
            }
            let ms = BotMoveSkill::from_i32(raw);
            self.state.bot_cvar_overrides.move_skill = true;
            self.bot_runtime.set_move_skill(ms);
            let ms_str = ms.as_i32().to_string();
            let _ = self.state.cvars.force_set("bot_moveskill", &ms_str);
            return format!("MoveSkill set to {} ({ms:?})\n", ms.as_i32());
        }
        if sub.eq_ignore_ascii_case("addbot") {
            let mut team = if args.argc() >= 3 {
                match BotTeam::parse(args.argv(2)) {
                    Some(BotTeam::Spectator) => {
                        return "cannot add a bot to spectator team\n".to_owned();
                    }
                    Some(t) => Some(t),
                    None => {
                        return format!(
                            "unknown team '{}' (expected 1/axis/r or 2/allies/b)\n",
                            args.argv(2)
                        );
                    }
                }
            } else {
                None
            };
            if let Some(per_team) = self.bot_runtime.max_bots_per_team {
                let (bot_ax, bot_al) = self.bot_runtime.manager.team_counts();
                match team {
                    Some(BotTeam::Axis) if bot_ax >= per_team => {
                        return format!("Axis already at MaxBotsPerTeam ({per_team}).\n");
                    }
                    Some(BotTeam::Allies) if bot_al >= per_team => {
                        return format!("Allies already at MaxBotsPerTeam ({per_team}).\n");
                    }
                    None => {
                        if bot_ax >= per_team && bot_al >= per_team {
                            return format!("Both teams already at MaxBotsPerTeam ({per_team}).\n");
                        } else if bot_ax >= per_team {
                            team = Some(BotTeam::Allies);
                        } else if bot_al >= per_team {
                            team = Some(BotTeam::Axis);
                        }
                    }
                    _ => {}
                }
            }
            let class = if args.argc() >= 4 {
                match parse_omnibot_class_token(args.argv(3)) {
                    Some(c) => Some(c),
                    None => {
                        return format!(
                            "unknown class '{}' (expected 1..5 or \
                             soldier/medic/engineer/fieldops/covertops)\n",
                            args.argv(3)
                        );
                    }
                }
            } else {
                None
            };
            let name = if args.argc() >= 5 {
                let clean = sanitize_bot_name(&args.args_from(4));
                (!clean.is_empty()).then_some(clean)
            } else {
                None
            };
            return self.execute_native_bot_command(BotCommand::AddBot { team, class, name }, now);
        }
        if sub.eq_ignore_ascii_case("kickall") {
            self.state.bot_cvar_overrides.min_players = true;
            self.bot_runtime.manager.config.min_players = 0;
            self.bot_runtime.omnibot_min_bots = 0;
            let _ = self.state.cvars.force_set("bot_minplayers", "0");
            self.state
                .sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
            return self.execute_native_bot_command(BotCommand::KickBots { team: None }, now);
        }
        if sub.eq_ignore_ascii_case("kickbots") {
            let team = if args.argc() >= 3 {
                match BotTeam::parse(args.argv(2)) {
                    Some(BotTeam::Axis) => Some(BotTeam::Axis),
                    Some(BotTeam::Allies) => Some(BotTeam::Allies),
                    _ => {
                        return format!(
                            "unknown team '{}' (expected 1/axis/r or 2/allies/b)\n",
                            args.argv(2)
                        );
                    }
                }
            } else {
                None
            };
            return self.execute_native_bot_command(BotCommand::KickBots { team }, now);
        }
        if sub.eq_ignore_ascii_case("kickbot") {
            if args.argc() < 3 {
                return "Usage: bot kickbot <slot|name>\n".to_owned();
            }
            let target = args.args_from(2);
            let target_trimmed = target.trim();
            let Some((slot, name)) = self.find_live_bot_slot(target_trimmed) else {
                return format!("Bot '{target_trimmed}' is not on the server.\n");
            };
            let _ = self.drop_client_slot(slot, "Bot kicked", now);
            self.sync_native_serverinfo_status();
            return format!("Kicked bot '{name}' (slot {slot}).\n");
        }
        if sub.eq_ignore_ascii_case("balanceteams") {
            return self.handle_balanceteams(args, now);
        }
        if sub.eq_ignore_ascii_case("minclass") {
            return self.handle_class_limit_command(args, true);
        }
        if sub.eq_ignore_ascii_case("maxclass") {
            return self.handle_class_limit_command(args, false);
        }
        if sub.eq_ignore_ascii_case("weapon_restrict") {
            return self.handle_weapon_restrict(args);
        }
        if sub.eq_ignore_ascii_case("sleepbots") {
            if args.argc() < 3 {
                return format!(
                    "SleepBots is {}\n",
                    u8::from(self.bot_runtime.scheduler.config.sleep_when_empty)
                );
            }
            let Some(sleep) = parse_bool_toggle(args.argv(2)) else {
                return "Usage: bot sleepbots <0|1>\n".to_owned();
            };
            self.state.bot_cvar_overrides.sleep_when_empty = true;
            self.bot_runtime.scheduler.config.sleep_when_empty = sleep;
            let _ = self
                .state
                .cvars
                .force_set("bot_sleep_when_empty", if sleep { "1" } else { "0" });
            return format!("SleepBots set to {}\n", u8::from(sleep));
        }
        if sub.eq_ignore_ascii_case("pause") {
            if args.argc() < 3 {
                return format!("BotsPaused is {}\n", u8::from(self.bot_runtime.bots_paused));
            }
            let Some(paused) = parse_bool_toggle(args.argv(2)) else {
                return "Usage: bot pause <0|1>\n".to_owned();
            };
            self.bot_runtime.bots_paused = paused;
            let _ = self
                .state
                .cvars
                .force_set("bot_pause", if paused { "1" } else { "0" });
            return format!(
                "BotsPaused set to {} (bot slots remain connected).\n",
                u8::from(paused)
            );
        }
        format!("Unknown bot subcommand '{sub}'. Run 'bot help' for supported commands.\n")
    }

    fn format_bot_help() -> String {
        "Native Omni-Bot compatible commands:\n\
         Admin: bot maxbots [n|-1], bot minbots [n|-1], bot maxbotsperteam [n|-1], \
         bot difficulty [-1|0..6], bot moveskill [0..4], bot addbot [team] [class] [name], \
         bot kickbot <slot|name>, bot kickbots [team], bot kickall, bot balanceteams [0|1], \
         bot minclass <team> <class> [n], bot maxclass <team> <class> [n|-1], \
         bot weapon_restrict <team> <weapon> <0|1>, bot sleepbots [0|1], bot pause [0|1], \
         bot rollcall, bot status, bot version, bot help\n\
         Diagnostics/Scripts: bot debugbot <slot|name|all> <info|aim|path|goals|fpinfo|off>, \
         bot show_goals [pattern], bot show_routes, bot show_scripts, bot reload_scripts\n\
         Authoring (sv_cheats/RCON): bot goal_create <type> [name] [x y z], \
         bot goal_edit <name> <prop> <val>, bot goal_addaim <name> [x y z], \
         bot goal_delete <name>, bot goal_list [pattern], bot goal_save [map_name], \
         bot nav_rebake, \
         bot nav_link_add <ladder|jump|drop|teleport> <x1 y1 z1> <x2 y2 z2> [bidir], \
         bot nav_link_remove <index>\n"
            .to_owned()
    }
}
