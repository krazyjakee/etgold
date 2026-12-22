use std::time::Instant;

use etgold_bsp::{EgwHeightfieldTileData, EgwManifest};
use etgold_cvar::CvarFlags;
use etgold_net::{EtGoldServerMode, SNAPFLAG_SERVERCOUNT};
use etgold_physics::{CollisionWorld, EgwCollisionWorld, EgwHeightfieldData, IbspCollisionWorld};

use super::engine_bridge::ServerState;
use super::io_helpers::{arena_timelimit_minutes, bsp_entity_lump_slice};
use crate::bots::{BOT_STATUS_PING_MS, load_or_bake_navmesh_from_vfs};
use crate::client::ClientSlotState;
use crate::config::{
    CLASSIC_MAX_CLIENTS, CLASSIC_MAX_GENTITIES, MapDescriptor, NATIVE_MAX_CLIENTS,
    NATIVE_MAX_GENTITIES,
};
use crate::error::ServerError;
use crate::game_abi::GameEngineBridge;
use crate::map_load_cache::{PreloadedMapPayload, load_map_payload_once};
use crate::pure::PureManifest;
use crate::vehicles::{LoadedVehicleDefs, parse_vehicle_spawns};
use crate::world_bounds::WorldBoundsPolicy;

fn decode_egw_heightfield_tile(
    vfs: &etgold_vfs::Vfs,
    tile: &etgold_bsp::EgwHeightfieldTile,
) -> Result<EgwHeightfieldData, ServerError> {
    let bytes = vfs
        .read_bytes(&tile.height_path)
        .or_else(|_| vfs.read_discoverable_bytes(&tile.height_path))?;
    let decoded = EgwHeightfieldTileData::decode_ehf(&bytes)
        .map_err(|err| ServerError::Config(err.to_string()))?;
    let mut hf_data = EgwHeightfieldData::new(tile.clone(), decoded);
    let cutout_path = etgold_bsp::EgwHeightfieldCutoutMask::vfs_path_for_tile(&tile.height_path);
    if let Ok(cutout_bytes) = vfs
        .read_bytes(&cutout_path)
        .or_else(|_| vfs.read_discoverable_bytes(&cutout_path))
    {
        hf_data = hf_data.with_ecm1_cutout(&cutout_bytes);
    }
    Ok(hf_data)
}

fn decode_egw_heightfield_tiles_parallel(
    vfs: &etgold_vfs::Vfs,
    tiles: &[etgold_bsp::EgwHeightfieldTile],
) -> Result<Vec<EgwHeightfieldData>, ServerError> {
    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .min(8)
        .min(tiles.len());
    if workers <= 1 {
        return tiles
            .iter()
            .map(|tile| decode_egw_heightfield_tile(vfs, tile))
            .collect();
    }
    let chunk_size = tiles.len().div_ceil(workers);
    let chunks: Vec<Result<Vec<EgwHeightfieldData>, ServerError>> = std::thread::scope(|scope| {
        let handles: Vec<_> = tiles
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|tile| decode_egw_heightfield_tile(vfs, tile))
                        .collect::<Result<Vec<_>, _>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle.join().unwrap_or_else(|_| {
                    Err(ServerError::Config(
                        "heightfield tile decode worker panicked".to_owned(),
                    ))
                })
            })
            .collect()
    });
    let mut out = Vec::with_capacity(tiles.len());
    for chunk in chunks {
        out.extend(chunk?);
    }
    Ok(out)
}

impl super::DedicatedServer {
    /// Native objective maps have no qagame script to set the round clock. Use the
    /// arena packaged by the modkit unless the operator supplied a limit (including 0).
    fn apply_arena_timelimit(&mut self, map: &str, manifest: Option<&EgwManifest>) {
        if std::mem::take(&mut self.arena_timelimit) {
            self.state.cvars.remove("timelimit");
        }
        if self.state.cvars.get("timelimit").is_some()
            || manifest.is_none_or(|m| !m.territories.is_empty())
        {
            return;
        }
        let Some(stem) = etgold_vfs::sanitize_map_stem(map) else {
            return;
        };
        let path = format!("scripts/{stem}.arena");
        if let Ok(bytes) = self.state.vfs.read_discoverable_bytes(&path)
            && let Some(minutes) = arena_timelimit_minutes(&bytes, &stem)
            && self
                .state
                .cvars
                .register_i32("timelimit", minutes, CvarFlags::SERVERINFO)
                .is_ok()
        {
            self.arena_timelimit = true;
            tracing::info!(map, minutes, "using arena round time limit");
        }
    }

    fn build_map_descriptor(
        &mut self,
        name: &str,
        is_egw_world: bool,
        uses_vehicles: bool,
    ) -> MapDescriptor {
        let cvars = &mut self.state.cvars;
        cvars.apply_latched_cvar("sv_maxclients");
        cvars.apply_latched_cvar("g_gametype");
        let max_clients = cvars
            .get("sv_maxclients")
            .map_or(self.state.config.max_clients, |c| {
                usize::try_from(c.as_i32()).unwrap_or(1)
            })
            .clamp(1, NATIVE_MAX_CLIENTS);
        let gametype = cvars
            .get("g_gametype")
            .map_or(self.state.config.gametype, |c| c.as_i32());
        let mut desc = MapDescriptor {
            name: name.to_owned(),
            is_egw_world,
            max_clients,
            max_entities: CLASSIC_MAX_GENTITIES,
            gametype,
            uses_vehicles,
        };
        if self.client_hosted || desc.required_mode() == EtGoldServerMode::Native {
            desc.max_entities = NATIVE_MAX_GENTITIES;
        }
        desc
    }

    /// Describe `name` for a map change (`map` command or startup `+map`), auto-detecting
    /// ETGold World (`.egw`) maps and `vehicle_spawn` entities in both `.egw` and `.bsp` maps.
    ///
    /// As in ET, the latched `sv_maxclients` and `g_gametype` take effect on the map change, so
    /// `set sv_maxclients 128; map oasis` enters Native mode and a later `set sv_maxclients 32;
    /// map oasis` returns to Classic. An ETGold World (`maps/<name>.egw`) or any map containing
    /// `vehicle_spawn` entities is always Native.
    pub fn map_descriptor(&mut self, name: &str) -> MapDescriptor {
        let egw_path = format!("maps/{name}.egw");
        let is_egw_world = self.state.vfs.exists_discoverable(&egw_path);
        let uses_vehicles = if is_egw_world {
            self.state
                .vfs
                .read_discoverable_bytes(&egw_path)
                .ok()
                .and_then(|bytes| {
                    let text = etgold_vfs::decode_et_text(&bytes);
                    EgwManifest::parse(&text).ok()
                })
                .is_some_and(|manifest| !parse_vehicle_spawns(&manifest.entity_string).is_empty())
        } else {
            let bsp_path = format!("maps/{name}.bsp");
            self.state
                .vfs
                .read_discoverable_bytes(&bsp_path)
                .ok()
                .and_then(|bytes| {
                    let lump = bsp_entity_lump_slice(&bytes)?;
                    let entity_text = etgold_vfs::decode_et_text(lump);
                    Some(!parse_vehicle_spawns(&entity_text).is_empty())
                })
                .unwrap_or(false)
        };
        self.build_map_descriptor(name, is_egw_world, uses_vehicles)
    }

    /// Load a map by name from VFS in a single pass: reads and decompresses the `.egw` or
    /// `.bsp` archive once via [`load_map_payload_once`], derives the [`MapDescriptor`] (applying
    /// latched `sv_maxclients` / `g_gametype` and auto-detecting ETGold World / `vehicle_spawn`
    /// entities), and initializes the collision world and game module.
    pub fn load_map_by_name(&mut self, name: &str) -> Result<(), ServerError> {
        self.state.vfs.clear_referenced_paks();
        let payload = load_map_payload_once(&self.state.vfs, name)?;
        let desc = self.build_map_descriptor(name, payload.is_egw_world(), payload.has_vehicles());
        self.load_map_with_preloaded(&desc, payload)
    }

    /// Load a map from the VFS by [`MapDescriptor`] (resolving ETGold World `.egw` when
    /// `descriptor.is_egw_world` or `maps/<name>.egw` is present, otherwise IBSP v47 `.bsp`),
    /// decide Classic vs Native mode, disconnect legacy clients on Classic -> Native
    /// transitions, and initialize the game module.
    pub fn load_map_from_vfs(&mut self, descriptor: &MapDescriptor) -> Result<(), ServerError> {
        let egw_path = format!("maps/{}.egw", descriptor.name);
        if descriptor.is_egw_world && !self.state.vfs.exists_discoverable(&egw_path) {
            return Err(ServerError::MapNotFound(descriptor.name.clone()));
        }
        self.state.vfs.clear_referenced_paks();
        let payload = load_map_payload_once(&self.state.vfs, &descriptor.name)?;
        self.load_map_with_preloaded(descriptor, payload)
    }

    /// Initialize a map from an already-read [`PreloadedMapPayload`] without re-reading or
    /// re-decompressing the map archive from VFS.
    pub fn load_map_with_preloaded(
        &mut self,
        descriptor: &MapDescriptor,
        payload: PreloadedMapPayload,
    ) -> Result<(), ServerError> {
        match payload {
            PreloadedMapPayload::Egw {
                manifest,
                has_vehicles,
                ..
            } => {
                let tile_data =
                    decode_egw_heightfield_tiles_parallel(&self.state.vfs, &manifest.tiles)?;
                let world = EgwCollisionWorld::from_manifest(&manifest, tile_data);
                let mut egw_desc = descriptor.clone();
                egw_desc.is_egw_world = true;
                egw_desc.uses_vehicles = egw_desc.uses_vehicles || has_vehicles;
                egw_desc.max_entities = egw_desc.max_entities.max(NATIVE_MAX_GENTITIES);
                self.load_map_with_world_inner(&egw_desc, Box::new(world), Some(&manifest))
            }
            PreloadedMapPayload::Bsp {
                bsp,
                raw_entities,
                has_vehicles,
                ..
            } => {
                let world = IbspCollisionWorld::from_bsp(&bsp, raw_entities);
                if has_vehicles && !descriptor.uses_vehicles {
                    let mut bsp_desc = descriptor.clone();
                    bsp_desc.uses_vehicles = true;
                    bsp_desc.max_entities = bsp_desc.max_entities.max(NATIVE_MAX_GENTITIES);
                    return self.load_map_with_world(&bsp_desc, Box::new(world));
                }
                self.load_map_with_world(descriptor, Box::new(world))
            }
        }
    }

    /// Load a map using an explicit [`CollisionWorld`] (useful for unit/integration tests and
    /// future ETGold World `.egw` loaders), enforcing mode-gating transitions and
    /// automatically selecting the Classic or Native [`GameHost`] for the map.
    pub fn load_map_with_world(
        &mut self,
        descriptor: &MapDescriptor,
        collision: Box<dyn CollisionWorld>,
    ) -> Result<(), ServerError> {
        self.load_map_with_world_inner(descriptor, collision, None)
    }

    fn load_map_with_world_inner(
        &mut self,
        descriptor: &MapDescriptor,
        collision: Box<dyn CollisionWorld>,
        egw_manifest: Option<&EgwManifest>,
    ) -> Result<(), ServerError> {
        let now = Instant::now();
        let prev_mode = self.state.mode;
        let prev_native_bots = self.native_bots_enabled();
        let next_mode = descriptor.required_mode();
        let next_native_bots = self.state.bot_engine.uses_native_runtime(next_mode);

        // Shut down previous map cleanly in the currently active game host.
        if self.game_initialized {
            self.xpsave_checkpoint_all_live_clients();
            self.hosts.active_mut().shutdown(false, &mut self.state);
            self.game_initialized = false;
        }
        // Flush and close any file handles left open by the previous game host.
        let open_handles: Vec<i32> = self.state.open_files.keys().copied().collect();
        for handle in open_handles {
            self.state.fs_close(handle);
        }

        // Never carry bot slots across a native <-> Omni-Bot engine ownership boundary so
        // `BotRuntime` and `qagame`'s Omni-Bot never inherit each other's client slots.
        if prev_native_bots != next_native_bots {
            let bot_slots: Vec<usize> = self
                .state
                .clients
                .iter()
                .enumerate()
                .filter_map(|(idx, slot)| slot.as_ref().is_some_and(|c| c.is_bot).then_some(idx))
                .collect();
            for slot_idx in bot_slots {
                self.bot_runtime.on_bot_removed(slot_idx);
                self.state.remove_client_slot(slot_idx);
            }
        }

        // Prevent cross-map evidence clip contamination, clear any active vote, and
        // reset any active territory mode engine.
        self.demo_buffer.clear();
        self.callvote.reset(&mut self.state);
        self.territory_engine = None;
        self.territory_manifest = None;
        self.territory_last_input.clear();
        self.territory_selected_spawns.clear();
        self.territory_intermission = false;
        self.territory_match_started = false;
        self.territory_intermission_ready.clear();
        self.standalone_fireteams.clear();
        self.fireteam_opted_out.clear();
        self.last_auto_squad_ms = 0;
        self.state.clear_territory_client_syncs();
        self.state.pending_territory_host_events.clear();
        self.world_bounds.set_policy(None);

        // Classic -> Native transition: disconnect every connected legacy or
        // Native-incompatible client with a reliable `disconnect "<message>"` command BEFORE
        // switching map state (so the packet is still encoded with their Classic profile).
        if prev_mode == EtGoldServerMode::Classic && next_mode == EtGoldServerMode::Native {
            let reason = self.state.effective_etgold_message.clone();
            let min_ver = self.state.config.etgold_min_version;
            let to_drop: Vec<usize> = self
                .state
                .clients
                .iter()
                .enumerate()
                .filter_map(|(idx, slot)| {
                    let c = slot.as_ref()?;
                    (!c.is_bot
                        && ServerState::is_live_client_state(c.state)
                        && !c.is_native_compatible(min_ver))
                    .then_some(idx)
                })
                .collect();
            for slot_idx in to_drop {
                let addr = self.state.clients[slot_idx].as_ref().map(|c| c.addr);
                if self.drop_client_slot(slot_idx, &reason, now) {
                    tracing::info!(
                        client_num = slot_idx,
                        ?addr,
                        map = %descriptor.name,
                        "dropped legacy/incompatible client on Classic -> Native map change"
                    );
                }
            }
        }

        self.restart_time_ms = None;
        self.last_restart_frame = None;
        self.state.mode = next_mode;
        self.hosts.active = next_mode;
        self.state.server_id = self.state.server_id.wrapping_add(1).max(1);
        self.state.snap_flag_server_bit ^= SNAPFLAG_SERVERCOUNT;
        self.state.checksum_feed = self
            .state
            .checksum_feed
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223)
            ^ self.state.server_id;
        self.state.level_time_ms = 100;
        self.state.fatal_game_error = None;
        self.state.tag_files.clear();
        self.state.sounds.clear();
        self.state.flat_baselines.clear();
        self.state.flat_baselines_raw.clear();
        self.state.world.replace_map(&descriptor.name, collision);
        let bounds_entity_string = egw_manifest
            .map(|m| m.entity_string.as_str())
            .unwrap_or_else(|| self.state.world.collision().entity_string());
        self.world_bounds
            .set_policy(WorldBoundsPolicy::from_entity_string(bounds_entity_string));

        // Resize client table for the new map's max_clients. When transitioning from a larger
        // Native slot table to a smaller Classic table, disconnect and truncate slots >= target
        // BEFORE initializing the next host so `qagame` never receives an OOB client slot.
        let target_slots = descriptor.max_clients.clamp(
            1,
            match next_mode {
                EtGoldServerMode::Classic => CLASSIC_MAX_CLIENTS,
                EtGoldServerMode::Native => NATIVE_MAX_CLIENTS,
            },
        );
        self.state.config.max_clients = target_slots;
        self.state.scenario = egw_manifest.and_then(etgold_bsp::scenario::Definition::load);
        self.state.egw_max_clients = descriptor.is_egw_world.then_some(target_slots);
        self.state.config.max_entities = descriptor.max_entities;
        self.state.config.gametype = descriptor.gametype;
        if self.state.clients.len() > target_slots {
            for slot_idx in target_slots..self.state.clients.len() {
                let _ = self.drop_client_slot(
                    slot_idx,
                    "Server switched to a map with fewer player slots",
                    now,
                );
                self.state.remove_client_slot(slot_idx);
            }
            self.state.clients.truncate(target_slots);
        } else if self.state.clients.len() < target_slots {
            self.state.clients.resize_with(target_slots, || None);
        }
        let oob_bot_slots: Vec<usize> = self
            .bot_runtime
            .manager
            .agents()
            .filter(|a| a.client_num >= target_slots)
            .map(|a| a.client_num)
            .collect();
        for slot_idx in oob_bot_slots {
            self.bot_runtime.on_bot_removed(slot_idx);
        }

        self.apply_arena_timelimit(&descriptor.name, egw_manifest);
        // Refresh `sv_pure` manifest with the new `checksum_feed` and map scope.
        self.state.pure_manifest = PureManifest::from_vfs(
            &mut self.state.vfs,
            self.state.checksum_feed,
            Some(&descriptor.name),
        );
        self.state.sync_info_configstrings();
        let _ = self.state.cvars.force_set("mapname", &descriptor.name);
        if self.state.cvars.get("sv_mapname").is_some() {
            let _ = self.state.cvars.force_set("sv_mapname", &descriptor.name);
        }
        // sv_ccmds.c:SV_Map_f: a new map starts from `GS_INITIALIZE` (the game turns it into
        // `GS_WARMUP`), never from the previous map's playing or intermission state.
        let _ = self.state.cvars.force_set("gamestate", "-1");
        let _ = self
            .state
            .cvars
            .force_set("sv_serverid", &self.state.server_id.to_string());

        // Reset remaining connected (ETGold or Classic) clients for the new map gamestate and
        // switch their wire `ProtocolProfile` in lockstep with the new map's mode.
        let mut surviving_slots = Vec::new();
        for (slot_idx, slot) in self.state.clients.iter_mut().enumerate() {
            if let Some(client) = slot.as_mut()
                && ServerState::is_live_client_state(client.state)
            {
                let is_bot = client.is_bot;
                client.reset_for_map_change();
                client.update_profile_for_mode(next_mode);
                if is_bot {
                    client.state = ClientSlotState::Active;
                    client.gamestate_sent = true;
                    client.pure_verified = true;
                    client.ping_ms = BOT_STATUS_PING_MS;
                } else {
                    client.pure_verified = !self.state.config.sv_pure;
                }
                surviving_slots.push((slot_idx, is_bot));
            }
        }

        self.init_vehicle_defs_and_host(egw_manifest, false)?;
        // Standard idTech3 / ET:Legacy `SV_SpawnServer` settle frames (+100 ms x 3) so deferred
        // map entity spawns (`FinishSpawningItem`, `G_FindTeams`, `func_constructible`) complete
        // before publishing referenced paks and re-attaching surviving clients.
        for _ in 0..3 {
            self.state.level_time_ms = self.state.level_time_ms.saturating_add(100);
            self.hosts
                .active_mut()
                .run_frame(self.state.level_time_ms, &mut self.state)?;
        }
        // Populate static entity baselines (`SV_CreateBaseline`) after map-load settle frames.
        let baseline_entities = self.hosts.active().snapshot_entities();
        self.state.world.populate_baselines(&baseline_entities);
        self.state.rebuild_flat_baselines();
        self.state
            .pure_manifest
            .refresh_referenced_from_vfs(&self.state.vfs);
        self.state.sync_info_configstrings();
        self.init_territory_engine_if_applicable(egw_manifest, &descriptor.name);
        if self.native_bots_enabled() {
            let navmesh = load_or_bake_navmesh_from_vfs(
                &self.state.vfs,
                &self.state.config.fs_homepath,
                &descriptor.name,
            );
            if let Some(ref nav) = navmesh {
                tracing::info!(
                    map = %descriptor.name,
                    polys = nav.total_polys(),
                    offmesh = nav.offmesh_links.len(),
                    "loaded ENAV1 navmesh for native bot AI"
                );
            }
            self.state.world.set_navmesh(navmesh);
            let bot_entity_string = egw_manifest
                .map(|m| m.entity_string.as_str())
                .unwrap_or_else(|| self.state.world.collision().entity_string());
            self.bot_runtime.on_map_change_with_world(
                &descriptor.name,
                bot_entity_string,
                descriptor.gametype,
                self.territory_engine.is_some(),
                &self.state.vfs,
                Some(self.state.world.collision()),
            );
            self.sync_omnibot_compat_config();
        } else {
            self.state.world.set_navmesh(None);
            self.bot_runtime.reset_for_classic_map();
        }

        // Re-register surviving clients with the newly initialized game host (matching
        // `SV_SpawnServer` `GAME_CLIENT_CONNECT(..., firstTime = false)`), calibrate their timing
        // guards to the settled `level_time_ms`, and send the new map's gamestate.
        let settled_time_ms = self.state.level_time_ms;
        for (slot_idx, is_bot) in surviving_slots {
            if let Some(client) = self.state.clients[slot_idx].as_mut() {
                client.timing_guard.reset_for_active(settled_time_ms);
            }
            let first_time = is_bot && prev_mode != next_mode;
            match self.hosts.active_mut().client_connect(
                slot_idx as i32,
                first_time,
                is_bot,
                &mut self.state,
            ) {
                Ok(None) => {
                    if is_bot {
                        self.seed_initial_territory_sync_for_client(slot_idx);
                        let _ = self
                            .hosts
                            .active_mut()
                            .client_begin(slot_idx as i32, &mut self.state);
                        if self.native_bots_enabled() {
                            self.sync_bot_team_and_class(slot_idx, now);
                        }
                    } else {
                        self.send_gamestate_to_client(slot_idx, now);
                    }
                }
                Ok(Some(reason)) => {
                    let _ = self.drop_client_slot(slot_idx, &reason, now);
                }
                Err(err) => {
                    tracing::warn!(
                        client_num = slot_idx,
                        %err,
                        "GAME_CLIENT_CONNECT failed for surviving client after map change"
                    );
                    let reason = format!("Reconnect failed on map change: {err}");
                    let _ = self.drop_client_slot(slot_idx, &reason, now);
                }
            }
        }

        self.sync_native_serverinfo_status();
        self.master.request_immediate_heartbeat();

        tracing::info!(
            map = %descriptor.name,
            mode = %self.state.mode,
            server_id = self.state.server_id,
            max_clients = self.state.effective_max_clients(),
            "loaded map"
        );
        Ok(())
    }
    /// Discover and publish active data-driven vehicle definitions from VFS for Native maps
    /// before `GAME_INIT` so `NativeVehicleGameHost` and clients receive identical IDs, paths,
    /// hashes, and `sv_pure` referenced paks, then run `GAME_INIT` with coalesced info broadcasts.
    fn init_vehicle_defs_and_host(
        &mut self,
        egw_manifest: Option<&EgwManifest>,
        restart: bool,
    ) -> Result<(), ServerError> {
        if self.state.mode == EtGoldServerMode::Native {
            let loaded_defs = LoadedVehicleDefs::load_from_vfs(&self.state.vfs);
            let mut cs_updates = Vec::new();
            {
                let vehicle_ent_str = egw_manifest
                    .or(self.territory_manifest.as_ref())
                    .map(|m| m.entity_string.as_str())
                    .unwrap_or_else(|| self.state.world.collision().entity_string());
                loaded_defs.publish_configstrings(vehicle_ent_str, |idx, val| {
                    cs_updates.push((idx, val.to_owned()));
                });
            }
            for (idx, val) in cs_updates {
                self.state.set_configstring(idx, &val);
            }
            self.state.vehicle_defs = loaded_defs;
        } else {
            self.state.vehicle_defs = LoadedVehicleDefs::with_builtins();
        }

        self.state.info_broadcast_coalescer.begin_batch();
        let init_res = self.hosts.active_mut().init(
            self.state.level_time_ms,
            self.state.checksum_feed,
            restart,
            &mut self.state,
        );
        let pending_info = self.state.info_broadcast_coalescer.end_batch();
        if !pending_info.is_empty() {
            self.state.flush_info_configstrings(pending_info);
        }
        init_res?;
        self.game_initialized = true;
        Ok(())
    }

    pub(super) fn perform_map_restart(&mut self, now: Instant) -> Result<(), ServerError> {
        if !self.game_initialized {
            return Ok(());
        }
        self.last_restart_frame = Some(self.frame_count);
        tracing::info!(
            map = %self.state.world.map_name,
            level_time = self.state.level_time_ms,
            gamestate = self.state.cvars.get_i32("gamestate").unwrap_or(-1),
            "restarting map in place (map_restart)"
        );
        self.callvote.reset(&mut self.state);
        self.xpsave_checkpoint_all_live_clients();
        self.hosts.active_mut().shutdown(true, &mut self.state);
        self.game_initialized = false;
        let open_handles: Vec<i32> = self.state.open_files.keys().copied().collect();
        for handle in open_handles {
            self.state.fs_close(handle);
        }

        self.state.snap_flag_server_bit ^= SNAPFLAG_SERVERCOUNT;
        self.state.fatal_game_error = None;
        self.state.tag_files.clear();
        self.state.sounds.clear();
        self.state.world.reset_entity_tokens();
        // Clear any linked entity colliders left over from before `map_restart` (`SV_ClearWorld`).
        for ent_num in 0..self.state.config.max_entities as i32 {
            self.state.world.collision_mut().unlink_entity(ent_num);
        }

        self.init_vehicle_defs_and_host(None, true)?;

        // Standard ET:Legacy 6-frame settle after `GAME_INIT(..., restart = qtrue)` so
        // world entities and spawn points finish initializing before re-attaching clients.
        //
        // Match `SV_MapRestart_f`: do NOT regenerate `world.baselines` / `flat_baselines` here.
        // Connected clients only receive `svc_baseline` inside `svc_gamestate` (on connect or map
        // change), never on `map_restart`, so overwriting server baselines without resending
        // `svc_gamestate` desynchronizes delta decoding (e.g. leaving the `goldrush` tank at its
        // pre-script brush origin instead of `spln0`).
        for _ in 0..6 {
            self.state.level_time_ms = self.state.level_time_ms.saturating_add(100);
            self.hosts
                .active_mut()
                .run_frame(self.state.level_time_ms, &mut self.state)?;
        }
        self.territory_last_input.clear();
        self.territory_selected_spawns.clear();
        self.territory_intermission = false;
        self.territory_match_started = false;
        self.territory_intermission_ready.clear();
        self.standalone_fireteams.clear();
        self.fireteam_opted_out.clear();
        self.last_auto_squad_ms = 0;
        self.state.clear_territory_client_syncs();
        self.state.pending_territory_host_events.clear();
        self.world_bounds.reset();
        if let Some(manifest) = self.territory_manifest.clone() {
            let map_name = self.state.world.map_name.clone();
            self.territory_engine = None;
            self.init_territory_engine_if_applicable(Some(&manifest), &map_name);
        } else if self.native_fireteams_enabled() {
            self.publish_fireteam_configstrings();
        }
        if self.native_bots_enabled() {
            self.bot_runtime.on_map_restart();
        }

        self.state.send_server_command(-1, "map_restart");

        let settled_time_ms = self.state.level_time_ms;
        let mut reattach = Vec::new();
        for (slot_idx, slot) in self.state.clients.iter_mut().enumerate() {
            if let Some(client) = slot.as_mut()
                && ServerState::is_live_client_state(client.state)
            {
                let was_active = client.state == ClientSlotState::Active;
                let is_bot = client.is_bot;
                client.delta_message = -1;
                client.force_no_delta = true;
                client.last_raw_usercmd_time = 0;
                client.timing_guard.reset_for_active(settled_time_ms);
                client.interest_state.clear();
                client.routed_sounds.clear();
                reattach.push((slot_idx, was_active, is_bot));
            }
        }

        for (slot_idx, was_active, is_bot) in reattach {
            match self.hosts.active_mut().client_connect(
                slot_idx as i32,
                false,
                is_bot,
                &mut self.state,
            ) {
                Ok(None) => {
                    if was_active || is_bot {
                        self.seed_initial_territory_sync_for_client(slot_idx);
                        let _ = self
                            .hosts
                            .active_mut()
                            .client_begin(slot_idx as i32, &mut self.state);
                        if !is_bot {
                            self.xpsave_on_client_begin(slot_idx);
                        }
                        if is_bot && self.native_bots_enabled() {
                            self.sync_bot_team_and_class(slot_idx, now);
                        }
                    }
                }
                Ok(Some(reason)) => {
                    let _ = self.drop_client_slot(slot_idx, &reason, now);
                }
                Err(err) => {
                    tracing::warn!(
                        client_num = slot_idx,
                        %err,
                        "GAME_CLIENT_CONNECT failed after map_restart"
                    );
                }
            }
        }

        self.sync_native_serverinfo_status();

        Ok(())
    }
}
