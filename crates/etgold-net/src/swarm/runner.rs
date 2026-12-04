use std::cmp::Ordering;
use std::net::SocketAddr;

use glam::Vec3;
use tracing::debug;

use super::behavior::{
    SwarmBehavior, SwarmVehicleContext, SwarmVehicleRole, generate_scripted_usercmd,
    generate_vehicle_usercmd,
};
use super::config::{SwarmConfig, SwarmVehicleConfig};
use crate::client::{ClientEvent, ConnectionState, NetClient, NetClientConfig};
use crate::error::NetError;
use crate::oob::build_getchallenge;
use crate::protocol::{EntityState, PlayerState, ProtocolProfile, UserCmd, buttons};
use crate::snapshot::{DownloadMessage, Snapshot};
use crate::systeminfo::{
    ETGOLD_CLIENT_VERSION, ETGOLD_USERINFO_KEY, EtGoldCapabilities, format_etgold_userinfo,
};
use crate::vehicle::{
    ET_VEHICLE, PlayerVehicleSeat, VehicleNetState, WIRE_MAX_VEHICLE_SEATS,
    decode_player_vehicle_seat,
};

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
    /// Cumulative vehicle-crew [`UserCmd`]s generated while seated across all clients.
    pub vehicle_cmds_sent: u64,
    /// Cumulative `+activate` ([`buttons::BUTTON_ACTIVATE`]) boarding pulses sent across bots.
    pub activate_pulses_sent: u64,
    /// Cumulative `seat <n>` reliable commands queued across all clients.
    pub seat_switch_cmds_sent: u64,
    /// Number of swarm clients currently observed seated in a vehicle.
    pub seated_clients_observed: usize,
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
    vehicle_config: SwarmVehicleConfig,
    current_seat: Option<PlayerVehicleSeat>,
    last_player_origin: Option<Vec3>,
    observed_vehicles: Vec<VehicleNetState>,
    seated_ticks: u64,
    vehicle_cmds_sent: u64,
    activate_pulses_sent: u64,
    seat_switch_cmds_sent: u64,
}

impl SwarmClient {
    /// Spawn a new disconnected headless [`SwarmClient`] bound to an ephemeral UDP port.
    pub fn new(index: usize, config: &SwarmConfig) -> Result<Self, NetError> {
        let mut base = NetClientConfig::default();
        let _ = base
            .userinfo
            .set("name", &format!("SwarmBot{:03}", index + 1));
        // Classic bots model a pre-Native ETGold client and omit `NATIVE_PROTOCOL`.
        let caps = if config.etgold_native {
            EtGoldCapabilities::CLIENT_CAPABILITIES
        } else {
            EtGoldCapabilities::from_bits_retain(
                EtGoldCapabilities::CLIENT_CAPABILITIES.bits()
                    & !EtGoldCapabilities::NATIVE_PROTOCOL.bits(),
            )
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
        let behavior = if config.vehicle.enabled {
            SwarmBehavior::VehicleCrew
        } else {
            SwarmBehavior::from_index(index)
        };
        Ok(Self {
            index,
            behavior,
            seed: config.seed,
            client,
            tick: 0,
            realtime_ms: 0,
            snapshots_received: 0,
            bytes_sent: 0,
            bytes_received: 0,
            vehicle_config: config.vehicle.clone(),
            current_seat: None,
            last_player_origin: None,
            observed_vehicles: Vec::new(),
            seated_ticks: 0,
            vehicle_cmds_sent: 0,
            activate_pulses_sent: 0,
            seat_switch_cmds_sent: 0,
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

    /// Currently observed vehicle seat binding decoded from [`PlayerState`], if seated.
    #[must_use]
    pub const fn current_seat(&self) -> Option<PlayerVehicleSeat> {
        self.current_seat
    }

    /// Returns `true` when the latest observed [`PlayerState`] placed this client in a vehicle.
    #[must_use]
    pub const fn is_seated(&self) -> bool {
        self.current_seat.is_some()
    }

    /// Resolved [`SwarmVehicleRole`] for this client when seated, or `None` while on foot.
    #[must_use]
    pub fn vehicle_role(&self) -> Option<SwarmVehicleRole> {
        let seat = self.current_seat?;
        let vehicle_type_id = self
            .observed_vehicles
            .iter()
            .find(|v| v.entity_num == seat.vehicle_entity_num)
            .map(|v| v.vehicle_type_id);
        Some(SwarmVehicleRole::from_seat(
            seat.seat_index,
            vehicle_type_id,
        ))
    }

    /// Latest decoded [`VehicleNetState`] records observed from world snapshots.
    #[must_use]
    pub fn observed_vehicles(&self) -> &[VehicleNetState] {
        &self.observed_vehicles
    }

    /// Cumulative vehicle-crew [`UserCmd`]s generated while seated.
    #[must_use]
    pub const fn vehicle_cmds_sent(&self) -> u64 {
        self.vehicle_cmds_sent
    }

    /// Cumulative `+activate` ([`buttons::BUTTON_ACTIVATE`]) boarding pulses sent by this client.
    #[must_use]
    pub const fn activate_pulses_sent(&self) -> u64 {
        self.activate_pulses_sent
    }

    /// Cumulative `seat <n>` reliable commands queued by this client.
    #[must_use]
    pub const fn seat_switch_cmds_sent(&self) -> u64 {
        self.seat_switch_cmds_sent
    }

    /// Borrow the underlying [`NetClient`].
    #[must_use]
    pub fn client(&self) -> &NetClient {
        &self.client
    }

    /// Observe an authoritative [`PlayerState`] to track world origin and occupied vehicle seat.
    pub fn observe_player_state(&mut self, ps: &PlayerState) -> Option<PlayerVehicleSeat> {
        let seat = decode_player_vehicle_seat(ps);
        self.last_player_origin = Some(ps.origin);
        if self.current_seat != seat {
            self.seated_ticks = 0;
        }
        self.current_seat = seat;
        seat
    }

    /// Observe raw snapshot [`EntityState`] records, caching all decoded `ET_VEHICLE` entities.
    pub fn observe_entities(&mut self, entities: &[EntityState]) {
        self.observed_vehicles.clear();
        for es in entities {
            if es.e_type == ET_VEHICLE
                && let Some(vehicle) = VehicleNetState::from_entity_state(es)
            {
                self.observed_vehicles.push(vehicle);
            }
        }
    }

    /// Observe decoded [`VehicleNetState`] records directly (useful for in-process harnesses).
    pub fn observe_vehicles(&mut self, vehicles: &[VehicleNetState]) {
        self.observed_vehicles.clear();
        self.observed_vehicles.extend_from_slice(vehicles);
    }

    /// Observe a full world [`Snapshot`], updating both visible vehicles and local seat state.
    pub fn observe_snapshot(&mut self, snap: &Snapshot) -> Option<PlayerVehicleSeat> {
        self.observe_entities(&snap.entities);
        self.observe_player_state(&snap.player_state)
    }

    /// Build the [`SwarmVehicleContext`] used by [`generate_vehicle_usercmd`] on this tick.
    #[must_use]
    pub fn vehicle_context(&self) -> SwarmVehicleContext {
        let vehicle_type_id = self.current_seat.and_then(|seat| {
            self.observed_vehicles
                .iter()
                .find(|v| v.entity_num == seat.vehicle_entity_num)
                .map(|v| v.vehicle_type_id)
        });
        SwarmVehicleContext {
            seat: self.current_seat,
            vehicle_type_id,
            player_origin: self.last_player_origin,
            target_origin: self.nearest_vehicle_origin(),
            activate_pulse_ticks: self.vehicle_config.activate_pulse_ticks.max(1),
        }
    }

    fn nearest_vehicle_origin(&self) -> Option<Vec3> {
        let origin = self.last_player_origin.unwrap_or(Vec3::ZERO);
        let mut best_open: Option<(f32, i32, Vec3)> = None;
        let mut best_intact: Option<(f32, i32, Vec3)> = None;

        for v in &self.observed_vehicles {
            if v.destroyed || !v.origin.is_finite() {
                continue;
            }
            let dist_sq = v.origin.distance_squared(origin);
            if !dist_sq.is_finite() {
                continue;
            }
            let is_better = |cur: Option<(f32, i32, Vec3)>| -> bool {
                match cur {
                    None => true,
                    Some((best_d, best_ent, _)) => match dist_sq.total_cmp(&best_d) {
                        Ordering::Less => true,
                        Ordering::Equal => v.entity_num < best_ent,
                        Ordering::Greater => false,
                    },
                }
            };
            if v.occupied_count() < usize::from(v.seat_count) && is_better(best_open) {
                best_open = Some((dist_sq, v.entity_num, v.origin));
            }
            if is_better(best_intact) {
                best_intact = Some((dist_sq, v.entity_num, v.origin));
            }
        }

        if let Some((_, _, pos)) = best_open.or(best_intact) {
            return Some(pos);
        }

        if !self.vehicle_config.vehicle_targets.is_empty() {
            let idx = (self.index + (self.tick as usize / 80))
                % self.vehicle_config.vehicle_targets.len();
            let target = self.vehicle_config.vehicle_targets[idx];
            return Some(Vec3::new(
                target[0] as f32,
                target[1] as f32,
                target[2] as f32,
            ));
        }

        None
    }

    /// Compute the optional `"seat <N>"` reliable client command to queue on this tick when
    /// seated and seat switching is configured.
    #[must_use]
    pub fn next_seat_switch_command(&self) -> Option<String> {
        let seat = self.current_seat?;
        let interval = self.vehicle_config.seat_switch_interval_ticks?;
        if interval == 0 || self.seated_ticks == 0 || !self.seated_ticks.is_multiple_of(interval) {
            return None;
        }
        if let Some(preferred) = self.vehicle_config.preferred_seat {
            let preferred_idx = preferred.checked_sub(1)?;
            if seat.seat_index == preferred_idx {
                return None;
            }
            return Some(format!("seat {preferred}"));
        }
        let seat_count = self
            .observed_vehicles
            .iter()
            .find(|v| v.entity_num == seat.vehicle_entity_num)
            .map(|v| v.seat_count)
            .filter(|&n| n >= 2)
            .unwrap_or(2);
        let next_seat_1based = ((seat.seat_index + 1) % seat_count) + 1;
        Some(format!("seat {next_seat_1based}"))
    }

    /// Queue a reliable `seat` client command (`"seat <N>"` 1-based when `Some(n)`, or `"seat"`
    /// to cycle seats when `None`) and update vehicle telemetry.
    pub fn queue_seat_command(&mut self, seat_one_based: Option<u8>) -> Result<i32, NetError> {
        let cmd = match seat_one_based {
            Some(n) if (1..=WIRE_MAX_VEHICLE_SEATS as u8).contains(&n) => format!("seat {n}"),
            Some(n) => {
                return Err(NetError::Protocol(format!(
                    "vehicle seat {n} must be in 1..={WIRE_MAX_VEHICLE_SEATS}"
                )));
            }
            None => String::from("seat"),
        };
        let seq = self.client.queue_reliable_command(cmd.as_str())?;
        self.seat_switch_cmds_sent = self.seat_switch_cmds_sent.saturating_add(1);
        self.bytes_sent = self.bytes_sent.saturating_add(cmd.len() as u64 + 6);
        Ok(seq)
    }

    fn record_usercmd_telemetry(&mut self, cmd: &UserCmd) {
        if self.current_seat.is_some() {
            self.vehicle_cmds_sent = self.vehicle_cmds_sent.saturating_add(1);
        }
        if (cmd.buttons & buttons::BUTTON_ACTIVATE) != 0 {
            self.activate_pulses_sent = self.activate_pulses_sent.saturating_add(1);
        }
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
        if self.behavior == SwarmBehavior::VehicleCrew || self.current_seat.is_some() {
            let ctx = self.vehicle_context();
            generate_vehicle_usercmd(&ctx, self.index, self.tick, server_time, self.seed)
        } else {
            generate_scripted_usercmd(self.behavior, self.index, self.tick, server_time, self.seed)
        }
    }

    /// Generate the next scripted [`UserCmd`], update vehicle/boarding telemetry, and advance
    /// the bot's deterministic simulation tick without performing UDP I/O.
    pub fn next_scripted_tick(&mut self, server_time: i32) -> UserCmd {
        if self.current_seat.is_some() {
            self.seated_ticks = self.seated_ticks.saturating_add(1);
        }
        let cmd = self.next_usercmd(server_time);
        self.record_usercmd_telemetry(&cmd);
        self.tick = self.tick.saturating_add(1);
        cmd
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
                    self.observe_snapshot(snap);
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
        if self.current_seat.is_some() {
            self.seated_ticks = self.seated_ticks.saturating_add(1);
        }

        if self.client.state() >= ConnectionState::Primed {
            let _ = self.client.set_cgame_time(self.realtime_ms, tick_ms, 1.0);
            if let Some(seat_cmd) = self.next_seat_switch_command()
                && self
                    .client
                    .queue_reliable_command(seat_cmd.as_str())
                    .is_ok()
            {
                self.seat_switch_cmds_sent = self.seat_switch_cmds_sent.saturating_add(1);
                self.bytes_sent = self.bytes_sent.saturating_add(seat_cmd.len() as u64 + 6);
            }
            let server_time = self
                .client
                .usercmd_server_time()
                .unwrap_or(self.realtime_ms);
            let cmd = self.next_usercmd(server_time);
            self.record_usercmd_telemetry(&cmd);
            self.client.push_usercmd(cmd);
            self.client.send_packet(false)?;
            // 6-byte Netchan header + 12-byte client header + ~24-byte Huffman usercmd payload.
            self.bytes_sent = self.bytes_sent.saturating_add(42);
        }

        self.tick = self.tick.saturating_add(1);
        Ok(events)
    }
}

/// Orchestrates up to [`super::MAX_SWARM_CLIENTS`] (`128`) headless [`NetClient`] bots against a server.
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
            if client.is_seated() {
                stats.seated_clients_observed += 1;
            }
            stats.snapshots_received = stats
                .snapshots_received
                .saturating_add(client.snapshots_received());
            stats.bytes_sent = stats.bytes_sent.saturating_add(client.bytes_sent());
            stats.bytes_received = stats.bytes_received.saturating_add(client.bytes_received());
            stats.vehicle_cmds_sent = stats
                .vehicle_cmds_sent
                .saturating_add(client.vehicle_cmds_sent());
            stats.activate_pulses_sent = stats
                .activate_pulses_sent
                .saturating_add(client.activate_pulses_sent());
            stats.seat_switch_cmds_sent = stats
                .seat_switch_cmds_sent
                .saturating_add(client.seat_switch_cmds_sent());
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
