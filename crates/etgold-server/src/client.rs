//! Server-side per-client slot state machine (`client_t`), reliable command rings, snapshot
//! history, and legacy-vs-ETGold client tracking (#49, #50).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::Instant;

use etgold_cvar::InfoString;
use etgold_net::{
    DownloadMessage, EntityState, EtGoldUserInfo, Gamestate, MAX_RELIABLE_COMMANDS, NetError,
    NetSource, Netchan, PACKET_BACKUP, PACKET_MASK, ProtocolProfile, Snapshot, UserCmd,
    build_server_message, parse_userinfo_etgold,
};

use crate::pure::ClientDownload;
use crate::timing::ClientTimingGuard;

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
    /// Outgoing snapshot ring indexed by `message_num & PACKET_MASK` for delta compression.
    pub snapshot_ring: Vec<Option<Snapshot>>,
    /// Active `.pk3` download transfer, if any.
    pub download: Option<ClientDownload>,
    /// Per-client command timing / speedhack / antiwarp validator (#51).
    pub timing_guard: ClientTimingGuard,
    /// Display score for `statusResponse`.
    pub score: i32,
    /// Estimated ping in milliseconds for `statusResponse`.
    pub ping_ms: i32,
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
            snapshot_ring: vec![None; PACKET_BACKUP],
            download: None,
            timing_guard: ClientTimingGuard::new(0),
            score: 0,
            ping_ms: 0,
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
        if unacked as usize >= MAX_RELIABLE_COMMANDS - 1 {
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

    /// Record a received client reliable command's raw wire bytes at `seq`.
    ///
    /// Returns `true` if `seq` is newer than [`Self::last_client_command`] and should be executed.
    pub fn record_client_command(&mut self, seq: i32, command: impl Into<Vec<u8>>) -> bool {
        if seq <= self.last_client_command {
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
        let mut out = Vec::new();
        let first = i64::from(self.reliable_acknowledge) + 1;
        let last = i64::from(self.reliable_sequence);
        if last < first {
            return out;
        }
        let max_emit = (MAX_RELIABLE_COMMANDS - 1) as i64;
        let count = (last - first + 1).min(max_emit);
        for offset in 0..count {
            let seq = (first + offset) as i32;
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

    /// Build, XOR-scramble, and Netchan-fragment a server message containing pending reliable
    /// commands and optional gamestate / download / snapshot payloads.
    pub fn build_outbound_datagrams(
        &mut self,
        gamestate: Option<&Gamestate>,
        download: Option<&DownloadMessage>,
        mut snapshot: Option<Snapshot>,
        baselines: &BTreeMap<u16, EntityState>,
    ) -> Result<Vec<Vec<u8>>, NetError> {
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
            self.force_no_delta = false;
        }
        if gamestate.is_some() {
            self.gamestate_sent = true;
            if self.state == ClientSlotState::Connected {
                self.state = ClientSlotState::Primed;
            }
        }

        self.netchan.transmit_all(&payload)
    }

    /// Transition this client into [`ClientSlotState::Zombie`] and emit a reliable
    /// `disconnect "<reason>"` packet so the client sees the reason cleanly (plan §3.4, #50).
    pub fn drop_with_reason(&mut self, reason: &str, now: Instant) -> Vec<Vec<u8>> {
        let sanitized: String = reason
            .chars()
            .filter(|c| !matches!(c, '"' | '\r' | '\n' | '\0'))
            .collect();
        let _ = self.queue_server_command(format!("disconnect \"{sanitized}\""));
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
        self.pure_verified = false;
        self.delta_message = -1;
        self.force_no_delta = true;
        self.last_usercmd = UserCmd::default();
        self.last_raw_usercmd_time = 0;
        self.download = None;
        self.timing_guard = ClientTimingGuard::new(0);
        self.snapshot_ring.fill(None);
    }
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
}
