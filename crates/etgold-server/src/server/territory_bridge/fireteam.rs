use etgold_cvar::CmdArgs;
use etgold_net::EtGoldServerMode;

use super::sanitize_territory_text;
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::server::snapshots::team_from_player_state;
use crate::server::{
    CS_FIRETEAMS, CS_FIRETEAMS_EXT, DedicatedServer, MAX_CLASSIC_FIRETEAMS, MAX_FIRETEAMS_EXT,
};
use crate::territory::{
    ExpandedFireteamManager, MAX_NATIVE_FIRETEAMS_PER_TEAM, NATIVE_FIRETEAM_NAMES_ALLIES,
    NATIVE_FIRETEAM_NAMES_AXIS,
};

impl DedicatedServer {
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
                .territory_engine
                .as_mut()
                .map(|e| e.fireteams.create_fireteam(team, cid, private));
            match res {
                Some(Ok(ft_id)) => {
                    let ft_name = self
                        .territory_engine
                        .as_ref()
                        .and_then(|e| e.fireteams.get(ft_id))
                        .map_or("Fireteam", |f| f.name.as_str())
                        .to_owned();
                    self.publish_fireteam_configstrings();
                    self.sync_territory_clients_state();
                    self.state
                        .send_server_command(cid, &format!("cpm \"Created fireteam {ft_name}.\""));
                }
                Some(Err(err)) => {
                    let msg = sanitize_territory_text(&err.to_string());
                    self.state
                        .send_server_command(cid, &format!("cpm \"{msg}\""));
                }
                None => {}
            }
        } else if sub.eq_ignore_ascii_case("invite") {
            if args.argc() < 3 {
                self.state
                    .send_server_command(cid, "cpm \"Usage: fireteam invite <slot|name>\"");
                return;
            }
            let Some((target_slot, target_name)) = self.resolve_live_client_target(args.argv(2))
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
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            let Some(ft) = engine.fireteams.fireteam_of(cid) else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft.leader_client_num != cid {
                self.state
                    .send_server_command(cid, "cpm \"Only the fireteam leader can invite.\"");
                return;
            }
            let ft_id = ft.id;
            let ft_name = ft.name.clone();
            match engine.fireteams.join_fireteam(ft_id, target_cid, team) {
                Ok(()) => {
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
                    self.sync_territory_clients_state();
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
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            let resolved_ft =
                resolve_fireteam_for_team(&engine.fireteams, team, &token, target_from_client);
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
            match engine.fireteams.join_fireteam(ft_id, cid, team) {
                Ok(()) => {
                    self.publish_fireteam_configstrings();
                    self.sync_territory_clients_state();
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
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            if engine.fireteams.fireteam_of(cid).is_none() {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            }
            let _ = engine.fireteams.leave_fireteam(cid);
            self.publish_fireteam_configstrings();
            self.sync_territory_clients_state();
            self.state
                .send_server_command(cid, "cpm \"Left fireteam.\"");
        } else if sub.eq_ignore_ascii_case("disband") {
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            let Some(ft) = engine.fireteams.fireteam_of(cid) else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft.leader_client_num != cid {
                self.state
                    .send_server_command(cid, "cpm \"Only the fireteam leader can disband.\"");
                return;
            }
            let members = ft.members.clone();
            let ft_name = ft.name.clone();
            for member in &members {
                let _ = engine.fireteams.leave_fireteam(*member);
            }
            self.publish_fireteam_configstrings();
            self.sync_territory_clients_state();
            for member in members {
                self.state.send_server_command(
                    member,
                    &format!("cpm \"Fireteam {ft_name} was disbanded.\""),
                );
            }
        } else if sub.eq_ignore_ascii_case("kick") {
            if args.argc() < 3 {
                self.state
                    .send_server_command(cid, "cpm \"Usage: fireteam kick <slot|name>\"");
                return;
            }
            let target_client = self
                .resolve_live_client_target(args.argv(2))
                .map(|(s, _)| s as i32)
                .or_else(|| args.argv(2).trim().parse::<i32>().ok());
            let Some(target_cid) = target_client else {
                self.state
                    .send_server_command(cid, "cpm \"Player not found.\"");
                return;
            };
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            let Some(ft) = engine.fireteams.fireteam_of(cid) else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft.leader_client_num != cid {
                self.state
                    .send_server_command(cid, "cpm \"Only the fireteam leader can kick.\"");
                return;
            }
            if target_cid == cid || !ft.members.contains(&target_cid) {
                self.state
                    .send_server_command(cid, "cpm \"Target is not a member of your fireteam.\"");
                return;
            }
            let ft_name = ft.name.clone();
            let _ = engine.fireteams.leave_fireteam(target_cid);
            self.publish_fireteam_configstrings();
            self.sync_territory_clients_state();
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
            let target_client = self
                .resolve_live_client_target(args.argv(2))
                .map(|(s, _)| s as i32)
                .or_else(|| args.argv(2).trim().parse::<i32>().ok());
            let Some(target_cid) = target_client else {
                self.state
                    .send_server_command(cid, "cpm \"Player not found.\"");
                return;
            };
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            let Some(ft) = engine.fireteams.fireteam_of(cid) else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft.leader_client_num != cid {
                self.state
                    .send_server_command(cid, "cpm \"Only the fireteam leader can promote.\"");
                return;
            }
            if target_cid == cid || !ft.members.contains(&target_cid) {
                self.state
                    .send_server_command(cid, "cpm \"Target is not a member of your fireteam.\"");
                return;
            }
            let ft_id = ft.id;
            let ft_team = ft.team;
            let ft_name = ft.name.clone();
            let other_members: Vec<i32> = ft
                .members
                .iter()
                .copied()
                .filter(|&m| m != target_cid)
                .collect();
            for member in &other_members {
                let _ = engine.fireteams.leave_fireteam(*member);
            }
            for member in &other_members {
                let _ = engine.fireteams.join_fireteam(ft_id, *member, ft_team);
            }
            self.publish_fireteam_configstrings();
            self.sync_territory_clients_state();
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
                "cpm \"Usage: fireteam <create|invite|apply|leave|disband|kick|promote> [target]\"",
            );
        }
    }

    pub(in crate::server) fn on_territory_client_team_changed(&mut self, slot_idx: usize) {
        let cid = slot_idx as i32;
        let ps = self.hosts.active().client_player_state(cid);
        let new_team = team_from_player_state(&ps);
        let left_fireteam = if let Some(engine) = self.territory_engine.as_mut() {
            if engine
                .fireteams
                .fireteam_of(cid)
                .is_some_and(|ft| ft.team != new_team)
            {
                let _ = engine.fireteams.leave_fireteam(cid);
                true
            } else {
                false
            }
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
            self.state.send_server_command(cid, "getspawnpt 0 0 0");
        }
        if left_fireteam {
            self.publish_fireteam_configstrings();
        }
        self.sync_territory_clients_state();
    }

    pub(in crate::server) fn publish_fireteam_configstrings(&mut self) {
        let is_native = self.state.mode == EtGoldServerMode::Native;
        let max_slots = if is_native {
            usize::from(MAX_CLASSIC_FIRETEAMS + MAX_FIRETEAMS_EXT)
        } else {
            usize::from(MAX_CLASSIC_FIRETEAMS)
        };
        let mut updates: Vec<(u16, String)> = Vec::new();
        let Some(engine) = self.territory_engine.as_ref() else {
            return;
        };
        for slot in 0..max_slots {
            let cs_idx = if slot < usize::from(MAX_CLASSIC_FIRETEAMS) {
                CS_FIRETEAMS + slot as u16
            } else {
                CS_FIRETEAMS_EXT + (slot as u16 - MAX_CLASSIC_FIRETEAMS)
            };
            let existing = self.state.world.get_configstring(cs_idx);
            if let Some(ft) = engine.fireteams.get(slot as u16) {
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
        if let Some(ft) = fireteams.get(num)
            && ft.team == team
        {
            return Some((ft.id, ft.name.clone(), ft.private));
        }
        if let Some(zero_based) = num.checked_sub(1)
            && let Some(ft) = fireteams.get(zero_based)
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
