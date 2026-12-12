mod cvars;
mod fs_bridge;

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::net::SocketAddr;
use std::time::Instant;

use etgold_cvar::{CmdArgs, Cvar, CvarFlags, CvarRegistry, InfoString};
use etgold_net::{EntityState, EtGoldServerMode, UserCmd, parse_userinfo_etgold};
use etgold_physics::{CollisionWorld, LinkedEntity, TraceResult};
use etgold_vfs::Vfs;
use glam::Vec3;

pub(super) use cvars::{register_server_cvars, sync_server_config_cvar};

use super::io_helpers::{
    AsyncAppendLogWriter, LoadedTagFile, MAX_TAG_FILES, OpenGameFile, RegisteredSound,
    parse_tag_file, parse_wav_duration_ms, split_console_commands,
};
use super::{
    MAX_RCON_REDIRECT_BYTES, MAX_REGISTERED_SOUNDS, TERRITORY_CLIENT_SYNC_PREFIX,
    TERRITORY_HOST_EVENT_KEY,
};
use crate::bots::BotCvarOverrides;
use crate::bots::omnibot_compat::BotEngine;
use crate::client::{ClientSlotState, ServerClient};
use crate::config::{CLASSIC_MAX_CLIENTS, NATIVE_MAX_CLIENTS, NATIVE_MAX_GENTITIES, ServerConfig};
use crate::game_abi::{GameEngineBridge, GameHost};
use crate::map_load_cache::{DiscoverableMapsCache, InfoBroadcastCoalescer};
use crate::pure::PureManifest;
use crate::territory::TerritoryClientSync;
use crate::vehicles::LoadedVehicleDefs;
use crate::world::ServerWorld;

/// Bounded inbox tapping `G_SEND_SERVER_COMMAND` and `G_SET_CONFIGSTRING` updates for
/// [`crate::bots::classic_modes::ClassicWorldObserver`] (#217).
#[derive(Debug, Default)]
pub(super) struct BotObserverInbox {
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

    pub(super) fn push_server_command(&mut self, server_id: i32, text: &str, level_time_ms: i32) {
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

    pub(super) fn push_configstring(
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

    pub(super) fn drain_for_server(&mut self, server_id: i32) -> BotObserverInboxDrain {
        self.reset_if_server_changed(server_id);
        (
            self.configstrings.drain(..).collect(),
            self.server_commands.drain(..).collect(),
        )
    }
}

pub(super) type BotObserverInboxDrain = (Vec<(u16, String, i32)>, Vec<(String, i32)>);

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
pub(super) struct OobReplyCache {
    pub(super) dirty: bool,
    pub(super) info_base: String,
    pub(super) status_info: String,
    pub(super) status_players: String,
}

/// Pair of game hosts owned by [`super::DedicatedServer`], selected automatically per loaded map.
pub(super) struct GameHostPair {
    pub(super) classic: Box<dyn GameHost>,
    pub(super) native: Box<dyn GameHost>,
    pub(super) active: EtGoldServerMode,
}

impl std::fmt::Debug for GameHostPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GameHostPair")
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}

impl GameHostPair {
    pub(super) fn active(&self) -> &dyn GameHost {
        match self.active {
            EtGoldServerMode::Classic => self.classic.as_ref(),
            EtGoldServerMode::Native => self.native.as_ref(),
        }
    }

    pub(super) fn active_mut(&mut self) -> &mut dyn GameHost {
        match self.active {
            EtGoldServerMode::Classic => self.classic.as_mut(),
            EtGoldServerMode::Native => self.native.as_mut(),
        }
    }
}

/// Mutable server state exposed to [`GameHost`] through [`GameEngineBridge`].
pub(super) struct ServerState {
    pub(super) config: ServerConfig,
    pub(super) cvars: CvarRegistry,
    pub(super) vfs: Vfs,
    pub(super) world: ServerWorld,
    pub(super) egw_max_clients: Option<usize>,
    pub(super) clients: Vec<Option<ServerClient>>,
    /// `O(1)` lookup from `(client_addr, qport)` to client slot index.
    pub(super) client_index: HashMap<(SocketAddr, u16), usize>,
    /// Incremental count of `Connected | Primed | Active` client slots.
    pub(super) active_client_count: usize,
    /// Incremental count of live server-hosted bot slots.
    pub(super) active_bot_count: usize,
    /// Flat `entity_num`-indexed baseline table for zero-clone `write_snapshot_with_slice`.
    pub(super) flat_baselines: Vec<EntityState>,
    /// Cached formatted `getinfo`/`getstatus` OOB replies.
    pub(super) oob_cache: OobReplyCache,
    /// Lazily spawned background writer offloading `FS_APPEND_SYNC` disk appends.
    pub(super) async_log_writer: Option<AsyncAppendLogWriter>,
    /// Whether passive player fingerprinting & privacy notice are enabled
    /// (`sv_fingerprintEnabled`).
    pub(super) fingerprint_enabled: bool,
    /// Whether high-confidence fingerprint matches auto-kick (`sv_fingerprintAutoKick`).
    pub(super) fingerprint_auto_kick: bool,
    /// Whether built-in server-side XP save is enabled (`sv_xpSave`).
    pub(super) xpsave_enabled: bool,
    /// Disconnect expiration window in seconds for built-in XP save (`sv_xpSaveMaxAge`, default
    /// 86,400 = 24 hours).
    pub(super) xpsave_max_age_secs: u64,
    /// Set when `sv_xpSaveMaxAge` changes so `DedicatedServer` updates `xpsave`.
    pub(super) xpsave_cvars_dirty: bool,
    /// Set when `sv_demoRecord` or `sv_demoMaxMiB` changes so `DedicatedServer` syncs
    /// `demo_buffer`.
    pub(super) demo_cvars_dirty: bool,
    /// Set when any `bot_*` or `omnibot_*` cvar changes so `DedicatedServer` syncs `bot_runtime`.
    pub(super) bot_cvars_dirty: bool,
    /// Active bot backend selection (`bot_engine`: `auto` | `native` | `omnibot`).
    pub(super) bot_engine: BotEngine,
    /// Tracks which `bot_*` cvars were explicitly set by the operator so explicit native
    /// overrides always take precedence over `omni-bot.cfg` fallbacks.
    pub(super) bot_cvar_overrides: BotCvarOverrides,
    pub(super) pure_manifest: PureManifest,
    pub(super) mode: EtGoldServerMode,
    pub(super) effective_etgold_message: String,
    pub(super) startup_warnings: Vec<String>,
    pub(super) server_id: i32,
    pub(super) snap_flag_server_bit: u8,
    pub(super) checksum_feed: i32,
    pub(super) level_time_ms: i32,
    pub(super) started_at: Instant,
    pub(super) cmd_args: CmdArgs,
    pub(super) pending_console_cmds: VecDeque<String>,
    pub(super) pending_drops: Vec<(usize, String)>,
    pub(super) open_files: HashMap<i32, OpenGameFile>,
    pub(super) next_file_handle: i32,
    pub(super) tag_files: Vec<LoadedTagFile>,
    pub(super) sounds: Vec<RegisteredSound>,
    pub(super) vm_cvar_handles: Vec<String>,
    pub(super) vm_cvar_index: HashMap<String, i32>,
    pub(super) discoverable_maps_cache: DiscoverableMapsCache,
    pub(super) info_broadcast_coalescer: InfoBroadcastCoalescer,
    pub(super) rcon_redirect: Option<String>,
    pub(super) master_dirty: bool,
    pub(super) fatal_game_error: Option<String>,
    pub(super) territory_client_sync: HashMap<i32, TerritoryClientSync>,
    pub(super) territory_client_sync_dirty: Vec<i32>,
    pub(super) pending_territory_host_events: Vec<String>,
    /// `etgold_quicdl` systeminfo value while QuicDL runs on the game port.
    pub(super) quicdl_offer: Option<String>,
    /// Data-driven vehicle definitions loaded from VFS for the active map.
    pub(super) vehicle_defs: LoadedVehicleDefs,
    /// Queued `G_PB_STAT_REPORT` records emitted by `qagame` during the current tick.
    pub(super) pending_pb_stat_reports: Vec<crate::punkbuster::PbStatReport>,
    /// Bounded tap of `G_SEND_SERVER_COMMAND` / `G_SET_CONFIGSTRING` events for Classic bots.
    pub(super) bot_observer_inbox: BotObserverInbox,
}

impl ServerState {
    pub(super) const fn is_live_client_state(state: ClientSlotState) -> bool {
        matches!(
            state,
            ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
        )
    }

    pub(super) fn invalidate_oob_cache(&mut self) {
        self.oob_cache.dirty = true;
    }

    pub(super) fn set_territory_client_sync(&mut self, cid: i32, sync: TerritoryClientSync) {
        if self.territory_client_sync.get(&cid) == Some(&sync) {
            return;
        }
        self.territory_client_sync.insert(cid, sync);
        if !self.territory_client_sync_dirty.contains(&cid) {
            self.territory_client_sync_dirty.push(cid);
        }
    }

    pub(super) fn remove_territory_client_sync(&mut self, cid: i32) {
        self.territory_client_sync.remove(&cid);
        self.territory_client_sync_dirty.retain(|&id| id != cid);
    }

    pub(super) fn clear_territory_client_syncs(&mut self) {
        self.territory_client_sync.clear();
        self.territory_client_sync_dirty.clear();
    }

    pub(super) fn rebuild_flat_baselines(&mut self) {
        let baselines = self.world.baselines();
        let Some((&max_key, _)) = baselines.last_key_value() else {
            self.flat_baselines.clear();
            return;
        };
        let len = (usize::from(max_key) + 1).min(NATIVE_MAX_GENTITIES);
        self.flat_baselines.clear();
        self.flat_baselines.resize(len, EntityState::default());
        for (&num, &ent) in baselines {
            if let Some(slot) = self.flat_baselines.get_mut(usize::from(num)) {
                *slot = ent;
            }
        }
    }

    pub(super) fn set_client_slot(&mut self, slot_idx: usize, client: ServerClient) {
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

    pub(super) fn remove_client_slot(&mut self, slot_idx: usize) {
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

    pub(super) fn mark_client_zombie_in_index(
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

    pub(super) fn lookup_client_slot(&self, addr: SocketAddr, qport: u16) -> Option<usize> {
        let &idx = self.client_index.get(&(addr, qport))?;
        self.clients
            .get(idx)
            .and_then(Option::as_ref)
            .is_some_and(|c| {
                c.addr == addr && c.netchan.qport == qport && Self::is_live_client_state(c.state)
            })
            .then_some(idx)
    }

    pub(super) fn refresh_oob_cache(&mut self) {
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

    pub(super) const fn active_client_count(&self) -> usize {
        self.active_client_count
    }

    pub(super) const fn active_bot_count(&self) -> usize {
        self.active_bot_count
    }

    pub(super) const fn human_client_count(&self) -> usize {
        self.active_client_count
            .saturating_sub(self.active_bot_count)
    }

    pub(super) fn effective_max_clients(&self) -> usize {
        let cap = match self.mode {
            EtGoldServerMode::Classic => CLASSIC_MAX_CLIENTS,
            EtGoldServerMode::Native => NATIVE_MAX_CLIENTS,
        };
        self.config.max_clients.clamp(1, cap)
    }

    #[inline]
    pub(super) const fn native_bots_enabled(&self) -> bool {
        self.bot_engine.uses_native_runtime(self.mode)
    }

    /// Returns `true` when ETGold's built-in bot runtime owns a Classic `qagame` map and must
    /// mask `omnibot_enable 0` (and reject `G_BOT_ALLOCATE_CLIENT`) on the `qagame` side so
    /// C++ Omni-Bot never loads or competes for client slots.
    #[inline]
    pub(super) const fn masks_qagame_omnibot(&self) -> bool {
        matches!(self.mode, EtGoldServerMode::Classic) && self.native_bots_enabled()
    }

    #[inline]
    fn is_masked_omnibot_cvar(&self, name: &str) -> bool {
        self.masks_qagame_omnibot() && name.eq_ignore_ascii_case("omnibot_enable")
    }

    #[inline]
    fn vm_cvar_mod_count(&self, name: &str, raw_mod_count: u64) -> i32 {
        let base = raw_mod_count as i32;
        if name.eq_ignore_ascii_case("omnibot_enable") {
            base.wrapping_mul(2)
                .wrapping_add(i32::from(self.masks_qagame_omnibot()))
        } else {
            base
        }
    }
}

impl GameEngineBridge for ServerState {
    fn print(&mut self, text: &str) {
        if let Some(ref mut buf) = self.rcon_redirect
            && buf.len() < MAX_RCON_REDIRECT_BYTES
        {
            let remaining = MAX_RCON_REDIRECT_BYTES - buf.len();
            if text.len() <= remaining {
                buf.push_str(text);
            } else {
                let mut end = remaining;
                while end > 0 && !text.is_char_boundary(end) {
                    end -= 1;
                }
                buf.push_str(&text[..end]);
            }
        }
        let trimmed = text.trim_end_matches(['\r', '\n']);
        if !trimmed.is_empty() {
            tracing::info!(target: "qagame", "{trimmed}");
        }
    }

    fn error(&mut self, text: &str) {
        let msg = text.trim().to_owned();
        tracing::error!(target: "qagame", error = %msg, "fatal qagame G_ERROR");
        self.fatal_game_error = Some(msg);
    }

    fn milliseconds(&self) -> i32 {
        self.started_at.elapsed().as_millis().min(i32::MAX as u128) as i32
    }

    fn cvar_register(
        &mut self,
        name: &str,
        default_value: &str,
        flags: u32,
    ) -> (i32, i32, f32, i32, String) {
        let lower = name.to_ascii_lowercase();
        let cvar_flags = CvarFlags::from_bits_truncate(flags);
        let prev_flags = self.cvars.get(name).map(Cvar::flags);
        let prev_val = self.cvars.get_str(name).map(str::to_owned);
        // Preserve canonical casing (`P` stays `P`) and let `CvarRegistry::register` merge flags,
        // update `reset_value`, and apply any latched value.
        let _ = self.cvars.register(name, default_value, cvar_flags);
        let handle = if let Some(&h) = self.vm_cvar_index.get(&lower) {
            h
        } else {
            let h = (self.vm_cvar_handles.len() + 1) as i32;
            self.vm_cvar_handles.push(name.to_owned());
            self.vm_cvar_index.insert(lower, h);
            h
        };
        if self.is_masked_omnibot_cvar(name) {
            let mod_count = self.cvars.get(name).map_or(0, |cv| {
                self.vm_cvar_mod_count(name, cv.modification_count())
            });
            return (handle, mod_count, 0.0, 0, "0".to_owned());
        }
        if let Some(cv) = self.cvars.get(name) {
            let new_flags = cv.flags();
            let mod_count = self.vm_cvar_mod_count(name, cv.modification_count());
            let fval = cv.as_f32();
            let ival = cv.as_i32();
            let sval = cv.as_str().to_owned();
            if new_flags.intersects(CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO)
                && (prev_flags != Some(new_flags) || prev_val.as_deref() != Some(sval.as_str()))
            {
                self.sync_and_broadcast_info_configstrings(new_flags);
            } else if new_flags.contains(CvarFlags::SERVERINFO_NOUPDATE)
                && (prev_flags != Some(new_flags) || prev_val.as_deref() != Some(sval.as_str()))
            {
                let serverinfo = self.build_serverinfo().to_wire_string();
                self.world.set_configstring(0, &serverinfo);
                self.invalidate_oob_cache();
            }
            (handle, mod_count, fval, ival, sval)
        } else {
            let f = default_value.parse::<f32>().unwrap_or(0.0);
            let i = default_value.parse::<i32>().unwrap_or(f as i32);
            (handle, 0, f, i, default_value.to_owned())
        }
    }

    fn cvar_modification_count(&self, handle: i32) -> Option<i32> {
        let idx = usize::try_from(handle.checked_sub(1)?).ok()?;
        let name = self.vm_cvar_handles.get(idx)?;
        let cv = self.cvars.get(name)?;
        Some(self.vm_cvar_mod_count(name, cv.modification_count()))
    }

    fn cvar_update(&self, handle: i32) -> Option<(i32, f32, i32, String)> {
        let idx = usize::try_from(handle.checked_sub(1)?).ok()?;
        let name = self.vm_cvar_handles.get(idx)?;
        let cv = self.cvars.get(name)?;
        let mod_count = self.vm_cvar_mod_count(name, cv.modification_count());
        if self.is_masked_omnibot_cvar(name) {
            return Some((mod_count, 0.0, 0, "0".to_owned()));
        }
        Some((mod_count, cv.as_f32(), cv.as_i32(), cv.as_str().to_owned()))
    }

    fn cvar_set(&mut self, name: &str, value: &str) {
        // `Cvar_SetSafe` refuses `CVAR_PROTECTED`. The server's own secrets and security
        // settings are off limits too: a community map's `.script` can run `cvar rconPassword
        // set 1337` (`G_ScriptAction_Cvar` -> `trap_Cvar_Set`) and so take over rcon, or relax
        // `sv_pure` / downloads, on every server that hosts the map.
        let protected = self
            .cvars
            .get(name)
            .is_some_and(|cv| cv.flags().contains(CvarFlags::PROTECTED))
            || is_engine_security_cvar(name)
            || name.eq_ignore_ascii_case("bot_engine");
        if protected {
            tracing::warn!(cvar = name, "game module may not set protected cvar");
            return;
        }
        if self.masks_qagame_omnibot()
            && (name.eq_ignore_ascii_case("omnibot_enable")
                || name.eq_ignore_ascii_case("omnibot_playing"))
        {
            return;
        }
        let prev_val = self.cvars.get_str(name).map(str::to_owned);
        // Match ET:Legacy `G_CVAR_SET` (`Cvar_SetSafe` -> `Cvar_Set`): game modules drive their
        // own `CVAR_ROM` state cvars (e.g. `gamestate`, `omnibot_playing`, `g_restarted`,
        // `sv_mapname`, `voteFlags`, `P`) via `trap_Cvar_Set`, while engine-owned `CVAR_PROTECTED`,
        // `CVAR_INIT`, and core engine `ROM` cvars stay write-protected.
        let is_engine_locked = name.eq_ignore_ascii_case("mapname")
            || name.eq_ignore_ascii_case("sv_serverid")
            || name.eq_ignore_ascii_case("sv_cheats")
            || name.eq_ignore_ascii_case("version")
            || name.eq_ignore_ascii_case("protocol")
            || name.eq_ignore_ascii_case("//trap_GetValue")
            || self.cvars.get(name).is_some_and(|cv| {
                cv.flags()
                    .intersects(CvarFlags::PROTECTED | CvarFlags::INIT)
            });
        let allow_rom_write = !is_engine_locked
            && self
                .cvars
                .get(name)
                .is_some_and(|cv| cv.flags().contains(CvarFlags::ROM));
        let result = if allow_rom_write {
            self.cvars.force_set(name, value)
        } else {
            self.cvars.set(name, value)
        };
        if let Ok(cv) = result {
            let flags = cv.flags();
            let active_val = cv.value().to_owned();
            if prev_val.as_deref() != Some(active_val.as_str()) {
                self.sync_config_from_cvar(name, &active_val);
                if flags.intersects(CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO) {
                    self.sync_and_broadcast_info_configstrings(flags);
                } else if flags.contains(CvarFlags::SERVERINFO_NOUPDATE) {
                    let serverinfo = self.build_serverinfo().to_wire_string();
                    self.world.set_configstring(0, &serverinfo);
                }
            }
        }
    }

    fn cvar_integer(&self, name: &str) -> i32 {
        if self.is_masked_omnibot_cvar(name) {
            return 0;
        }
        self.cvars.get_i32(name).unwrap_or(0)
    }

    fn cvar_string(&self, name: &str) -> String {
        if self.is_masked_omnibot_cvar(name) {
            return "0".to_owned();
        }
        self.cvars.get_str(name).unwrap_or_default().to_owned()
    }

    fn cvar_latched_string(&self, name: &str) -> String {
        if self.is_masked_omnibot_cvar(name) {
            return "0".to_owned();
        }
        self.cvars
            .get(name)
            .map(|c| c.latched_value().unwrap_or_else(|| c.as_str()).to_owned())
            .unwrap_or_default()
    }

    fn argc(&self) -> usize {
        self.cmd_args.argc()
    }

    fn argv(&self, index: usize) -> String {
        self.cmd_args.argv(index).to_owned()
    }

    fn send_console_command(&mut self, exec_when: i32, text: &str) {
        const MAX_PENDING_CONSOLE_CMDS: usize = 4096;
        let pieces = split_console_commands(text);
        if exec_when == 1 {
            // `EXEC_INSERT`: prepend in reverse so pieces run ahead of queued commands.
            for piece in pieces.into_iter().rev() {
                if self.pending_console_cmds.len() >= MAX_PENDING_CONSOLE_CMDS {
                    break;
                }
                self.pending_console_cmds.push_front(piece);
            }
        } else {
            for piece in pieces {
                if self.pending_console_cmds.len() >= MAX_PENDING_CONSOLE_CMDS {
                    break;
                }
                self.pending_console_cmds.push_back(piece);
            }
        }
    }

    fn drop_client(&mut self, client_num: i32, reason: &str) {
        if let Ok(slot) = usize::try_from(client_num)
            && slot < self.clients.len()
        {
            self.pending_drops.push((slot, reason.to_owned()));
        }
    }

    fn send_server_command(&mut self, client_num: i32, text: &str) {
        if self.native_bots_enabled() {
            self.bot_observer_inbox
                .push_server_command(self.server_id, text, self.level_time_ms);
        }
        if client_num < 0 {
            for (slot_idx, slot) in self.clients.iter_mut().enumerate() {
                if let Some(client) = slot.as_mut()
                    && !client.is_bot
                    && matches!(
                        client.state,
                        ClientSlotState::Connected
                            | ClientSlotState::Primed
                            | ClientSlotState::Active
                    )
                    && let Err(reason) = client.queue_server_command(text)
                {
                    tracing::warn!(
                        client_num = slot_idx,
                        %reason,
                        "queuing client drop after server command overflow"
                    );
                    self.pending_drops.push((slot_idx, reason.to_owned()));
                }
            }
        } else if let Ok(slot_idx) = usize::try_from(client_num)
            && let Some(Some(client)) = self.clients.get_mut(slot_idx)
            && !client.is_bot
            && matches!(
                client.state,
                ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
            )
            && let Err(reason) = client.queue_server_command(text)
        {
            tracing::warn!(
                client_num = slot_idx,
                %reason,
                "queuing client drop after server command overflow"
            );
            self.pending_drops.push((slot_idx, reason.to_owned()));
        }
    }

    fn set_configstring(&mut self, index: u16, value: &str) {
        fn send_cs(state: &mut ServerState, text: &str) {
            for (slot_idx, slot) in state.clients.iter_mut().enumerate() {
                if let Some(client) = slot.as_mut()
                    && !client.is_bot
                    && client.gamestate_sent
                    && matches!(
                        client.state,
                        ClientSlotState::Connected
                            | ClientSlotState::Primed
                            | ClientSlotState::Active
                    )
                    && let Err(reason) = client.queue_server_command(text)
                {
                    tracing::warn!(
                        client_num = slot_idx,
                        %reason,
                        "queuing client drop after server command overflow"
                    );
                    state.pending_drops.push((slot_idx, reason.to_owned()));
                }
            }
        }
        if self.world.set_configstring(index, value) {
            if self.native_bots_enabled() {
                self.bot_observer_inbox.push_configstring(
                    self.server_id,
                    index,
                    value,
                    self.level_time_ms,
                );
            }
            let escaped = value.replace('"', "");
            let cmd = format!("cs {index} \"{escaped}\"");
            // `MAX_STRING_CHARS` is 1024; split oversized runtime configstrings via canonical
            // `bcs0`/`bcs1`/`bcs2` commands matching `SV_SendConfigstring` and `ServerCommandFilter`.
            const MAX_CS_CMD_BYTES: usize = 1000;
            const MAX_BCS_CHUNK_BYTES: usize = 960;
            if cmd.len() < MAX_CS_CMD_BYTES {
                send_cs(self, &cmd);
            } else {
                let mut chunks: Vec<&str> = Vec::new();
                let mut start = 0;
                while start < escaped.len() {
                    let mut end = (start + MAX_BCS_CHUNK_BYTES).min(escaped.len());
                    while end > start && !escaped.is_char_boundary(end) {
                        end -= 1;
                    }
                    if end == start {
                        // Single char larger than chunk budget (impossible here, defensive).
                        end = escaped[start..]
                            .chars()
                            .next()
                            .map_or(escaped.len(), |c| start + c.len_utf8());
                    }
                    chunks.push(&escaped[start..end]);
                    start = end;
                }
                if chunks.len() == 1 {
                    send_cs(self, &format!("bcs0 {index} \"{}\"", chunks[0]));
                    send_cs(self, &format!("bcs2 {index} \"\""));
                } else {
                    for (i, chunk) in chunks.iter().enumerate() {
                        let op = if i == 0 {
                            "bcs0"
                        } else if i + 1 == chunks.len() {
                            "bcs2"
                        } else {
                            "bcs1"
                        };
                        send_cs(self, &format!("{op} {index} \"{chunk}\""));
                    }
                }
            }
        }
    }

    fn get_configstring(&self, index: u16) -> String {
        self.world.get_configstring(index).to_owned()
    }

    fn get_userinfo(&self, client_num: i32) -> String {
        usize::try_from(client_num)
            .ok()
            .and_then(|idx| self.clients.get(idx))
            .and_then(|slot| slot.as_ref())
            .map(|c| c.userinfo.to_wire_string())
            .unwrap_or_default()
    }

    fn set_userinfo(&mut self, client_num: i32, value: &str) {
        if let Ok(idx) = usize::try_from(client_num)
            && let Some(Some(client)) = self.clients.get_mut(idx)
        {
            client.userinfo = InfoString::parse(value);
            client.etgold_info = parse_userinfo_etgold(&client.userinfo);
            self.invalidate_oob_cache();
        }
    }

    fn get_serverinfo(&self) -> String {
        self.world.get_configstring(0).to_owned()
    }

    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        self.world.collision().trace_world_and_entities(
            start,
            end,
            mins,
            maxs,
            pass_entity_num,
            content_mask,
            capsule,
        )
    }

    fn point_contents(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        self.world
            .collision()
            .point_contents_world_and_entities(point, pass_entity_num)
    }

    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
        self.world.collision().in_pvs(p1, p2)
    }

    fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
        self.world.collision().in_pvs_ignore_portals(p1, p2)
    }

    fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool) {
        self.world
            .collision_mut()
            .adjust_area_portal_state(area1, area2, open);
    }

    fn areas_connected(&self, area1: i32, area2: i32) -> bool {
        self.world.collision().areas_connected(area1, area2)
    }

    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
        self.world
            .collision()
            .entities_in_box(mins, maxs, max_count)
    }

    fn get_usercmd(&self, client_num: i32) -> UserCmd {
        usize::try_from(client_num)
            .ok()
            .and_then(|idx| self.clients.get(idx))
            .and_then(|slot| slot.as_ref())
            .map(|c| c.last_usercmd)
            .unwrap_or_default()
    }

    fn bot_allocate_client(&mut self, client_num: i32) -> i32 {
        if self.masks_qagame_omnibot() {
            return -1;
        }
        let max_clients = self.effective_max_clients().min(self.clients.len());
        if max_clients == 0 {
            return -1;
        }
        let is_free = |slot: &Option<ServerClient>| {
            slot.as_ref()
                .is_none_or(|c| c.state == ClientSlotState::Free)
        };
        // Match ET:Legacy `SV_BotAllocateClient(int clientNum)`:
        // - `clientNum > 0`: allocate that specific slot if in bounds and free.
        // - `clientNum <= 0`: allocate the first free non-private slot (skipping slot 0 on
        //   listen servers where `dedicated == 0`, matching Wolfenstein's host-slot reservation).
        let slot_idx = if client_num > 0 {
            let Ok(idx) = usize::try_from(client_num) else {
                return -1;
            };
            if idx >= max_clients || !is_free(&self.clients[idx]) {
                return -1;
            }
            idx
        } else {
            let base_slot = usize::from(self.config.dedicated == 0);
            let min_slot = base_slot.max(self.config.sv_private_clients.min(max_clients));
            let Some(idx) = (min_slot..max_clients).find(|&i| is_free(&self.clients[i])) else {
                return -1;
            };
            idx
        };
        let mut client = ServerClient::new_bot(slot_idx, InfoString::new(), Instant::now());
        client.update_profile_for_mode(self.mode);
        client.timing_guard.reset_for_active(self.level_time_ms);
        self.set_client_slot(slot_idx, client);
        slot_idx as i32
    }

    fn bot_free_client(&mut self, client_num: i32) {
        let Ok(slot_idx) = usize::try_from(client_num) else {
            return;
        };
        if self
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .is_some_and(|c| c.is_bot)
        {
            self.remove_client_slot(slot_idx);
        }
    }

    fn bot_user_command(&mut self, client_num: i32, cmd: UserCmd) -> bool {
        let max_clients = self.effective_max_clients().min(self.clients.len());
        let Ok(slot_idx) = usize::try_from(client_num) else {
            return false;
        };
        if slot_idx >= max_clients {
            return false;
        }
        let Some(client) = self.clients[slot_idx].as_mut() else {
            return false;
        };
        client.last_usercmd = cmd;
        client.last_raw_usercmd_time = cmd.server_time;
        client.state == ClientSlotState::Active
    }

    fn bot_command_target_ready(&self, client_num: i32) -> bool {
        let max_clients = self.effective_max_clients().min(self.clients.len());
        let Ok(slot_idx) = usize::try_from(client_num) else {
            return false;
        };
        if slot_idx >= max_clients {
            return false;
        }
        self.clients[slot_idx]
            .as_ref()
            .is_some_and(|c| matches!(c.state, ClientSlotState::Active | ClientSlotState::Primed))
    }

    fn replace_cmd_args(&mut self, args: CmdArgs) -> CmdArgs {
        std::mem::replace(&mut self.cmd_args, args)
    }

    fn next_entity_token(&mut self) -> Option<String> {
        self.world.next_entity_token()
    }

    fn fs_get_file_list(&self, dir: &str, ext: &str) -> Vec<String> {
        self.fs_get_file_list_impl(dir, ext)
    }

    fn fs_open_read(&mut self, path: &str) -> Option<(i32, i32)> {
        self.fs_open_read_impl(path)
    }

    fn fs_open_write(&mut self, path: &str, append: bool, sync: bool) -> Option<i32> {
        self.fs_open_write_impl(path, append, sync)
    }

    fn fs_read(&mut self, handle: i32, len: usize) -> Vec<u8> {
        self.fs_read_impl(handle, len)
    }

    fn fs_write(&mut self, handle: i32, data: &[u8]) -> usize {
        self.fs_write_impl(handle, data)
    }

    fn fs_rename(&mut self, from: &str, to: &str) -> bool {
        self.fs_rename_impl(from, to)
    }

    fn fs_seek(&mut self, handle: i32, offset: i64, origin: i32) -> i32 {
        self.fs_seek_impl(handle, offset, origin)
    }

    fn fs_tell(&mut self, handle: i32) -> i32 {
        self.fs_tell_impl(handle)
    }

    fn fs_close(&mut self, handle: i32) {
        self.fs_close_impl(handle);
    }

    fn set_brush_model(&mut self, _entity_num: i32, model_name: &str) -> Option<(i32, Vec3, Vec3)> {
        let idx = model_name.strip_prefix('*')?.parse::<usize>().ok()?;
        let (mins, maxs) = self.world.collision().inline_model_bounds(idx)?;
        Some((idx as i32, mins, maxs))
    }

    fn link_entity(&mut self, entity: LinkedEntity) {
        self.world.collision_mut().link_entity(entity);
    }

    fn unlink_entity(&mut self, entity_num: i32) {
        self.world.collision_mut().unlink_entity(entity_num);
    }

    fn register_tag(&mut self, filename: &str) -> i32 {
        let trimmed = filename.trim();
        if trimmed.is_empty() {
            return 0;
        }
        if let Some(pos) = self
            .tag_files
            .iter()
            .position(|tf| tf.filename.eq_ignore_ascii_case(trimmed))
        {
            return (pos + 1) as i32;
        }
        if self.tag_files.len() >= MAX_TAG_FILES {
            tracing::warn!(filename = trimmed, "MAX_TAG_FILES reached");
            return 0;
        }
        let Ok(bytes) = self.vfs.read_bytes(trimmed) else {
            tracing::debug!(
                filename = trimmed,
                "G_REGISTERTAG: .tag file not found in VFS"
            );
            return 0;
        };
        let Some(tags) = parse_tag_file(&bytes) else {
            tracing::warn!(filename = trimmed, "G_REGISTERTAG: invalid TAG3 file");
            return 0;
        };
        self.tag_files.push(LoadedTagFile {
            filename: trimmed.to_owned(),
            tags,
        });
        self.tag_files.len() as i32
    }

    fn get_tag(
        &self,
        _client_num: i32,
        tag_file_num: i32,
        tag_name: &str,
    ) -> Option<([f32; 3], [[f32; 3]; 3])> {
        let idx = usize::try_from(tag_file_num.checked_sub(1)?).ok()?;
        let tf = self.tag_files.get(idx)?;
        tf.tags
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(tag_name))
            .map(|t| (t.origin, t.axis))
    }

    fn register_sound(&mut self, sample: &str, _compressed: bool) -> i32 {
        let trimmed = sample.trim();
        if trimmed.is_empty() {
            return 0;
        }
        if let Some(pos) = self
            .sounds
            .iter()
            .position(|s| s.name.eq_ignore_ascii_case(trimmed))
        {
            return (pos + 1) as i32;
        }
        if self.sounds.len() >= MAX_REGISTERED_SOUNDS {
            tracing::warn!(sample = trimmed, "MAX_REGISTERED_SOUNDS reached");
            return 0;
        }

        let read_sound = |path: &str| -> Option<Vec<u8>> {
            self.resolve_home_file_path(path)
                .filter(|p| p.is_file())
                .and_then(|p| fs::read(p).ok())
                .or_else(|| self.vfs.read_bytes(path).ok())
                .or_else(|| self.vfs.read_discoverable_bytes(path).ok())
        };
        let bytes = read_sound(trimmed).or_else(|| {
            if trimmed.to_ascii_lowercase().ends_with(".wav") {
                None
            } else {
                read_sound(&format!("{trimmed}.wav"))
            }
        });
        let length_ms = bytes
            .as_deref()
            .and_then(parse_wav_duration_ms)
            .unwrap_or(0);
        self.sounds.push(RegisteredSound {
            name: trimmed.to_owned(),
            length_ms,
        });
        self.sounds.len() as i32
    }

    fn get_sound_length(&self, sfx_handle: i32) -> i32 {
        let Some(idx) = sfx_handle
            .checked_sub(1)
            .and_then(|v| usize::try_from(v).ok())
        else {
            return 0;
        };
        self.sounds.get(idx).map_or(0, |s| s.length_ms)
    }

    fn cvar_set_description(&mut self, name: &str, description: &str) {
        if name == TERRITORY_HOST_EVENT_KEY {
            self.pending_territory_host_events
                .push(description.to_owned());
        }
    }

    fn vm_ext_get_value(&self, key: &str) -> Option<String> {
        if let Some(cid_str) = key.strip_prefix(TERRITORY_CLIENT_SYNC_PREFIX) {
            return cid_str
                .parse::<i32>()
                .ok()
                .and_then(|cid| self.territory_client_sync.get(&cid))
                .map(|sync| sync.encode());
        }
        <dyn GameEngineBridge>::default_vm_ext_get_value(key)
    }

    fn territory_client_sync(&self, client_num: i32) -> Option<TerritoryClientSync> {
        self.territory_client_sync.get(&client_num).copied()
    }

    fn take_dirty_territory_client_syncs(
        &mut self,
        out: &mut Vec<(i32, TerritoryClientSync)>,
    ) -> bool {
        out.clear();
        for cid in self.territory_client_sync_dirty.drain(..) {
            if let Some(&sync) = self.territory_client_sync.get(&cid) {
                out.push((cid, sync));
            }
        }
        true
    }

    fn egw_max_clients(&self) -> Option<usize> {
        self.egw_max_clients
    }

    fn collision_world(&self) -> &dyn CollisionWorld {
        self.world.collision()
    }

    fn fatal_error(&self) -> Option<&str> {
        self.fatal_game_error.as_deref()
    }

    fn pb_stat_report(&mut self, client_num: i32, category: &str, values: &str) {
        if self.pending_pb_stat_reports.len() < crate::punkbuster::MAX_PB_STAT_REPORTS {
            self.pending_pb_stat_reports
                .push(crate::punkbuster::PbStatReport {
                    client_num,
                    category: category.to_owned(),
                    values: values.to_owned(),
                });
        }
    }
}

/// Engine-owned secrets and security settings a game module (or the map scripts it runs) may
/// never change through `trap_Cvar_Set`.
fn is_engine_security_cvar(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "rconPassword",
        "sv_privatePassword",
        "sv_pure",
        "sv_allowDownload",
    ];
    NAMES.iter().any(|n| n.eq_ignore_ascii_case(name))
        || name.to_ascii_lowercase().starts_with("sv_www")
}
