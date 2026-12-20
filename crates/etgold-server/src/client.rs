//! Server-side per-client slot state machine (`client_t`), reliable command rings, snapshot
//! history, and legacy-vs-ETGold client tracking.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use etgold_cvar::InfoString;
use etgold_net::{
    DownloadMessage, ENTITY_RAW_FIELDS, EntityState, EtGoldCapabilities, EtGoldServerMode,
    EtGoldUserInfo, Gamestate, InlineAreaMask, MAX_MSGLEN, MAX_RELIABLE_COMMANDS, MsgWriter,
    NATIVE_MAX_GENTITIES, NetError, NetSource, Netchan, PACKET_BACKUP, PACKET_MASK,
    ProtocolProfile, SemVer, Snapshot, UserCmd, build_server_message_into,
    build_server_message_with_raw_into, parse_userinfo_etgold, satisfies_etgold_min,
    truncate_reliable_command,
};

use crate::fingerprint::{ClockSkewEstimator, HandshakeSignal, InputSignatureEstimator};
use crate::interest::{ClientInterestState, QuantizedSoundOrigin};
use crate::pure::ClientDownload;
use crate::timing::ClientTimingGuard;

/// Minimum allowed per-client downstream rate (`rate`, bytes/sec) so a hostile client cannot stall
/// Netchan fragment pacing indefinitely.
pub const MIN_CLIENT_RATE_BPS: u32 = 1_000;
/// Default per-client downstream rate (`rate`, bytes/sec) when omitted from `userinfo`.
pub const DEFAULT_CLIENT_RATE_BPS: u32 = 25_000;
/// Upper per-client downstream rate clamp when `sv_maxRate == 0` (unlimited).
pub const MAX_UNBOUNDED_CLIENT_RATE_BPS: u32 = 90_000;
/// Per-slot initial stagger step for periodic fingerprint evaluations (`slot % 120 * 250ms` spans
/// the 30 s evaluation window cleanly to prevent synchronized map-change spikes).
pub const FINGERPRINT_EVAL_STAGGER_STEP: Duration = Duration::from_millis(250);
const FINGERPRINT_EVAL_STAGGER_BUCKETS: u32 = 120;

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
    /// ET 2.60b / ET:Legacy clients.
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
    /// Outgoing Netchan message sequence number of the last transmitted `svc_gamestate`.
    pub gamestate_message_num: Option<i32>,
    /// Timestamp when the last `svc_gamestate` was transmitted (for resend rate limiting).
    pub last_gamestate_sent_at: Option<Instant>,
    /// `true` while a `donedl` gamestate waits for staged Netchan fragments to drain or for the
    /// resend interval to pass (`SV_Netchan_Transmit` queues it rather than dropping it). The
    /// client sends `donedl` once, so the request must survive until it is answered.
    pub gamestate_requested: bool,
    /// Timestamp of the last accepted `userinfo` update broadcast (for spam throttling).
    pub last_userinfo_broadcast_at: Option<Instant>,
    /// Timestamp of the last accepted `say` / `say_team` chat command (for spam throttling).
    pub last_say_at: Option<Instant>,
    /// Earliest timestamp at which the next Netchan fragment may be transmitted (`rate` pacing).
    pub next_fragment_send_at: Instant,
    /// Effective downstream bandwidth limit in bytes/sec (clamped by `sv_maxRate`).
    pub rate_bps: u32,
    /// Outgoing snapshot ring indexed by `message_num & PACKET_MASK` for delta compression.
    pub snapshot_ring: Vec<Option<Snapshot>>,
    /// Parallel pre-marshaled `[u32; ENTITY_RAW_FIELDS]` ring matching [`Self::snapshot_ring`].
    pub(crate) snapshot_raw_ring: Vec<Vec<[u32; ENTITY_RAW_FIELDS]>>,
    /// Per-snapshot send timestamps indexed by `message_num & PACKET_MASK` for RTT measurement.
    pub snapshot_sent_at: [(i32, Instant); PACKET_BACKUP],
    /// Active `.pk3` download transfer, if any.
    pub download: Option<ClientDownload>,
    /// Per-client command timing / speedhack / antiwarp validator.
    pub timing_guard: ClientTimingGuard,
    /// Per-client spatial/LOS interest state, priority accumulators, and visible enemy IDs.
    pub interest_state: ClientInterestState,
    /// Latest spatial sound cues routed (exact if visible, quantized if occluded) for this client.
    pub routed_sounds: Vec<QuantizedSoundOrigin>,
    /// Passive hardware crystal clock-skew estimator.
    pub clock_skew: ClockSkewEstimator,
    /// Passive mouse angle-step / command-cadence input-signature estimator.
    pub input_signature: InputSignatureEstimator,
    /// Server-local fingerprint store record ID for this client session.
    pub fingerprint_id: Option<String>,
    /// Normalized uppercase `cl_guid` locked at connect time for built-in XP save (`None` for
    /// bots or clients without a valid GUID).
    pub xp_guid: Option<String>,
    /// `true` once a reconnect XP restore banner has been sent during this session.
    pub xp_restore_announced: bool,
    /// Connect-time JA3-style handshake signal.
    pub handshake_signal: Option<HandshakeSignal>,
    /// Last timestamp when periodic fingerprint estimation ran for this client.
    pub last_fingerprint_eval_at: Instant,
    /// Timestamp of the last `/report` command issued by this client (spam throttle).
    pub last_report_at: Option<Instant>,
    /// Display score for `statusResponse`.
    pub score: i32,
    /// Estimated smoothed round-trip ping in milliseconds for `statusResponse` / scoreboard.
    pub ping_ms: i32,
    /// `true` for server-hosted synthetic bot slots (no UDP peer, skipped by Netchan/timeouts).
    pub is_bot: bool,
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
        let xp_guid = crate::xpsave::normalize_xp_guid(userinfo.get("cl_guid"));
        let fp_stagger = FINGERPRINT_EVAL_STAGGER_STEP
            .saturating_mul((client_num as u32) % FINGERPRINT_EVAL_STAGGER_BUCKETS);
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
            gamestate_requested: false,
            last_userinfo_broadcast_at: None,
            last_say_at: None,
            next_fragment_send_at: now,
            rate_bps,
            snapshot_ring: vec![None; PACKET_BACKUP],
            snapshot_raw_ring: vec![Vec::new(); PACKET_BACKUP],
            snapshot_sent_at: [(-1, now); PACKET_BACKUP],
            download: None,
            timing_guard: ClientTimingGuard::new(0),
            interest_state: ClientInterestState::new(),
            routed_sounds: Vec::new(),
            clock_skew: ClockSkewEstimator::default(),
            input_signature: InputSignatureEstimator::default(),
            fingerprint_id: None,
            xp_guid,
            xp_restore_announced: false,
            handshake_signal: None,
            last_fingerprint_eval_at: now + fp_stagger,
            last_report_at: None,
            score: 0,
            ping_ms: 0,
            is_bot: false,
            has_ping_sample: false,
        }
    }

    /// Allocate a synthetic server-hosted bot client slot (no UDP socket, ping = `0`).
    #[must_use]
    pub fn new_bot(client_num: usize, userinfo: InfoString, now: Instant) -> Self {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let mut client = Self::new_connected(client_num, addr, 0, 0, userinfo, now);
        client.is_bot = true;
        client.xp_guid = None;
        client.xp_restore_announced = false;
        client.state = ClientSlotState::Active;
        client.pure_verified = true;
        client.gamestate_sent = true;
        client.ping_ms = 0;
        client
    }

    /// Returns `true` if this client advertises `EtGoldCapabilities::NATIVE_PROTOCOL` and meets
    /// the optional minimum ETGold version requirement.
    #[must_use]
    pub const fn is_native_compatible(&self, min_version: Option<SemVer>) -> bool {
        match self.etgold_info {
            Some(info) => {
                info.capabilities
                    .contains(EtGoldCapabilities::NATIVE_PROTOCOL)
                    && satisfies_etgold_min(info.version, min_version)
            }
            None => false,
        }
    }

    /// Synchronize [`Self::profile`] with the active server `mode`:
    /// - In [`EtGoldServerMode::Native`], Native-capable ETGold clients use
    ///   [`ProtocolProfile::EtGoldNative`].
    /// - In [`EtGoldServerMode::Classic`], ETGold clients revert to [`ProtocolProfile::EtLegacy`]
    ///   (and vanilla 2.60b clients stay on [`ProtocolProfile::Et260b`]).
    pub fn update_profile_for_mode(&mut self, mode: EtGoldServerMode) {
        self.profile = detect_client_profile_for_mode(&self.userinfo, mode);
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

    /// Validate and apply a client-reported `reliableAcknowledge` using signed wrapping bounds.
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
    /// allow resending.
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

    /// Record the transmission timestamp of an outgoing snapshot sequence for RTT calculation.
    pub fn record_snapshot_sent(&mut self, seq: i32, now: Instant) {
        if seq <= 0 {
            return;
        }
        let idx = (seq as usize) & PACKET_MASK;
        self.snapshot_sent_at[idx] = (seq, now);
    }

    /// Update smoothed RTT [`Self::ping_ms`] from a client `message_acknowledge` sequence at `now`.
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

    /// Emit the next staged Netchan fragment into `out` if [`Self::next_fragment_send_at`] has
    /// been reached, returning `true` when a datagram was written.
    pub fn poll_next_fragment_into(&mut self, now: Instant, out: &mut Vec<u8>) -> bool {
        if !self.netchan.unsent_fragments || now < self.next_fragment_send_at {
            return false;
        }
        if !self.netchan.transmit_next_fragment_into(out) {
            return false;
        }
        self.advance_rate_budget(out.len(), now);
        true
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
        self.server_commands[idx] = truncate_reliable_command(command.into());
        Ok(self.reliable_sequence)
    }

    /// Lookup a previously queued server reliable command by sequence number (for XOR descrambling).
    #[must_use]
    pub fn server_command_bytes(&self, seq: i32) -> &[u8] {
        self.server_commands[(seq as usize) & (MAX_RELIABLE_COMMANDS - 1)].as_bytes()
    }

    /// Returns `true` if `seq` jumps forward past [`Self::last_client_command`] by more than
    /// [`MAX_RELIABLE_COMMANDS`].
    #[must_use]
    pub const fn is_client_command_jump_too_large(&self, seq: i32) -> bool {
        let delta = seq.wrapping_sub(self.last_client_command);
        delta > 0 && delta as usize > MAX_RELIABLE_COMMANDS
    }

    /// Record a received client reliable command's raw wire bytes at `seq`.
    ///
    /// Returns `true` if `seq` is newer than [`Self::last_client_command`] (within
    /// [`MAX_RELIABLE_COMMANDS`]) and should be executed. Forward jumps larger than
    /// [`MAX_RELIABLE_COMMANDS`] are rejected.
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

    fn pending_commands_iter(
        server_commands: &[String],
        reliable_acknowledge: i32,
        reliable_sequence: i32,
    ) -> impl Iterator<Item = (i32, &str)> {
        let unacked = reliable_sequence.wrapping_sub(reliable_acknowledge);
        let count = if unacked <= 0 {
            0
        } else {
            (unacked as usize).min(MAX_RELIABLE_COMMANDS - 1)
        };
        (1..=count).map(move |offset| {
            let seq = reliable_acknowledge.wrapping_add(offset as i32);
            let idx = (seq as usize) & (MAX_RELIABLE_COMMANDS - 1);
            (seq, server_commands[idx].as_str())
        })
    }

    /// Borrow an iterator over all unacknowledged server reliable commands as `(seq, &str)`
    /// without heap allocation.
    pub fn pending_server_commands_iter(&self) -> impl Iterator<Item = (i32, &str)> {
        Self::pending_commands_iter(
            &self.server_commands,
            self.reliable_acknowledge,
            self.reliable_sequence,
        )
    }

    /// Collect all unacknowledged server reliable commands as `(seq, &str)`.
    #[must_use]
    pub fn pending_server_commands(&self) -> Vec<(i32, &str)> {
        self.pending_server_commands_iter().collect()
    }

    fn delta_reference_from_ring(
        snapshot_ring: &[Option<Snapshot>],
        outgoing_sequence: i32,
        delta_message: i32,
        force_no_delta: bool,
    ) -> Option<&Snapshot> {
        if force_no_delta || delta_message <= 0 {
            return None;
        }
        let age = outgoing_sequence.wrapping_sub(delta_message);
        if age <= 0 || age as usize >= PACKET_BACKUP {
            return None;
        }
        let idx = (delta_message as usize) & PACKET_MASK;
        snapshot_ring[idx]
            .as_ref()
            .filter(|s| s.message_num == delta_message)
    }

    /// Split-borrow `interest_state` alongside read-only views of the delta-reference snapshot
    /// (`delta_message`) and most-recently-sent snapshot (`interest_state.last_sent_snapshot_seq`)
    /// from [`Self::snapshot_ring`] and [`Self::snapshot_raw_ring`].
    #[allow(clippy::type_complexity)]
    pub(crate) fn interest_and_ring_refs(
        &mut self,
    ) -> (
        &mut ClientInterestState,
        Option<(&Snapshot, &[[u32; ENTITY_RAW_FIELDS]])>,
        Option<(&[EntityState], &[[u32; ENTITY_RAW_FIELDS]])>,
    ) {
        let outgoing_seq = self.netchan.outgoing_sequence;
        let old_ref = if self.force_no_delta || self.delta_message <= 0 {
            None
        } else {
            let age = outgoing_seq.wrapping_sub(self.delta_message);
            if age <= 0 || age as usize >= PACKET_BACKUP {
                None
            } else {
                let idx = (self.delta_message as usize) & PACKET_MASK;
                self.snapshot_ring[idx]
                    .as_ref()
                    .filter(|s| s.message_num == self.delta_message)
                    .map(|s| (s, self.snapshot_raw_ring[idx].as_slice()))
            }
        };
        let last_sent_ref = self.interest_state.last_sent_snapshot_seq.and_then(|seq| {
            if seq <= 0 {
                return None;
            }
            let idx = (seq as usize) & PACKET_MASK;
            self.snapshot_ring[idx]
                .as_ref()
                .filter(|s| s.message_num == seq)
                .map(|s| {
                    (
                        s.entities.as_slice(),
                        self.snapshot_raw_ring[idx].as_slice(),
                    )
                })
        });
        (&mut self.interest_state, old_ref, last_sent_ref)
    }

    /// Look up the delta reference snapshot matching `self.delta_message`, if valid and within
    /// `PACKET_BACKUP`.
    #[must_use]
    pub fn delta_reference_snapshot(&self) -> Option<&Snapshot> {
        Self::delta_reference_from_ring(
            &self.snapshot_ring,
            self.netchan.outgoing_sequence,
            self.delta_message,
            self.force_no_delta,
        )
    }

    /// Recycle the `entities` buffer from the `snapshot_ring` slot about to be overwritten by
    /// `self.netchan.outgoing_sequence` (which is at least `PACKET_BACKUP` ticks old and can never
    /// be referenced by [`Self::delta_reference_snapshot`]), preserving heap capacity across ticks.
    pub fn take_reusable_snapshot_buffers(&mut self) -> (Vec<EntityState>, InlineAreaMask) {
        let idx = (self.netchan.outgoing_sequence as usize) & PACKET_MASK;
        self.snapshot_raw_ring[idx].clear();
        match self.snapshot_ring[idx].take() {
            Some(mut old) => {
                old.entities.clear();
                old.area_mask.clear();
                (old.entities, old.area_mask)
            }
            None => (Vec::new(), InlineAreaMask::new()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_outbound_payload_into<'w>(
        &mut self,
        writer: &'w mut MsgWriter,
        gamestate: Option<&Gamestate>,
        download: Option<&DownloadMessage>,
        mut snapshot: Option<Snapshot>,
        baselines: &[EntityState],
        now: Option<Instant>,
    ) -> Result<&'w [u8], NetError> {
        let outgoing_seq = self.netchan.outgoing_sequence;
        if let Some(ref mut snap) = snapshot {
            snap.message_num = outgoing_seq;
        }
        {
            let delta_ref = if snapshot.is_some() {
                Self::delta_reference_from_ring(
                    &self.snapshot_ring,
                    outgoing_seq,
                    self.delta_message,
                    self.force_no_delta,
                )
            } else {
                None
            };
            let snap_tuple = snapshot.as_ref().map(|s| (s, delta_ref, baselines));
            let pending_iter = Self::pending_commands_iter(
                &self.server_commands,
                self.reliable_acknowledge,
                self.reliable_sequence,
            );
            let client_cmds: &[Vec<u8>] = &self.client_commands;
            let _ = build_server_message_into(
                writer,
                self.last_client_command,
                pending_iter,
                gamestate,
                download,
                snap_tuple,
                self.challenge,
                outgoing_seq,
                self.profile,
                |seq| client_cmds[(seq as usize) & (MAX_RELIABLE_COMMANDS - 1)].as_slice(),
            )?;
        }

        self.reliable_sent = self.reliable_sequence;
        if let Some(snap) = snapshot {
            let idx = (outgoing_seq as usize) & PACKET_MASK;
            self.snapshot_ring[idx] = Some(snap);
            self.snapshot_raw_ring[idx].clear();
            if let Some(ts) = now {
                self.record_snapshot_sent(outgoing_seq, ts);
            }
            self.force_no_delta = false;
        }
        if gamestate.is_some() {
            self.gamestate_sent = true;
            self.gamestate_requested = false;
            self.gamestate_message_num = Some(outgoing_seq);
            if let Some(ts) = now {
                self.last_gamestate_sent_at = Some(ts);
            }
            if self.state == ClientSlotState::Connected {
                self.state = ClientSlotState::Primed;
            }
        }
        Ok(writer.as_bytes())
    }

    /// Build, XOR-scramble, and start paced Netchan transmission using pre-marshaled raw entity
    /// fields (`write_snapshot_with_raw`), storing `(snap, snap_raw)` in the snapshot ring and
    /// returning the displaced ring slot's cleared buffers for zero-allocation reuse next tick.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn build_paced_outbound_datagram_with_raw_into(
        &mut self,
        writer: &mut MsgWriter,
        download: Option<&DownloadMessage>,
        mut snapshot: Option<(Snapshot, Vec<[u32; ENTITY_RAW_FIELDS]>)>,
        baselines: &[EntityState],
        baselines_raw: &[[u32; ENTITY_RAW_FIELDS]],
        now: Instant,
        tx_buf: &mut Vec<u8>,
    ) -> Result<(Vec<EntityState>, Vec<[u32; ENTITY_RAW_FIELDS]>), NetError> {
        let outgoing_seq = self.netchan.outgoing_sequence;
        if let Some((ref mut snap, _)) = snapshot {
            snap.message_num = outgoing_seq;
        }
        {
            let delta_ref_pair =
                if snapshot.is_some() && !self.force_no_delta && self.delta_message > 0 {
                    let age = outgoing_seq.wrapping_sub(self.delta_message);
                    if age > 0 && (age as usize) < PACKET_BACKUP {
                        let idx = (self.delta_message as usize) & PACKET_MASK;
                        self.snapshot_ring[idx]
                            .as_ref()
                            .filter(|s| s.message_num == self.delta_message)
                            .map(|s| (s, self.snapshot_raw_ring[idx].as_slice()))
                    } else {
                        None
                    }
                } else {
                    None
                };
            let can_use_raw = snapshot.as_ref().is_none_or(|(s, sr)| {
                sr.len() == s.entities.len()
                    && delta_ref_pair.is_none_or(|(old, or)| or.len() == old.entities.len())
            });
            let pending_iter = Self::pending_commands_iter(
                &self.server_commands,
                self.reliable_acknowledge,
                self.reliable_sequence,
            );
            let client_cmds: &[Vec<u8>] = &self.client_commands;
            if can_use_raw {
                let snap_tuple = snapshot
                    .as_ref()
                    .map(|(s, sr)| (s, sr.as_slice(), delta_ref_pair, baselines_raw));
                let _ = build_server_message_with_raw_into(
                    writer,
                    self.last_client_command,
                    pending_iter,
                    None,
                    download,
                    snap_tuple,
                    self.challenge,
                    outgoing_seq,
                    self.profile,
                    |seq| client_cmds[(seq as usize) & (MAX_RELIABLE_COMMANDS - 1)].as_slice(),
                )?;
            } else {
                let snap_tuple = snapshot
                    .as_ref()
                    .map(|(s, _)| (s, delta_ref_pair.map(|(old, _)| old), baselines));
                let _ = build_server_message_into(
                    writer,
                    self.last_client_command,
                    pending_iter,
                    None,
                    download,
                    snap_tuple,
                    self.challenge,
                    outgoing_seq,
                    self.profile,
                    |seq| client_cmds[(seq as usize) & (MAX_RELIABLE_COMMANDS - 1)].as_slice(),
                )?;
            }
        }

        self.reliable_sent = self.reliable_sequence;
        let mut evicted_entities = Vec::new();
        let mut evicted_raw = Vec::new();
        if let Some((snap, snap_raw)) = snapshot {
            let idx = (outgoing_seq as usize) & PACKET_MASK;
            if let Some(mut prev) = self.snapshot_ring[idx].replace(snap) {
                prev.entities.clear();
                evicted_entities = prev.entities;
            }
            evicted_raw = std::mem::replace(&mut self.snapshot_raw_ring[idx], snap_raw);
            evicted_raw.clear();
            self.record_snapshot_sent(outgoing_seq, now);
            self.force_no_delta = false;
        }
        self.netchan.transmit_into(writer.as_bytes(), tx_buf)?;
        self.advance_rate_budget(tx_buf.len(), now);
        Ok((evicted_entities, evicted_raw))
    }

    /// Build, XOR-scramble, and start paced Netchan transmission into reusable `writer` and
    /// `tx_buf` buffers using flat `&[EntityState]` baselines (`O(1)` lookup, zero per-tick
    /// `MsgWriter` / snapshot / reliable-command / baseline clones).
    #[allow(clippy::too_many_arguments)]
    pub fn build_paced_outbound_datagram_into(
        &mut self,
        writer: &mut MsgWriter,
        gamestate: Option<&Gamestate>,
        download: Option<&DownloadMessage>,
        snapshot: Option<Snapshot>,
        baselines: &[EntityState],
        now: Instant,
        tx_buf: &mut Vec<u8>,
    ) -> Result<(), NetError> {
        let payload = self.build_outbound_payload_into(
            writer,
            gamestate,
            download,
            snapshot,
            baselines,
            Some(now),
        )?;
        self.netchan.transmit_into(payload, tx_buf)?;
        self.advance_rate_budget(tx_buf.len(), now);
        Ok(())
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
        let flat_baselines = baselines_map_to_flat(baselines);
        let mut writer = MsgWriter::new(MAX_MSGLEN);
        let payload = self.build_outbound_payload_into(
            &mut writer,
            gamestate,
            download,
            snapshot,
            &flat_baselines,
            None,
        )?;
        self.netchan.transmit_all(payload)
    }

    /// Transition this client into [`ClientSlotState::Zombie`] and emit a reliable
    /// `disconnect "<reason>"` packet so the client sees the reason cleanly.
    pub fn drop_with_reason(&mut self, reason: &str, now: Instant) -> Vec<Vec<u8>> {
        let sanitized: String = reason
            .chars()
            .filter(|c| !matches!(c, '"' | '\r' | '\n' | '\0'))
            .collect();
        let cmd = format!("disconnect \"{sanitized}\"");
        if self.queue_server_command(cmd.clone()).is_err() {
            // Even when dropping specifically for reliable-queue overflow, ensure the final
            // `disconnect "<reason>"` command is still queued and transmitted to the client.
            self.reliable_acknowledge = self.reliable_sequence;
            let _ = self.queue_server_command(cmd);
        }
        let mut writer = MsgWriter::new(MAX_MSGLEN);
        let datagrams = self
            .build_outbound_payload_into(&mut writer, None, None, None, &[], None)
            .and_then(|payload| self.netchan.transmit_all(payload))
            .unwrap_or_default();
        self.state = ClientSlotState::Zombie;
        self.zombie_since = Some(now);
        self.download = None;
        self.interest_state.clear();
        self.routed_sounds.clear();
        self.clock_skew = ClockSkewEstimator::default();
        self.input_signature = InputSignatureEstimator::default();
        self.fingerprint_id = None;
        self.handshake_signal = None;
        self.last_report_at = None;
        datagrams
    }

    /// Reset per-map state while keeping the client connected across a map change (`SV_Map_f`).
    pub fn reset_for_map_change(&mut self) {
        self.state = ClientSlotState::Connected;
        self.gamestate_sent = false;
        self.gamestate_message_num = None;
        self.last_gamestate_sent_at = None;
        self.gamestate_requested = false;
        self.pure_verified = false;
        self.delta_message = -1;
        self.force_no_delta = true;
        self.last_usercmd = UserCmd::default();
        self.last_raw_usercmd_time = 0;
        self.download = None;
        self.timing_guard = ClientTimingGuard::new(0);
        self.interest_state.clear();
        self.routed_sounds.clear();
        self.snapshot_ring.fill(None);
        for raw_slot in &mut self.snapshot_raw_ring {
            raw_slot.clear();
        }
        for entry in &mut self.snapshot_sent_at {
            entry.0 = -1;
        }
    }
}

fn baselines_map_to_flat(baselines: &BTreeMap<u16, EntityState>) -> Vec<EntityState> {
    let Some((&max_key, _)) = baselines.last_key_value() else {
        return Vec::new();
    };
    let len = (usize::from(max_key) + 1).min(NATIVE_MAX_GENTITIES);
    let mut flat = vec![EntityState::default(); len];
    for (&num, &ent) in baselines {
        if let Some(slot) = flat.get_mut(usize::from(num)) {
            *slot = ent;
        }
    }
    flat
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

/// Infer Classic [`ProtocolProfile`] from client `userinfo`: ET:Legacy / ETGold clients carry
/// `etVersion` starting with `"ET Legacy"` (or an `etgold` key), while vanilla ET 2.60b clients
/// do not.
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

/// Infer [`ProtocolProfile`] from client `userinfo` for a specific server operating `mode`:
/// - In [`EtGoldServerMode::Native`], ETGold clients advertising
///   [`EtGoldCapabilities::NATIVE_PROTOCOL`] use [`ProtocolProfile::EtGoldNative`].
/// - In [`EtGoldServerMode::Classic`], ETGold clients use [`ProtocolProfile::EtLegacy`] (restoring
///   Classic wire encoding on Native -> Classic transitions).
#[must_use]
pub fn detect_client_profile_for_mode(
    userinfo: &InfoString,
    mode: EtGoldServerMode,
) -> ProtocolProfile {
    if mode == EtGoldServerMode::Native
        && parse_userinfo_etgold(userinfo).is_some_and(|info| {
            info.capabilities
                .contains(EtGoldCapabilities::NATIVE_PROTOCOL)
        })
    {
        return ProtocolProfile::EtGoldNative;
    }
    detect_client_profile(userinfo)
}

#[cfg(test)]
mod tests;
