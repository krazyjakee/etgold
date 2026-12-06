use std::net::SocketAddr;
use std::time::Instant;

use etgold_net::{EtGoldServerMode, parse_client_message_into, short2angle};
use glam::Vec3;

use crate::client::ClientSlotState;
use crate::fingerprint::PRIVACY_DISCLOSURE_NOTICE;
use crate::game_abi::GameEngineBridge;
use crate::server::engine_bridge::ServerState;
use crate::server::{DedicatedServer, GAMESTATE_RESEND_INTERVAL};
use crate::timing::CommandTimingVerdict;

impl DedicatedServer {
    pub(super) fn handle_client_packet(&mut self, datagram: &[u8], from: SocketAddr, now: Instant) {
        if datagram.len() < 6 {
            return;
        }
        let qport = u16::from_le_bytes([datagram[4], datagram[5]]);
        let Some(slot_idx) = self.state.lookup_client_slot(from, qport) else {
            return;
        };

        self.reassembled_buf.clear();
        let (challenge, profile, gamestate_already_sent) = {
            let Some(client) = self.state.clients[slot_idx].as_mut() else {
                return;
            };
            match client
                .netchan
                .process_into(datagram, &mut self.reassembled_buf)
            {
                Ok(Some(_hdr)) => (client.challenge, client.profile, client.gamestate_sent),
                Ok(None) => return,
                Err(err) => {
                    tracing::debug!(client_num = slot_idx, %from, %err, "netchan rejected client datagram");
                    return;
                }
            }
        };

        let parsed = {
            let Some(client) = self.state.clients[slot_idx].as_ref() else {
                return;
            };
            parse_client_message_into(
                &mut self.reassembled_buf,
                challenge,
                self.state.checksum_feed,
                profile,
                |seq| client.server_command_bytes(seq),
                &mut self.client_msg_scratch,
            )
        };
        if let Err(err) = parsed {
            tracing::debug!(
                client_num = slot_idx,
                %from,
                %err,
                "ignored invalid client message"
            );
            return;
        }

        self.client_new_commands_scratch.clear();
        let server_id = self.client_msg_scratch.server_id;
        let (command_jump_too_large, ping_update) = {
            let Some(client) = self.state.clients[slot_idx].as_mut() else {
                return;
            };
            if !client.update_reliable_acknowledge(self.client_msg_scratch.reliable_acknowledge) {
                tracing::debug!(
                    client_num = slot_idx,
                    %from,
                    ack = self.client_msg_scratch.reliable_acknowledge,
                    seq = client.reliable_sequence,
                    "ignored client packet with out-of-range reliable_acknowledge"
                );
                return;
            }
            client.last_packet_at = now;
            let ping_update =
                client.update_ping_from_ack(self.client_msg_scratch.message_acknowledge, now);
            client.force_no_delta = self.client_msg_scratch.explicit_no_delta;
            if self.client_msg_scratch.explicit_no_delta {
                client.delta_message = -1;
            } else if self.client_msg_scratch.delta_move {
                client.delta_message = self.client_msg_scratch.message_acknowledge;
            }
            client.last_server_id = server_id;

            let mut jump_too_large = false;
            let mut raw_iter = self.client_msg_scratch.reliable_command_bytes.drain(..);
            for (seq, cmd) in self.client_msg_scratch.reliable_commands.drain(..) {
                let raw = raw_iter
                    .next()
                    .map(|(_, bytes)| bytes)
                    .unwrap_or_else(|| cmd.as_bytes().to_vec());
                if client.is_client_command_jump_too_large(seq) {
                    jump_too_large = true;
                    break;
                }
                if client.record_client_command(seq, raw) {
                    self.client_new_commands_scratch.push(cmd);
                }
            }
            (jump_too_large, ping_update)
        };

        if let Some(ping_ms) = ping_update {
            self.hosts
                .active_mut()
                .set_client_ping(slot_idx as i32, ping_ms);
            self.state.invalidate_oob_cache();
        }

        if command_jump_too_large {
            self.drop_client_slot(slot_idx, "Client command overflow", now);
            return;
        }

        let stale_server_id = server_id != self.state.server_id;
        // Send initial gamestate if not yet sent, or rate-limit resends on stale `server_id`.
        if !gamestate_already_sent {
            self.send_gamestate_to_client(slot_idx, now);
        } else if stale_server_id {
            let can_resend = self.state.clients[slot_idx].as_ref().is_some_and(|c| {
                !c.has_unsent_fragments() && c.can_resend_gamestate(now, GAMESTATE_RESEND_INTERVAL)
            });
            if can_resend {
                self.send_gamestate_to_client(slot_idx, now);
            }
        }

        if !self.client_new_commands_scratch.is_empty() {
            let mut new_commands = std::mem::take(&mut self.client_new_commands_scratch);
            for cmd in &new_commands {
                if !self.is_client_slot_live_and_undropped(slot_idx) {
                    break;
                }
                self.execute_client_command(slot_idx, cmd, stale_server_id, now);
            }
            new_commands.clear();
            self.client_new_commands_scratch = new_commands;
        }

        // Skip stale-map `usercmds` and stop processing if client disconnected / was dropped.
        if stale_server_id || !self.is_client_slot_live_and_undropped(slot_idx) {
            return;
        }

        // Feed incoming usercmds into the game host (`GAME_CLIENT_THINK`).
        if !self.client_msg_scratch.usercmds.is_empty() {
            let is_active_or_primed = self.state.clients[slot_idx].as_ref().is_some_and(|c| {
                matches!(c.state, ClientSlotState::Primed | ClientSlotState::Active)
                    && c.pure_verified
            });
            if is_active_or_primed {
                let mut enter_game = false;
                if let Some(client) = self.state.clients[slot_idx].as_mut()
                    && client.state == ClientSlotState::Primed
                {
                    client.state = ClientSlotState::Active;
                    client
                        .timing_guard
                        .reset_for_active(self.state.level_time_ms);
                    enter_game = true;
                }
                if enter_game {
                    self.seed_initial_territory_sync_for_client(slot_idx);
                    let _ = self
                        .hosts
                        .active_mut()
                        .client_begin(slot_idx as i32, &mut self.state);
                    self.xpsave_on_client_begin(slot_idx);
                    if self.state.fingerprint_enabled {
                        self.state.send_server_command(
                            slot_idx as i32,
                            &format!("print \"^3Privacy: {PRIVACY_DISCLOSURE_NOTICE}\\n\""),
                        );
                    }
                }
                // ET:Legacy `SV_UserMove`: skip cmds newer than the packet's last one (from
                // before a map_restart) and cmds already executed (the `cl_packetdup` resends,
                // and the `serverTime 0` cmds a client sends before its first snapshot).
                let newest_time = self
                    .client_msg_scratch
                    .usercmds
                    .last()
                    .map_or(0, |c| c.server_time);
                let usercmd_count = self.client_msg_scratch.usercmds.len();
                let mut packet_cmd_elapsed_ms: i32 = 0;
                for cmd_idx in 0..usercmd_count {
                    let mut cmd = self.client_msg_scratch.usercmds[cmd_idx];
                    if !self.is_client_slot_live_and_undropped(slot_idx) {
                        break;
                    }
                    let last_time = self.state.clients[slot_idx]
                        .as_ref()
                        .map_or(0, |c| c.last_raw_usercmd_time);
                    if cmd.server_time > newest_time || cmd.server_time <= last_time {
                        continue;
                    }
                    let raw_time = cmd.server_time;
                    let level_time_ms = self.state.level_time_ms;
                    let is_native = self.state.mode == EtGoldServerMode::Native;
                    let verdict = self.state.clients[slot_idx].as_mut().map(|c| {
                        if is_native {
                            c.timing_guard.validate_usercmd(&cmd, level_time_ms)
                        } else {
                            c.timing_guard.validate_usercmd_classic(&cmd, level_time_ms)
                        }
                    });
                    match verdict {
                        Some(CommandTimingVerdict::Accept {
                            effective_server_time,
                            ..
                        }) => {
                            if is_native {
                                cmd.server_time = effective_server_time;
                            }
                        }
                        Some(CommandTimingVerdict::RateLimited) => continue,
                        Some(CommandTimingVerdict::DropViolation(reason)) => {
                            tracing::warn!(
                                client_num = slot_idx,
                                %from,
                                reason = %reason,
                                "dropping client for hard command timing violation"
                            );
                            self.state.pending_drops.push((slot_idx, reason));
                            break;
                        }
                        None => break,
                    }

                    if last_time > 0 {
                        let cmd_dt = raw_time.wrapping_sub(last_time);
                        if (1..=200).contains(&cmd_dt) {
                            packet_cmd_elapsed_ms = packet_cmd_elapsed_ms.saturating_add(cmd_dt);
                        }
                    }

                    if let Some(client) = self.state.clients[slot_idx].as_mut() {
                        client.last_usercmd = cmd;
                        client.last_raw_usercmd_time = raw_time;
                        if self.state.fingerprint_enabled {
                            client.input_signature.record_usercmd(
                                raw_time,
                                cmd.angles[0],
                                cmd.angles[1],
                            );
                        }
                    }
                    let has_action_input = cmd.forward_move != 0
                        || cmd.right_move != 0
                        || cmd.up_move != 0
                        || cmd.buttons != 0
                        || cmd.wbuttons != 0;
                    let angles_changed = self
                        .territory_last_input
                        .get(&slot_idx)
                        .is_none_or(|&(_, prev_angles)| prev_angles != cmd.angles);
                    if has_action_input || angles_changed {
                        self.territory_last_input
                            .insert(slot_idx, (level_time_ms, cmd.angles));
                    }

                    let view_angles = Vec3::new(
                        short2angle(cmd.angles[0] as i16),
                        short2angle(cmd.angles[1] as i16),
                        short2angle(cmd.angles[2] as i16),
                    );
                    self.suspicion.record_view_angles(
                        slot_idx as i32,
                        self.state.level_time_ms,
                        view_angles,
                    );

                    let _ = self
                        .hosts
                        .active_mut()
                        .client_think(slot_idx as i32, &mut self.state);
                }
                self.drain_and_evaluate_combat_events();

                // Feed wall-clock arrival cadence into ClockSkewEstimator once per move packet
                // (never invoking `.estimate()` on the hot packet path, #82).
                if self.state.fingerprint_enabled
                    && packet_cmd_elapsed_ms > 0
                    && let Some(client) = self.state.clients[slot_idx].as_mut()
                {
                    let arrival_us = now
                        .saturating_duration_since(self.state.started_at)
                        .as_micros()
                        .min(i64::MAX as u128) as i64;
                    client.clock_skew.record_packet_arrival(
                        arrival_us,
                        i64::from(packet_cmd_elapsed_ms).saturating_mul(1000),
                    );
                }
            }
        }
    }

    pub(in crate::server) fn send_gamestate_to_client(&mut self, slot_idx: usize, now: Instant) {
        let Some(client) = self.state.clients[slot_idx].as_mut() else {
            return;
        };
        if client.is_bot {
            return;
        }
        let outgoing_seq = client.netchan.outgoing_sequence;
        let gs = self.state.world.build_gamestate(
            slot_idx as i32,
            client.reliable_sequence,
            self.state.checksum_feed,
        );
        match client.build_paced_outbound_datagram_into(
            &mut self.msg_writer,
            Some(&gs),
            None,
            None,
            &self.state.flat_baselines,
            now,
            &mut self.tx_buf,
        ) {
            Ok(()) => {
                client.mark_gamestate_sent(outgoing_seq, now);
                let addr = client.addr;
                let _ = self.transport.send_to(&self.tx_buf, addr);
            }
            Err(err) => {
                tracing::warn!(client_num = slot_idx, %err, "failed to build gamestate datagram");
            }
        }
    }

    /// Sends the `donedl` gamestates deferred by [`Self::execute_client_command`] once the
    /// client's staged fragments have drained and the resend interval has passed. Runs before any
    /// datagram of this frame is batched, so the gamestate keeps its Netchan order.
    pub(in crate::server) fn send_requested_gamestates(&mut self, now: Instant) {
        for slot_idx in 0..self.state.clients.len() {
            let Some(client) = self.state.clients[slot_idx].as_mut() else {
                continue;
            };
            if client.is_bot
                || !client.gamestate_requested
                || !ServerState::is_live_client_state(client.state)
                || client.has_unsent_fragments()
                || !client.can_resend_gamestate(now, GAMESTATE_RESEND_INTERVAL)
            {
                continue;
            }
            // Answered (or failed to build) once; a failure must not retry every frame.
            client.gamestate_requested = false;
            self.send_gamestate_to_client(slot_idx, now);
        }
    }
}
