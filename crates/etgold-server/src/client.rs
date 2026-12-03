//! Server-side per-client slot state machine (`client_t`), reliable command rings, snapshot
//! history, and legacy-vs-ETGold client tracking (#49, #50).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use etgold_cvar::InfoString;
use etgold_net::{
    DownloadMessage, EntityState, EtGoldUserInfo, Gamestate, MAX_RELIABLE_COMMANDS, NetError,
    NetSource, Netchan, PACKET_BACKUP, PACKET_MASK, ProtocolProfile, Snapshot, UserCmd,
    build_server_message, parse_userinfo_etgold,
};

use crate::pure::ClientDownload;
use crate::timing::ClientTimingGuard;

/// Minimum allowed per-client downstream rate (`rate`, bytes/sec) so a hostile client cannot stall
/// Netchan fragment pacing indefinitely.
pub const MIN_CLIENT_RATE_BPS: u32 = 1_000;
/// Default per-client downstream rate (`rate`, bytes/sec) when omitted from `userinfo`.
pub const DEFAULT_CLIENT_RATE_BPS: u32 = 25_000;
/// Upper per-client downstream rate clamp when `sv_maxRate == 0` (unlimited).
pub const MAX_UNBOUNDED_CLIENT_RATE_BPS: u32 = 90_000;
/// Minimum interval between retransmitting full `svc_gamestate` payloads to the same client (#66).
pub const GAMESTATE_RESEND_MIN_INTERVAL: Duration = Duration::from_secs(2);

/// Lifecycle state of a server client slot (`clientState_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientSlotState {
    /// Slot is available for a new connection (`CS_FREE`).
    Free,
    /// Recently disconnected; held briefly so late packets are ignored (`CS_ZOMBIE`).
    Zombie,
    /// Connected via `connect` / `connectResponse`, awaiting gamestate (`CS_CONNECTED`).
    Connected,
    /// Gamestate sent; awaiting `cp` / initial `usercmd` (`CS_PRIMED`).
    Primed,
    /// Active in game, receiving delta snapshots (`CS_ACTIVE`).
    Active,
}

/// Per-client server slot (`client_t` in `server.h`).
#[derive(Debug)]
pub struct ServerClient {
    /// Slot index (`0..max_clients`).
    pub client_num: usize,
    /// Current lifecycle state.
    pub state: ClientSlotState,
    /// Client UDP socket address.
    pub addr: SocketAddr,
    /// Protocol profile negotiated for this client (`EtLegacy` or `Et260b`).
    pub profile: ProtocolProfile,
    /// Server-side Netchan for this client.
    pub netchan: Netchan,
    /// Challenge token verified during `connect`.
    pub challenge: i32,
    /// Parsed client userinfo (`\name\...\rate\...`).
    pub userinfo: InfoString,
    /// Parsed `etgold` capability key if the client is an ETGold client; `None` for legacy
    /// ET 2.60b / ET:Legacy clients (#50).
    pub etgold_info: Option<EtGoldUserInfo>,
    /// Last time any packet arrived from this client.
    pub last_packet_at: Instant,
    /// Timestamp when slot entered [`ClientSlotState::Zombie`].
    pub zombie_since: Option<Instant>,
    /// Next server reliable command sequence to allocate (`reliableSequence`).
    pub reliable_sequence: i32,
    /// Highest server reliable command acknowledged by the client (`reliableAcknowledge`).
    pub reliable_acknowledge: i32,
    /// Highest server reliable command already sent to the client (`reliableSent`).
    pub reliable_sent: i32,
    /// Server-to-client reliable command ring buffer (`reliableCommands[MAX_RELIABLE_COMMANDS]`).
    pub server_commands: Vec<String>,
    /// Highest client reliable command sequence executed (`lastClientCommand`).
    pub last_client_command: i32,
    /// Client-to-server reliable command ring buffer (`seq & (MAX_RELIABLE_COMMANDS - 1)`),
    /// storing exact raw sanitized wire bytes for `SV_Netchan_Encode` XOR scrambling.
    pub client_commands: Vec<Vec<u8>>,
    /// Highest server message sequence acknowledged by the client (`deltaMessage`).
    pub delta_message: i32,
    /// `true` when the client requested an uncompressed snapshot (`clc_moveNoDelta` or reconnect).
    pub force_no_delta: bool,
    /// Most recent `usercmd_t` received from this client.
    pub last_usercmd: UserCmd,
    /// `serverTime` of the newest executed usercmd exactly as the client sent it (before Native
    /// antiwarp adjustment); `SV_UserMove` skips duplicate cmds at or below it.
    pub last_raw_usercmd_time: i32,
    /// Last `server_id` echoed by the client.
    pub last_server_id: i32,
    /// `true` once `sv_pure 1` `cp` verification succeeded (or when `sv_pure 0`).
    pub pure_verified: bool,
    /// `true` once `svc_gamestate` has been transmitted for the current map.
    pub gamestate_sent: bool,
    /// Outgoing Netchan message sequence number of the last transmitted `svc_gamestate` (#66).
    pub gamestate_message_num: Option<i32>,
    /// Timestamp when the last `svc_gamestate` was transmitted (for resend rate limiting, #66).
    pub last_gamestate_sent_at: Option<Instant>,
    /// Timestamp of the last accepted `userinfo` update broadcast (for spam throttling, #66).
    pub last_userinfo_broadcast_at: Option<Instant>,
    /// Timestamp of the last accepted `say` / `say_team` chat command (for spam throttling, #66).
    pub last_say_at: Option<Instant>,
    /// Earliest timestamp at which the next Netchan fragment may be transmitted (`rate` pacing, #66).
    pub next_fragment_send_at: Instant,
    /// Effective downstream bandwidth limit in bytes/sec (clamped by `sv_maxRate`, #66).
    pub rate_bps: u32,
    /// Outgoing snapshot ring indexed by `message_num & PACKET_MASK` for delta compression.
    pub snapshot_ring: Vec<Option<Snapshot>>,
    /// Per-snapshot send timestamps indexed by `message_num & PACKET_MASK` for RTT measurement (#69).
    pub snapshot_sent_at: [(i32, Instant); PACKET_BACKUP],
    /// Active `.pk3` download transfer, if any.
    pub download: Option<ClientDownload>,
    /// Per-client command timing / speedhack / antiwarp validator (#51).
    pub timing_guard: ClientTimingGuard,
    /// Display score for `statusResponse`.
    pub score: i32,
    /// Estimated smoothed round-trip ping in milliseconds for `statusResponse` / scoreboard (#69).
    pub ping_ms: i32,
    /// Whether at least one RTT sample has been measured into [`Self::ping_ms`].
    has_ping_sample: bool,
}

impl ServerClient {
    /// Allocate a newly connected client slot (`SV_DirectConnect`).
    #[must_use]
    pub fn new_connected(
        client_num: usize,
        addr: SocketAddr,
        qport: u16,
        challenge: i32,
        userinfo: InfoString,
        now: Instant,
    ) -> Self {
        let etgold_info = parse_userinfo_etgold(&userinfo);
        let profile = detect_client_profile(&userinfo);
        let rate_bps = parse_client_rate(&userinfo, 0);
        Self {
            client_num,
            state: ClientSlotState::Connected,
            addr,
            profile,
            netchan: Netchan::new(NetSource::Server, qport),
            challenge,
            userinfo,
            etgold_info,
            last_packet_at: now,
            zombie_since: None,
            reliable_sequence: 0,
            reliable_acknowledge: 0,
            reliable_sent: 0,
            server_commands: vec![String::new(); MAX_RELIABLE_COMMANDS],
            last_client_command: 0,
            client_commands: vec![Vec::new(); MAX_RELIABLE_COMMANDS],
            delta_message: -1,
            force_no_delta: true,
            last_usercmd: UserCmd::default(),
            last_raw_usercmd_time: 0,
            last_server_id: 0,
            pure_verified: false,
            gamestate_sent: false,
            gamestate_message_num: None,
            last_gamestate_sent_at: None,
            last_userinfo_broadcast_at: None,
            last_say_at: None,
            next_fragment_send_at: now,
            rate_bps,
            snapshot_ring: vec![None; PACKET_BACKUP],
            snapshot_sent_at: [(-1, now); PACKET_BACKUP],
            download: None,
            timing_guard: ClientTimingGuard::new(0),
            score: 0,
            ping_ms: 0,
            has_ping_sample: false,
        }
    }

    /// Returns `true` if this client is a legacy ET 2.60b / ET:Legacy client (no `etgold` key).
    #[must_use]
    pub const fn is_legacy_client(&self) -> bool {
        self.etgold_info.is_none()
    }

    /// Client's current display name from `userinfo` (or `"UnnamedPlayer"`).
    #[must_use]
    pub fn name(&self) -> &str {
        self.userinfo
            .get("name")
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or("UnnamedPlayer")
    }

    /// Whether the client advertises `cl_wwwDownload != 0` in its userinfo.
    #[must_use]
    pub fn www_download_enabled(&self) -> bool {
        self.userinfo
            .get("cl_wwwDownload")
            .is_none_or(|v| v.trim().parse::<i32>().unwrap_or(1) != 0)
    }

    /// Recompute [`Self::rate_bps`] from `userinfo["rate"]`, clamped by `sv_max_rate` (`0` =
    /// unlimited up to [`MAX_UNBOUNDED_CLIENT_RATE_BPS`]).
    pub fn update_rate_from_userinfo(&mut self, sv_max_rate: u32) {
        self.rate_bps = parse_client_rate(&self.userinfo, sv_max_rate);
    }

    /// Validate and apply a client-reported `reliableAcknowledge` using signed wrapping bounds
    /// (#66).
    ///
    /// Returns `false` (leaving [`Self::reliable_acknowledge`] unchanged) if `ack` is ahead of
    /// [`Self::reliable_sequence`], rolls backwards behind [`Self::reliable_acknowledge`], or
    /// lags behind [`Self::reliable_sequence`] by `>= MAX_RELIABLE_COMMANDS`.
    pub fn update_reliable_acknowledge(&mut self, ack: i32) -> bool {
        let unacked = self.reliable_sequence.wrapping_sub(ack);
        if unacked < 0 || unacked as usize >= MAX_RELIABLE_COMMANDS {
            return false;
        }
        if ack.wrapping_sub(self.reliable_acknowledge) < 0 {
            return false;
        }
        self.reliable_acknowledge = ack;
        true
    }

    /// Returns `true` if enough time has elapsed since the previous `svc_gamestate` send to
    /// allow resending (`#66`).
    #[must_use]
    pub fn can_resend_gamestate(&self, now: Instant, min_interval: Duration) -> bool {
        self.last_gamestate_sent_at
            .is_none_or(|prev| now.saturating_duration_since(prev) >= min_interval)
    }

    /// Record that `svc_gamestate` was sent in Netchan sequence `message_num` at `now`.
    pub fn mark_gamestate_sent(&mut self, message_num: i32, now: Instant) {
        self.gamestate_sent = true;
        self.gamestate_message_num = Some(message_num);
        self.last_gamestate_sent_at = Some(now);
    }

    /// Record the transmission timestamp of an outgoing snapshot sequence for RTT calculation (#69).
    pub fn record_snapshot_sent(&mut self, seq: i32, now: Instant) {
        if seq <= 0 {
            return;
        }
        let idx = (seq as usize) & PACKET_MASK;
        self.snapshot_sent_at[idx] = (seq, now);
    }

    /// Update smoothed RTT [`Self::ping_ms`] from a client `message_acknowledge` sequence at `now`
    /// (#69).
    ///
    /// Consumes the recorded send timestamp on first acknowledgement so duplicate client packets
    /// carrying the same `message_acknowledge` do not inflate the measured ping.
    pub fn update_ping_from_ack(&mut self, ack_seq: i32, now: Instant) -> Option<i32> {
        if ack_seq <= 0 {
            return None;
        }
        let idx = (ack_seq as usize) & PACKET_MASK;
        let (stored_seq, sent_at) = self.snapshot_sent_at[idx];
        if stored_seq != ack_seq {
            return None;
        }
        self.snapshot_sent_at[idx].0 = -1;
        let sample_ms = now.saturating_duration_since(sent_at).as_millis().min(999) as i32;
        if !self.has_ping_sample {
            self.ping_ms = sample_ms;
            self.has_ping_sample = true;
        } else {
            self.ping_ms = ((self.ping_ms * 3 + sample_ms + 2) / 4).clamp(0, 999);
        }
        Some(self.ping_ms)
    }

    /// Returns `true` if Netchan still has staged outgoing fragments awaiting paced transmission.
    #[must_use]
    pub const fn has_unsent_fragments(&self) -> bool {
        self.netchan.unsent_fragments
    }

    /// Advance [`Self::next_fragment_send_at`] according to [`Self::rate_bps`] after sending
    /// `bytes_sent` bytes at `now`.
    pub fn advance_rate_budget(&mut self, bytes_sent: usize, now: Instant) {
        if bytes_sent == 0 {
            return;
        }
        let rate = u64::from(self.rate_bps.max(MIN_CLIENT_RATE_BPS));
        let delay_ms = ((bytes_sent as u64).saturating_mul(1000) / rate).max(1);
        self.next_fragment_send_at = now + Duration::from_millis(delay_ms);
    }

    /// Emit the next staged Netchan fragment if [`Self::next_fragment_send_at`] has been reached.
    pub fn poll_next_fragment(&mut self, now: Instant) -> Option<Vec<u8>> {
        if !self.netchan.unsent_fragments || now < self.next_fragment_send_at {
            return None;
        }
        let dgram = self.netchan.transmit_next_fragment()?;
        self.advance_rate_budget(dgram.len(), now);
        Some(dgram)
    }

    /// Queue a reliable server command (`SV_AddServerCommand`).
    ///
    /// Returns `Err` if the client's reliable buffer overflowed (`reliable_sequence - reliable_acknowledge >= MAX_RELIABLE_COMMANDS`).
    pub fn queue_server_command(
        &mut self,
        command: impl Into<String>,
    ) -> Result<i32, &'static str> {
        let unacked = self
            .reliable_sequence
            .wrapping_sub(self.reliable_acknowledge);
        if unacked < 0 || unacked as usize >= MAX_RELIABLE_COMMANDS - 1 {
            return Err("Server command overflow");
        }
        self.reliable_sequence = self.reliable_sequence.wrapping_add(1);
        let idx = (self.reliable_sequence as usize) & (MAX_RELIABLE_COMMANDS - 1);
        self.server_commands[idx] = command.into();
        Ok(self.reliable_sequence)
    }

    /// Lookup a previously queued server reliable command by sequence number (for XOR descrambling).
    #[must_use]
    pub fn server_command_bytes(&self, seq: i32) -> &[u8] {
        self.server_commands[(seq as usize) & (MAX_RELIABLE_COMMANDS - 1)].as_bytes()
    }

    /// Returns `true` if `seq` jumps forward past [`Self::last_client_command`] by more than
    /// [`MAX_RELIABLE_COMMANDS`] (#66).
    #[must_use]
    pub const fn is_client_command_jump_too_large(&self, seq: i32) -> bool {
        let delta = seq.wrapping_sub(self.last_client_command);
        delta > 0 && delta as usize > MAX_RELIABLE_COMMANDS
    }

    /// Record a received client reliable command's raw wire bytes at `seq`.
    ///
    /// Returns `true` if `seq` is newer than [`Self::last_client_command`] (within
    /// [`MAX_RELIABLE_COMMANDS`]) and should be executed. Forward jumps larger than
    /// [`MAX_RELIABLE_COMMANDS`] are rejected (#66).
    pub fn record_client_command(&mut self, seq: i32, command: impl Into<Vec<u8>>) -> bool {
        let delta = seq.wrapping_sub(self.last_client_command);
        if delta <= 0 || delta as usize > MAX_RELIABLE_COMMANDS {
            return false;
        }
        self.last_client_command = seq;
        let idx = (seq as usize) & (MAX_RELIABLE_COMMANDS - 1);
        self.client_commands[idx] = command.into();
        true
    }

    /// Lookup the raw wire bytes of a recorded client reliable command (for server-to-client XOR
    /// encoding via `SV_Netchan_Encode`).
    #[must_use]
    pub fn client_command_bytes(&self, seq: i32) -> &[u8] {
        &self.client_commands[(seq as usize) & (MAX_RELIABLE_COMMANDS - 1)]
    }

    /// Collect all unacknowledged server reliable commands as `(seq, &str)`.
    #[must_use]
    pub fn pending_server_commands(&self) -> Vec<(i32, &str)> {
        let unacked = self
            .reliable_sequence
            .wrapping_sub(self.reliable_acknowledge);
        if unacked <= 0 {
            return Vec::new();
        }
        let count = (unacked as usize).min(MAX_RELIABLE_COMMANDS - 1);
        let mut out = Vec::with_capacity(count);
        for offset in 1..=count {
            let seq = self.reliable_acknowledge.wrapping_add(offset as i32);
            let idx = (seq as usize) & (MAX_RELIABLE_COMMANDS - 1);
            out.push((seq, self.server_commands[idx].as_str()));
        }
        out
    }

    /// Look up the delta reference snapshot matching `self.delta_message`, if valid and within
    /// `PACKET_BACKUP`.
    #[must_use]
    pub fn delta_reference_snapshot(&self) -> Option<&Snapshot> {
        if self.force_no_delta || self.delta_message <= 0 {
            return None;
        }
        let age = self
            .netchan
            .outgoing_sequence
            .wrapping_sub(self.delta_message);
        if age <= 0 || age as usize >= PACKET_BACKUP {
            return None;
        }
        let idx = (self.delta_message as usize) & PACKET_MASK;
        self.snapshot_ring[idx]
            .as_ref()
            .filter(|s| s.message_num == self.delta_message)
    }

    fn build_outbound_payload(
        &mut self,
        gamestate: Option<&Gamestate>,
        download: Option<&DownloadMessage>,
        mut snapshot: Option<Snapshot>,
        baselines: &BTreeMap<u16, EntityState>,
        now: Option<Instant>,
    ) -> Result<Vec<u8>, NetError> {
        let outgoing_seq = self.netchan.outgoing_sequence;
        let pending_owned: Vec<(i32, String)> = self
            .pending_server_commands()
            .into_iter()
            .map(|(s, c)| (s, c.to_owned()))
            .collect();
        let pending_refs: Vec<(i32, &str)> = pending_owned
            .iter()
            .map(|(s, c)| (*s, c.as_str()))
            .collect();

        if let Some(ref mut snap) = snapshot {
            snap.message_num = outgoing_seq;
        }
        let delta_ref = if snapshot.is_some() {
            self.delta_reference_snapshot().cloned()
        } else {
            None
        };
        let snap_tuple = snapshot
            .as_ref()
            .map(|s| (s, delta_ref.as_ref(), baselines));

        let payload = build_server_message(
            self.last_client_command,
            &pending_refs,
            gamestate,
            download,
            snap_tuple,
            self.challenge,
            outgoing_seq,
            self.profile,
            |seq| self.client_command_bytes(seq),
        )?;

        self.reliable_sent = self.reliable_sequence;
        if let Some(snap) = snapshot {
            let idx = (outgoing_seq as usize) & PACKET_MASK;
            self.snapshot_ring[idx] = Some(snap);
            if let Some(ts) = now {
                self.record_snapshot_sent(outgoing_seq, ts);
            }
            self.force_no_delta = false;
        }
        if gamestate.is_some() {
            self.gamestate_sent = true;
            self.gamestate_message_num = Some(outgoing_seq);
            if let Some(ts) = now {
                self.last_gamestate_sent_at = Some(ts);
            }
            if self.state == ClientSlotState::Connected {
                self.state = ClientSlotState::Primed;
            }
        }
        Ok(payload)
    }

    /// Build, XOR-scramble, and Netchan-fragment a server message containing pending reliable
    /// commands and optional gamestate / download / snapshot payloads, emitting all fragments
    /// immediately.
    pub fn build_outbound_datagrams(
        &mut self,
        gamestate: Option<&Gamestate>,
        download: Option<&DownloadMessage>,
        snapshot: Option<Snapshot>,
        baselines: &BTreeMap<u16, EntityState>,
    ) -> Result<Vec<Vec<u8>>, NetError> {
        let payload =
            self.build_outbound_payload(gamestate, download, snapshot, baselines, None)?;
        self.netchan.transmit_all(&payload)
    }

    /// Build, XOR-scramble, and start paced Netchan transmission of a server message at `now`,
    /// returning the first UDP datagram and staging any remaining fragments for
    /// [`Self::poll_next_fragment`] (#66).
    pub fn build_paced_outbound_datagram(
        &mut self,
        gamestate: Option<&Gamestate>,
        download: Option<&DownloadMessage>,
        snapshot: Option<Snapshot>,
        baselines: &BTreeMap<u16, EntityState>,
        now: Instant,
    ) -> Result<Vec<u8>, NetError> {
        let payload =
            self.build_outbound_payload(gamestate, download, snapshot, baselines, Some(now))?;
        let first = self.netchan.transmit(&payload)?;
        self.advance_rate_budget(first.len(), now);
        Ok(first)
    }

    /// Transition this client into [`ClientSlotState::Zombie`] and emit a reliable
    /// `disconnect "<reason>"` packet so the client sees the reason cleanly (plan §3.4, #50).
    pub fn drop_with_reason(&mut self, reason: &str, now: Instant) -> Vec<Vec<u8>> {
        let sanitized: String = reason
            .chars()
            .filter(|c| !matches!(c, '"' | '\r' | '\n' | '\0'))
            .collect();
        let cmd = format!("disconnect \"{sanitized}\"");
        if self.queue_server_command(cmd.clone()).is_err() {
            // Even when dropping specifically for reliable-queue overflow (#66), ensure the final
            // `disconnect "<reason>"` command is still queued and transmitted to the client.
            self.reliable_acknowledge = self.reliable_sequence;
            let _ = self.queue_server_command(cmd);
        }
        let empty_baselines = BTreeMap::new();
        let datagrams = self
            .build_outbound_datagrams(None, None, None, &empty_baselines)
            .unwrap_or_default();
        self.state = ClientSlotState::Zombie;
        self.zombie_since = Some(now);
        self.download = None;
        datagrams
    }

    /// Reset per-map state while keeping the client connected across a map change (`SV_Map_f`).
    pub fn reset_for_map_change(&mut self) {
        self.state = ClientSlotState::Connected;
        self.gamestate_sent = false;
        self.gamestate_message_num = None;
        self.last_gamestate_sent_at = None;
        self.pure_verified = false;
        self.delta_message = -1;
        self.force_no_delta = true;
        self.last_usercmd = UserCmd::default();
        self.last_raw_usercmd_time = 0;
        self.download = None;
        self.timing_guard = ClientTimingGuard::new(0);
        self.snapshot_ring.fill(None);
        for entry in &mut self.snapshot_sent_at {
            entry.0 = -1;
        }
    }
}

/// Parse and clamp `userinfo["rate"]` against `sv_max_rate` (`0` = unlimited up to
/// [`MAX_UNBOUNDED_CLIENT_RATE_BPS`]).
#[must_use]
pub fn parse_client_rate(userinfo: &InfoString, sv_max_rate: u32) -> u32 {
    let raw = userinfo
        .get("rate")
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(DEFAULT_CLIENT_RATE_BPS);
    let cap = if sv_max_rate == 0 {
        MAX_UNBOUNDED_CLIENT_RATE_BPS
    } else {
        sv_max_rate.max(MIN_CLIENT_RATE_BPS)
    };
    raw.clamp(MIN_CLIENT_RATE_BPS, cap)
}

/// Infer [`ProtocolProfile`] from client `userinfo`: ET:Legacy / ETGold clients carry `etVersion`
/// starting with `"ET Legacy"` (or an `etgold` key), while vanilla ET 2.60b clients do not.
#[must_use]
pub fn detect_client_profile(userinfo: &InfoString) -> ProtocolProfile {
    if parse_userinfo_etgold(userinfo).is_some() {
        return ProtocolProfile::EtLegacy;
    }
    if let Some(ver) = userinfo.get("etVersion")
        && ver.to_ascii_lowercase().contains("et legacy")
    {
        return ProtocolProfile::EtLegacy;
    }
    ProtocolProfile::Et260b
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_net::{
        MsgReader, ServerEvent, SnapshotHistory, netchan_decode_from_header, parse_server_message,
    };

    fn make_etlegacy_client(now: Instant) -> ServerClient {
        let mut userinfo = InfoString::new();
        userinfo.set("name", "TestPlayer").unwrap();
        userinfo.set("etVersion", "ET Legacy v2.83").unwrap();
        ServerClient::new_connected(
            0,
            SocketAddr::from(([127, 0, 0, 1], 27961)),
            27961,
            0x1357_9BDF,
            userinfo,
            now,
        )
    }

    #[test]
    fn reset_for_map_change_clears_usercmd_clock_and_state() {
        let now = Instant::now();
        let mut client = make_etlegacy_client(now);
        client.state = ClientSlotState::Active;
        client.gamestate_sent = true;
        client.pure_verified = true;
        client.delta_message = 42;
        client.force_no_delta = false;
        client.last_raw_usercmd_time = 123_456;
        client.last_usercmd = UserCmd {
            server_time: 123_456,
            forward_move: 127,
            ..UserCmd::default()
        };

        client.reset_for_map_change();

        assert_eq!(client.state, ClientSlotState::Connected);
        assert!(!client.gamestate_sent);
        assert!(!client.pure_verified);
        assert_eq!(client.delta_message, -1);
        assert!(client.force_no_delta);
        assert_eq!(client.last_raw_usercmd_time, 0);
        assert_eq!(client.last_usercmd, UserCmd::default());
    }

    #[test]
    fn raw_non_ascii_client_command_bytes_roundtrip_netchan_xor() {
        let now = Instant::now();
        let mut client = make_etlegacy_client(now);
        assert_eq!(client.profile, ProtocolProfile::EtLegacy);

        // Raw Latin-1/Windows-1252 wire bytes sent by an ET:Legacy client (`Jörg`).
        let raw_client_cmd: &[u8] = b"userinfo \"\\name\\J\xf6rg\"";
        assert!(client.record_client_command(1, raw_client_cmd.to_vec()));
        assert!(!client.record_client_command(1, b"duplicate".to_vec()));
        assert_eq!(client.client_command_bytes(1), raw_client_cmd);

        client.queue_server_command("print \"hi\"\n").unwrap();
        let datagrams = client
            .build_outbound_datagrams(None, None, None, &BTreeMap::new())
            .unwrap();

        let mut client_chan = Netchan::new_client(27961);
        let mut reassembled = None;
        for dgram in &datagrams {
            if let Some(pkt) = client_chan.process(dgram).unwrap() {
                reassembled = Some(pkt);
            }
        }
        let mut pkt = reassembled.expect("client netchan must reassemble server reply");
        netchan_decode_from_header(
            &mut pkt.payload,
            client.challenge,
            pkt.sequence,
            client.profile.strip_high_ascii(),
            |ack| {
                assert_eq!(ack, 1);
                raw_client_cmd
            },
        )
        .unwrap();

        let mut reader = MsgReader::new(&pkt.payload);
        let mut server_cmd_seq = 0;
        let mut history = SnapshotHistory::new();
        let parsed = parse_server_message(
            &mut reader,
            pkt.sequence,
            &mut server_cmd_seq,
            &mut history,
            client.profile,
        )
        .unwrap();
        assert_eq!(parsed.reliable_acknowledge, 1);
        assert_eq!(
            parsed.events,
            vec![ServerEvent::ServerCommand {
                sequence: 1,
                command: "print \"hi\"\n".to_owned(),
                raw: b"print \"hi\"\n".to_vec(),
            }]
        );
    }

    #[test]
    fn reliable_acknowledge_and_client_command_jump_bounds_are_enforced() {
        let now = Instant::now();
        let mut client = make_etlegacy_client(now);

        for i in 1..=5 {
            assert_eq!(client.queue_server_command(format!("print \"{i}\"")), Ok(i));
        }
        // Spoofed future ack, underflow, and i32::MIN must all fail without mutating state.
        assert!(!client.update_reliable_acknowledge(6));
        assert!(!client.update_reliable_acknowledge(i32::MIN));
        assert!(!client.update_reliable_acknowledge(-1));
        assert_eq!(client.reliable_acknowledge, 0);

        // Monotonic valid acks succeed; rolling backwards fails.
        assert!(client.update_reliable_acknowledge(3));
        assert_eq!(client.reliable_acknowledge, 3);
        assert!(!client.update_reliable_acknowledge(2));
        assert_eq!(client.reliable_acknowledge, 3);
        assert!(client.update_reliable_acknowledge(5));
        assert_eq!(client.reliable_acknowledge, 5);

        // Client command forward jumps > MAX_RELIABLE_COMMANDS are rejected.
        let too_far = (MAX_RELIABLE_COMMANDS as i32) + 1;
        assert!(client.is_client_command_jump_too_large(too_far));
        assert!(!client.record_client_command(too_far, b"say hi".to_vec()));
        assert_eq!(client.last_client_command, 0);
        assert!(client.record_client_command(1, b"say ok".to_vec()));
        assert_eq!(client.last_client_command, 1);
    }

    #[test]
    fn snapshot_rtt_ping_smoothing_and_duplicate_ack_dedup() {
        let t0 = Instant::now();
        let mut client = make_etlegacy_client(t0);

        client.record_snapshot_sent(10, t0);
        let p1 = client.update_ping_from_ack(10, t0 + Duration::from_millis(40));
        assert_eq!(p1, Some(40));
        assert_eq!(client.ping_ms, 40);

        // Re-acking the same sequence must not inflate ping.
        assert_eq!(
            client.update_ping_from_ack(10, t0 + Duration::from_millis(200)),
            None
        );
        assert_eq!(client.ping_ms, 40);

        // Second sample smooths via EWMA: (40*3 + 80 + 2) / 4 = 50.
        client.record_snapshot_sent(11, t0 + Duration::from_millis(50));
        let p2 = client.update_ping_from_ack(11, t0 + Duration::from_millis(130));
        assert_eq!(p2, Some(50));
        assert_eq!(client.ping_ms, 50);
    }

    #[test]
    fn drop_with_reason_still_delivers_disconnect_when_reliable_queue_overflowed() {
        let now = Instant::now();
        let mut client = make_etlegacy_client(now);
        for i in 0..(MAX_RELIABLE_COMMANDS - 1) {
            client
                .queue_server_command(format!("print \"{i}\""))
                .unwrap();
        }
        assert!(client.queue_server_command("overflow").is_err());

        let dgrams = client.drop_with_reason("Server command overflow", now);
        assert_eq!(client.state, ClientSlotState::Zombie);
        assert!(!dgrams.is_empty());
        assert_eq!(client.pending_server_commands().len(), 1);
        assert_eq!(
            client.pending_server_commands()[0].1,
            "disconnect \"Server command overflow\""
        );
    }
}
