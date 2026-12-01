//! Incoming server packets (`CL_PacketEvent`, `CL_ParseServerMessage`): netchan decoding,
//! snapshot statistics, demo recording and engine-side server commands.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use etgold_cvar::CmdArgs;
use tracing::{debug, trace, warn};

use super::{
    ClientEvent, ConnectionState, NetClient, OutPacket, SNAPSHOT_STATS_CAPACITY, SnapshotStats,
    UNKNOWN_PING,
};
use crate::clock::{SNAPFLAG_NOT_ACTIVE, SNAPFLAG_RATE_DELAYED};
use crate::demo::DemoRecorder;
use crate::error::NetError;
use crate::msg::MsgReader;
use crate::netchan::netchan_decode_from_header;
use crate::oob::is_oob_packet;
use crate::protocol::{MAX_RELIABLE_COMMANDS, PACKET_BACKUP, PACKET_MASK, UserCmd};
use crate::server_cmd::ServerCommandAction;
use crate::snapshot::{DownloadMessage, SharedServerEvent, Snapshot, parse_server_message_shared};

impl NetClient {
    pub(super) fn handle_datagram(
        &mut self,
        from: SocketAddr,
        datagram: &[u8],
        events: &mut Vec<ClientEvent>,
    ) -> Result<(), NetError> {
        if is_oob_packet(datagram) {
            return self.handle_oob(from, datagram, events);
        }

        if self.state < ConnectionState::Connected {
            trace!("ignoring sequenced packet while in state {:?}", self.state);
            return Ok(());
        }

        if self.server_addr != Some(from) {
            trace!("ignoring sequenced packet from unexpected peer {from}");
            return Ok(());
        }

        let sequence = {
            let Some(netchan) = self.netchan.as_mut() else {
                return Ok(());
            };
            match netchan.process_into(datagram, &mut self.rx_payload_buf)? {
                Some(header) => header.sequence,
                None => return Ok(()),
            }
        };

        let strip_high_ascii = self.config.profile.strip_high_ascii();
        let reliable_cmds = &self.reliable_commands;
        let _header_rel_ack = netchan_decode_from_header(
            &mut self.rx_payload_buf,
            self.challenge,
            sequence,
            strip_high_ascii,
            |rel_ack| reliable_cmds[(rel_ack as usize) & (MAX_RELIABLE_COMMANDS - 1)].as_str(),
        )?;

        // Only an accepted, in-order, decodable packet proves the server is alive: runts,
        // duplicates and incomplete fragments must not extend `cl_timeout` or the OOB
        // `disconnect` anti-spoof window.
        self.last_packet_recv = Instant::now();
        self.server_message_sequence = sequence;

        let parsed = {
            let mut reader = MsgReader::new(&self.rx_payload_buf);
            parse_server_message_shared(
                &mut reader,
                sequence,
                &mut self.server_command_sequence,
                &mut self.snapshot_history,
                self.config.profile,
            )?
        };

        // A server can never acknowledge more than we sent; clamping also keeps the
        // retransmit range in `build_client_packet_in_scratch` bounded.
        self.reliable_acknowledge = parsed.reliable_acknowledge.min(self.reliable_sequence);
        let oldest_kept = self
            .reliable_sequence
            .saturating_sub(MAX_RELIABLE_COMMANDS as i32);
        if self.reliable_acknowledge < oldest_kept {
            self.reliable_acknowledge = self.reliable_sequence;
        }

        // `CL_PacketEvent` → `CL_WriteDemoMessage` once the message has been parsed.
        let has_uncompressed_snapshot = parsed
            .events
            .iter()
            .any(|ev| matches!(ev, SharedServerEvent::Snapshot(snap) if snap.delta_num <= 0));
        let has_gamestate = parsed
            .events
            .iter()
            .any(|ev| matches!(ev, SharedServerEvent::Gamestate(_)));
        Self::record_demo_message_flags(
            &mut self.demo,
            sequence,
            &self.rx_payload_buf,
            has_uncompressed_snapshot,
            has_gamestate,
        );

        // `parse_server_message_shared` already advanced `self.server_command_sequence` past
        // every gamestate / server command in this packet; event dispatch must not rewind it.
        let mut send_cp = false;
        for ev in parsed.events {
            match ev {
                SharedServerEvent::Gamestate(gs) => {
                    self.server_id = gs.server_id();
                    self.client_num = gs.client_num;
                    self.checksum_feed = gs.checksum_feed;
                    self.server_command_filter.reset(gs.server_command_sequence);
                    self.latest_gamestate = Some(gs.clone());
                    // `CL_ClearState`: a new gamestate restarts the client's view of time and
                    // forgets the previous map's usercmds and outgoing packet history.
                    self.clock.reset();
                    self.last_packet_realtime_ms = None;
                    self.last_snapshot_message_num = None;
                    for cmd in &mut self.usercmds {
                        *cmd = UserCmd::default();
                    }
                    self.cmd_number = 0;
                    for pkt in &mut self.out_packets {
                        *pkt = OutPacket::default();
                    }

                    debug!(
                        server_id = self.server_id,
                        client_num = self.client_num,
                        configstrings = gs.configstrings.len(),
                        baselines = gs.baselines.len(),
                        "received svc_gamestate"
                    );

                    self.transition(ConnectionState::Primed, events);
                    events.push(ClientEvent::Gamestate(gs));

                    if self.config.auto_send_cp {
                        let cp = format!("cp {} @ {}", self.server_id, self.checksum_feed);
                        let _ = self.queue_reliable_command(cp);
                        // Transmit once the whole packet has been processed.
                        send_cp = true;
                    }
                }
                SharedServerEvent::ServerCommand {
                    sequence,
                    command,
                    raw,
                } => {
                    let idx = (sequence as usize) & (MAX_RELIABLE_COMMANDS - 1);
                    self.server_commands[idx] = raw;

                    if !self.execute_server_command(sequence, &command, events) {
                        // Connection dropped; ignore the rest of this message.
                        return Ok(());
                    }
                }
                SharedServerEvent::Download(dl) => {
                    self.dispatch_download_event(dl, events);
                }
                SharedServerEvent::Snapshot(snap) => {
                    if snap.valid {
                        self.record_snapshot_stats(&snap);
                        self.clock.on_snapshot(snap.server_time, snap.snap_flags);
                        // `CL_FirstSnapshot` ignores snapshots without entities.
                        if self.state == ConnectionState::Primed
                            && snap.snap_flags & SNAPFLAG_NOT_ACTIVE == 0
                        {
                            self.transition(ConnectionState::Active, events);
                        }
                    }
                    events.push(ClientEvent::Snapshot(Arc::unwrap_or_clone(snap)));
                }
            }
        }

        if send_cp && let Err(err) = self.send_packet(true) {
            debug!(%err, "failed to send pure checksum packet");
        }

        Ok(())
    }

    pub(super) fn dispatch_download_event(
        &mut self,
        dl: DownloadMessage,
        events: &mut Vec<ClientEvent>,
    ) {
        if !self.config.www_download_enabled()
            && let DownloadMessage::WwwRedirect { url, .. } = &dl
        {
            if self.www_declined_url.as_deref() != Some(url.as_str()) {
                debug!("cl_wwwDownload is 0; declining HTTP redirect");
                // `SV_WWWDownload_f` only accepts `fail` after an `ack` (`bWWWing`) and drops
                // the client with "unexpected wwwdl fail" otherwise; `CL_ParseDownload` always
                // acknowledges the redirect before failing it.
                let _ = self.queue_reliable_command("wwwdl ack");
                let _ = self.queue_reliable_command("wwwdl fail");
                self.www_declined_url = Some(url.clone());
            }
        } else {
            events.push(ClientEvent::Download(dl));
        }
    }

    /// Compute `cl.snap.ping` and lagometer data for a freshly parsed valid snapshot.
    pub(super) fn record_snapshot_stats(&mut self, snap: &Snapshot) {
        let mut ping_ms = UNKNOWN_PING;
        if let Some(netchan) = &self.netchan {
            for i in 0..PACKET_BACKUP {
                let idx = ((netchan.outgoing_sequence - 1 - i as i32) as usize) & PACKET_MASK;
                let pkt = self.out_packets[idx];
                // Slots never sent (e.g. cleared by a new gamestate) carry no timing.
                let Some(sent_at) = pkt.sent_at else {
                    continue;
                };
                if snap.player_state.command_time >= pkt.server_time {
                    ping_ms = i32::try_from(sent_at.elapsed().as_millis()).unwrap_or(i32::MAX);
                    break;
                }
            }
        }
        let dropped_packets = self
            .last_snapshot_message_num
            .map_or(0, |prev| (snap.message_num - prev - 1).max(0));
        self.last_snapshot_message_num = Some(snap.message_num);

        if self.snapshot_stats.len() >= SNAPSHOT_STATS_CAPACITY {
            self.snapshot_stats.pop_front();
        }
        self.snapshot_stats.push_back(SnapshotStats {
            message_num: snap.message_num,
            server_time: snap.server_time,
            ping_ms,
            snap_flags: snap.snap_flags,
            rate_delayed: snap.snap_flags & SNAPFLAG_RATE_DELAYED != 0,
            dropped_packets,
        });
    }

    /// Run engine-side server command handling (`CL_GetServerCommand`) and emit the resulting
    /// events. Returns `false` when the connection was dropped.
    pub(super) fn execute_server_command(
        &mut self,
        sequence: i32,
        command: &str,
        events: &mut Vec<ClientEvent>,
    ) -> bool {
        let fresh = sequence > self.server_command_filter.last_executed();
        match self.server_command_filter.process(sequence, command) {
            ServerCommandAction::Ignore => {
                // `//auth-srv` comment commands go to the auth handler (`Auth_Server_Command_f`).
                if fresh
                    && let Some(rest) = command.strip_prefix("//")
                    && CmdArgs::tokenize(rest).argv(0) == "auth-srv"
                {
                    self.auth_commands.push(rest.to_owned());
                }
            }
            ServerCommandAction::Forward { command } => {
                events.push(ClientEvent::ServerCommand { sequence, command });
            }
            ServerCommandAction::Configstring {
                index,
                value,
                command,
            } => {
                if let Some(gs) = &mut self.latest_gamestate {
                    gs.configstrings.insert(index, value);
                    if index == 1 {
                        self.server_id = gs.server_id();
                    }
                }
                events.push(ClientEvent::ServerCommand { sequence, command });
            }
            ServerCommandAction::MapRestart { command } => {
                // Clear outgoing commands before passing the restart to the cgame. The command
                // number is kept, as in the C client (`Com_Memset(cl.cmds, 0, ...)`).
                for cmd in &mut self.usercmds {
                    *cmd = UserCmd::default();
                }
                events.push(ClientEvent::ServerCommand { sequence, command });
            }
            ServerCommandAction::Disconnect(reason) => {
                warn!(?reason, "server sent reliable disconnect command");
                self.reset_session();
                events.push(ClientEvent::Disconnected(reason));
                return false;
            }
            ServerCommandAction::Drop(reason) => {
                warn!(%reason, "dropping connection");
                self.reset_session();
                events.push(ClientEvent::Disconnected(Some(reason)));
                return false;
            }
        }
        true
    }

    /// Saves one parsed server message to the active demo. While waiting for the first
    /// uncompressed snapshot only a new gamestate (map change) is saved: it is a complete
    /// resync point that supersedes the header's configstrings and baselines.
    fn record_demo_message_flags(
        demo_slot: &mut Option<DemoRecorder>,
        sequence: i32,
        payload: &[u8],
        has_uncompressed_snapshot: bool,
        has_gamestate: bool,
    ) {
        let Some(demo) = demo_slot.as_mut() else {
            return;
        };
        if demo.waiting && has_uncompressed_snapshot {
            demo.waiting = false;
        }
        if demo.waiting && !has_gamestate {
            return;
        }
        if let Err(err) = demo.writer.write_message(sequence, payload) {
            warn!(%err, path = %demo.path.display(), "demo write failed; recording stopped");
            *demo_slot = None;
        }
    }

    #[cfg(test)]
    pub(super) fn record_demo_message(
        &mut self,
        sequence: i32,
        payload: &[u8],
        events: &[crate::snapshot::ServerEvent],
    ) {
        let has_uncompressed_snapshot = events.iter().any(|ev| {
            matches!(
                ev,
                crate::snapshot::ServerEvent::Snapshot(snap) if snap.delta_num <= 0
            )
        });
        let has_gamestate = events
            .iter()
            .any(|ev| matches!(ev, crate::snapshot::ServerEvent::Gamestate(_)));
        Self::record_demo_message_flags(
            &mut self.demo,
            sequence,
            payload,
            has_uncompressed_snapshot,
            has_gamestate,
        );
    }
}
