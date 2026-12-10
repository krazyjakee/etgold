//! Native bot console/RCON commands, Omni-Bot compatibility config sync, status formatting, and
//! serverinfo `P` / `omnibot_playing` synchronization.

use std::fmt::Write as _;
use std::time::Instant;

use etgold_cvar::{CmdArgs, CvarFlags, strip_colors};
use etgold_net::EtGoldServerMode;

use crate::bots::{
    BOT_NAME_TAG, BotCommand, BotDifficulty, BotFillMode, BotTeam, MAX_BOT_SLOTS, load_omnibot_cfg,
    load_or_bake_navmesh_from_vfs, omnibot_difficulty_to_native, omnibot_max_bots_per_team_cap,
    parse_omnibot_class_token, sanitize_bot_name,
};
use crate::client::ClientSlotState;
use crate::interest::EntityTeam;
use crate::server::DedicatedServer;
use crate::server::engine_bridge::ServerState;
use crate::server::snapshots::team_from_player_state;

impl DedicatedServer {
    pub(in crate::server) fn format_bot_status(&self) -> String {
        if !self.native_bots_enabled() {
            let omnibot_enable = self.state.cvars.get_i32("omnibot_enable").unwrap_or(0);
            return format!(
                "bots: native_ai=disabled (Classic map uses Omni-Bot; bot_engine={}) bots={} \
                 humans={} omnibot_enable={omnibot_enable}\n",
                self.state.bot_engine.as_str(),
                self.state.active_bot_count(),
                self.state.human_client_count(),
            );
        }
        let cfg = &self.bot_runtime.manager.config;
        let (bot_ax, bot_al) = self.bot_runtime.manager.team_counts();
        let nav_str = self.state.world.navmesh().map_or_else(
            || "none".to_owned(),
            |nav| format!("{} polys", nav.total_polys()),
        );
        let mode_str = if self.territory_engine.is_some() {
            "territory".to_owned()
        } else if let Some(goals) = self.bot_runtime.classic_goals.as_ref() {
            format!(
                "classic({:?}, {} goals)",
                self.bot_runtime.classic_mode,
                goals.goals.len()
            )
        } else {
            "none".to_owned()
        };
        let mut out = format!(
            "bots: total={} (axis={} allies={}) humans={} engine={} enable={} fill={} min={} \
             max={} skill={} sleep_when_empty={} nav={} ai_mode={}\n{}\n",
            self.bot_runtime.manager.bot_count(),
            bot_ax,
            bot_al,
            self.state.human_client_count(),
            self.state.bot_engine.as_str(),
            u8::from(cfg.enable),
            self.bot_runtime.fill_mode.as_str(),
            cfg.min_players,
            cfg.max_bots,
            cfg.difficulty.as_i32(),
            u8::from(self.bot_runtime.scheduler.config.sleep_when_empty),
            nav_str,
            mode_str,
            self.bot_runtime.scheduler.telemetry().summary_line(),
        );
        for agent in self.bot_runtime.manager.agents() {
            let team_label = format!("{:?}", agent.team);
            let class_label = format!("{:?}", agent.class);
            let cid = agent.client_num as i32;
            let ps = self.hosts.active().client_player_state(cid);
            let pos = ps.origin;
            let seat = self
                .hosts
                .active()
                .bot_player_seat(cid)
                .map_or_else(String::new, |s| {
                    format!(
                        " seat={}:{}{}",
                        s.vehicle_entity_num,
                        s.seat_index,
                        self.bot_runtime.debug_vehicle_label(agent.client_num)
                    )
                });
            let path = agent.locomotion.path().map_or_else(
                || "none".to_owned(),
                |p| {
                    let wp = agent
                        .locomotion
                        .current_waypoint()
                        .map_or(-1.0, |w| w.pos.distance(pos));
                    format!(
                        "{}wp{} next={wp:.0}",
                        if p.partial { "partial:" } else { "" },
                        p.waypoints.len()
                    )
                },
            );
            let goal = agent.goal.map_or(-1.0, |g| g.distance(pos));
            let _ = writeln!(
                out,
                "  slot={:<3} {:<18} team={:<6} class={:<9} vital={:?} hp={} score={} \
                 pos=({:.0},{:.0},{:.0}){seat} job={} goal_dist={goal:.0} path={path}",
                agent.client_num,
                agent.name,
                team_label,
                class_label,
                agent.vital,
                ps.stats[0],
                ps.persistant[0],
                pos.x,
                pos.y,
                pos.z,
                self.bot_runtime.debug_job_label(agent.client_num),
            );
        }
        out
    }

    /// Synchronize active [`crate::bots::BotRuntime`] lifecycle with the current `bot_engine` /
    /// server mode whenever `bot_engine` changes on an already-loaded Classic map.
    pub(in crate::server) fn reconcile_bot_engine_state(&mut self) {
        if !self.game_initialized || self.state.mode != EtGoldServerMode::Classic {
            return;
        }
        if self.native_bots_enabled() {
            // Drop any legacy Omni-Bot slots not managed by `BotRuntime` so the two engines
            // never share or fight over Classic client slots.
            let unmanaged_bots: Vec<usize> = self
                .state
                .clients
                .iter()
                .enumerate()
                .filter_map(|(idx, slot)| {
                    let c = slot.as_ref()?;
                    (c.is_bot
                        && ServerState::is_live_client_state(c.state)
                        && self.bot_runtime.manager.agent(idx).is_none())
                    .then_some(idx)
                })
                .collect();
            let now = Instant::now();
            for slot_idx in unmanaged_bots {
                let _ = self.drop_client_slot(slot_idx, "Switched bot_engine to native", now);
            }
            if self.bot_runtime.classic_goals.is_none() && self.territory_engine.is_none() {
                let map_name = self.state.world.map_name.clone();
                let navmesh = load_or_bake_navmesh_from_vfs(
                    &self.state.vfs,
                    &self.state.config.fs_homepath,
                    &map_name,
                );
                if let Some(ref nav) = navmesh {
                    tracing::info!(
                        map = %map_name,
                        polys = nav.total_polys(),
                        offmesh = nav.offmesh_links.len(),
                        "loaded ENAV1 navmesh for Classic native bot AI"
                    );
                }
                self.state.world.set_navmesh(navmesh);
                let entity_string = self.state.world.collision().entity_string().to_owned();
                let gametype = self.state.config.gametype;
                self.bot_runtime.on_map_change(
                    &map_name,
                    &entity_string,
                    gametype,
                    false,
                    &self.state.vfs,
                );
                self.sync_native_serverinfo_status();
            }
        } else if self.bot_runtime.manager.bot_count() > 0
            || self.bot_runtime.classic_goals.is_some()
        {
            let native_slots: Vec<usize> = self
                .bot_runtime
                .manager
                .agents()
                .map(|a| a.client_num)
                .collect();
            let now = Instant::now();
            for slot_idx in native_slots {
                if !self.drop_client_slot(slot_idx, "Switched bot_engine away from native", now) {
                    self.bot_runtime.on_bot_removed(slot_idx);
                }
            }
            self.state.world.set_navmesh(None);
            self.bot_runtime.reset_for_classic_map();
            self.state
                .sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
        }
    }

    /// Synchronize standard ET:Legacy Omni-Bot configuration (`omnibot_enable`, `omnibot_path`,
    /// and `omni-bot.cfg`) into ETGold's native [`crate::bots::BotRuntime`] for any fields that
    /// were not explicitly overridden via `bot_*` cvars.
    pub(in crate::server) fn sync_omnibot_compat_config(&mut self) {
        self.reconcile_bot_engine_state();
        let Some(omnibot_enable) = self.state.cvars.get_i32("omnibot_enable") else {
            return;
        };
        let overrides = self.state.bot_cvar_overrides;
        let prev_min = self.bot_runtime.manager.config.min_players;
        let prev_floor = self.bot_runtime.omnibot_min_bots;
        let prev_max = self.bot_runtime.manager.config.max_bots;
        let prev_diff = self.bot_runtime.manager.config.difficulty;
        let prev_fill = self.bot_runtime.fill_mode;
        let prev_enable = self.bot_runtime.manager.config.enable;
        let prev_sleep = self.bot_runtime.scheduler.config.sleep_when_empty;

        if omnibot_enable == 0 {
            if self.bot_runtime.omnibot_cfg_applied {
                self.bot_runtime.omnibot_cfg_applied = false;
                if !overrides.min_players {
                    self.bot_runtime.manager.config.min_players = 0;
                    self.bot_runtime.omnibot_min_bots = 0;
                    let _ = self.state.cvars.force_set("bot_minplayers", "0");
                }
                if !overrides.fill_mode {
                    self.bot_runtime.fill_mode = BotFillMode::MinPlayers;
                    let mode_str = BotFillMode::MinPlayers.as_str();
                    let _ = self.state.cvars.force_set("bot_fill_mode", mode_str);
                }
                self.bot_runtime.quota_dirty = true;
                self.state
                    .sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
            }
            return;
        }

        let omnibot_path = self.state.cvars.get_str("omnibot_path");
        let loaded = load_omnibot_cfg(
            omnibot_path,
            &self.state.config.fs_basepath,
            &self.state.config.fs_homepath,
            &self.state.config.fs_game,
        );
        let Some((cfg_path, omni)) = loaded else {
            tracing::debug!(
                omnibot_path = omnibot_path.unwrap_or(""),
                "omnibot_enable is active but no omni-bot.cfg was found for native bot fallback"
            );
            return;
        };

        if !overrides.enable {
            self.bot_runtime.manager.config.enable = true;
            let _ = self.state.cvars.force_set("bot_enable", "1");
        }

        let omni_max = omni.max_bots.unwrap_or(-1);
        let omni_min = omni.min_bots.unwrap_or(-1);
        if !overrides.min_players {
            if omni_max > 0 {
                let target = (omni_max as usize).min(MAX_BOT_SLOTS);
                self.bot_runtime.manager.config.min_players = target;
                self.bot_runtime.omnibot_min_bots = if omni_min > 0 {
                    (omni_min as usize).min(MAX_BOT_SLOTS)
                } else {
                    0
                };
                if !overrides.fill_mode {
                    self.bot_runtime.fill_mode = BotFillMode::MinPlayers;
                    let mode_str = BotFillMode::MinPlayers.as_str();
                    let _ = self.state.cvars.force_set("bot_fill_mode", mode_str);
                }
                let target_str = target.to_string();
                let _ = self.state.cvars.force_set("bot_minplayers", &target_str);
            } else if omni_min > 0 {
                let target = (omni_min as usize).min(MAX_BOT_SLOTS);
                self.bot_runtime.manager.config.min_players = target;
                self.bot_runtime.omnibot_min_bots = target;
                if !overrides.fill_mode {
                    self.bot_runtime.fill_mode = BotFillMode::Fixed;
                    let mode_str = BotFillMode::Fixed.as_str();
                    let _ = self.state.cvars.force_set("bot_fill_mode", mode_str);
                }
                let target_str = target.to_string();
                let _ = self.state.cvars.force_set("bot_minplayers", &target_str);
            } else {
                self.bot_runtime.manager.config.min_players = 0;
                self.bot_runtime.omnibot_min_bots = 0;
                let _ = self.state.cvars.force_set("bot_minplayers", "0");
            }
        }

        if !overrides.max_bots
            && let Some(per_team) = omni.max_bots_per_team
            && let Some(cap) = omnibot_max_bots_per_team_cap(per_team)
        {
            self.bot_runtime.manager.config.max_bots = cap;
            let _ = self.state.cvars.force_set("bot_maxbots", &cap.to_string());
        }

        if !overrides.difficulty
            && let Some(raw_diff) = omni.current_difficulty
            && let Some(native_diff) = omnibot_difficulty_to_native(raw_diff)
        {
            self.bot_runtime.manager.config.difficulty = native_diff;
            let diff_str = native_diff.as_i32().to_string();
            let _ = self.state.cvars.force_set("bot_difficulty", &diff_str);
            let _ = self.state.cvars.force_set("bot_skill", &diff_str);
        }

        if !overrides.sleep_when_empty
            && let Some(sleep_bots) = omni.sleep_bots
        {
            self.bot_runtime.scheduler.config.sleep_when_empty = sleep_bots;
            let sleep_str = if sleep_bots { "1" } else { "0" };
            let _ = self
                .state
                .cvars
                .force_set("bot_sleep_when_empty", sleep_str);
        }

        let changed = self.bot_runtime.manager.config.min_players != prev_min
            || self.bot_runtime.omnibot_min_bots != prev_floor
            || self.bot_runtime.manager.config.max_bots != prev_max
            || self.bot_runtime.manager.config.difficulty != prev_diff
            || self.bot_runtime.fill_mode != prev_fill
            || self.bot_runtime.manager.config.enable != prev_enable
            || self.bot_runtime.scheduler.config.sleep_when_empty != prev_sleep;
        if changed || !self.bot_runtime.omnibot_cfg_applied {
            tracing::info!(
                path = %cfg_path.display(),
                min_players = self.bot_runtime.manager.config.min_players,
                min_bots_floor = self.bot_runtime.omnibot_min_bots,
                fill_mode = self.bot_runtime.fill_mode.as_str(),
                difficulty = self.bot_runtime.manager.config.difficulty.as_i32(),
                sleep_when_empty = self.bot_runtime.scheduler.config.sleep_when_empty,
                "applied omni-bot.cfg settings to native bot runtime"
            );
            self.bot_runtime.quota_dirty = true;
            if self.native_bots_enabled() {
                self.state
                    .sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
            }
        }
        self.bot_runtime.omnibot_cfg_applied = true;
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
        if args.argc() < 2 {
            return "Usage: bot <maxbots|minbots|difficulty|addbot|kickbot|kickall|\
                    balanceteams|rollcall|version|status>\n"
                .to_owned();
        }
        let sub = args.argv(1);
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
        if sub.eq_ignore_ascii_case("difficulty") {
            if args.argc() < 3 {
                return format!(
                    "Difficulty is {} ({:?})\n",
                    self.bot_runtime.manager.config.difficulty.as_i32(),
                    self.bot_runtime.manager.config.difficulty
                );
            }
            let Ok(raw) = args.argv(2).trim().parse::<i32>() else {
                return "Usage: bot difficulty <-1|0..6>\n".to_owned();
            };
            let diff = omnibot_difficulty_to_native(raw).unwrap_or(BotDifficulty::Hard);
            self.state.bot_cvar_overrides.difficulty = true;
            self.bot_runtime.manager.config.difficulty = diff;
            let diff_str = diff.as_i32().to_string();
            let _ = self.state.cvars.force_set("bot_difficulty", &diff_str);
            let _ = self.state.cvars.force_set("bot_skill", &diff_str);
            self.state
                .sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
            return format!("Difficulty set to {} ({diff:?})\n", diff.as_i32());
        }
        if sub.eq_ignore_ascii_case("addbot") {
            let team = if args.argc() >= 3 {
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
        if sub.eq_ignore_ascii_case("kickbot") {
            if args.argc() < 3 {
                return "Usage: bot kickbot <slot|name>\n".to_owned();
            }
            let target = args.args_from(2);
            let target_trimmed = target.trim();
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
            let found = slot_match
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
                                || (!target_untagged.is_empty()
                                    && untagged.contains(&target_untagged)))
                            .then(|| (idx, c.name().to_owned()))
                        })
                });
            let Some((slot, name)) = found else {
                return format!("Bot '{target_trimmed}' is not on the server.\n");
            };
            let _ = self.drop_client_slot(slot, "Bot kicked", now);
            self.sync_native_serverinfo_status();
            return format!("Kicked bot '{name}' (slot {slot}).\n");
        }
        if sub.eq_ignore_ascii_case("balanceteams") {
            return "BalanceTeams is 1 (native bots balance teams automatically).\n".to_owned();
        }
        if sub.eq_ignore_ascii_case("rollcall")
            || sub.eq_ignore_ascii_case("version")
            || sub.eq_ignore_ascii_case("status")
            || sub.eq_ignore_ascii_case("info")
        {
            return self.format_bot_status();
        }
        if sub.eq_ignore_ascii_case("help") {
            return "Native Omni-Bot compatible commands: bot maxbots, bot minbots, \
                    bot difficulty, bot addbot, bot kickbot, bot kickall, bot balanceteams, \
                    bot rollcall, bot version\n"
                .to_owned();
        }
        format!("Unknown bot subcommand '{sub}'. Run 'bot help' for supported commands.\n")
    }

    /// Keep `CS_SERVERINFO` status cvars (`P`, `omnibot_playing`) accurate whenever ETGold's
    /// built-in bot runtime owns the active map (both Classic `qagame` and Native `.egw` maps),
    /// ensuring server browsers and `getstatus` reflect live bot counts and team slots.
    pub(in crate::server) fn sync_native_serverinfo_status(&mut self) {
        if !self.native_bots_enabled() || !self.game_initialized {
            return;
        }
        let mut changed = false;
        let is_classic = self.state.mode == EtGoldServerMode::Classic;
        let bot_str = self.state.active_bot_count().to_string();
        if self.state.cvars.get("omnibot_playing").is_none() && is_classic {
            let _ = self.state.cvars.register(
                "omnibot_playing",
                &bot_str,
                CvarFlags::SERVERINFO_NOUPDATE | CvarFlags::ROM,
            );
            changed = true;
        } else if self.state.cvars.get("omnibot_playing").is_some()
            && self.state.cvars.get_str("omnibot_playing") != Some(bot_str.as_str())
        {
            let _ = self.state.cvars.force_set("omnibot_playing", &bot_str);
            changed = true;
        }
        let team_map = self.build_native_team_map_string();
        if self.state.cvars.get("P").is_none() && is_classic {
            let _ = self.state.cvars.register(
                "P",
                &team_map,
                CvarFlags::SERVERINFO_NOUPDATE | CvarFlags::ROM,
            );
            changed = true;
        } else if self.state.cvars.get("P").is_some()
            && self.state.cvars.get_str("P") != Some(team_map.as_str())
        {
            let _ = self.state.cvars.force_set("P", &team_map);
            changed = true;
        }
        if changed {
            let serverinfo = self.state.build_serverinfo().to_wire_string();
            self.state.world.set_configstring(0, &serverinfo);
            self.state.invalidate_oob_cache();
        }
    }

    /// Compute ET's compact `P` team-map string (`-` empty, `1` Axis, `2` Allies, `3` Spectator)
    /// across active slots up to the highest connected client slot.
    fn build_native_team_map_string(&self) -> String {
        let mut last_live = None;
        for (idx, slot) in self.state.clients.iter().enumerate() {
            if slot
                .as_ref()
                .is_some_and(|c| ServerState::is_live_client_state(c.state))
            {
                last_live = Some(idx);
            }
        }
        let Some(last) = last_live else {
            return String::new();
        };
        let mut out = String::with_capacity(last + 1);
        for slot_idx in 0..=last {
            let Some(client) = self.state.clients[slot_idx].as_ref() else {
                out.push('-');
                continue;
            };
            if !ServerState::is_live_client_state(client.state) {
                out.push('-');
                continue;
            }
            let ps = self.hosts.active().client_player_state(slot_idx as i32);
            let ch = match team_from_player_state(&ps) {
                EntityTeam::Axis => '1',
                EntityTeam::Allies => '2',
                EntityTeam::Neutral => '3',
            };
            out.push(ch);
        }
        out
    }
}
