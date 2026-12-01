//! Outgoing client packets: `CL_WritePacket` (`client/cl_input.c`) and `NET_SendPacket` with the
//! `cl_packetloss` / `cl_packetdelay` simulation.

use std::net::SocketAddr;
use std::time::Instant;

use tracing::trace;

use super::{NetClient, OutPacket};
use crate::error::NetError;
use crate::msg::msg_hash_key;
use crate::netchan::netchan_encode_from_header;
use crate::netsim::{PacketSimulator, SimVerdict};
use crate::protocol::{
    CMD_MASK, ClcOp, MAX_PACKET_USERCMDS, MAX_RELIABLE_COMMANDS, PACKET_MASK, UserCmd,
    write_delta_usercmd_key,
};
use crate::transport::UdpTransport;

impl NetClient {
    /// Build and XOR-scramble a client message payload directly inside `self.tx_writer`.
    pub(super) fn build_client_packet_in_scratch(
        &mut self,
        force_no_delta: bool,
    ) -> Result<(), NetError> {
        let outgoing_sequence = self
            .netchan
            .as_ref()
            .ok_or(NetError::InvalidState("netchan not initialized"))?
            .outgoing_sequence;

        let writer = &mut self.tx_writer;
        writer.reset();
        writer.set_bitstream();
        writer.set_strip_high_ascii(self.config.profile.strip_high_ascii());

        // Fixed 3-long header (bytes 0..12 remain unscrambled per CL_ENCODE_START = 12).
        writer.write_long(self.server_id)?;
        writer.write_long(self.server_message_sequence)?;
        writer.write_long(self.server_command_sequence)?;

        // Write all unacknowledged reliable client commands.
        // Widen to i64 so `reliable_acknowledge == i32::MAX` can neither overflow nor wrap.
        let first_unacked = i64::from(self.reliable_acknowledge) + 1;
        for seq in first_unacked..=i64::from(self.reliable_sequence) {
            let seq = seq as i32;
            let cmd = &self.reliable_commands[(seq as usize) & (MAX_RELIABLE_COMMANDS - 1)];
            writer.write_byte(ClcOp::ClientCommand as u8)?;
            writer.write_long(seq)?;
            writer.write_string(cmd)?;
        }

        // Bundle redundant usercmds (`cl_packetdup + 1` frames back, up to MAX_PACKET_USERCMDS).
        let packet_dup = self.config.packet_dup.min(5) as i32;
        let old_packet_idx = ((outgoing_sequence - 1 - packet_dup) as usize) & PACKET_MASK;
        let mut count = self.cmd_number - self.out_packets[old_packet_idx].cmd_number;
        if count > MAX_PACKET_USERCMDS as i32 {
            count = MAX_PACKET_USERCMDS as i32;
        }

        if count >= 1 {
            let demo_waiting = self.demo.as_ref().is_some_and(|d| d.waiting);
            let need_no_delta = force_no_delta
                || demo_waiting
                || self
                    .snapshot_history
                    .latest()
                    .is_none_or(|s| !s.valid || s.message_num != self.server_message_sequence);

            writer.write_byte(if need_no_delta {
                ClcOp::MoveNoDelta as u8
            } else {
                ClcOp::Move as u8
            })?;
            writer.write_byte(count as u8)?;

            let last_server_cmd = &self.server_commands
                [(self.server_command_sequence as usize) & (MAX_RELIABLE_COMMANDS - 1)];
            let mut key = self.checksum_feed;
            key ^= self.server_message_sequence;
            key ^= msg_hash_key(last_server_cmd, 32, self.config.profile.strip_high_ascii());

            let mut prev = UserCmd::default();
            for i in 0..count {
                let idx = ((self.cmd_number - count + i + 1) as usize) & CMD_MASK;
                let cmd = self.usercmds[idx];
                write_delta_usercmd_key(writer, key, &prev, &cmd)?;
                prev = cmd;
            }
        }

        writer.write_byte(ClcOp::Eof as u8)?;

        // Record outgoing packet metadata before Netchan increments outgoing_sequence. The
        // server time is always the latest usercmd's, even for reliable-only / keepalive packets
        // that carry no usercmds, so they cannot match every snapshot with a fake ~0 ms ping.
        let out_idx = (outgoing_sequence as usize) & PACKET_MASK;
        self.out_packets[out_idx] = OutPacket {
            cmd_number: self.cmd_number,
            server_time: self.usercmds[(self.cmd_number as usize) & CMD_MASK].server_time,
            sent_at: Some(Instant::now()),
        };

        // Scramble payload in place starting at byte 12 (`CL_Netchan_Encode`).
        let server_cmds = &self.server_commands;
        netchan_encode_from_header(
            writer.as_bytes_mut(),
            self.challenge,
            self.config.profile.strip_high_ascii(),
            |rel_ack| server_cmds[(rel_ack as usize) & (MAX_RELIABLE_COMMANDS - 1)].as_slice(),
        )?;

        Ok(())
    }

    /// Build a complete XOR-encoded client message payload (`CL_WritePacket` + `CL_Netchan_Encode`),
    /// ready to be framed by [`Netchan::transmit_all`].
    pub fn build_client_packet(&mut self, force_no_delta: bool) -> Result<Vec<u8>, NetError> {
        self.build_client_packet_in_scratch(force_no_delta)?;
        Ok(self.tx_writer.as_bytes().to_vec())
    }

    /// Build, scramble, frame via Netchan, and transmit a client packet to the server.
    pub fn send_packet(&mut self, force_no_delta: bool) -> Result<(), NetError> {
        let server_addr = self
            .server_addr
            .ok_or(NetError::InvalidState("not connected to a server"))?;
        self.build_client_packet_in_scratch(force_no_delta)?;
        let mut more = {
            let netchan = self
                .netchan
                .as_mut()
                .ok_or(NetError::InvalidState("netchan not initialized"))?;
            netchan.transmit_into(self.tx_writer.as_bytes(), &mut self.tx_dgram_buf)?
        };
        Self::send_raw_parts(
            &self.transport,
            &mut self.net_sim,
            &self.tx_dgram_buf,
            server_addr,
        )?;
        while more {
            let emitted = {
                let netchan = self
                    .netchan
                    .as_mut()
                    .ok_or(NetError::InvalidState("netchan not initialized"))?;
                netchan.transmit_next_fragment_into(&mut self.tx_dgram_buf)
            };
            if !emitted {
                break;
            }
            Self::send_raw_parts(
                &self.transport,
                &mut self.net_sim,
                &self.tx_dgram_buf,
                server_addr,
            )?;
            more = self.netchan.as_ref().is_some_and(|n| n.unsent_fragments);
        }
        self.last_packet_sent = Instant::now();
        self.last_packet_realtime_ms = self.frame_realtime_ms;
        Ok(())
    }

    /// Send a datagram through the simulated loss / delay hook (`NET_SendPacket`).
    pub(super) fn send_raw(&mut self, data: &[u8], to: SocketAddr) -> Result<(), NetError> {
        Self::send_raw_parts(&self.transport, &mut self.net_sim, data, to)
    }

    fn send_raw_parts(
        transport: &UdpTransport,
        net_sim: &mut PacketSimulator,
        data: &[u8],
        to: SocketAddr,
    ) -> Result<(), NetError> {
        if net_sim.is_passthrough() {
            transport.send_to(data, to)?;
            return Ok(());
        }
        let now = Instant::now();
        for (delayed, dst) in net_sim.take_due(now) {
            transport.send_to(&delayed, dst)?;
        }
        match net_sim.submit(data, to, now) {
            SimVerdict::Send => {
                transport.send_to(data, to)?;
            }
            SimVerdict::Drop => trace!(len = data.len(), "cl_packetloss: dropped packet"),
            SimVerdict::Delayed => {}
        }
        Ok(())
    }

    pub(super) fn flush_delayed_packets(&mut self, now: Instant) -> Result<(), NetError> {
        for (data, to) in self.net_sim.take_due(now) {
            self.transport.send_to(&data, to)?;
        }
        Ok(())
    }
}
