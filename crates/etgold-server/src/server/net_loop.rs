mod client_commands;
mod oob;
mod packet;

use std::time::Instant;

use etgold_net::{MAX_BATCH_SIZE, MAX_PACKETLEN, is_oob_packet};
use etgold_quicdl::QuicDlServer;

use super::MAX_DATAGRAMS_PER_FRAME;
use super::engine_bridge::ServerState;
use super::io_helpers::current_unix_epoch_secs;
use crate::client::ClientSlotState;

impl super::DedicatedServer {
    /// Idempotently disconnect and zombie a single client slot, capturing a final fingerprint
    /// estimate, notifying `qagame` once when initialized, transmitting reliable
    /// `disconnect "<reason>"` datagrams, updating the `O(1)` lookup index / active count,
    /// and cleaning up suspicion, admin review, and active kick vote state.
    pub(super) fn drop_client_slot(&mut self, slot_idx: usize, reason: &str, now: Instant) -> bool {
        let Some((addr, qport, is_bot)) = self
            .state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .and_then(|c| {
                ServerState::is_live_client_state(c.state).then_some((
                    c.addr,
                    c.netchan.qport,
                    c.is_bot,
                ))
            })
        else {
            return false;
        };
        if !is_bot && self.state.fingerprint_enabled {
            self.update_client_fingerprint(slot_idx, current_unix_epoch_secs(), false);
        }
        if !is_bot {
            self.xpsave_on_client_disconnect(slot_idx);
        }
        if self.game_initialized {
            let _ = self
                .hosts
                .active_mut()
                .client_disconnect(slot_idx as i32, &mut self.state);
        }
        if is_bot {
            self.bot_runtime.on_bot_removed(slot_idx);
            self.state.remove_client_slot(slot_idx);
        } else {
            if let Some(Some(client)) = self.state.clients.get_mut(slot_idx) {
                let dgrams = client.drop_with_reason(reason, now);
                for d in dgrams {
                    let _ = self.transport.send_to(&d, addr);
                }
                client.download = None;
            }
            self.state
                .mark_client_zombie_in_index(slot_idx, addr, qport, true);
            if self.native_bots_enabled() {
                self.bot_runtime.quota_dirty = true;
            }
        }
        self.territory_last_input.remove(&slot_idx);
        self.territory_selected_spawns.remove(&slot_idx);
        self.territory_intermission_ready.remove(&slot_idx);
        self.state.remove_territory_client_sync(slot_idx as i32);
        self.world_bounds.forget_player(slot_idx as i32);
        self.fireteam_opted_out.remove(&slot_idx);
        if self.native_fireteams_enabled() {
            let _ = self.active_fireteams_mut().leave_fireteam(slot_idx as i32);
            self.publish_fireteam_configstrings();
        }
        self.suspicion.remove_client(slot_idx as i32);
        self.bot_debug.unsubscribe(slot_idx);
        self.admin_review.remove_client(slot_idx as i32);
        let remaining_active = self.state.active_client_count();
        self.callvote
            .client_disconnected(slot_idx as i32, remaining_active, &mut self.state);
        true
    }

    pub(super) fn is_client_slot_live_and_undropped(&self, slot_idx: usize) -> bool {
        let live = self
            .state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .is_some_and(|c| ServerState::is_live_client_state(c.state));
        live && !self
            .state
            .pending_drops
            .iter()
            .any(|(idx, _)| *idx == slot_idx)
    }

    pub(super) fn poll_network(&mut self, now: Instant) {
        let max_datagrams =
            MAX_DATAGRAMS_PER_FRAME.max(self.state.effective_max_clients().saturating_mul(32));
        let mut processed = 0usize;
        while processed < max_datagrams && !self.quicdl_routing() {
            let batch_cap = (max_datagrams - processed).min(self.rx_batch_bufs.len());
            let count = match self.transport.recv_batch(
                &mut self.rx_batch_bufs[..batch_cap],
                &mut self.rx_batch_meta,
            ) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) => {
                    tracing::debug!(%err, "UDP batch receive error");
                    break;
                }
            };
            for i in 0..count {
                let (len, from) = self.rx_batch_meta[i];
                // LAN hosts bind all interfaces for discovery. Filter before OOB handling
                // as well as gameplay. Hosted matches never enable the QUIC router.
                if len == 0
                    || (self.client_hosted
                        && self.state.config.dedicated != 2
                        && !etgold_net::pacing::is_lan_address(from.ip()))
                {
                    continue;
                }
                let pkt = std::mem::take(&mut self.rx_batch_bufs[i]);
                let slice = &pkt[..len.min(pkt.len())];
                if self
                    .quicdl
                    .as_mut()
                    .is_some_and(|quicdl| quicdl.intercept(slice, from))
                {
                    // QUIC datagram for QuicDL (the router reads the socket from now on).
                } else if is_oob_packet(slice) {
                    self.handle_oob_packet(slice, from, now);
                } else {
                    self.handle_client_packet(slice, from, now);
                }
                self.rx_batch_bufs[i] = pkt;
            }
            processed += count;
            if count < batch_cap {
                break;
            }
        }
        // Once QuicDL routes the socket, game datagrams arrive in order through its queue.
        while processed < max_datagrams {
            let Some((pkt, from)) = self.quicdl.as_ref().and_then(QuicDlServer::recv_game) else {
                break;
            };
            if is_oob_packet(&pkt) {
                self.handle_oob_packet(&pkt, from, now);
            } else {
                self.handle_client_packet(&pkt, from, now);
            }
            processed += 1;
        }
    }

    /// Whether QuicDL's router reads the game socket (see [`QuicDlServer`]).
    pub(super) fn quicdl_routing(&self) -> bool {
        self.quicdl.as_ref().is_some_and(QuicDlServer::is_routing)
    }

    /// Publishes connected players, offered paks and limits to the QuicDL workers.
    pub(super) fn sync_quicdl_policy(&mut self) {
        if self.quicdl.is_none() {
            return;
        }
        let config = &self.state.config;
        self.quicdl_policy.set_limits(
            config.sv_quic_download && config.sv_allow_download,
            config.sv_dl_rate,
        );
        self.quicdl_players_scratch.clear();
        for (slot, client) in self.state.clients.iter().enumerate() {
            let Some(client) = client
                .as_ref()
                .filter(|c| !c.is_bot && ServerState::is_live_client_state(c.state))
            else {
                continue;
            };
            let Ok(slot_u16) = u16::try_from(slot) else {
                continue;
            };
            self.quicdl_players_scratch
                .push((slot_u16, client.addr.ip(), client.challenge));
        }
        if self.quicdl_players_scratch != self.quicdl_players {
            self.quicdl_policy.set_players(&self.quicdl_players_scratch);
            std::mem::swap(&mut self.quicdl_players, &mut self.quicdl_players_scratch);
        }
        if self.quicdl_server_id != Some(self.state.server_id) {
            self.quicdl_policy
                .set_manifest(self.state.pure_manifest.clone());
            self.quicdl_server_id = Some(self.state.server_id);
        }
    }

    pub(super) fn process_pending_drops(&mut self, now: Instant) {
        let drops = std::mem::take(&mut self.state.pending_drops);
        for (slot_idx, reason) in drops {
            let _ = self.drop_client_slot(slot_idx, &reason, now);
        }
    }

    pub(super) fn expire_zombies_and_timeouts(&mut self, now: Instant) {
        let client_timeout = self.state.config.client_timeout;
        let zombie_timeout = self.state.config.zombie_timeout;
        let mut timed_out = Vec::new();

        for (idx, slot) in self.state.clients.iter_mut().enumerate() {
            let Some(client) = slot.as_mut() else {
                continue;
            };
            if client.is_bot {
                continue;
            }
            match client.state {
                ClientSlotState::Zombie => {
                    if client
                        .zombie_since
                        .is_some_and(|t| now.saturating_duration_since(t) >= zombie_timeout)
                    {
                        *slot = None;
                    }
                }
                ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active => {
                    if now.saturating_duration_since(client.last_packet_at) >= client_timeout {
                        timed_out.push(idx);
                    }
                }
                ClientSlotState::Free => {
                    *slot = None;
                }
            }
        }

        for idx in timed_out {
            self.state.pending_drops.push((idx, "Timed out".to_owned()));
        }
        self.process_pending_drops(now);
    }

    pub(super) fn pop_tx_buf(&mut self) -> Vec<u8> {
        let mut buf = self
            .tx_pool
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(MAX_PACKETLEN + 64));
        buf.clear();
        buf
    }

    pub(super) fn recycle_tx_buf(&mut self, mut buf: Vec<u8>) {
        buf.clear();
        if self.tx_pool.len() < MAX_BATCH_SIZE * 2 {
            self.tx_pool.push(buf);
        }
    }

    pub(super) fn flush_tx_batch(&mut self) {
        if self.tx_batch.is_empty() {
            return;
        }
        let _ = self.transport.send_batch(&self.tx_batch);
        for (mut buf, _) in self.tx_batch.drain(..) {
            buf.clear();
            if self.tx_pool.len() < MAX_BATCH_SIZE * 2 {
                self.tx_pool.push(buf);
            }
        }
    }
}
