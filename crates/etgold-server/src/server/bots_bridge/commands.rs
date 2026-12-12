//! Native bot console/RCON commands, full Omni-Bot administration/diagnostic parity,
//! Omni-Bot compatibility config sync, status formatting, and serverinfo `P` /
//! `omnibot_playing` synchronization.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::Instant;

use etgold_cvar::{CmdArgs, CvarFlags, strip_colors};
use etgold_net::EtGoldServerMode;
use etgold_physics::bg_classes::{
    WP_BAZOOKA, WP_GARAND, WP_GPG40, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_K43,
    WP_LANDMINE, WP_M7, WP_MOBILE_BROWNING, WP_MOBILE_MG42, WP_MORTAR, WP_MORTAR2, WP_PANZERFAUST,
};
use etgold_physics::weapon::{WP_DYNAMITE, WP_SATCHEL};
use glam::Vec3;

use super::authoring::forward_dir_from_angles;
use crate::bots::runtime::BotDebugFlags;
use crate::bots::{
    BOT_NAME_TAG, BotCommand, BotDifficultyMode, BotFillMode, BotMoveSkill, BotRoleMask, BotTeam,
    MAX_BOT_SLOTS, canonical_weapon_name_to_et_id, load_omnibot_cfg, load_or_bake_navmesh_from_vfs,
    omnibot_difficulty_to_native, omnibot_max_bots_per_team_cap, parse_omnibot_class_token,
    sanitize_bot_name,
};
use crate::client::ClientSlotState;
use crate::interest::EntityTeam;
use crate::server::DedicatedServer;
use crate::server::engine_bridge::ServerState;
use crate::server::snapshots::team_from_player_state;

/// Caller identity and privilege context for `bot <subcmd>` execution.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::server) enum BotCommandCaller {
    /// Local dedicated server console or authenticated RCON session.
    ConsoleOrRcon,
    /// In-game connected client slot (authoring requires `sv_cheats 1` or `is_admin = true`;
    /// server administration requires `is_admin = true`).
    #[allow(dead_code)]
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
             max={} skill={} moveskill={} balance={} paused={} sleep_when_empty={} nav={} \
             ai_mode={}\n{}\n",
            self.bot_runtime.manager.bot_count(),
            bot_ax,
            bot_al,
            self.state.human_client_count(),
            self.state.bot_engine.as_str(),
            u8::from(cfg.enable),
            self.bot_runtime.fill_mode.as_str(),
            cfg.min_players,
            cfg.max_bots,
            cfg.difficulty_mode.as_i32(),
            cfg.move_skill.as_i32(),
            u8::from(self.bot_runtime.balance_teams),
            u8::from(self.bot_runtime.bots_paused),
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
            let (forward, right) = self
                .state
                .clients
                .get(agent.client_num)
                .and_then(Option::as_ref)
                .map_or((0, 0), |c| {
                    (c.last_usercmd.forward_move, c.last_usercmd.right_move)
                });
            let _ = writeln!(
                out,
                "  slot={:<3} {:<18} team={:<6} class={:<9} vital={:?} hp={} score={} \
                 pos=({:.0},{:.0},{:.0}){seat} job={} goal_dist={goal:.0} path={path} \
                 move=({forward},{right}) speed_xy={:.0} stalled={}",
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
                ps.velocity.truncate().length(),
                agent.locomotion.is_stalled(),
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
                self.bot_runtime.on_map_change_with_world(
                    &map_name,
                    &entity_string,
                    gametype,
                    false,
                    &self.state.vfs,
                    Some(self.state.world.collision()),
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
            self.bot_runtime.max_bots_per_team = Some((per_team as usize).min(MAX_BOT_SLOTS / 2));
            self.bot_runtime.manager.config.max_bots = cap;
            let _ = self.state.cvars.force_set("bot_maxbots", &cap.to_string());
        }

        if let Some(balance) = omni.balance_teams {
            self.bot_runtime.balance_teams = balance;
        }

        if !overrides.difficulty
            && let Some(raw_diff) = omni.current_difficulty
            && let Some(native_diff) = omnibot_difficulty_to_native(raw_diff)
        {
            self.bot_runtime.manager.config.difficulty = native_diff;
            self.bot_runtime.manager.config.difficulty_mode = BotDifficultyMode::Fixed(native_diff);
            let diff_str = native_diff.as_i32().to_string();
            let _ = self.state.cvars.force_set("bot_difficulty", &diff_str);
            let _ = self.state.cvars.force_set("bot_skill", &diff_str);
        }

        if !overrides.move_skill
            && let Some(ms) = omni.combat_movement.resolved_move_skill()
        {
            self.bot_runtime.set_move_skill(ms);
            let ms_str = ms.as_i32().to_string();
            let _ = self.state.cvars.force_set("bot_moveskill", &ms_str);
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

        self.bot_runtime
            .weapon_restrictions
            .apply_omnibot_heavy_weapons(&omni.heavy_weapons);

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

        // --- In-game Goal & Nav Authoring (permission/cheat validated) ---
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

        // --- Diagnostics & Live Scripting ---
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

        // --- Read-only Status & Help ---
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

        // --- Server Administration Commands ---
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

    fn find_live_bot_slot(&self, target_trimmed: &str) -> Option<(usize, String)> {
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

    fn handle_maxbotsperteam(&mut self, args: &CmdArgs, now: Instant) -> String {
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

    fn handle_balanceteams(&mut self, args: &CmdArgs, now: Instant) -> String {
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

    fn handle_class_limit_command(&mut self, args: &CmdArgs, is_min: bool) -> String {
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

    fn handle_weapon_restrict(&mut self, args: &CmdArgs) -> String {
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

    fn handle_debugbot(&mut self, args: &CmdArgs) -> String {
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

    fn handle_show_routes(&self) -> String {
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

    fn handle_show_scripts(&mut self) -> String {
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

    fn handle_reload_scripts(&mut self) -> String {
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
