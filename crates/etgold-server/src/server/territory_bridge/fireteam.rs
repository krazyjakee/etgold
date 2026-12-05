use etgold_cvar::{CmdArgs, strip_colors};
use etgold_net::EtGoldServerMode;

use super::sanitize_territory_text;
use crate::bots::BotClass;
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::server::engine_bridge::ServerState;
use crate::server::snapshots::team_from_player_state;
use crate::server::{
    CS_FIRETEAMS, CS_FIRETEAMS_EXT, DedicatedServer, MAX_CLASSIC_FIRETEAMS, MAX_FIRETEAMS_EXT,
};
use crate::territory::{
    ExpandedFireteamManager, MAX_NATIVE_FIRETEAMS_PER_TEAM, NATIVE_FIRETEAM_NAMES_ALLIES,
    NATIVE_FIRETEAM_NAMES_AXIS,
};

/// Target size (1 human leader + up to 3 teammate bots) when auto-populating a human's squad on a
/// Native server with bots, leaving slots free up to 8 for manual invites or other humans.
const AUTO_SQUAD_TARGET_SIZE: usize = 4;

/// Minimum interval (ms) between periodic human+bot auto-squad top-up checks.
pub(in crate::server) const AUTO_SQUAD_INTERVAL_MS: i32 = 1_000;

impl DedicatedServer {
    /// Whether ETGold's server-side fireteam manager is active (all Native maps and any map with
    /// an active Territory engine). Classic servers with external `qagame` handle `fireteam`
    /// inside `qagame`.
    #[inline]
    pub(in crate::server) const fn native_fireteams_enabled(&self) -> bool {
        self.territory_engine.is_some() || matches!(self.state.mode, EtGoldServerMode::Native)
    }

    /// Active server-side fireteam manager (the Territory engine's manager when Territory is
    /// active, otherwise the standalone Native fireteam manager).
    #[inline]
    pub(in crate::server) fn active_fireteams(&self) -> &ExpandedFireteamManager {
        self.territory_engine
            .as_ref()
            .map_or(&self.standalone_fireteams, |e| &e.fireteams)
    }

    /// Mutable reference to the active server-side fireteam manager.
    #[inline]
    pub(in crate::server) fn active_fireteams_mut(&mut self) -> &mut ExpandedFireteamManager {
        self.territory_engine
            .as_mut()
            .map_or(&mut self.standalone_fireteams, |e| &mut e.fireteams)
    }

    /// Resolve a `fireteam` target argument (`<slot|name>`), supporting both ET:Legacy's 1-based
    /// client numbers (`cid + 1`, sent by `mp_fireteamadmin` / `mp_fireteamwindow`) and 0-based
    /// console slot indices, plus color-stripped case-insensitive player names.
    fn resolve_fireteam_target_client(
        &self,
        token: &str,
        caller_cid: i32,
        prefer_member_of: Option<u16>,
        required_team: Option<EntityTeam>,
    ) -> Option<(usize, String)> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return None;
        }
        let live_slot = |slot_idx: usize| -> Option<(usize, String)> {
            let c = self.state.clients.get(slot_idx)?.as_ref()?;
            ServerState::is_live_client_state(c.state).then(|| (slot_idx, c.name().to_owned()))
        };
        let matches_context = |slot_idx: usize| -> bool {
            let target_cid = slot_idx as i32;
            if target_cid == caller_cid {
                return false;
            }
            if let Some(ft_id) = prefer_member_of {
                return self
                    .active_fireteams()
                    .get(ft_id)
                    .is_some_and(|ft| ft.members.contains(&target_cid));
            }
            if let Some(team) = required_team {
                let ps = self.hosts.active().client_player_state(target_cid);
                return team_from_player_state(&ps) == team
                    && self.active_fireteams().fireteam_of(target_cid).is_none();
            }
            true
        };

        if let Ok(num) = trimmed.parse::<usize>() {
            // Prefer ET:Legacy 1-based (`cid + 1`) when it matches the expected fireteam/team
            // context so client UI menu clicks always hit the exact selected player.
            if let Some(one_based) = num.checked_sub(1)
                && let Some(hit) = live_slot(one_based)
                && matches_context(one_based)
            {
                return Some(hit);
            }
            // Fall back to 0-based slot index (console commands & legacy tests).
            if let Some(hit) = live_slot(num)
                && matches_context(num)
            {
                return Some(hit);
            }
            // Neither satisfied the strict context: still resolve a live slot so callers can
            // produce an accurate error message ("not on your team", "not in your fireteam", etc.).
            if let Some(one_based) = num.checked_sub(1)
                && one_based as i32 != caller_cid
                && let Some(hit) = live_slot(one_based)
            {
                return Some(hit);
            }
            if let Some(hit) = live_slot(num) {
                return Some(hit);
            }
            return None;
        }

        let needle = strip_colors(trimmed);
        self.state
            .clients
            .iter()
            .enumerate()
            .find_map(|(idx, slot)| {
                let c = slot.as_ref()?;
                if !ServerState::is_live_client_state(c.state) {
                    return None;
                }
                let raw = c.name();
                (raw.eq_ignore_ascii_case(trimmed)
                    || strip_colors(raw).eq_ignore_ascii_case(&needle))
                .then(|| (idx, raw.to_owned()))
            })
    }

    pub(in crate::server) fn handle_territory_fireteam(&mut self, slot_idx: usize, args: &CmdArgs) {
        let cid = slot_idx as i32;
        let ps = self.hosts.active().client_player_state(cid);
        let team = team_from_player_state(&ps);
        if team == EntityTeam::Neutral {
            self.state.send_server_command(
                cid,
                "cpm \"Join Axis or Allies before using fireteam commands.\"",
            );
            return;
        }
        let sub = args.argv(1);
        if sub.eq_ignore_ascii_case("create") {
            let private = args.argc() >= 3
                && (args.argv(2).eq_ignore_ascii_case("private") || args.argv(2) == "1");
            let res = self
                .active_fireteams_mut()
                .create_fireteam(team, cid, private);
            match res {
                Ok(ft_id) => {
                    self.fireteam_opted_out.remove(&slot_idx);
                    let ft_name = self
                        .active_fireteams()
                        .get(ft_id)
                        .map_or("Fireteam", |f| f.name.as_str())
                        .to_owned();
                    self.publish_fireteam_configstrings();
                    if self.territory_engine.is_some() {
                        self.sync_territory_clients_state();
                    }
                    self.state
                        .send_server_command(cid, &format!("cpm \"Created fireteam {ft_name}.\""));
                }
                Err(err) => {
                    let msg = sanitize_territory_text(&err.to_string());
                    self.state
                        .send_server_command(cid, &format!("cpm \"{msg}\""));
                }
            }
        } else if sub.eq_ignore_ascii_case("invite") {
            if args.argc() < 3 {
                self.state
                    .send_server_command(cid, "cpm \"Usage: fireteam invite <slot|name>\"");
                return;
            }
            let Some((target_slot, target_name)) =
                self.resolve_fireteam_target_client(args.argv(2), cid, None, Some(team))
            else {
                self.state
                    .send_server_command(cid, "cpm \"Player not found.\"");
                return;
            };
            let target_cid = target_slot as i32;
            let target_ps = self.hosts.active().client_player_state(target_cid);
            if team_from_player_state(&target_ps) != team {
                self.state
                    .send_server_command(cid, "cpm \"Cannot invite an opposing team player.\"");
                return;
            }
            let Some((ft_id, ft_leader, ft_name)) = self
                .active_fireteams()
                .fireteam_of(cid)
                .map(|ft| (ft.id, ft.leader_client_num, ft.name.clone()))
            else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft_leader != cid {
                self.state
                    .send_server_command(cid, "cpm \"Only the fireteam leader can invite.\"");
                return;
            }
            match self
                .active_fireteams_mut()
                .join_fireteam(ft_id, target_cid, team)
            {
                Ok(()) => {
                    self.fireteam_opted_out.remove(&target_slot);
                    if self
                        .state
                        .clients
                        .get(target_slot)
                        .and_then(Option::as_ref)
                        .is_some_and(|c| c.is_bot)
                    {
                        self.bot_runtime.on_bot_joined_fireteam(
                            target_slot,
                            ft_id,
                            cid,
                            self.state.level_time_ms,
                        );
                    }
                    self.publish_fireteam_configstrings();
                    if self.territory_engine.is_some() {
                        self.sync_territory_clients_state();
                    }
                    let safe_name = sanitize_territory_text(&target_name);
                    self.state.send_server_command(
                        cid,
                        &format!("cpm \"Added {safe_name} to fireteam {ft_name}.\""),
                    );
                    self.state.send_server_command(
                        target_cid,
                        &format!("cpm \"Joined fireteam {ft_name}.\""),
                    );
                }
                Err(err) => {
                    let msg = sanitize_territory_text(&err.to_string());
                    self.state
                        .send_server_command(cid, &format!("cpm \"{msg}\""));
                }
            }
        } else if sub.eq_ignore_ascii_case("propose") {
            if args.argc() < 3 {
                self.state
                    .send_server_command(cid, "cpm \"Usage: fireteam propose <slot|name>\"");
                return;
            }
            let Some((ft_id, ft_leader, ft_name)) = self
                .active_fireteams()
                .fireteam_of(cid)
                .map(|ft| (ft.id, ft.leader_client_num, ft.name.clone()))
            else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            let Some((target_slot, target_name)) =
                self.resolve_fireteam_target_client(args.argv(2), cid, None, Some(team))
            else {
                self.state
                    .send_server_command(cid, "cpm \"Player not found.\"");
                return;
            };
            let target_cid = target_slot as i32;
            let target_ps = self.hosts.active().client_player_state(target_cid);
            if team_from_player_state(&target_ps) != team {
                self.state
                    .send_server_command(cid, "cpm \"Cannot propose an opposing team player.\"");
                return;
            }
            let leader_is_bot = usize::try_from(ft_leader)
                .ok()
                .and_then(|s| self.state.clients.get(s))
                .and_then(Option::as_ref)
                .is_some_and(|c| c.is_bot);
            let target_is_bot = self
                .state
                .clients
                .get(target_slot)
                .and_then(Option::as_ref)
                .is_some_and(|c| c.is_bot);
            let safe_name = sanitize_territory_text(&target_name);
            if leader_is_bot || target_is_bot {
                match self
                    .active_fireteams_mut()
                    .join_fireteam(ft_id, target_cid, team)
                {
                    Ok(()) => {
                        if target_is_bot {
                            self.bot_runtime.on_bot_joined_fireteam(
                                target_slot,
                                ft_id,
                                ft_leader,
                                self.state.level_time_ms,
                            );
                        }
                        self.publish_fireteam_configstrings();
                        if self.territory_engine.is_some() {
                            self.sync_territory_clients_state();
                        }
                        self.state.send_server_command(
                            cid,
                            &format!("cpm \"Added {safe_name} to fireteam {ft_name}.\""),
                        );
                    }
                    Err(err) => {
                        let msg = sanitize_territory_text(&err.to_string());
                        self.state
                            .send_server_command(cid, &format!("cpm \"{msg}\""));
                    }
                }
            } else {
                let caller_name = self
                    .state
                    .clients
                    .get(slot_idx)
                    .and_then(Option::as_ref)
                    .map_or("Teammate", |c| c.name());
                let safe_caller = sanitize_territory_text(caller_name);
                self.state.send_server_command(
                    ft_leader,
                    &format!(
                        "cpm \"{safe_caller} proposed inviting {safe_name} to fireteam {ft_name}.\""
                    ),
                );
                self.state.send_server_command(
                    cid,
                    &format!("cpm \"Proposed {safe_name} to fireteam leader.\""),
                );
            }
        } else if sub.eq_ignore_ascii_case("apply") {
            if args.argc() < 3 {
                self.state
                    .send_server_command(cid, "cpm \"Usage: fireteam apply <id|name>\"");
                return;
            }
            let token = args.argv(2).trim().to_owned();
            let target_from_client = self
                .resolve_live_client_target(&token)
                .map(|(s, _)| s as i32);
            let resolved_ft = resolve_fireteam_for_team(
                self.active_fireteams(),
                team,
                &token,
                target_from_client,
            );
            let Some((ft_id, ft_name, is_private)) = resolved_ft else {
                self.state
                    .send_server_command(cid, "cpm \"Fireteam not found on your team.\"");
                return;
            };
            if is_private {
                self.state.send_server_command(
                    cid,
                    &format!("cpm \"Fireteam {ft_name} is private; request an invite.\""),
                );
                return;
            }
            match self.active_fireteams_mut().join_fireteam(ft_id, cid, team) {
                Ok(()) => {
                    self.fireteam_opted_out.remove(&slot_idx);
                    self.publish_fireteam_configstrings();
                    if self.territory_engine.is_some() {
                        self.sync_territory_clients_state();
                    }
                    self.state
                        .send_server_command(cid, &format!("cpm \"Joined fireteam {ft_name}.\""));
                }
                Err(err) => {
                    let msg = sanitize_territory_text(&err.to_string());
                    self.state
                        .send_server_command(cid, &format!("cpm \"{msg}\""));
                }
            }
        } else if sub.eq_ignore_ascii_case("leave") {
            if self.active_fireteams().fireteam_of(cid).is_none() {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            }
            let _ = self.active_fireteams_mut().leave_fireteam(cid);
            self.fireteam_opted_out.insert(slot_idx);
            self.publish_fireteam_configstrings();
            if self.territory_engine.is_some() {
                self.sync_territory_clients_state();
            }
            self.state
                .send_server_command(cid, "cpm \"Left fireteam.\"");
        } else if sub.eq_ignore_ascii_case("disband") {
            let Some((ft_leader, members, ft_name)) = self
                .active_fireteams()
                .fireteam_of(cid)
                .map(|ft| (ft.leader_client_num, ft.members.clone(), ft.name.clone()))
            else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft_leader != cid {
                self.state
                    .send_server_command(cid, "cpm \"Only the fireteam leader can disband.\"");
                return;
            }
            for &member in &members {
                let _ = self.active_fireteams_mut().leave_fireteam(member);
                if let Ok(m_slot) = usize::try_from(member) {
                    self.bot_runtime.on_bot_left_fireteam(m_slot);
                }
            }
            self.fireteam_opted_out.insert(slot_idx);
            self.publish_fireteam_configstrings();
            if self.territory_engine.is_some() {
                self.sync_territory_clients_state();
            }
            for member in members {
                self.state.send_server_command(
                    member,
                    &format!("cpm \"Fireteam {ft_name} was disbanded.\""),
                );
            }
        } else if sub.eq_ignore_ascii_case("privacy") {
            let Some((ft_id, ft_leader, ft_name)) = self
                .active_fireteams()
                .fireteam_of(cid)
                .map(|ft| (ft.id, ft.leader_client_num, ft.name.clone()))
            else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft_leader != cid {
                self.state.send_server_command(
                    cid,
                    "cpm \"Only the fireteam leader can change privacy.\"",
                );
                return;
            }
            let updated = if args.argc() >= 3 {
                let arg = args.argv(2);
                let private = arg.eq_ignore_ascii_case("private") || arg == "1";
                self.active_fireteams_mut().set_private(ft_id, private)
            } else {
                self.active_fireteams_mut().toggle_private(ft_id)
            };
            if let Some(is_private) = updated {
                self.publish_fireteam_configstrings();
                if self.territory_engine.is_some() {
                    self.sync_territory_clients_state();
                }
                let status = if is_private { "private" } else { "public" };
                self.state.send_server_command(
                    cid,
                    &format!("cpm \"Fireteam {ft_name} is now {status}.\""),
                );
            }
        } else if sub.eq_ignore_ascii_case("warn") {
            if args.argc() < 3 {
                self.state
                    .send_server_command(cid, "cpm \"Usage: fireteam warn <slot|name>\"");
                return;
            }
            let Some((ft_id, ft_leader, members, ft_name)) =
                self.active_fireteams().fireteam_of(cid).map(|ft| {
                    (
                        ft.id,
                        ft.leader_client_num,
                        ft.members.clone(),
                        ft.name.clone(),
                    )
                })
            else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft_leader != cid {
                self.state
                    .send_server_command(cid, "cpm \"Only the fireteam leader can warn.\"");
                return;
            }
            let Some((target_slot, target_name)) =
                self.resolve_fireteam_target_client(args.argv(2), cid, Some(ft_id), None)
            else {
                self.state
                    .send_server_command(cid, "cpm \"Player not found.\"");
                return;
            };
            let target_cid = target_slot as i32;
            if target_cid == cid || !members.contains(&target_cid) {
                self.state
                    .send_server_command(cid, "cpm \"Target is not a member of your fireteam.\"");
                return;
            }
            let safe_name = sanitize_territory_text(&target_name);
            self.state.send_server_command(
                target_cid,
                &format!("cpm \"You were warned by the leader of fireteam {ft_name}.\""),
            );
            self.state
                .send_server_command(cid, &format!("cpm \"Warned {safe_name}.\""));
        } else if sub.eq_ignore_ascii_case("kick") {
            if args.argc() < 3 {
                self.state
                    .send_server_command(cid, "cpm \"Usage: fireteam kick <slot|name>\"");
                return;
            }
            let Some((ft_id, ft_leader, members, ft_name)) =
                self.active_fireteams().fireteam_of(cid).map(|ft| {
                    (
                        ft.id,
                        ft.leader_client_num,
                        ft.members.clone(),
                        ft.name.clone(),
                    )
                })
            else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft_leader != cid {
                self.state
                    .send_server_command(cid, "cpm \"Only the fireteam leader can kick.\"");
                return;
            }
            let target_client = self
                .resolve_fireteam_target_client(args.argv(2), cid, Some(ft_id), None)
                .map(|(s, _)| s as i32)
                .or_else(|| args.argv(2).trim().parse::<i32>().ok());
            let Some(target_cid) = target_client else {
                self.state
                    .send_server_command(cid, "cpm \"Player not found.\"");
                return;
            };
            if target_cid == cid || !members.contains(&target_cid) {
                self.state
                    .send_server_command(cid, "cpm \"Target is not a member of your fireteam.\"");
                return;
            }
            let _ = self.active_fireteams_mut().leave_fireteam(target_cid);
            if let Ok(t_slot) = usize::try_from(target_cid) {
                self.bot_runtime.on_bot_left_fireteam(t_slot);
            }
            self.publish_fireteam_configstrings();
            if self.territory_engine.is_some() {
                self.sync_territory_clients_state();
            }
            self.state.send_server_command(
                target_cid,
                &format!("cpm \"You were kicked from fireteam {ft_name}.\""),
            );
            self.state.send_server_command(
                cid,
                &format!("cpm \"Removed slot {target_cid} from fireteam {ft_name}.\""),
            );
        } else if sub.eq_ignore_ascii_case("promote") || sub.eq_ignore_ascii_case("admin") {
            if args.argc() < 3 {
                self.state
                    .send_server_command(cid, "cpm \"Usage: fireteam promote <slot|name>\"");
                return;
            }
            let Some((ft_id, ft_leader, ft_team, members, ft_name)) =
                self.active_fireteams().fireteam_of(cid).map(|ft| {
                    (
                        ft.id,
                        ft.leader_client_num,
                        ft.team,
                        ft.members.clone(),
                        ft.name.clone(),
                    )
                })
            else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft_leader != cid {
                self.state
                    .send_server_command(cid, "cpm \"Only the fireteam leader can promote.\"");
                return;
            }
            let target_client = self
                .resolve_fireteam_target_client(args.argv(2), cid, Some(ft_id), None)
                .map(|(s, _)| s as i32)
                .or_else(|| args.argv(2).trim().parse::<i32>().ok());
            let Some(target_cid) = target_client else {
                self.state
                    .send_server_command(cid, "cpm \"Player not found.\"");
                return;
            };
            if target_cid == cid || !members.contains(&target_cid) {
                self.state
                    .send_server_command(cid, "cpm \"Target is not a member of your fireteam.\"");
                return;
            }
            let other_members: Vec<i32> = members
                .iter()
                .copied()
                .filter(|&m| m != target_cid)
                .collect();
            for member in &other_members {
                let _ = self.active_fireteams_mut().leave_fireteam(*member);
            }
            for member in &other_members {
                let _ = self
                    .active_fireteams_mut()
                    .join_fireteam(ft_id, *member, ft_team);
            }
            self.publish_fireteam_configstrings();
            if self.territory_engine.is_some() {
                self.sync_territory_clients_state();
            }
            self.state.send_server_command(
                target_cid,
                &format!("cpm \"You were promoted to leader of fireteam {ft_name}.\""),
            );
            self.state.send_server_command(
                cid,
                &format!("cpm \"Promoted slot {target_cid} to leader of {ft_name}.\""),
            );
        } else {
            self.state.send_server_command(
                cid,
                "cpm \"Usage: fireteam <create|invite|propose|apply|leave|disband|privacy|warn|kick|promote> [target]\"",
            );
        }
    }

    /// Automatically creates and tops up a 4-player fireteam (human leader + up to 3 balanced
    /// teammate bots) for each live human on Axis or Allies when Native bots are active and the
    /// human has not explicitly left/disbanded their fireteam.
    pub(in crate::server) fn auto_populate_human_fireteams(&mut self) {
        if !self.native_fireteams_enabled()
            || !self.native_bots_enabled()
            || self.bot_runtime.manager.bot_count() == 0
        {
            return;
        }
        let mut humans: Vec<(usize, EntityTeam)> = Vec::new();
        let mut free_bots: Vec<(usize, EntityTeam, BotClass)> = Vec::new();
        for (slot_idx, slot) in self.state.clients.iter().enumerate() {
            let Some(client) = slot.as_ref() else {
                continue;
            };
            if !ServerState::is_live_client_state(client.state) {
                continue;
            }
            let ps = self.hosts.active().client_player_state(slot_idx as i32);
            let team = team_from_player_state(&ps);
            if !matches!(team, EntityTeam::Axis | EntityTeam::Allies) {
                continue;
            }
            if client.is_bot {
                if self
                    .active_fireteams()
                    .fireteam_of(slot_idx as i32)
                    .is_none()
                {
                    let class = self
                        .bot_runtime
                        .manager
                        .agent(slot_idx)
                        .map_or(BotClass::Soldier, |a| a.class);
                    free_bots.push((slot_idx, team, class));
                }
            } else if !self.fireteam_opted_out.contains(&slot_idx) {
                humans.push((slot_idx, team));
            }
        }
        if humans.is_empty() || free_bots.is_empty() {
            return;
        }

        // Prioritize support classes (Medic, Field Ops, Engineer) so the player's squad is useful.
        let class_rank = |c: BotClass| -> u8 {
            match c {
                BotClass::Medic => 0,
                BotClass::FieldOps => 1,
                BotClass::Engineer => 2,
                BotClass::Soldier => 3,
                BotClass::CovertOps => 4,
            }
        };
        free_bots.sort_by_key(|&(slot, _, class)| (class_rank(class), slot));

        let level_time_ms = self.state.level_time_ms;
        let mut changed = false;

        for (h_slot, h_team) in humans {
            let h_cid = h_slot as i32;
            let has_free_teammate_bot = free_bots.iter().any(|&(_, t, _)| t == h_team);
            if !has_free_teammate_bot {
                continue;
            }
            let ft_info = self
                .active_fireteams()
                .fireteam_of(h_cid)
                .map(|ft| (ft.id, ft.leader_client_num, ft.members.len()));

            let (ft_id, mut member_count) = match ft_info {
                Some((id, leader, count)) => {
                    if leader != h_cid || count >= AUTO_SQUAD_TARGET_SIZE {
                        continue;
                    }
                    (id, count)
                }
                None => match self
                    .active_fireteams_mut()
                    .create_fireteam(h_team, h_cid, false)
                {
                    Ok(id) => {
                        changed = true;
                        (id, 1)
                    }
                    Err(_) => continue,
                },
            };

            let mut used_classes: Vec<BotClass> = Vec::new();
            while member_count < AUTO_SQUAD_TARGET_SIZE {
                // Prefer a free teammate bot whose class isn't already in the squad.
                let pick = free_bots
                    .iter()
                    .position(|&(_, t, c)| t == h_team && !used_classes.contains(&c))
                    .or_else(|| free_bots.iter().position(|&(_, t, _)| t == h_team));
                let Some(idx) = pick else {
                    break;
                };
                let (bot_slot, _, bot_class) = free_bots.remove(idx);
                if self
                    .active_fireteams_mut()
                    .join_fireteam(ft_id, bot_slot as i32, h_team)
                    .is_ok()
                {
                    self.bot_runtime
                        .on_bot_joined_fireteam(bot_slot, ft_id, h_cid, level_time_ms);
                    used_classes.push(bot_class);
                    member_count += 1;
                    changed = true;
                }
            }
        }

        if changed {
            self.publish_fireteam_configstrings();
            if self.territory_engine.is_some() {
                self.sync_territory_clients_state();
            }
        }
    }

    pub(in crate::server) fn on_territory_client_team_changed(&mut self, slot_idx: usize) {
        let cid = slot_idx as i32;
        let ps = self.hosts.active().client_player_state(cid);
        let new_team = team_from_player_state(&ps);
        self.fireteam_opted_out.remove(&slot_idx);
        let left_fireteam = if self.native_fireteams_enabled()
            && self
                .active_fireteams()
                .fireteam_of(cid)
                .is_some_and(|ft| ft.team != new_team)
        {
            let _ = self.active_fireteams_mut().leave_fireteam(cid);
            true
        } else {
            false
        };
        let spawn_invalid = self
            .territory_selected_spawns
            .get(&slot_idx)
            .copied()
            .is_some_and(|choice| {
                self.territory_engine
                    .as_ref()
                    .is_none_or(|engine| match choice {
                        crate::territory::TerritorySpawnChoice::Region(idx) => {
                            engine.region(idx).is_none_or(|r| r.owner != new_team)
                        }
                        crate::territory::TerritorySpawnChoice::ForwardSpawn(fs_id) => engine
                            .forward_spawns()
                            .get(&fs_id)
                            .is_none_or(|fs| fs.team != new_team),
                        crate::territory::TerritorySpawnChoice::SquadRally => left_fireteam,
                    })
            });
        if left_fireteam || spawn_invalid {
            self.territory_selected_spawns.remove(&slot_idx);
            if self.territory_engine.is_some() {
                self.state.send_server_command(cid, "getspawnpt 0 0 0");
            }
        }
        if left_fireteam {
            self.publish_fireteam_configstrings();
        }
        if self.territory_engine.is_some() {
            self.sync_territory_clients_state();
        }
        if matches!(new_team, EntityTeam::Axis | EntityTeam::Allies) {
            self.auto_populate_human_fireteams();
        }
    }

    pub(in crate::server) fn publish_fireteam_configstrings(&mut self) {
        if !self.native_fireteams_enabled() {
            return;
        }
        let is_native = self.state.mode == EtGoldServerMode::Native;
        let max_slots = if is_native {
            usize::from(MAX_CLASSIC_FIRETEAMS + MAX_FIRETEAMS_EXT)
        } else {
            usize::from(MAX_CLASSIC_FIRETEAMS)
        };
        let mut updates: Vec<(u16, String)> = Vec::new();
        let fireteams = self.active_fireteams();
        for slot in 0..max_slots {
            let cs_idx = if slot < usize::from(MAX_CLASSIC_FIRETEAMS) {
                CS_FIRETEAMS + slot as u16
            } else {
                CS_FIRETEAMS_EXT + (slot as u16 - MAX_CLASSIC_FIRETEAMS)
            };
            let existing = self.state.world.get_configstring(cs_idx);
            if let Some(ft) = fireteams.get(slot as u16) {
                let mut bits = 0u128;
                for &m in &ft.members {
                    if (0..128).contains(&m) {
                        bits |= 1u128 << (m as u32);
                    }
                }
                let mask = if is_native {
                    format!("{bits:032x}")
                } else {
                    format!("{:016x}", bits as u64)
                };
                let offset = usize::from(ft.id) % MAX_NATIVE_FIRETEAMS_PER_TEAM;
                let callsign = match ft.team {
                    EntityTeam::Axis if is_native => NATIVE_FIRETEAM_NAMES_AXIS[offset],
                    EntityTeam::Allies if is_native => NATIVE_FIRETEAM_NAMES_ALLIES[offset],
                    _ => ft.name.as_str(),
                };
                let team_wire = ft.team.wire_id();
                let payload = format!(
                    r"\id\{}\l\{}\p\{}\n\{}\t\{}\c\{}",
                    ft.id,
                    ft.leader_client_num,
                    u8::from(ft.private),
                    sanitize_territory_text(callsign),
                    team_wire,
                    mask
                );
                if existing != payload {
                    updates.push((cs_idx, payload));
                }
            } else if !existing.is_empty()
                && (slot < usize::from(MAX_CLASSIC_FIRETEAMS) || existing.starts_with(r"\id\"))
                && existing != r"\id\-1"
            {
                updates.push((cs_idx, r"\id\-1".to_owned()));
            }
        }
        for (idx, val) in updates {
            self.state.set_configstring(idx, &val);
        }
    }
}

fn resolve_fireteam_for_team(
    fireteams: &ExpandedFireteamManager,
    team: EntityTeam,
    token: &str,
    client_hint: Option<i32>,
) -> Option<(u16, String, bool)> {
    let total_slots = MAX_NATIVE_FIRETEAMS_PER_TEAM * 2;
    for id in 0..total_slots {
        if let Some(ft) = fireteams.get(id as u16)
            && ft.team == team
            && ft.name.eq_ignore_ascii_case(token)
        {
            return Some((ft.id, ft.name.clone(), ft.private));
        }
    }
    if let Ok(num) = token.parse::<u16>() {
        // Prefer ET:Legacy 1-based slot index (`slot + 1`, sent by `mp_fireteamadmin`) first.
        if let Some(zero_based) = num.checked_sub(1)
            && let Some(ft) = fireteams.get(zero_based)
            && ft.team == team
        {
            return Some((ft.id, ft.name.clone(), ft.private));
        }
        if let Some(ft) = fireteams.get(num)
            && ft.team == team
        {
            return Some((ft.id, ft.name.clone(), ft.private));
        }
    }
    if let Some(target_cid) = client_hint
        && let Some(ft) = fireteams.fireteam_of(target_cid)
        && ft.team == team
    {
        return Some((ft.id, ft.name.clone(), ft.private));
    }
    None
}
