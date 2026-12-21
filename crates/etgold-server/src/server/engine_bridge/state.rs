//! Mutable [`ServerState`], [`GameHostPair`], [`OobReplyCache`], and [`BotObserverInbox`]
//! definitions and client-slot/cache bookkeeping helpers.

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::time::Instant;

use etgold_cvar::{CmdArgs, CvarRegistry};
use etgold_net::{ENTITY_RAW_FIELDS, EntityState, EtGoldServerMode, ZERO_ENTITY_RAW_FIELDS};
use etgold_vfs::Vfs;

use crate::bots::BotCvarOverrides;
use crate::bots::omnibot_compat::BotEngine;
use crate::client::{ClientSlotState, ServerClient};
use crate::config::{CLASSIC_MAX_CLIENTS, NATIVE_MAX_CLIENTS, NATIVE_MAX_GENTITIES, ServerConfig};
use crate::game_abi::GameHost;
use crate::map_load_cache::{DiscoverableMapsCache, InfoBroadcastCoalescer};
use crate::pure::PureManifest;
use crate::server::io_helpers::{
    AsyncAppendLogWriter, LoadedTagFile, OpenGameFile, RegisteredSound,
};
use crate::territory::{TerritoryClientSync, TerritoryHostEvent};
use crate::vehicles::LoadedVehicleDefs;
use crate::world::ServerWorld;

/// Bounded inbox tapping `G_SEND_SERVER_COMMAND` and `G_SET_CONFIGSTRING` updates for
/// [`crate::bots::classic_modes::ClassicWorldObserver`] (#217).
#[derive(Debug, Default)]
pub(in crate::server) struct BotObserverInbox {
    last_server_id: i32,
    server_commands: VecDeque<(String, i32)>,
    configstrings: VecDeque<(u16, String, i32)>,
}

impl BotObserverInbox {
    const MAX_SERVER_COMMANDS: usize = 256;
    const MAX_CONFIGSTRINGS: usize = 512;

    fn reset_if_server_changed(&mut self, server_id: i32) {
        if self.last_server_id != server_id {
            self.last_server_id = server_id;
            self.server_commands.clear();
            self.configstrings.clear();
        }
    }

    pub(in crate::server) fn push_server_command(
        &mut self,
        server_id: i32,
        text: &str,
        level_time_ms: i32,
    ) {
        if !is_bot_observable_server_command(text) {
            return;
        }
        self.reset_if_server_changed(server_id);
        if self.server_commands.len() >= Self::MAX_SERVER_COMMANDS {
            self.server_commands.pop_front();
        }
        self.server_commands
            .push_back((text.to_owned(), level_time_ms));
    }

    pub(in crate::server) fn push_configstring(
        &mut self,
        server_id: i32,
        index: u16,
        value: &str,
        level_time_ms: i32,
    ) {
        self.reset_if_server_changed(server_id);
        if self.configstrings.len() >= Self::MAX_CONFIGSTRINGS {
            self.configstrings.pop_front();
        }
        self.configstrings
            .push_back((index, value.to_owned(), level_time_ms));
    }

    pub(in crate::server) fn drain_for_server(&mut self, server_id: i32) -> BotObserverInboxDrain {
        self.reset_if_server_changed(server_id);
        (
            self.configstrings.drain(..).collect(),
            self.server_commands.drain(..).collect(),
        )
    }
}

pub(in crate::server) type BotObserverInboxDrain = (Vec<(u16, String, i32)>, Vec<(String, i32)>);

fn is_bot_observable_server_command(text: &str) -> bool {
    let verb = text.split_ascii_whitespace().next().unwrap_or("");
    verb.eq_ignore_ascii_case("cpm")
        || verb.eq_ignore_ascii_case("cp")
        || verb.eq_ignore_ascii_case("bp")
        || verb.eq_ignore_ascii_case("wm_announce")
        || verb.eq_ignore_ascii_case("wm_announce_icon")
        || verb.eq_ignore_ascii_case("chat")
        || verb.eq_ignore_ascii_case("tchat")
        || verb.eq_ignore_ascii_case("vchat")
        || verb.eq_ignore_ascii_case("vtchat")
        || verb.eq_ignore_ascii_case("cs")
}

/// Cached pre-formatted OOB `getinfo` / `getstatus` payload components, invalidated whenever
/// serverinfo or connected player score/ping/name state changes.
#[derive(Debug, Default)]
pub(in crate::server) struct OobReplyCache {
    pub(in crate::server) dirty: bool,
    pub(in crate::server) info_base: String,
    pub(in crate::server) status_info: String,
    pub(in crate::server) status_players: String,
}

/// Pair of game hosts owned by [`crate::server::DedicatedServer`], selected automatically per
/// loaded map.
pub(in crate::server) struct GameHostPair {
    pub(in crate::server) classic: Box<dyn GameHost>,
    pub(in crate::server) native: Box<dyn GameHost>,
    pub(in crate::server) active: EtGoldServerMode,
}

impl std::fmt::Debug for GameHostPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GameHostPair")
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}

impl GameHostPair {
    pub(in crate::server) fn active(&self) -> &dyn GameHost {
        match self.active {
            EtGoldServerMode::Classic => self.classic.as_ref(),
            EtGoldServerMode::Native => self.native.as_ref(),
        }
    }

    pub(in crate::server) fn active_mut(&mut self) -> &mut dyn GameHost {
        match self.active {
            EtGoldServerMode::Classic => self.classic.as_mut(),
            EtGoldServerMode::Native => self.native.as_mut(),
        }
    }
}

/// Mutable server state exposed to [`GameHost`] through [`crate::game_abi::GameEngineBridge`].
pub(in crate::server) struct ServerState {
    pub(in crate::server) config: ServerConfig,
    pub(in crate::server) cvars: CvarRegistry,
    pub(in crate::server) vfs: Vfs,
    pub(in crate::server) world: ServerWorld,
    pub(in crate::server) egw_max_clients: Option<usize>,
    pub(in crate::server) scenario: Option<std::sync::Arc<etgold_bsp::scenario::Definition>>,
    pub(in crate::server) clients: Vec<Option<ServerClient>>,
    /// `O(1)` lookup from `(client_addr, qport)` to client slot index.
    pub(in crate::server) client_index: HashMap<(SocketAddr, u16), usize>,
    /// Incremental count of `Connected | Primed | Active` client slots.
    pub(in crate::server) active_client_count: usize,
    /// Incremental count of live server-hosted bot slots.
    pub(in crate::server) active_bot_count: usize,
    /// Flat `entity_num`-indexed baseline table for zero-clone `write_snapshot_with_slice`.
    pub(in crate::server) flat_baselines: Vec<EntityState>,
    /// Pre-marshaled `[u32; ENTITY_RAW_FIELDS]` mirror of [`Self::flat_baselines`] built once on
    /// map load for zero-marshal `write_snapshot_with_raw` and MTU bit-length accounting.
    pub(in crate::server) flat_baselines_raw: Vec<[u32; ENTITY_RAW_FIELDS]>,
    /// Cached formatted `getinfo`/`getstatus` OOB replies.
    pub(in crate::server) oob_cache: OobReplyCache,
    /// Lazily spawned background writer offloading `FS_APPEND_SYNC` disk appends.
    pub(in crate::server) async_log_writer: Option<AsyncAppendLogWriter>,
    /// Whether passive player fingerprinting & privacy notice are enabled
    /// (`sv_fingerprintEnabled`).
    pub(in crate::server) fingerprint_enabled: bool,
    /// Whether high-confidence fingerprint matches auto-kick (`sv_fingerprintAutoKick`).
    pub(in crate::server) fingerprint_auto_kick: bool,
    /// Whether built-in server-side XP save is enabled (`sv_xpSave`).
    pub(in crate::server) xpsave_enabled: bool,
    /// Disconnect expiration window in seconds for built-in XP save (`sv_xpSaveMaxAge`, default
    /// 86,400 = 24 hours).
    pub(in crate::server) xpsave_max_age_secs: u64,
    /// Set when `sv_xpSaveMaxAge` changes so `DedicatedServer` updates `xpsave`.
    pub(in crate::server) xpsave_cvars_dirty: bool,
    /// Set when `sv_demoRecord` or `sv_demoMaxMiB` changes so `DedicatedServer` syncs
    /// `demo_buffer`.
    pub(in crate::server) demo_cvars_dirty: bool,
    /// Set when any `bot_*` or `omnibot_*` cvar changes so `DedicatedServer` syncs `bot_runtime`.
    pub(in crate::server) bot_cvars_dirty: bool,
    /// Active bot backend selection (`bot_engine`: `auto` | `native` | `omnibot`).
    pub(in crate::server) bot_engine: BotEngine,
    /// Tracks which `bot_*` cvars were explicitly set by the operator so explicit native
    /// overrides always take precedence over `omni-bot.cfg` fallbacks.
    pub(in crate::server) bot_cvar_overrides: BotCvarOverrides,
    pub(in crate::server) pure_manifest: PureManifest,
    pub(in crate::server) mode: EtGoldServerMode,
    pub(in crate::server) effective_etgold_message: String,
    pub(in crate::server) startup_warnings: Vec<String>,
    pub(in crate::server) server_id: i32,
    pub(in crate::server) snap_flag_server_bit: u8,
    pub(in crate::server) checksum_feed: i32,
    pub(in crate::server) level_time_ms: i32,
    pub(in crate::server) started_at: Instant,
    pub(in crate::server) cmd_args: CmdArgs,
    pub(in crate::server) pending_console_cmds: VecDeque<String>,
    pub(in crate::server) pending_drops: Vec<(usize, String)>,
    pub(in crate::server) open_files: HashMap<i32, OpenGameFile>,
    pub(in crate::server) next_file_handle: i32,
    pub(in crate::server) tag_files: Vec<LoadedTagFile>,
    pub(in crate::server) sounds: Vec<RegisteredSound>,
    pub(in crate::server) vm_cvar_handles: Vec<String>,
    pub(in crate::server) vm_cvar_index: HashMap<String, i32>,
    pub(in crate::server) discoverable_maps_cache: DiscoverableMapsCache,
    pub(in crate::server) info_broadcast_coalescer: InfoBroadcastCoalescer,
    pub(in crate::server) rcon_redirect: Option<String>,
    pub(in crate::server) master_dirty: bool,
    pub(in crate::server) fatal_game_error: Option<String>,
    pub(in crate::server) territory_client_sync: HashMap<i32, TerritoryClientSync>,
    pub(in crate::server) territory_client_sync_dirty: Vec<i32>,
    pub(in crate::server) pending_territory_host_events: Vec<TerritoryHostEvent>,
    /// `etgold_quicdl` systeminfo value while QuicDL runs on the game port.
    pub(in crate::server) quicdl_offer: Option<String>,
    /// Data-driven vehicle definitions loaded from VFS for the active map.
    pub(in crate::server) vehicle_defs: LoadedVehicleDefs,
    /// Queued `G_PB_STAT_REPORT` records emitted by `qagame` during the current tick.
    pub(in crate::server) pending_pb_stat_reports: Vec<crate::punkbuster::PbStatReport>,
    /// Bounded tap of `G_SEND_SERVER_COMMAND` / `G_SET_CONFIGSTRING` events for Classic bots.
    pub(in crate::server) bot_observer_inbox: BotObserverInbox,
}

impl ServerState {
    pub(in crate::server) const fn is_live_client_state(state: ClientSlotState) -> bool {
        matches!(
            state,
            ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
        )
    }

    pub(in crate::server) fn invalidate_oob_cache(&mut self) {
        self.oob_cache.dirty = true;
    }

    pub(in crate::server) fn set_territory_client_sync(
        &mut self,
        cid: i32,
        sync: TerritoryClientSync,
    ) {
        if self.territory_client_sync.get(&cid) == Some(&sync) {
            return;
        }
        self.territory_client_sync.insert(cid, sync);
        if !self.territory_client_sync_dirty.contains(&cid) {
            self.territory_client_sync_dirty.push(cid);
        }
    }

    pub(in crate::server) fn remove_territory_client_sync(&mut self, cid: i32) {
        self.territory_client_sync.remove(&cid);
        self.territory_client_sync_dirty.retain(|&id| id != cid);
    }

    pub(in crate::server) fn clear_territory_client_syncs(&mut self) {
        self.territory_client_sync.clear();
        self.territory_client_sync_dirty.clear();
    }

    pub(in crate::server) fn rebuild_flat_baselines(&mut self) {
        let baselines = self.world.baselines();
        let Some((&max_key, _)) = baselines.last_key_value() else {
            self.flat_baselines.clear();
            self.flat_baselines_raw.clear();
            return;
        };
        let len = (usize::from(max_key) + 1).min(NATIVE_MAX_GENTITIES);
        self.flat_baselines.clear();
        self.flat_baselines.resize(len, EntityState::default());
        self.flat_baselines_raw.clear();
        self.flat_baselines_raw.resize(len, ZERO_ENTITY_RAW_FIELDS);
        for (&num, &ent) in baselines {
            let idx = usize::from(num);
            if let Some(slot) = self.flat_baselines.get_mut(idx) {
                *slot = ent;
                ent.raw_fields_into(&mut self.flat_baselines_raw[idx]);
            }
        }
    }

    pub(in crate::server) fn set_client_slot(&mut self, slot_idx: usize, client: ServerClient) {
        if let Some(prev) = self.clients[slot_idx].take()
            && Self::is_live_client_state(prev.state)
        {
            if !prev.is_bot
                && self.client_index.get(&(prev.addr, prev.netchan.qport)) == Some(&slot_idx)
            {
                self.client_index.remove(&(prev.addr, prev.netchan.qport));
            }
            self.active_client_count = self.active_client_count.saturating_sub(1);
            if prev.is_bot {
                self.active_bot_count = self.active_bot_count.saturating_sub(1);
            }
        }
        if Self::is_live_client_state(client.state) {
            if !client.is_bot {
                self.client_index
                    .insert((client.addr, client.netchan.qport), slot_idx);
            }
            self.active_client_count = self.active_client_count.saturating_add(1);
            if client.is_bot {
                self.active_bot_count = self.active_bot_count.saturating_add(1);
            }
        }
        self.clients[slot_idx] = Some(client);
        self.invalidate_oob_cache();
    }

    pub(in crate::server) fn remove_client_slot(&mut self, slot_idx: usize) {
        if let Some(prev) = self.clients[slot_idx].take()
            && Self::is_live_client_state(prev.state)
        {
            if !prev.is_bot
                && self.client_index.get(&(prev.addr, prev.netchan.qport)) == Some(&slot_idx)
            {
                self.client_index.remove(&(prev.addr, prev.netchan.qport));
            }
            self.active_client_count = self.active_client_count.saturating_sub(1);
            if prev.is_bot {
                self.active_bot_count = self.active_bot_count.saturating_sub(1);
            }
            self.invalidate_oob_cache();
        }
    }

    pub(in crate::server) fn mark_client_zombie_in_index(
        &mut self,
        slot_idx: usize,
        addr: SocketAddr,
        qport: u16,
        was_live: bool,
    ) {
        if self.client_index.get(&(addr, qport)) == Some(&slot_idx) {
            self.client_index.remove(&(addr, qport));
        }
        if was_live {
            self.active_client_count = self.active_client_count.saturating_sub(1);
            self.invalidate_oob_cache();
        }
    }

    pub(in crate::server) fn lookup_client_slot(
        &self,
        addr: SocketAddr,
        qport: u16,
    ) -> Option<usize> {
        let &idx = self.client_index.get(&(addr, qport))?;
        self.clients
            .get(idx)
            .and_then(Option::as_ref)
            .is_some_and(|c| {
                c.addr == addr && c.netchan.qport == qport && Self::is_live_client_state(c.state)
            })
            .then_some(idx)
    }

    pub(in crate::server) fn refresh_oob_cache(&mut self) {
        if !self.oob_cache.dirty {
            return;
        }
        self.oob_cache.info_base = self.build_info_response_info(None).to_wire_string();
        self.oob_cache.status_info = self.build_serverinfo().to_wire_string();
        self.oob_cache.status_players.clear();
        for client in self.clients.iter().flatten() {
            if !Self::is_live_client_state(client.state) {
                continue;
            }
            let clean_name: String = client
                .name()
                .chars()
                .filter(|c| !matches!(c, '"' | '\r' | '\n' | '\0'))
                .collect();
            let _ = writeln!(
                self.oob_cache.status_players,
                "{} {} \"{}\"",
                client.score, client.ping_ms, clean_name
            );
        }
        self.oob_cache.dirty = false;
    }

    pub(in crate::server) const fn active_client_count(&self) -> usize {
        self.active_client_count
    }

    pub(in crate::server) const fn active_bot_count(&self) -> usize {
        self.active_bot_count
    }

    pub(in crate::server) const fn human_client_count(&self) -> usize {
        self.active_client_count
            .saturating_sub(self.active_bot_count)
    }

    pub(in crate::server) fn effective_max_clients(&self) -> usize {
        let cap = match self.mode {
            EtGoldServerMode::Classic => CLASSIC_MAX_CLIENTS,
            EtGoldServerMode::Native => NATIVE_MAX_CLIENTS,
        };
        self.config.max_clients.clamp(1, cap)
    }

    #[inline]
    pub(in crate::server) const fn native_bots_enabled(&self) -> bool {
        self.bot_engine.uses_native_runtime(self.mode)
    }

    /// Returns `true` when ETGold's built-in bot runtime owns a Classic `qagame` map and must
    /// mask `omnibot_enable 0` (and reject `G_BOT_ALLOCATE_CLIENT`) on the `qagame` side so
    /// C++ Omni-Bot never loads or competes for client slots.
    #[inline]
    pub(in crate::server) const fn masks_qagame_omnibot(&self) -> bool {
        matches!(self.mode, EtGoldServerMode::Classic) && self.native_bots_enabled()
    }

    #[inline]
    pub(super) fn is_masked_omnibot_cvar(&self, name: &str) -> bool {
        self.masks_qagame_omnibot() && name.eq_ignore_ascii_case("omnibot_enable")
    }

    #[inline]
    pub(super) fn vm_cvar_mod_count(&self, name: &str, raw_mod_count: u64) -> i32 {
        let base = raw_mod_count as i32;
        if name.eq_ignore_ascii_case("omnibot_enable") {
            base.wrapping_mul(2)
                .wrapping_add(i32::from(self.masks_qagame_omnibot()))
        } else {
            base
        }
    }
}
