//! Connectionless packets and the `getchallenge` / `getinfo` / `connect` handshake
//! (`CL_ConnectionlessPacket` in `client/cl_main.c`).

use std::net::SocketAddr;
use std::time::Instant;

use etgold_cvar::CmdArgs;
use tracing::{debug, trace, warn};

use super::{
    ClientEvent, ConnectionState, DISCONNECT_SPOOF_WINDOW, NetClient, PendingHandoff,
    UNKNOWN_DISCONNECT_MESSAGE,
};
use crate::agent::UserAgent;
use crate::error::NetError;
use crate::netchan::Netchan;
use crate::oob::{
    ChallengeResponse, OobPacket, ServerInfo, ServerPrint, build_connect_packet,
    build_getchallenge, build_getinfo, build_oob_print, parse_oob_packet,
};
use crate::protocol::PROTOCOL_VERSION;

impl NetClient {
    pub(super) fn handle_oob(
        &mut self,
        from: SocketAddr,
        datagram: &[u8],
        events: &mut Vec<ClientEvent>,
    ) -> Result<(), NetError> {
        let ping_ms = self.last_handshake_send.elapsed().as_millis() as u32;
        // Malformed OOB packets can come from anyone on the internet: drop them quietly.
        let pkt = match parse_oob_packet(datagram, from, ping_ms) {
            Ok(pkt) => pkt,
            Err(err) => {
                trace!(%err, %from, "ignoring malformed OOB packet");
                return Ok(());
            }
        };

        match pkt {
            OobPacket::ChallengeResponse(ch) => {
                if self.state != ConnectionState::Challenging {
                    events.push(ClientEvent::Oob(OobPacket::ChallengeResponse(ch)));
                } else if self.server_addr == Some(from) {
                    self.accept_challenge(from, ch, events)?;
                } else {
                    self.probe_challenge_handoff(from, ch);
                }
            }
            OobPacket::ConnectResponse => {
                if self.state == ConnectionState::Connecting && self.server_addr == Some(from) {
                    self.awaiting_info = false;
                    self.netchan = Some(Netchan::new_client(self.config.qport));
                    self.last_packet_recv = Instant::now();
                    self.transition(ConnectionState::Connected, events);
                    // Send initial packet immediately so server responds with svc_gamestate.
                    self.send_packet(true)?;
                } else {
                    events.push(ClientEvent::Oob(OobPacket::ConnectResponse));
                }
            }
            OobPacket::InfoResponse(mut info) => {
                if self.state == ConnectionState::Connecting
                    && self.awaiting_info
                    && self.server_addr == Some(from)
                {
                    self.handle_handshake_info(&info, events)?;
                } else if let Some(ch) = self.confirmed_handoff(from, &info) {
                    self.accept_challenge(from, ch, events)?;
                } else {
                    if let Some(ms) = self.take_query_ping(from) {
                        info.ping_ms = ms;
                    }
                    events.push(ClientEvent::Oob(OobPacket::InfoResponse(info)));
                }
            }
            OobPacket::StatusResponse(mut status) => {
                if let Some(ms) = self.take_query_ping(from) {
                    status.ping_ms = ms;
                }
                events.push(ClientEvent::Oob(OobPacket::StatusResponse(status)));
            }
            OobPacket::Disconnect(reason) => {
                if self.state == ConnectionState::Disconnected || self.server_addr != Some(from) {
                    events.push(ClientEvent::Oob(OobPacket::Disconnect(reason)));
                } else if self.state >= ConnectionState::Connected
                    && self.last_packet_recv.elapsed() < DISCONNECT_SPOOF_WINDOW
                {
                    // Sequenced packets arrived recently: possibly a spoofed disconnect.
                    debug!(
                        ?reason,
                        "ignoring OOB disconnect within the anti-spoof window"
                    );
                } else {
                    warn!(?reason, "received OOB disconnect from server");
                    let reason = reason.unwrap_or_else(|| UNKNOWN_DISCONNECT_MESSAGE.to_owned());
                    self.abort_connection(reason, events);
                }
            }
            OobPacket::Print(message) => self.handle_print(from, message, events),
            OobPacket::Echo(payload) => {
                if self.is_trusted_peer(from) {
                    let args = CmdArgs::tokenize(&payload);
                    let reply = build_oob_print(args.argv(0));
                    self.send_raw(&reply, from)?;
                } else {
                    trace!("ignoring echo from untrusted peer {from}");
                }
            }
            other => {
                events.push(ClientEvent::Oob(other));
            }
        }
        Ok(())
    }

    /// Takes the challenge (`CA_CONNECTING` -> `CA_CHALLENGING`) and starts the `getinfo` /
    /// `connect` step. As in ET (`clc.serverAddress = *from`), the responder becomes the server
    /// address: every later handshake step and the netchan are bound to it.
    fn accept_challenge(
        &mut self,
        from: SocketAddr,
        ch: ChallengeResponse,
        events: &mut Vec<ClientEvent>,
    ) -> Result<(), NetError> {
        if self.pending_handoff.take().is_some() {
            // Drop the "challenge from unexpected address" notice.
            self.server_message = None;
        }
        self.server_addr = Some(from);
        self.challenge = ch.challenge;
        self.only_visible_clients = ch.only_visible_clients;
        self.last_packet_recv = Instant::now();
        events.push(ClientEvent::ChallengeReceived(ch));
        self.transition(ConnectionState::Connecting, events);
        if self.config.detect_profile {
            self.awaiting_info = true;
            self.send_handshake_getinfo()
        } else {
            self.send_connect()
        }
    }

    /// `challengeResponse` from an address other than the one dialled while `Challenging`.
    /// ET adopts the responder's address ("allows a server proxy to hand off connections"),
    /// which multi-homed servers bound to `0.0.0.0` rely on: they answer from their primary IP
    /// even when a secondary IP or a DNS alias was dialled.
    ///
    /// Following any sender blindly would let an off-path host that guesses our port redirect
    /// the handshake and collect our `connect` userinfo (password, GUID), so the hand-off is
    /// bounded:
    /// - only before `getinfo` / `connect` is sent, and a reply from the dialled address
    ///   always wins;
    /// - the new address must echo a random nonce: it is sent `getinfo <nonce>` and its
    ///   `infoResponse` has to carry it as `challenge` (`SVC_Info` echoes its argument), which
    ///   a spoofed or blind reply cannot do ([`Self::confirmed_handoff`]);
    /// - at most one probe per retransmit interval, so a flood can neither replace the probe
    ///   nor make us reflect a request per spoofed packet.
    ///
    /// While unconfirmed, [`Self::server_message`] reads "challenge from unexpected address
    /// ..." instead of the handshake hanging silently.
    fn probe_challenge_handoff(&mut self, from: SocketAddr, ch: ChallengeResponse) {
        let now = Instant::now();
        if self.pending_handoff.as_ref().is_some_and(|pending| {
            now.saturating_duration_since(pending.probed_at) < self.config.retransmit_interval
        }) {
            debug!(%from, "hand-off already being verified; ignoring challengeResponse");
            return;
        }
        warn!(%from, "challenge from unexpected address; verifying hand-off");
        self.server_message = Some(format!("challenge from unexpected address {from}"));
        let nonce = (crate::entropy::random_u32() & 0x7fff_ffff).to_string();
        if let Err(err) = self.send_raw(&build_getinfo(Some(&nonce)), from) {
            debug!(%err, %from, "failed to probe hand-off address");
        }
        self.pending_handoff = Some(PendingHandoff {
            addr: from,
            response: ch,
            nonce,
            probed_at: now,
        });
    }

    /// The pending hand-off's challenge when `info` is its probe reply: from the same address
    /// and echoing our nonce.
    fn confirmed_handoff(&self, from: SocketAddr, info: &ServerInfo) -> Option<ChallengeResponse> {
        if self.state != ConnectionState::Challenging {
            return None;
        }
        let pending = self.pending_handoff.as_ref()?;
        if pending.addr != from || info.info.get("challenge") != Some(pending.nonce.as_str()) {
            return None;
        }
        debug!(%from, "server handed the connection off; following it");
        Some(pending.response)
    }

    /// `CL_ServerInfoPacketCheck` during `CA_CHALLENGING_INFO`: verify the protocol, parse the
    /// user agent, pick the profile and send `connect` immediately.
    fn handle_handshake_info(
        &mut self,
        info: &ServerInfo,
        events: &mut Vec<ClientEvent>,
    ) -> Result<(), NetError> {
        let protocol = info
            .info
            .get("protocol")
            .and_then(|p| p.trim().parse::<i64>().ok())
            .unwrap_or(0);
        if protocol != i64::from(PROTOCOL_VERSION) {
            self.abort_connection(
                format!(
                    "Game server uses unsupported protocol: {protocol}, expected {PROTOCOL_VERSION}"
                ),
                events,
            );
            return Ok(());
        }

        let agent = UserAgent::parse(info.info.get("version").unwrap_or_default());
        let profile = agent.profile();
        if profile != self.config.profile {
            debug!(?profile, version = %agent.string, "server user agent selects protocol profile");
        }
        self.config.profile = profile;
        self.server_agent = Some(agent.clone());
        self.awaiting_info = false;
        events.push(ClientEvent::ProfileDetected { profile, agent });
        self.send_connect()
    }

    /// `CL_PrintPacket`: prints are accepted from the server and the rcon target only. Error
    /// markups and `et://` redirects end the connection; while handshaking any server print
    /// (`Server is full.`, ban messages) ends the attempt instead of retrying.
    fn handle_print(&mut self, from: SocketAddr, message: String, events: &mut Vec<ClientEvent>) {
        if !self.is_trusted_peer(from) {
            trace!("ignoring print from untrusted peer {from}");
            return;
        }
        let print = ServerPrint::classify(&message);
        let from_server =
            self.server_addr == Some(from) && self.state != ConnectionState::Disconnected;
        let handshaking = matches!(
            self.state,
            ConnectionState::Challenging | ConnectionState::Connecting
        );
        if from_server && (print.is_error() || handshaking) {
            if let ServerPrint::Redirect(url) = &print {
                events.push(ClientEvent::Redirect(url.clone()));
            }
            self.abort_connection(print.user_message(), events);
        } else {
            events.push(ClientEvent::Print { from, message });
        }
    }

    fn is_trusted_peer(&self, from: SocketAddr) -> bool {
        self.server_addr == Some(from) || self.rcon_addr == Some(from)
    }

    pub(super) fn send_getchallenge(&mut self) -> Result<(), NetError> {
        let addr = self
            .server_addr
            .ok_or(NetError::InvalidState("missing server_addr"))?;
        let pkt = build_getchallenge();
        self.send_raw(&pkt, addr)?;
        self.last_handshake_send = Instant::now();
        Ok(())
    }

    /// `getinfo <challenge>` during `CA_CHALLENGING_INFO`.
    pub(super) fn send_handshake_getinfo(&mut self) -> Result<(), NetError> {
        let addr = self
            .server_addr
            .ok_or(NetError::InvalidState("missing server_addr"))?;
        let pkt = build_getinfo(Some(&self.challenge.to_string()));
        self.send_raw(&pkt, addr)?;
        self.last_handshake_send = Instant::now();
        Ok(())
    }

    pub(super) fn send_connect(&mut self) -> Result<(), NetError> {
        let addr = self
            .server_addr
            .ok_or(NetError::InvalidState("missing server_addr"))?;

        let mut userinfo = self.config.userinfo.clone();
        userinfo.set(
            "protocol",
            &self.config.profile.protocol_version().to_string(),
        )?;
        userinfo.set("qport", &self.config.qport.to_string())?;
        userinfo.set("challenge", &self.challenge.to_string())?;

        let pkt = build_connect_packet(&userinfo)?;
        self.send_raw(&pkt, addr)?;
        self.last_handshake_send = Instant::now();
        Ok(())
    }
}
