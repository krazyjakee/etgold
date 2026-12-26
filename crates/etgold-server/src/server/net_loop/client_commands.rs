use std::time::Instant;

use etgold_cvar::{CmdArgs, InfoString};
use etgold_net::{parse_userinfo_etgold, player_configstring_index};
use etgold_physics::PERS_TEAM;

use crate::bots::{BotClass, BotTeam};
use crate::client::ServerClient;
use crate::config::NATIVE_MAX_CLIENTS;
use crate::game_abi::GameEngineBridge;
use crate::pure::{ClientDownload, PureVerifyResult, WwwdlAction};
use crate::server::{
    DEFAULT_EVIDENCE_CLIP_WINDOW_MS, DedicatedServer, GAMESTATE_RESEND_INTERVAL,
    REPORT_MIN_INTERVAL, SAY_MIN_INTERVAL, USERINFO_MIN_INTERVAL,
};

impl DedicatedServer {
    pub(in crate::server) fn execute_client_command(
        &mut self,
        slot_idx: usize,
        raw_cmd: &str,
        stale_server_id: bool,
        now: Instant,
    ) {
        let args = CmdArgs::tokenize(raw_cmd);
        let cmd = args.argv(0);
        if cmd.is_empty() {
            return;
        }

        if cmd.eq_ignore_ascii_case("disconnect") {
            let _ = self.drop_client_slot(slot_idx, "disconnected", now);
            return;
        }

        if cmd.eq_ignore_ascii_case("bot") && self.native_bots_enabled() {
            let reply = self.execute_client_bot_command(slot_idx, &args, now);
            let escaped = reply.trim_end().replace('"', "'");
            self.state
                .send_server_command(slot_idx as i32, &format!("print \"{escaped}\\n\""));
            return;
        }

        if cmd.eq_ignore_ascii_case("botdebug") {
            let auth = self.bot_debug_auth_for_slot(slot_idx);
            let camera = self.bot_debug_camera_for_slot(slot_idx);
            let reply = self.bot_debug.handle_client_command(
                slot_idx,
                auth,
                raw_cmd,
                camera,
                self.bot_runtime.classic_goals.as_mut(),
            );
            let msg = match reply {
                Ok(ok) => ok,
                Err(err) => format!("botdebug error: {err}"),
            };
            let escaped = msg.replace('"', "'");
            self.state
                .send_server_command(slot_idx as i32, &format!("print \"{escaped}\\n\""));
            return;
        }

        if cmd.eq_ignore_ascii_case("cp") {
            if !self.state.config.sv_pure {
                if let Some(c) = self.state.clients[slot_idx].as_mut() {
                    c.pure_verified = true;
                }
                return;
            }
            match self
                .state
                .pure_manifest
                .verify_cp_command(raw_cmd, self.state.server_id)
            {
                PureVerifyResult::Valid => {
                    if let Some(c) = self.state.clients[slot_idx].as_mut() {
                        c.pure_verified = true;
                    }
                }
                PureVerifyResult::StaleServerId { .. } => {}
                PureVerifyResult::Invalid(reason) => {
                    self.state.pending_drops.push((slot_idx, reason));
                }
            }
            return;
        }

        if cmd.eq_ignore_ascii_case("download") && args.argc() >= 2 {
            let requested = args.argv(1);
            let client_www = self.state.clients[slot_idx]
                .as_ref()
                .is_some_and(ServerClient::www_download_enabled);
            let dl = ClientDownload::begin(
                requested,
                &self.state.pure_manifest,
                self.state.config.sv_allow_download,
                self.state.config.sv_www_download,
                &self.state.config.sv_www_base_url,
                self.state.config.sv_www_dl_disconnected,
                &self.state.config.sv_www_fallback_url,
                client_www,
            );
            if let Some(client) = self.state.clients[slot_idx].as_mut() {
                client.download = Some(dl);
            }
            return;
        }

        if cmd.eq_ignore_ascii_case("nextdl") && args.argc() >= 2 {
            if let Ok(block) = args.argv(1).parse::<u16>()
                && let Some(Some(client)) = self.state.clients.get_mut(slot_idx)
                && let Some(dl) = client.download.as_mut()
            {
                dl.ack_block(block);
                if dl.is_udp_complete() {
                    client.download = None;
                }
            }
            return;
        }

        if cmd.eq_ignore_ascii_case("wwwdl") {
            let subcmd = args.argv(1);
            let action = self.state.clients[slot_idx]
                .as_mut()
                .and_then(|c| c.download.as_mut())
                .map_or(WwwdlAction::Ignored, |dl| {
                    dl.handle_wwwdl(subcmd, self.state.config.sv_allow_download)
                });
            match action {
                WwwdlAction::Continue | WwwdlAction::Ignored => {}
                WwwdlAction::ClearDownload => {
                    if let Some(client) = self.state.clients[slot_idx].as_mut() {
                        client.download = None;
                    }
                }
                WwwdlAction::Disconnect(reason) => {
                    let _ = self.drop_client_slot(slot_idx, reason, now);
                }
            }
            return;
        }

        if cmd.eq_ignore_ascii_case("stopdl") || cmd.eq_ignore_ascii_case("donedl") {
            let had_download = self.state.clients[slot_idx]
                .as_mut()
                .is_some_and(|client| client.download.take().is_some());
            if cmd.eq_ignore_ascii_case("donedl") {
                // `SV_DoneDownload_f` always answers with a gamestate, and the client asks only
                // once. Behind staged fragments (or within the resend interval) defer it to
                // `send_requested_gamestates` instead of dropping it, which left the client on
                // the download screen forever.
                let send_now = self.state.clients[slot_idx].as_ref().is_some_and(|c| {
                    !c.has_unsent_fragments()
                        && (had_download || c.can_resend_gamestate(now, GAMESTATE_RESEND_INTERVAL))
                });
                if send_now {
                    self.send_gamestate_to_client(slot_idx, now);
                } else if let Some(client) = self.state.clients[slot_idx].as_mut() {
                    client.gamestate_requested = true;
                }
            }
            return;
        }

        // Ignore stale-map `userinfo` and game commands until the client matches `server_id`.
        if stale_server_id {
            return;
        }

        if cmd.eq_ignore_ascii_case("userinfo") && args.argc() >= 2 {
            let raw_info = args.argv(1);
            if !InfoString::validate(raw_info) {
                tracing::debug!(client_num = slot_idx, "rejected malformed client userinfo");
                return;
            }
            let mut new_info = InfoString::parse(raw_info);
            new_info.remove("ip");
            let should_notify = {
                let Some(client) = self.state.clients[slot_idx].as_mut() else {
                    return;
                };
                if new_info.set("ip", &client.addr.to_string()).is_err() {
                    tracing::debug!(
                        client_num = slot_idx,
                        "rejected oversized client userinfo after adding server ip"
                    );
                    return;
                }
                client.userinfo = new_info;
                client.etgold_info = parse_userinfo_etgold(&client.userinfo);
                client.update_rate_from_userinfo(self.state.config.sv_max_rate);
                let throttled = client.last_userinfo_broadcast_at.is_some_and(|prev| {
                    now.saturating_duration_since(prev) < USERINFO_MIN_INTERVAL
                });
                if throttled {
                    false
                } else {
                    client.last_userinfo_broadcast_at = Some(now);
                    true
                }
            };
            self.state.invalidate_oob_cache();
            if should_notify {
                let _ = self
                    .hosts
                    .active_mut()
                    .client_userinfo_changed(slot_idx as i32, &mut self.state);
            }
            return;
        }

        if cmd.eq_ignore_ascii_case("report") {
            let throttled = self.state.clients[slot_idx].as_mut().is_some_and(|client| {
                let too_fast = client
                    .last_report_at
                    .is_some_and(|prev| now.saturating_duration_since(prev) < REPORT_MIN_INTERVAL);
                if !too_fast {
                    client.last_report_at = Some(now);
                }
                too_fast
            });
            if throttled {
                self.state.send_server_command(
                    slot_idx as i32,
                    "cpm \"Please wait before submitting another report.\"",
                );
                return;
            }
            if args.argc() < 2 {
                self.state.send_server_command(
                    slot_idx as i32,
                    "cpm \"Usage: report <slot|name> [reason]\"",
                );
                return;
            }
            let Some((target_slot, target_name)) = self.resolve_live_client_target(args.argv(1))
            else {
                self.state
                    .send_server_command(slot_idx as i32, "cpm \"Player not found.\"");
                return;
            };
            if target_slot == slot_idx {
                self.state
                    .send_server_command(slot_idx as i32, "cpm \"You cannot report yourself.\"");
                return;
            }
            let reason = if args.argc() >= 3 {
                args.args_from(2)
            } else {
                "player report".to_owned()
            };
            let safe_reason = reason.replace('"', "'");
            let clip = self.demo_buffer.capture_clip(
                target_slot as i32,
                self.state.world.map_name.clone(),
                format!("reported by slot {slot_idx}: {safe_reason}"),
                DEFAULT_EVIDENCE_CLIP_WINDOW_MS,
            );
            let clip_id = self.admin_review.record_flag_with_clip(
                target_slot as i32,
                target_name.clone(),
                self.suspicion.score(target_slot as i32),
                format!("report(slot {slot_idx}): {safe_reason}"),
                clip,
            );
            self.state.send_server_command(
                slot_idx as i32,
                &format!("cpm \"Report filed for {target_name} (clip #{clip_id}).\""),
            );
            return;
        }

        if (cmd.eq_ignore_ascii_case("callvote") || cmd.eq_ignore_ascii_case("cv"))
            && args.argc() >= 2
            && (args.argv(1).eq_ignore_ascii_case("kick")
                || args.argv(1).eq_ignore_ascii_case("clientkick"))
        {
            if args.argc() < 3 {
                self.state.send_server_command(
                    slot_idx as i32,
                    "cpm \"Usage: callvote kick <slot|name>\"",
                );
                return;
            }
            let (target_slot, target_name) = match self.resolve_kick_target(&args.args_from(2)) {
                Ok(target) => target,
                Err(message) => {
                    self.state
                        .send_server_command(slot_idx as i32, &format!("cpm \"{message}\""));
                    return;
                }
            };
            let target_suspicion = self.suspicion.score(target_slot as i32);
            let active_players = self.state.active_client_count();
            let _ = self.callvote.start_kick_vote(
                slot_idx as i32,
                target_slot as i32,
                &target_name,
                target_suspicion,
                None,
                active_players,
                self.state.level_time_ms,
                &mut self.state,
            );
            return;
        }

        if cmd.eq_ignore_ascii_case("vote") && self.callvote.is_active() {
            self.state.cmd_args = args;
            let active_players = self.state.active_client_count();
            let _ = self.callvote.handle_client_command(
                slot_idx as i32,
                active_players,
                self.state.level_time_ms,
                &mut self.state,
            );
            return;
        }

        if cmd.eq_ignore_ascii_case("say")
            || cmd.eq_ignore_ascii_case("say_team")
            || cmd.eq_ignore_ascii_case("say_buddy")
        {
            let throttled = self.state.clients[slot_idx].as_mut().is_some_and(|client| {
                let too_fast = client
                    .last_say_at
                    .is_some_and(|prev| now.saturating_duration_since(prev) < SAY_MIN_INTERVAL);
                if !too_fast {
                    client.last_say_at = Some(now);
                }
                too_fast
            });
            if throttled {
                return;
            }
        }

        if self.territory_engine.is_some() {
            if self.territory_intermission && cmd.eq_ignore_ascii_case("imready") {
                self.territory_intermission_ready.insert(slot_idx);
                self.maybe_accelerate_territory_intermission_restart();
                return;
            }
            if cmd.eq_ignore_ascii_case("setspawnpt") || cmd.eq_ignore_ascii_case("spawnpt") {
                self.handle_territory_setspawnpt(slot_idx, &args);
                return;
            }
            if cmd.eq_ignore_ascii_case("rally") {
                self.handle_territory_rally(slot_idx);
                return;
            }
            if cmd.eq_ignore_ascii_case("construct_spawn") {
                self.handle_territory_construct_spawn(slot_idx);
                return;
            }
            if cmd.eq_ignore_ascii_case("sabotage") {
                self.handle_territory_sabotage(slot_idx);
                return;
            }
            if cmd.eq_ignore_ascii_case("resupply") {
                self.sync_territory_clients_state();
                if let Some(sync) = self.state.territory_client_sync.get(&(slot_idx as i32))
                    && !sync.supplied
                {
                    self.state.send_server_command(
                        slot_idx as i32,
                        "cpm \"Resupply disabled: region is cut off from HQ!\"",
                    );
                    return;
                }
            }
        }

        if self.native_fireteams_enabled() && cmd.eq_ignore_ascii_case("fireteam") {
            self.handle_territory_fireteam(slot_idx, &args);
            return;
        }

        let is_bot_sender = self
            .state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .is_some_and(|c| c.is_bot);
        if !is_bot_sender
            && self.native_bots_enabled()
            && (cmd.eq_ignore_ascii_case("vsay_team")
                || cmd.eq_ignore_ascii_case("say_team")
                || cmd.eq_ignore_ascii_case("vsay_buddy")
                || cmd.eq_ignore_ascii_case("say_buddy"))
            && args.argc() >= 2
            && self.bot_runtime.manager.bot_count() > 0
        {
            let ps = self.hosts.active().client_player_state(slot_idx as i32);
            let sender_team = BotTeam::from_et_team(i32::from(ps.persistant[PERS_TEAM]));
            if matches!(sender_team, BotTeam::Axis | BotTeam::Allies) {
                let is_vsay =
                    cmd.eq_ignore_ascii_case("vsay_team") || cmd.eq_ignore_ascii_case("vsay_buddy");
                let text = args.args_from(1);
                let fireteams = self
                    .territory_engine
                    .as_ref()
                    .map_or(&self.standalone_fireteams, |e| &e.fireteams);
                self.bot_runtime.on_human_team_message(
                    is_vsay,
                    slot_idx,
                    sender_team,
                    ps.origin,
                    &text,
                    self.state.level_time_ms,
                    Some(fireteams),
                );
            }
        }

        let is_team_cmd = cmd.eq_ignore_ascii_case("team");
        let sync_bot_class = is_bot_sender
            && self.state.egw_max_clients == Some(NATIVE_MAX_CLIENTS)
            && (is_team_cmd
                || cmd.eq_ignore_ascii_case("class")
                || cmd.eq_ignore_ascii_case("setclass"));

        // Forward game-level client command to `GAME_CLIENT_COMMAND`.
        self.state.cmd_args = args;
        let _ = self
            .hosts
            .active_mut()
            .client_command(slot_idx as i32, &mut self.state);

        // The host may have assigned Soldier instead of a full class. The live player state
        // still describes this life, so use the accepted next-spawn class from CS_PLAYERS.
        if sync_bot_class
            && let Some(index) = player_configstring_index(slot_idx)
            && let Some(agent) = self.bot_runtime.manager.agent_mut(slot_idx)
        {
            let info = self.state.world.get_configstring(index);
            if let Some(class) = BotClass::parse(etgold_cvar::info_value_for_key(info, "lc")) {
                agent.class = class;
            }
        }

        if is_team_cmd && self.native_fireteams_enabled() {
            self.on_territory_client_team_changed(slot_idx);
        }
    }
}
