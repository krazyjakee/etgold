//! Headless multi-client load-test swarm (up to 128 [`NetClient`] instances).
//!
//! This module is gated behind `#[cfg(any(test, feature = "load-test-swarm"))]` and is disabled by
//! default so production/release builds never carry load-testing machinery.

use std::net::SocketAddr;

use tracing::debug;

use crate::client::{ClientEvent, ConnectionState, NetClient, NetClientConfig};
use crate::error::NetError;
use crate::oob::build_getchallenge;
use crate::protocol::{NATIVE_MAX_CLIENTS, ProtocolProfile, UserCmd, buttons};
use crate::snapshot::DownloadMessage;
use crate::systeminfo::{
    ETGOLD_CLIENT_VERSION, ETGOLD_USERINFO_KEY, EtGoldCapabilities, format_etgold_userinfo,
};

/// Upper bound on headless clients in a single [`LoadTestSwarm`] (`128`).
pub const MAX_SWARM_CLIENTS: usize = NATIVE_MAX_CLIENTS;
/// Default tick interval for swarm input generation (`50 ms` = `20 Hz`).
pub const DEFAULT_SWARM_TICK_MS: i32 = 50;

/// Configuration for a headless [`LoadTestSwarm`] session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmConfig {
    /// Number of headless clients to spawn (`1..=128`).
    pub client_count: usize,
    /// Target server UDP address.
    pub server_addr: SocketAddr,
    /// Fixed input tick interval in milliseconds (`>= 1`).
    pub tick_ms: i32,
    /// When `true`, bots use [`ProtocolProfile::EtGoldNative`] and advertise
    /// [`EtGoldCapabilities::NATIVE_PROTOCOL`]; otherwise classic [`ProtocolProfile::EtLegacy`].
    pub etgold_native: bool,
    /// Deterministic PRNG seed governing per-client scripted movement and combat inputs.
    pub seed: u64,
}

impl Default for SwarmConfig {
    fn default() -> Self {
        Self {
            client_count: 16,
            server_addr: SocketAddr::from(([127, 0, 0, 1], crate::address::PORT_SERVER)),
            tick_ms: DEFAULT_SWARM_TICK_MS,
            etgold_native: true,
            seed: 0x5EED_CAFE_0000_0051,
        }
    }
}

impl SwarmConfig {
    /// Validate client count (`1..=MAX_SWARM_CLIENTS`) and tick interval (`> 0`).
    pub fn validate(&self) -> Result<(), NetError> {
        if self.client_count == 0 || self.client_count > MAX_SWARM_CLIENTS {
            return Err(NetError::Protocol(format!(
                "swarm client_count {} must be in 1..={MAX_SWARM_CLIENTS}",
                self.client_count
            )));
        }
        if self.tick_ms <= 0 {
            return Err(NetError::Protocol(format!(
                "swarm tick_ms {} must be positive",
                self.tick_ms
            )));
        }
        Ok(())
    }
}

/// Deterministic scripted movement/combat behavior assigned to a [`SwarmClient`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SwarmBehavior {
    /// Walk forward along a lane, reversing heading periodically.
    Patrol,
    /// Run continuously in a smooth circle.
    Circle,
    /// Strafe rapidly left and right while advancing.
    Strafe,
    /// Sprint forward with periodic jumps.
    Jump,
    /// Sweep aim and fire periodic primary-attack bursts.
    Fire,
}

impl SwarmBehavior {
    /// All scripted behaviors in round-robin assignment order.
    pub const ALL: [Self; 5] = [
        Self::Patrol,
        Self::Circle,
        Self::Strafe,
        Self::Jump,
        Self::Fire,
    ];

    /// Assign a deterministic behavior from a zero-based client index.
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        Self::ALL[index % Self::ALL.len()]
    }
}

/// Deterministic splitmix64 mixing function for reproducible scripted inputs.
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Generate a deterministic scripted [`UserCmd`] for `client_index` at simulation `tick`.
#[must_use]
pub fn generate_scripted_usercmd(
    behavior: SwarmBehavior,
    client_index: usize,
    tick: u64,
    server_time: i32,
    seed: u64,
) -> UserCmd {
    let client_mix = splitmix64(seed ^ (client_index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let tick_mix = splitmix64(client_mix ^ tick);
    let base_yaw = ((client_mix & 0xFFFF) as f32 / 65536.0) * 360.0;
    let phase = (client_mix >> 16) % 32;
    let t = tick.wrapping_add(phase);

    let mut cmd = UserCmd {
        server_time,
        weapon: 3,
        ..UserCmd::default()
    };

    let (pitch, yaw) = match behavior {
        SwarmBehavior::Patrol => {
            cmd.forward_move = 127;
            let yaw = (base_yaw
                + if (t / 40).is_multiple_of(2) {
                    0.0
                } else {
                    180.0
                })
                % 360.0;
            let pitch = (((t % 20) as f32) - 10.0) * 0.5;
            (pitch, yaw)
        }
        SwarmBehavior::Circle => {
            cmd.forward_move = 127;
            cmd.right_move = 64;
            cmd.buttons = buttons::BUTTON_SPRINT;
            let yaw = (base_yaw + (t as f32) * 9.0) % 360.0;
            (0.0, yaw)
        }
        SwarmBehavior::Strafe => {
            cmd.forward_move = 96;
            cmd.right_move = if (t / 8).is_multiple_of(2) { 127 } else { -127 };
            let jitter = ((tick_mix & 0x1F) as f32) - 16.0;
            let yaw = (base_yaw + jitter).rem_euclid(360.0);
            (0.0, yaw)
        }
        SwarmBehavior::Jump => {
            cmd.forward_move = 127;
            cmd.up_move = if (t % 6) < 2 { 127 } else { 0 };
            cmd.buttons = buttons::BUTTON_SPRINT;
            let yaw = (base_yaw + (t as f32) * 3.0) % 360.0;
            (-4.0, yaw)
        }
        SwarmBehavior::Fire => {
            cmd.forward_move = 64;
            cmd.right_move = if (t / 12).is_multiple_of(2) { 64 } else { -64 };
            if (t % 10) < 4 {
                cmd.buttons = buttons::BUTTON_ATTACK;
            }
            let sweep = (((t % 24) as f32) - 12.0) * 2.5;
            let yaw = (base_yaw + sweep).rem_euclid(360.0);
            let pitch = (((tick_mix >> 8) & 0x0F) as f32) - 8.0;
            (pitch, yaw)
        }
    };

    cmd.set_view_angles(pitch, yaw, 0.0);
    cmd
}

/// Aggregate telemetry snapshot for a [`LoadTestSwarm`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SwarmStats {
    /// Total headless clients in the swarm.
    pub total_clients: usize,
    /// Clients in [`ConnectionState::Connected`] or later.
    pub connected_clients: usize,
    /// Clients in [`ConnectionState::Active`].
    pub active_clients: usize,
    /// Cumulative valid world snapshots received across all clients.
    pub snapshots_received: u64,
    /// Cumulative estimated bytes transmitted across all clients.
    pub bytes_sent: u64,
    /// Cumulative estimated bytes received across all clients.
    pub bytes_received: u64,
    /// Total simulation ticks executed by the swarm.
    pub ticks_executed: u64,
}

/// Single headless bot managed by [`LoadTestSwarm`].
#[derive(Debug)]
pub struct SwarmClient {
    index: usize,
    behavior: SwarmBehavior,
    seed: u64,
    client: NetClient,
    tick: u64,
    realtime_ms: i32,
    snapshots_received: u64,
    bytes_sent: u64,
    bytes_received: u64,
}

impl SwarmClient {
    /// Spawn a new disconnected headless [`SwarmClient`] bound to an ephemeral UDP port.
    pub fn new(index: usize, config: &SwarmConfig) -> Result<Self, NetError> {
        let mut base = NetClientConfig::default();
        let _ = base
            .userinfo
            .set("name", &format!("SwarmBot{:03}", index + 1));
        let caps = if config.etgold_native {
            EtGoldCapabilities::CLIENT_CAPABILITIES | EtGoldCapabilities::NATIVE_PROTOCOL
        } else {
            EtGoldCapabilities::CLIENT_CAPABILITIES
        };
        let _ = base.userinfo.set(
            ETGOLD_USERINFO_KEY,
            &format_etgold_userinfo(ETGOLD_CLIENT_VERSION, caps),
        );

        let net_config = NetClientConfig {
            profile: if config.etgold_native {
                ProtocolProfile::EtGoldNative
            } else {
                ProtocolProfile::EtLegacy
            },
            detect_profile: !config.etgold_native,
            qport: 1000u16
                .wrapping_add((config.seed as u16) & 0x7FFF)
                .wrapping_add(index as u16),
            ..base
        };

        let client = NetClient::bind_ephemeral(net_config)?;
        Ok(Self {
            index,
            behavior: SwarmBehavior::from_index(index),
            seed: config.seed,
            client,
            tick: 0,
            realtime_ms: 0,
            snapshots_received: 0,
            bytes_sent: 0,
            bytes_received: 0,
        })
    }

    /// Zero-based bot index within the swarm.
    #[must_use]
    pub const fn index(&self) -> usize {
        self.index
    }

    /// Assigned deterministic [`SwarmBehavior`].
    #[must_use]
    pub const fn behavior(&self) -> SwarmBehavior {
        self.behavior
    }

    /// Current connection lifecycle state.
    #[must_use]
    pub fn state(&self) -> ConnectionState {
        self.client.state()
    }

    /// Returns `true` once the netchan is established (`Connected`, `Primed`, or `Active`).
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.client.state() >= ConnectionState::Connected
    }

    /// Returns `true` when the client has received snapshots and is `Active`.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.client.state() == ConnectionState::Active
    }

    /// Number of valid world snapshots received by this client.
    #[must_use]
    pub const fn snapshots_received(&self) -> u64 {
        self.snapshots_received
    }

    /// Cumulative estimated bytes transmitted by this client.
    #[must_use]
    pub const fn bytes_sent(&self) -> u64 {
        self.bytes_sent
    }

    /// Cumulative estimated bytes received by this client.
    #[must_use]
    pub const fn bytes_received(&self) -> u64 {
        self.bytes_received
    }

    /// Borrow the underlying [`NetClient`].
    #[must_use]
    pub fn client(&self) -> &NetClient {
        &self.client
    }

    /// Mutably borrow the underlying [`NetClient`].
    pub fn client_mut(&mut self) -> &mut NetClient {
        &mut self.client
    }

    /// Begin connecting this headless bot to `server_addr`.
    pub fn connect(&mut self, server_addr: SocketAddr) -> Result<(), NetError> {
        self.client.connect(server_addr)?;
        self.bytes_sent = self
            .bytes_sent
            .saturating_add(build_getchallenge().len() as u64);
        Ok(())
    }

    /// Gracefully disconnect this headless bot.
    pub fn disconnect(&mut self) -> Result<(), NetError> {
        self.client.disconnect()
    }

    /// Preview the next deterministic [`UserCmd`] for this bot at `server_time`.
    #[must_use]
    pub fn next_usercmd(&self, server_time: i32) -> UserCmd {
        generate_scripted_usercmd(self.behavior, self.index, self.tick, server_time, self.seed)
    }

    /// Advance this client by one tick (`tick_ms`): poll incoming packets, update telemetry,
    /// and stream a deterministic scripted [`UserCmd`] when primed or active.
    pub fn step(&mut self, tick_ms: i32) -> Result<Vec<ClientEvent>, NetError> {
        let events = self.client.poll()?;
        for event in &events {
            self.bytes_received = self
                .bytes_received
                .saturating_add(estimate_event_bytes(event));
            match event {
                ClientEvent::Snapshot(snap) if snap.valid => {
                    self.snapshots_received = self.snapshots_received.saturating_add(1);
                }
                ClientEvent::ChallengeReceived(_) => {
                    // Handshake immediately emits `getinfo` or `connect`.
                    let est = if self.client.config().detect_profile {
                        24
                    } else {
                        self.client.config().userinfo.to_wire_string().len() as u64 + 24
                    };
                    self.bytes_sent = self.bytes_sent.saturating_add(est);
                }
                ClientEvent::ProfileDetected { .. } => {
                    let est = self.client.config().userinfo.to_wire_string().len() as u64 + 24;
                    self.bytes_sent = self.bytes_sent.saturating_add(est);
                }
                _ => {}
            }
        }

        self.realtime_ms = self.realtime_ms.wrapping_add(tick_ms);

        if self.client.state() >= ConnectionState::Primed {
            let _ = self.client.set_cgame_time(self.realtime_ms, tick_ms, 1.0);
            let server_time = self
                .client
                .usercmd_server_time()
                .unwrap_or(self.realtime_ms);
            let cmd = self.next_usercmd(server_time);
            self.client.push_usercmd(cmd);
            self.client.send_packet(false)?;
            // 6-byte Netchan header + 12-byte client header + ~24-byte Huffman usercmd payload.
            self.bytes_sent = self.bytes_sent.saturating_add(42);
        }

        self.tick = self.tick.saturating_add(1);
        Ok(events)
    }
}

/// Orchestrates up to [`MAX_SWARM_CLIENTS`] (`128`) headless [`NetClient`] bots against a server.
#[derive(Debug)]
pub struct LoadTestSwarm {
    config: SwarmConfig,
    clients: Vec<SwarmClient>,
    ticks_executed: u64,
}

impl LoadTestSwarm {
    /// Validate `config` and spawn `config.client_count` headless bots.
    pub fn new(config: SwarmConfig) -> Result<Self, NetError> {
        config.validate()?;
        let mut clients = Vec::with_capacity(config.client_count);
        for index in 0..config.client_count {
            clients.push(SwarmClient::new(index, &config)?);
        }
        Ok(Self {
            config,
            clients,
            ticks_executed: 0,
        })
    }

    /// Initiate connections for all bots in the swarm.
    pub fn connect_all(&mut self) -> Result<(), NetError> {
        let addr = self.config.server_addr;
        for client in &mut self.clients {
            client.connect(addr)?;
        }
        Ok(())
    }

    /// Disconnect all bots in the swarm.
    pub fn disconnect_all(&mut self) {
        for client in &mut self.clients {
            if let Err(err) = client.disconnect() {
                debug!(bot = client.index(), %err, "swarm bot disconnect error");
            }
        }
    }

    /// Execute one simulation tick across all bots and return updated [`SwarmStats`].
    pub fn step_all(&mut self) -> SwarmStats {
        let tick_ms = self.config.tick_ms;
        for client in &mut self.clients {
            if let Err(err) = client.step(tick_ms) {
                debug!(bot = client.index(), %err, "swarm bot step error");
            }
        }
        self.ticks_executed = self.ticks_executed.saturating_add(1);
        self.stats()
    }

    /// Aggregate current telemetry across all bots.
    #[must_use]
    pub fn stats(&self) -> SwarmStats {
        let mut stats = SwarmStats {
            total_clients: self.clients.len(),
            ticks_executed: self.ticks_executed,
            ..SwarmStats::default()
        };
        for client in &self.clients {
            if client.is_connected() {
                stats.connected_clients += 1;
            }
            if client.is_active() {
                stats.active_clients += 1;
            }
            stats.snapshots_received = stats
                .snapshots_received
                .saturating_add(client.snapshots_received());
            stats.bytes_sent = stats.bytes_sent.saturating_add(client.bytes_sent());
            stats.bytes_received = stats.bytes_received.saturating_add(client.bytes_received());
        }
        stats
    }

    /// Borrow the swarm configuration.
    #[must_use]
    pub fn config(&self) -> &SwarmConfig {
        &self.config
    }

    /// Borrow all managed bots.
    #[must_use]
    pub fn clients(&self) -> &[SwarmClient] {
        &self.clients
    }

    /// Mutably borrow all managed bots.
    pub fn clients_mut(&mut self) -> &mut [SwarmClient] {
        &mut self.clients
    }
}

fn estimate_event_bytes(event: &ClientEvent) -> u64 {
    match event {
        ClientEvent::Gamestate(gs) => {
            let cs_bytes: usize = gs.configstrings.values().map(String::len).sum();
            (cs_bytes + gs.baselines.len() * 64 + 16) as u64
        }
        ClientEvent::Snapshot(snap) => {
            (snap.area_mask.len() + 64 + snap.entities.len() * 32) as u64
        }
        ClientEvent::ServerCommand { command, .. } => (command.len() + 6) as u64,
        ClientEvent::Download(DownloadMessage::Block(block)) => (block.data.len() + 8) as u64,
        ClientEvent::Download(DownloadMessage::WwwRedirect { url, .. }) => (url.len() + 12) as u64,
        ClientEvent::Download(DownloadMessage::Error(msg)) => (msg.len() + 8) as u64,
        ClientEvent::Print { message, .. } => (message.len() + 10) as u64,
        ClientEvent::ChallengeReceived(_) => 24,
        ClientEvent::ProfileDetected { agent, .. } => (agent.string.len() + 32) as u64,
        ClientEvent::Oob(_) => 32,
        ClientEvent::StateChanged { .. }
        | ClientEvent::Redirect(_)
        | ClientEvent::Disconnected(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::systeminfo::parse_userinfo_etgold;

    #[test]
    fn swarm_config_validation_supports_up_to_128_clients() {
        let base = SwarmConfig::default();
        assert!(base.validate().is_ok());

        for count in [1usize, 64, 128] {
            let cfg = SwarmConfig {
                client_count: count,
                ..base.clone()
            };
            assert!(cfg.validate().is_ok(), "client_count={count}");
        }

        for bad_count in [0usize, 129, 256] {
            let cfg = SwarmConfig {
                client_count: bad_count,
                ..base.clone()
            };
            assert!(
                matches!(cfg.validate(), Err(NetError::Protocol(_))),
                "bad client_count={bad_count}"
            );
        }

        for bad_tick in [0, -1, -50] {
            let cfg = SwarmConfig {
                tick_ms: bad_tick,
                ..base.clone()
            };
            assert!(
                matches!(cfg.validate(), Err(NetError::Protocol(_))),
                "bad tick_ms={bad_tick}"
            );
        }
    }

    #[test]
    fn scripted_usercmd_is_deterministic_and_covers_all_behaviors() {
        let seed = 0xDEAD_BEEF_1234_5678;
        let mut saw_jump = false;
        let mut saw_attack = false;
        let mut saw_strafe_left = false;
        let mut saw_strafe_right = false;

        for (idx, behavior) in SwarmBehavior::ALL.iter().copied().enumerate() {
            assert_eq!(SwarmBehavior::from_index(idx), behavior);
            for tick in 0..80u64 {
                let server_time = (tick as i32) * 50;
                let a = generate_scripted_usercmd(behavior, idx, tick, server_time, seed);
                let b = generate_scripted_usercmd(behavior, idx, tick, server_time, seed);
                assert_eq!(
                    a, b,
                    "non-deterministic command for {behavior:?} tick {tick}"
                );
                assert_eq!(a.server_time, server_time);
                assert!((-127..=127).contains(&a.forward_move));
                assert!((-127..=127).contains(&a.right_move));
                assert!((-127..=127).contains(&a.up_move));
                assert!((0..=65535).contains(&a.angles[0]));
                assert!((0..=65535).contains(&a.angles[1]));
                assert!((0..=65535).contains(&a.angles[2]));

                if a.up_move > 0 {
                    saw_jump = true;
                }
                if (a.buttons & buttons::BUTTON_ATTACK) != 0 {
                    saw_attack = true;
                }
                if a.right_move < 0 {
                    saw_strafe_left = true;
                }
                if a.right_move > 0 {
                    saw_strafe_right = true;
                }
            }
        }

        assert!(saw_jump);
        assert!(saw_attack);
        assert!(saw_strafe_left);
        assert!(saw_strafe_right);

        // Different clients produce distinct trajectories.
        let c0 = generate_scripted_usercmd(SwarmBehavior::Circle, 0, 5, 250, seed);
        let c1 = generate_scripted_usercmd(SwarmBehavior::Circle, 1, 5, 250, seed);
        assert_ne!(c0.angles, c1.angles);
    }

    #[test]
    fn load_test_swarm_spawns_native_and_classic_bots_and_steps() {
        let cfg = SwarmConfig {
            client_count: 5,
            server_addr: SocketAddr::from(([127, 0, 0, 1], 27960)),
            tick_ms: 50,
            etgold_native: true,
            seed: 42,
        };
        let mut swarm = LoadTestSwarm::new(cfg).unwrap();
        assert_eq!(swarm.clients().len(), 5);

        let mut qports = HashSet::new();
        for (i, bot) in swarm.clients().iter().enumerate() {
            assert_eq!(bot.index(), i);
            assert_eq!(bot.behavior(), SwarmBehavior::from_index(i));
            assert_eq!(bot.client().config().profile, ProtocolProfile::EtGoldNative);
            assert!(!bot.client().config().detect_profile);
            assert!(qports.insert(bot.client().config().qport));
            let etgold = parse_userinfo_etgold(&bot.client().config().userinfo).unwrap();
            assert!(
                etgold
                    .capabilities
                    .contains(EtGoldCapabilities::NATIVE_PROTOCOL)
            );
        }

        let stats = swarm.step_all();
        assert_eq!(stats.total_clients, 5);
        assert_eq!(stats.connected_clients, 0);
        assert_eq!(stats.active_clients, 0);
        assert_eq!(stats.ticks_executed, 1);

        // Classic mode configures EtLegacy and omits NATIVE_PROTOCOL.
        let classic = LoadTestSwarm::new(SwarmConfig {
            client_count: 2,
            etgold_native: false,
            ..SwarmConfig::default()
        })
        .unwrap();
        assert_eq!(
            classic.clients()[0].client().config().profile,
            ProtocolProfile::EtLegacy
        );
        let etgold =
            parse_userinfo_etgold(&classic.clients()[0].client().config().userinfo).unwrap();
        assert!(
            !etgold
                .capabilities
                .contains(EtGoldCapabilities::NATIVE_PROTOCOL)
        );
    }
}
