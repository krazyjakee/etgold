use std::net::SocketAddr;
use std::time::Instant;

use etgold_cvar::{CmdArgs, InfoString, MAX_INFO_STRING};
use etgold_net::{
    EtGoldCapabilities, EtGoldServerMode, MAX_MSGLEN, MAX_PACKETLEN, OOB_HEADER, PROTOCOL_VERSION,
    ServerOobRequest, build_challenge_response, build_connect_response, build_oob_error_dialog,
    build_oob_print_reply, parse_server_oob_packet, parse_userinfo_etgold, satisfies_etgold_min,
};

use crate::bots::BotTeam;
use crate::client::{ClientSlotState, ServerClient};
use crate::fingerprint::{
    FingerprintAction, HandshakeSignal, IdentityHints, NetworkSignal, PlayerFingerprint,
};
use crate::master::RconVerdict;
use crate::server::engine_bridge::ServerState;
use crate::server::io_helpers::{
    chunk_rcon_output, current_unix_epoch_secs, is_valid_oob_challenge, split_console_commands,
    truncate_oob_infostring,
};
use crate::server::{DEFAULT_EVIDENCE_CLIP_WINDOW_MS, DedicatedServer, MAX_RCON_CHUNK_BYTES};

impl DedicatedServer {
    fn send_cached_info_response(&mut self, challenge: Option<&str>, to: SocketAddr) {
        self.state.refresh_oob_cache();
        self.tx_buf.clear();
        self.tx_buf.extend_from_slice(&OOB_HEADER);
        self.tx_buf.extend_from_slice(b"infoResponse\n");
        let base_start = self.tx_buf.len();
        self.tx_buf
            .extend_from_slice(self.state.oob_cache.info_base.as_bytes());
        if let Some(ch) = challenge.filter(|c| is_valid_oob_challenge(c)) {
            let suffix_len = 11 + ch.len(); // `\challenge\` + ch
            if self.tx_buf.len() + suffix_len <= MAX_PACKETLEN {
                self.tx_buf.extend_from_slice(b"\\challenge\\");
                self.tx_buf.extend_from_slice(ch.as_bytes());
            }
        }
        truncate_oob_infostring(&mut self.tx_buf, base_start, MAX_PACKETLEN);
        let _ = self.transport.send_to(&self.tx_buf, to);
    }

    fn send_cached_status_response(&mut self, challenge: Option<&str>, to: SocketAddr) {
        self.state.refresh_oob_cache();
        self.tx_buf.clear();
        self.tx_buf.extend_from_slice(&OOB_HEADER);
        self.tx_buf.extend_from_slice(b"statusResponse\n");
        let info_start = self.tx_buf.len();
        self.tx_buf
            .extend_from_slice(self.state.oob_cache.status_info.as_bytes());
        let info_max = info_start + MAX_INFO_STRING;
        if let Some(ch) = challenge.filter(|c| is_valid_oob_challenge(c)) {
            let suffix_len = 11 + ch.len();
            if self.tx_buf.len() + suffix_len <= info_max {
                self.tx_buf.extend_from_slice(b"\\challenge\\");
                self.tx_buf.extend_from_slice(ch.as_bytes());
            }
        }
        truncate_oob_infostring(&mut self.tx_buf, info_start, info_max);
        self.tx_buf.push(b'\n');
        // Match ET:Legacy `SVC_Status` (`MAX_MSGLEN` player buffer) so 64+ player servers do
        // not truncate player lines at `MAX_PACKETLEN`.
        for line in self.state.oob_cache.status_players.split_inclusive('\n') {
            if self.tx_buf.len() + line.len() > MAX_MSGLEN {
                break;
            }
            self.tx_buf.extend_from_slice(line.as_bytes());
        }
        let _ = self.transport.send_to(&self.tx_buf, to);
    }

    pub(super) fn handle_oob_packet(&mut self, packet: &[u8], from: SocketAddr, now: Instant) {
        let req = match parse_server_oob_packet(packet) {
            Ok(req) => req,
            Err(err) => {
                tracing::debug!(%from, %err, "ignored malformed OOB packet");
                return;
            }
        };

        match req {
            ServerOobRequest::GetInfo { challenge } => {
                if !self.oob_limiter.allow(from.ip(), now) {
                    return;
                }
                self.send_cached_info_response(challenge.as_deref(), from);
            }
            ServerOobRequest::GetStatus { challenge } => {
                if !self.oob_limiter.allow(from.ip(), now) {
                    return;
                }
                self.send_cached_status_response(challenge.as_deref(), from);
            }
            ServerOobRequest::GetChallenge { .. } => {
                if let Some(challenge) = self.challenges.issue(from, now) {
                    let reply = build_challenge_response(challenge, false);
                    let _ = self.transport.send_to(&reply, from);
                }
            }
            ServerOobRequest::Connect(userinfo) => {
                self.handle_direct_connect(userinfo, from, packet.len(), now);
            }
            ServerOobRequest::Rcon { password, command } => {
                match self.rcon_guard.check(
                    from.ip(),
                    &self.state.config.rcon_password,
                    &password,
                    now,
                ) {
                    RconVerdict::Allowed => {
                        let logged_command = redact_rcon_command(&command);
                        tracing::info!(%from, command = %logged_command, "rcon command executed");
                        self.state.rcon_redirect = Some(String::new());
                        let mut output = self.execute_console_command(&command, now);
                        let redirected = self.state.rcon_redirect.take().unwrap_or_default();
                        if !redirected.is_empty() {
                            output.push_str(&redirected);
                        }
                        for chunk in chunk_rcon_output(&output, MAX_RCON_CHUNK_BYTES) {
                            let reply = build_oob_print_reply(chunk);
                            let _ = self.transport.send_to(&reply, from);
                        }
                    }
                    RconVerdict::Denied(msg) => {
                        if self.oob_limiter.allow(from.ip(), now) {
                            let reply = build_oob_print_reply(msg);
                            let _ = self.transport.send_to(&reply, from);
                        }
                    }
                    RconVerdict::RateLimited => {}
                }
            }
            ServerOobRequest::PunkBuster(pb_pkt) => {
                if !self.oob_limiter.allow(from.ip(), now) {
                    return;
                }
                let replies = self.pb_host.on_pb_packet(from, &pb_pkt);
                for (dest, raw) in replies {
                    let _ = self.transport.send_to(&raw, dest);
                }
            }
            ServerOobRequest::Disconnect | ServerOobRequest::Unknown { .. } => {}
        }
    }

    fn handle_direct_connect(
        &mut self,
        mut userinfo: InfoString,
        from: SocketAddr,
        packet_len: usize,
        now: Instant,
    ) {
        if !InfoString::validate(&userinfo.to_wire_string()) {
            if self.oob_limiter.allow(from.ip(), now) {
                let reply = build_oob_print_reply("Invalid userinfo.\n");
                let _ = self.transport.send_to(&reply, from);
            }
            return;
        }

        let protocol = userinfo
            .get("protocol")
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(0);
        if protocol != PROTOCOL_VERSION {
            if self.oob_limiter.allow(from.ip(), now) {
                let reply = build_oob_error_dialog(&format!(
                    "Server uses protocol version {PROTOCOL_VERSION} (yours is {protocol})."
                ));
                let _ = self.transport.send_to(&reply, from);
            }
            return;
        }

        // Challenge tokens are single-use to block replay.
        let challenge = userinfo
            .get("challenge")
            .and_then(|v| v.trim().parse::<i32>().ok())
            .unwrap_or(0);
        if !self.challenges.verify(from, challenge, now) {
            if self.oob_limiter.allow(from.ip(), now) {
                let reply = build_oob_print_reply("No or bad challenge for address.\n");
                let _ = self.transport.send_to(&reply, from);
            }
            return;
        }

        // PunkBuster authorization gate (`sv_punkbuster 1` / `PbAuthClient`).
        if let crate::punkbuster::PbAuthDecision::Deny(reason) =
            self.pb_host.authorize_connect(from, &userinfo)
        {
            let reply = build_oob_print_reply(&format!("{reason}\n"));
            let _ = self.transport.send_to(&reply, from);
            tracing::info!(%from, %reason, "rejected client under PunkBuster policy");
            return;
        }

        // Native-mode compatibility gate: require `etgold` userinfo key,
        // `EtGoldCapabilities::NATIVE_PROTOCOL`, and `config.etgold_min_version`, replying with
        // `print\n[err_dialog]<msg>\n` (never `[err_update]` or `[err_prot]`).
        if self.state.mode == EtGoldServerMode::Native {
            match parse_userinfo_etgold(&userinfo) {
                None => {
                    let reply = build_oob_error_dialog(&self.state.effective_etgold_message);
                    let _ = self.transport.send_to(&reply, from);
                    tracing::info!(%from, "rejected legacy client on Native server with [err_dialog]");
                    return;
                }
                Some(eg_info) => {
                    if !eg_info
                        .capabilities
                        .contains(EtGoldCapabilities::NATIVE_PROTOCOL)
                    {
                        let reply = build_oob_error_dialog(&self.state.effective_etgold_message);
                        let _ = self.transport.send_to(&reply, from);
                        tracing::info!(
                            %from,
                            version = %eg_info.version,
                            caps = %format!("{:x}", eg_info.capabilities),
                            "rejected ETGold client lacking NATIVE_PROTOCOL on Native server"
                        );
                        return;
                    }
                    if !satisfies_etgold_min(eg_info.version, self.state.config.etgold_min_version)
                    {
                        let min_str = self
                            .state
                            .config
                            .etgold_min_version
                            .map_or_else(String::new, |v| v.to_string());
                        let msg = format!(
                            "{} (requires ETGold >= {min_str}, yours is {})",
                            self.state.effective_etgold_message, eg_info.version
                        );
                        let reply = build_oob_error_dialog(&msg);
                        let _ = self.transport.send_to(&reply, from);
                        tracing::info!(
                            %from,
                            client_ver = %eg_info.version,
                            min_ver = %min_str,
                            "rejected outdated ETGold client on Native server"
                        );
                        return;
                    }
                }
            }
        }

        let provided_password = userinfo.get("password").unwrap_or("");
        let has_private_password = !self.state.config.sv_private_password.is_empty()
            && provided_password == self.state.config.sv_private_password;
        if !self.state.config.g_password.is_empty()
            && provided_password != self.state.config.g_password
            && !has_private_password
        {
            let reply = build_oob_print_reply("Invalid password\n");
            let _ = self.transport.send_to(&reply, from);
            return;
        }

        let mut fp_record_id: Option<String> = None;
        let mut fp_handshake: Option<HandshakeSignal> = None;
        let mut fp_flag_note: Option<String> = None;
        if self.state.fingerprint_enabled {
            let now_epoch = current_unix_epoch_secs();
            let handshake = HandshakeSignal::from_connect(&userinfo, 0, packet_len);
            let network = NetworkSignal::new(from.ip(), None, false);
            let player_name = userinfo
                .get("name")
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .unwrap_or("UnnamedPlayer")
                .to_owned();
            let identity = IdentityHints {
                et_guid: userinfo
                    .get("cl_guid")
                    .map(str::trim)
                    .filter(|g| !g.is_empty())
                    .map(ToOwned::to_owned),
                names: vec![player_name],
                auth_account: None,
            };
            let candidate = PlayerFingerprint {
                network: network.clone(),
                handshake: handshake.clone(),
                clock_skew: None,
                input_signature: None,
                identity: identity.clone(),
                last_seen_epoch_secs: now_epoch,
                ban_expires_epoch_secs: None,
                evidence_clip_id: None,
            };
            if let Some((matched_id, breakdown)) =
                self.fingerprints
                    .find_best_match(&candidate, &self.fingerprint_matcher, now_epoch)
            {
                match breakdown.action {
                    FingerprintAction::AutoKick => {
                        tracing::warn!(
                            %from,
                            matched_id,
                            score = breakdown.total_score,
                            "rejected connect matching banned fingerprint (AutoKick)"
                        );
                        let reply = build_oob_error_dialog("You are banned from this server.");
                        let _ = self.transport.send_to(&reply, from);
                        return;
                    }
                    FingerprintAction::FlagForReview => {
                        tracing::info!(
                            %from,
                            matched_id,
                            score = breakdown.total_score,
                            confidence = ?breakdown.confidence,
                            "connect matched banned fingerprint; flagging for admin review"
                        );
                        fp_flag_note = Some(format!(
                            "fingerprint {:?} match against {matched_id} (score {:.2})",
                            breakdown.confidence, breakdown.total_score
                        ));
                    }
                    FingerprintAction::None => {}
                }
            }
            let ja3_prefix = &handshake.ja3_hash[..handshake.ja3_hash.len().min(16)];
            let record_id = format!("fp:{ja3_prefix}:{}", network.subnet.to_bucket_string());
            let merged = if let Some(existing) = self.fingerprints.get(&record_id).cloned() {
                let mut names = existing.identity.names;
                for name in &identity.names {
                    if !names.iter().any(|n| n == name) && names.len() < 16 {
                        names.push(name.clone());
                    }
                }
                PlayerFingerprint {
                    network,
                    handshake: handshake.clone(),
                    clock_skew: existing.clock_skew,
                    input_signature: existing.input_signature,
                    identity: IdentityHints {
                        et_guid: identity.et_guid.or(existing.identity.et_guid),
                        names,
                        auth_account: identity.auth_account.or(existing.identity.auth_account),
                    },
                    last_seen_epoch_secs: now_epoch,
                    ban_expires_epoch_secs: existing.ban_expires_epoch_secs,
                    evidence_clip_id: existing.evidence_clip_id,
                }
            } else {
                candidate
            };
            self.fingerprints.upsert(record_id.clone(), merged);
            fp_record_id = Some(record_id);
            fp_handshake = Some(handshake);
        }

        // Strip/replace server-owned `ip` key, rejecting on overflow so a near-limit userinfo
        // cannot omit or spoof `ip`.
        let qport = userinfo
            .get("qport")
            .and_then(|v| v.trim().parse::<i32>().ok())
            .map(|v| v as u16)
            .unwrap_or(0);
        userinfo.remove("ip");
        if userinfo.set("ip", &from.to_string()).is_err() {
            let reply = build_oob_print_reply("Userinfo string too long.\n");
            let _ = self.transport.send_to(&reply, from);
            return;
        }

        // Reuse an active slot for the same `(addr, qport)`, enforce `sv_maxClientsPerIp`, or
        // allocate a free slot honoring `sv_privateClients`.
        let max_clients = self.state.effective_max_clients();
        let existing_slot = self
            .state
            .lookup_client_slot(from, qport)
            .filter(|&idx| idx < max_clients);

        if existing_slot.is_none() && self.state.config.sv_max_clients_per_ip > 0 {
            let ip_count = self
                .state
                .clients
                .iter()
                .take(max_clients)
                .filter(|slot| {
                    slot.as_ref().is_some_and(|c| {
                        !c.is_bot
                            && c.addr.ip() == from.ip()
                            && ServerState::is_live_client_state(c.state)
                    })
                })
                .count();
            if ip_count >= self.state.config.sv_max_clients_per_ip {
                let reply = build_oob_print_reply("Too many connections from your IP address.\n");
                let _ = self.transport.send_to(&reply, from);
                return;
            }
        }

        let private_slots = self.state.config.sv_private_clients.min(max_clients);
        let start_slot = if has_private_password {
            0
        } else {
            private_slots
        };
        let slot_idx = match existing_slot {
            Some(idx) => {
                self.xpsave_on_client_disconnect(idx);
                if self.game_initialized {
                    let _ = self
                        .hosts
                        .active_mut()
                        .client_disconnect(idx as i32, &mut self.state);
                }
                self.territory_last_input.remove(&idx);
                self.territory_intermission_ready.remove(&idx);
                self.suspicion.remove_client(idx as i32);
                self.admin_review.remove_client(idx as i32);
                idx
            }
            None => {
                let found = self
                    .state
                    .clients
                    .iter()
                    .enumerate()
                    .take(max_clients)
                    .skip(start_slot)
                    .find_map(|(idx, slot)| {
                        slot.as_ref()
                            .is_none_or(|c| c.state == ClientSlotState::Free)
                            .then_some(idx)
                    });
                let slot_or_yielded = if found.is_some() || !self.native_bots_enabled() {
                    found
                } else {
                    let preferred_team = {
                        let (ax, al) = self.bot_runtime.manager.team_counts();
                        if ax >= al {
                            Some(BotTeam::Axis)
                        } else {
                            Some(BotTeam::Allies)
                        }
                    };
                    let candidate = self
                        .bot_runtime
                        .manager
                        .pick_yield_candidate(preferred_team)
                        .filter(|&idx| {
                            idx >= start_slot
                                && idx < max_clients
                                && self.state.clients[idx].as_ref().is_some_and(|c| c.is_bot)
                        })
                        .or_else(|| {
                            self.state
                                .clients
                                .iter()
                                .enumerate()
                                .take(max_clients)
                                .skip(start_slot)
                                .rev()
                                .find_map(|(idx, slot)| {
                                    slot.as_ref().is_some_and(|c| c.is_bot).then_some(idx)
                                })
                        });
                    if let Some(bot_slot) = candidate {
                        let _ = self.drop_client_slot(bot_slot, "Made room for human player", now);
                        Some(bot_slot)
                    } else {
                        None
                    }
                };
                match slot_or_yielded {
                    Some(idx) => idx,
                    None => {
                        let reply = build_oob_print_reply("Server is full.\n");
                        let _ = self.transport.send_to(&reply, from);
                        return;
                    }
                }
            }
        };

        let mut client =
            ServerClient::new_connected(slot_idx, from, qport, challenge, userinfo, now);
        client.update_profile_for_mode(self.state.mode);
        client
            .timing_guard
            .reset_for_active(self.state.level_time_ms);
        client.update_rate_from_userinfo(self.state.config.sv_max_rate);
        client.pure_verified = !self.state.config.sv_pure;
        client.fingerprint_id = fp_record_id;
        client.handshake_signal = fp_handshake;
        let client_name = client.name().to_owned();
        self.state.set_client_slot(slot_idx, client);

        // Ask the game module whether this client may join (`GAME_CLIENT_CONNECT`).
        match self.hosts.active_mut().client_connect(
            slot_idx as i32,
            existing_slot.is_none(),
            false,
            &mut self.state,
        ) {
            Ok(None) => {
                self.xpsave_on_client_connect(slot_idx);
                if let Some(note) = fp_flag_note {
                    let clip = self.demo_buffer.capture_clip(
                        slot_idx as i32,
                        self.state.world.map_name.clone(),
                        note.clone(),
                        DEFAULT_EVIDENCE_CLIP_WINDOW_MS,
                    );
                    let _ = self.admin_review.record_flag_with_clip(
                        slot_idx as i32,
                        client_name,
                        self.suspicion.score(slot_idx as i32),
                        note,
                        clip,
                    );
                }
                let _ = self.transport.send_to(&build_connect_response(), from);
                if self.native_bots_enabled() {
                    self.bot_runtime.quota_dirty = true;
                }
                tracing::info!(client_num = slot_idx, %from, "client connected");
            }
            Ok(Some(reject_reason)) => {
                self.state.remove_client_slot(slot_idx);
                let reply = build_oob_error_dialog(&reject_reason);
                let _ = self.transport.send_to(&reply, from);
            }
            Err(err) => {
                self.state.remove_client_slot(slot_idx);
                tracing::error!(%err, "GAME_CLIENT_CONNECT failed");
            }
        }
    }
}

fn is_sensitive_rcon_cvar(name: &str) -> bool {
    name.eq_ignore_ascii_case("rconPassword")
        || name.eq_ignore_ascii_case("g_password")
        || name.eq_ignore_ascii_case("sv_privatePassword")
        || name.eq_ignore_ascii_case("refereePassword")
        || name.eq_ignore_ascii_case("shoutcastPassword")
}

fn is_set_command(cmd: &str) -> bool {
    cmd.eq_ignore_ascii_case("set")
        || cmd.eq_ignore_ascii_case("seta")
        || cmd.eq_ignore_ascii_case("sets")
        || cmd.eq_ignore_ascii_case("setu")
        || cmd.eq_ignore_ascii_case("setl")
}

/// Redact secret arguments in RCON commands before writing them to server logs.
fn redact_rcon_command(command: &str) -> String {
    let pieces = split_console_commands(command);
    if pieces.is_empty() {
        return command.to_owned();
    }
    pieces
        .into_iter()
        .map(|piece| {
            let args = CmdArgs::tokenize(&piece);
            if args.argc() == 0 {
                return piece;
            }
            let cmd = args.argv(0);
            let cmd_norm = cmd.trim_start_matches('/');
            if is_set_command(cmd_norm) && args.argc() >= 3 && is_sensitive_rcon_cvar(args.argv(1))
            {
                return format!("{cmd} {} [REDACTED]", args.argv(1));
            }
            if is_sensitive_rcon_cvar(cmd_norm) && args.argc() >= 2 {
                return format!("{cmd} [REDACTED]");
            }
            if cmd_norm.eq_ignore_ascii_case("fp_export") && args.argc() >= 3 {
                if args.argc() > 3 {
                    return format!("{cmd} {} [REDACTED] {}", args.argv(1), args.args_from(3));
                }
                return format!("{cmd} {} [REDACTED]", args.argv(1));
            }
            piece
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::redact_rcon_command;

    #[test]
    fn redact_rcon_command_masks_passwords_and_fp_export_secret() {
        assert_eq!(
            redact_rcon_command("set rconPassword supersecret"),
            "set rconPassword [REDACTED]"
        );
        assert_eq!(
            redact_rcon_command("seta g_password \"clan pass\""),
            "seta g_password [REDACTED]"
        );
        assert_eq!(
            redact_rcon_command("sv_privatePassword hunter2"),
            "sv_privatePassword [REDACTED]"
        );
        assert_eq!(
            redact_rcon_command("fp_export fp:abc:1.2.3 shared_secret aimbot"),
            "fp_export fp:abc:1.2.3 [REDACTED] aimbot"
        );
        assert_eq!(
            redact_rcon_command("fp_export fp:abc:1.2.3 shared_secret"),
            "fp_export fp:abc:1.2.3 [REDACTED]"
        );
        assert_eq!(
            redact_rcon_command("rconPassword secret1; status; set g_password secret2"),
            "rconPassword [REDACTED]; status; set g_password [REDACTED]"
        );
        assert_eq!(
            redact_rcon_command("/set refereePassword refpass; /shoutcastPassword castpass"),
            "/set refereePassword [REDACTED]; /shoutcastPassword [REDACTED]"
        );
        // Non-secret commands and bare queries remain intact.
        assert_eq!(redact_rcon_command("status"), "status");
        assert_eq!(redact_rcon_command("rconPassword"), "rconPassword");
    }
}
